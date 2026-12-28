use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use lc_pycompat::{is_space, strip};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Result;
use crate::agent_process::{
    AgentCancellationScope, AgentProcessRequest, AgentProcessSpawner, cancelled, run_process,
    summary_error,
};
use crate::agent_wire::{CODEX_APP_SERVER, agent_failure, initialize_codex};
use crate::local_agent::{LocalAgentSettings, find_executable};
use crate::path::path_to_string;
use crate::unicode_data::is_printable;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentModel {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCatalog {
    pub executable: String,
    pub default_model: String,
    pub models: Vec<AgentModel>,
    pub warning: String,
}

pub fn local_agent_catalog(
    settings: &LocalAgentSettings,
    include_models: bool,
    spawner: &dyn AgentProcessSpawner,
    cancellation: Arc<dyn AgentCancellationScope>,
) -> Result<AgentCatalog> {
    if cancellation.is_cancelled() {
        return Err(cancelled());
    }
    let executable = find_executable(settings)?;
    let mut catalog = AgentCatalog {
        executable: path_to_string(&executable)
            .unwrap_or_else(|| executable.to_string_lossy())
            .into_owned(),
        default_model: String::new(),
        models: Vec::new(),
        warning: String::new(),
    };
    let mut request = AgentProcessRequest {
        executable,
        arguments: Vec::new(),
        label: settings.label()?.into(),
        timeout: Duration::from_secs(15),
    };
    if settings.agent == "codex" {
        request.arguments = CODEX_APP_SERVER
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect();
        codex_catalog(
            &mut catalog,
            include_models,
            spawner,
            &request,
            cancellation.clone(),
        )?;
    } else {
        request.timeout = Duration::from_secs(18);
        agy_catalog(
            &mut catalog,
            include_models,
            spawner,
            &mut request,
            cancellation.clone(),
        )?;
    }
    if cancellation.is_cancelled() {
        return Err(cancelled());
    }
    Ok(catalog)
}

fn model_id(value: &str) -> Option<&str> {
    if value.chars().take(1025).count() > 1024 || !is_printable(value) {
        return None;
    }
    let id = strip(value);
    (!id.is_empty()).then_some(id)
}

fn model_field(value: &Value) -> Option<&str> {
    value.as_str().and_then(model_id)
}

fn insert_model(
    models: &mut Vec<AgentModel>,
    indexes: &mut HashMap<String, usize>,
    id: &str,
    label: &str,
) {
    if let Some(&index) = indexes.get(id) {
        models[index].label = label.to_owned();
    } else {
        indexes.insert(id.to_owned(), models.len());
        models.push(AgentModel {
            id: id.to_owned(),
            label: label.to_owned(),
        });
    }
}

fn codex_catalog(
    catalog: &mut AgentCatalog,
    include_models: bool,
    spawner: &dyn AgentProcessSpawner,
    request: &AgentProcessRequest,
    cancellation: Arc<dyn AgentCancellationScope>,
) -> Result<()> {
    let result = run_process(spawner, request, cancellation, |pipe| {
        let mut rpc = initialize_codex(pipe)?;
        let configuration = rpc.read_config()?;
        if let Some(model) = model_field(&configuration["config"]["model"]) {
            catalog.default_model = model.to_owned();
            if !include_models {
                return Ok(());
            }
        }
        let mut params = json!({"limit": 100, "includeHidden": false, "modelProvider": "openai"});
        let mut cursors = HashSet::new();
        let mut indexes = HashMap::new();
        loop {
            let page = rpc.call("model/list", params.clone(), None)?;
            let items = page["data"]
                .as_array()
                .ok_or_else(|| summary_error("Codex 返回的模型列表格式无效"))?;
            for item in items {
                if item["hidden"] == Value::Bool(true) {
                    continue;
                }
                let Some(id) = model_field(&item["model"]).or_else(|| model_field(&item["id"]))
                else {
                    continue;
                };
                if catalog.default_model.is_empty() && item["isDefault"] == Value::Bool(true) {
                    catalog.default_model = id.to_owned();
                }
                if include_models {
                    let label = model_field(&item["displayName"]).unwrap_or(id);
                    insert_model(&mut catalog.models, &mut indexes, id, label);
                }
            }
            let cursor = &page["nextCursor"];
            if cursor.is_null() || (!include_models && !catalog.default_model.is_empty()) {
                return Ok(());
            }
            let Some(cursor) = cursor
                .as_str()
                .filter(|cursor| !cursor.is_empty() && cursors.insert((*cursor).to_owned()))
            else {
                return Err(summary_error("Codex 返回的模型分页信息无效"));
            };
            params["cursor"] = json!(cursor);
        }
    });
    catalog_warning(result, &mut catalog.warning)
}

fn agy_catalog(
    catalog: &mut AgentCatalog,
    include_models: bool,
    spawner: &dyn AgentProcessSpawner,
    request: &mut AgentProcessRequest,
    cancellation: Arc<dyn AgentCancellationScope>,
) -> Result<()> {
    request.arguments = ["--print", "/model", "--output-format", "json"]
        .map(str::to_owned)
        .to_vec();
    let result = agy_output(spawner, request, cancellation.clone()).and_then(|output| {
        let default = serde_json::from_str::<Value>(&output)
            .ok()
            .and_then(|response| {
                let command = &response["command"];
                (response["status"] == "SUCCESS" && command["name"] == "model")
                    .then(|| model_field(&command["data"]["id"]))
                    .flatten()
                    .map(str::to_owned)
            })
            .ok_or_else(|| summary_error("agy 未返回当前模型"))?;
        catalog.default_model = default;
        Ok(())
    });
    catalog_warning(result, &mut catalog.warning)?;
    if include_models {
        request.arguments = vec!["models".into()];
        let result = agy_output(spawner, request, cancellation).map(|output| {
            let mut indexes = HashMap::new();
            // Equivalent to str.splitlines(); splitting CRLF twice adds only an ignored empty row.
            for line in output.split([
                '\n', '\r', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}',
                '\u{2029}',
            ]) {
                if let Some((id, title)) = line.split_once('\t')
                    && let Some(id) = model_id(id).filter(|id| !id.chars().any(is_space))
                {
                    insert_model(
                        &mut catalog.models,
                        &mut indexes,
                        id,
                        model_id(title).unwrap_or(id),
                    );
                }
            }
        });
        catalog_warning(result, &mut catalog.warning)?;
    }
    Ok(())
}

fn agy_output(
    spawner: &dyn AgentProcessSpawner,
    request: &AgentProcessRequest,
    cancellation: Arc<dyn AgentCancellationScope>,
) -> Result<String> {
    run_process(spawner, request, cancellation, |pipe| {
        pipe.close_input()?;
        let mut output = Vec::new();
        while let Some(line) = pipe.read_line()? {
            output.extend(line);
        }
        if pipe.wait()? != 0 {
            output.extend(pipe.stderr_tail());
            return Err(agent_failure(
                pipe.label(),
                &String::from_utf8_lossy(&output),
                "catalog",
            ));
        }
        let bytes = output.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&output);
        Ok(String::from_utf8_lossy(bytes).into_owned())
    })
}

fn catalog_warning(result: Result<()>, warning: &mut String) -> Result<()> {
    if let Err(error) = result {
        if error.code != "summary_error" {
            return Err(error);
        }
        if warning.is_empty() {
            *warning = error.message;
        } else if *warning != error.message {
            warning.push(' ');
            warning.push_str(&error.message);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::model_id;

    #[test]
    fn model_id_budgets_match_python_fixture() {
        let fixtures: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/fixtures/step3/codepoint_budgets.json"
        ))
        .unwrap();
        for case in fixtures["cases"].as_array().unwrap() {
            if let Some(expected) = case["model_id"].as_str() {
                let text = case["text"].as_str().unwrap();
                assert_eq!(
                    model_id(text).unwrap_or_default().as_bytes(),
                    expected.as_bytes(),
                    "{}",
                    case["id"]
                );
            }
        }
    }

    #[test]
    fn model_ids_match_python_printability_and_codepoint_limits() {
        assert_eq!(model_id("  模型🫨 "), Some("模型🫨"));
        assert_eq!(model_id(""), None);
        assert_eq!(model_id("   "), None);
        for text in [
            "a\u{200d}b",
            "a\u{a0}",
            "a\u{feff}",
            "\u{0378}",
            "\u{e000}",
            "a\n",
            "a\t",
            "\u{1fae9}", // Added after Python 3.12's Unicode version.
        ] {
            assert_eq!(model_id(text), None, "{text:?}");
        }
        let limit = "🫨".repeat(1024);
        assert_eq!(model_id(&limit), Some(limit.as_str()));
        assert_eq!(model_id(&format!("{limit}x")), None);
        assert_eq!(
            model_id(&"e\u{301}".repeat(512)).unwrap().chars().count(),
            1024
        );
    }
}
