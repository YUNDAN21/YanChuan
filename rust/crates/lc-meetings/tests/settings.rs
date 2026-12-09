use lc_meetings::profiles::{ApiProfile, ApiProfileLibrary};
use lc_meetings::templates::{PromptTemplate, PromptTemplateLibrary, default_prompt_templates};
use serde_json::{Value, json};

#[test]
fn test_template_edits_selection_and_removal_keep_stable_ids_and_isolated_drafts() {
    let original =
        PromptTemplateLibrary::new(default_prompt_templates(), "general".into()).unwrap();
    let mut draft =
        PromptTemplateLibrary::new(original.templates().to_vec(), original.selected_id().into())
            .unwrap();
    let template = draft.add(" 项目周会 ", "只整理决定与下一步。").unwrap();
    assert_eq!(template.name, "项目周会");
    draft
        .update(&template.id, "研发周会", "保留负责人及截止日期。")
        .unwrap();
    draft.select("meeting").unwrap();
    draft.select(&template.id).unwrap();
    assert_eq!(draft.selected().id, template.id);
    assert_eq!(draft.selected().name, "研发周会");
    assert_eq!(draft.selected().prompt, "保留负责人及截止日期。");
    assert_eq!(original.templates().len(), 4);
    assert_eq!(original.selected_id(), "general");
    draft.remove(&template.id).unwrap();
    assert_eq!(draft.selected_id(), "general");
    assert_eq!(draft.templates().len(), 4);
}

#[test]
fn test_invalid_template_edits_leave_collection_unchanged_and_last_template_is_kept() {
    let template = PromptTemplate {
        id: "a".into(),
        name: "唯一模板".into(),
        prompt: "内容".into(),
    };
    let mut library = PromptTemplateLibrary::new(vec![template.clone()], "a".into()).unwrap();
    assert_eq!(
        library.update("a", "", "内容").unwrap_err().message,
        "模板名称不能为空"
    );
    assert_eq!(
        library.update("a", "名称", " \n ").unwrap_err().message,
        "总结提示词不能为空"
    );
    assert_eq!(
        library.add("新模板", "").unwrap_err().message,
        "总结提示词不能为空"
    );
    assert_eq!(
        library.remove("a").unwrap_err().message,
        "至少保留一个提示词模板"
    );
    assert_eq!(
        library.select("missing").unwrap_err().message,
        "提示词模板不存在"
    );
    assert_eq!(library.selected(), &template);
    assert_eq!(library.templates().len(), 1);
    assert_eq!(
        PromptTemplateLibrary::new(vec![template.clone(), template], "a".into())
            .err()
            .unwrap()
            .message,
        "提示词模板 ID 不能重复"
    );
}

fn profile() -> ApiProfile {
    serde_json::from_value(json!({
        "id": "a", "name": "默认", "base_url": "http://127.0.0.1:1/v1",
        "model": "old", "api_key": "synthetic-test-key"
    }))
    .unwrap()
}

#[test]
fn test_profile_crud_drafts_and_secret_representations() {
    let profile = profile();
    let original = ApiProfileLibrary::new(vec![profile.clone()], "a".into()).unwrap();
    let mut draft =
        ApiProfileLibrary::new(original.profiles().to_vec(), original.selected_id().into())
            .unwrap();
    let added = draft
        .add(ApiProfile {
            name: " Responses 服务 ".into(),
            base_url: Some(" http://127.0.0.1:2/v1/responses ".into()),
            protocol: Some("responses".into()),
            ..profile
        })
        .unwrap();
    assert!(!added.id.is_empty() && added.id != "a");
    let updated = ApiProfile {
        name: "远程服务".into(),
        ..added.clone()
    };
    draft.update(&added.id, updated).unwrap();
    assert_eq!(draft.selected().id, added.id);
    assert_eq!(draft.selected().protocol.as_deref(), Some("responses"));
    draft.selected().validate_for_inference("default").unwrap();
    assert_eq!(original.profiles().len(), 1);
    assert_eq!(original.selected_id(), "a");
    let failure = draft
        .update(&added.id, original.selected().clone())
        .unwrap_err();
    assert_eq!(failure.message, "API 配置 ID 不可更改");
    assert!(!failure.to_string().contains("synthetic-test-key"));
    draft.remove(&added.id).unwrap();
    assert_eq!(draft.selected_id(), "a");
    assert_eq!(
        draft.remove("a").unwrap_err().message,
        "至少保留一个 API 配置"
    );
}

#[test]
fn test_profile_validates_drafts_and_checks_inference_in_python_order() {
    let mut current = profile();
    current.model = Some(String::new());
    current.api_key = Some(String::new());
    current.validate().unwrap();
    assert_eq!(
        current
            .validate_for_inference("invalid")
            .unwrap_err()
            .message,
        "总结模型、密钥和超时时间需要有效配置"
    );
    current.protocol = Some("bad".into());
    assert_eq!(
        current
            .validate_for_inference("invalid")
            .unwrap_err()
            .message,
        "不支持的总结 API 协议"
    );
    current.base_url = Some("http://host:123456/path".into());
    assert_eq!(
        current
            .validate_for_inference("invalid")
            .unwrap_err()
            .message,
        "总结 API 端口无效"
    );
    current.connection = "agy".into();
    current.validate().unwrap();
    assert_eq!(
        current.validate_for_inference("none").unwrap_err().message,
        "Antigravity (agy) 不支持所选思考强度"
    );
    current.connection = "codex".into();
    current.validate_for_inference("none").unwrap();
    current.model = Some(" --flag".into());
    assert_eq!(
        current
            .validate_for_inference("invalid")
            .unwrap_err()
            .message,
        "本地 Agent 路径或模型无效"
    );
    current.model = Some(String::new());
    assert_eq!(
        current
            .validate_for_inference("invalid")
            .unwrap_err()
            .message,
        "Codex 不支持所选思考强度"
    );
}

#[test]
fn test_builtin_templates_match_python_bytes_and_order() {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/meeting_store.json")).unwrap();
    assert_eq!(
        serde_json::to_value(default_prompt_templates()).unwrap(),
        fixture["templates"]
    );
}
