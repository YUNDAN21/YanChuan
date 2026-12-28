use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use serde_json::Value;

struct Dependencies {
    internal: &'static [&'static str],
    external: &'static [&'static str],
}

fn allowed(package: &str) -> Option<Dependencies> {
    let (internal, external): (&[_], &[_]) = match package {
        "lc-pycompat" => (&[], &["serde_json"]),
        "lc-asr-core" => (&["lc-pycompat"], &["serde", "serde_json", "thiserror"]),
        "lc-asr-dsp" => (&[], &["rustfft"]),
        "lc-asr-text" => (&["lc-asr-core", "lc-pycompat"], &[]),
        "lc-asr-audio-file" => (&["lc-asr-core", "lc-asr-dsp", "lc-pycompat"], &["claxon"]),
        "lc-asr-native" => (
            &["lc-asr-core", "lc-pycompat"],
            &["parking_lot", "windows-sys"],
        ),
        "lc-ort" => (&["lc-asr-core"], &["ort", "windows-sys"]),
        "lc-vad-silero" => (&["lc-asr-core", "lc-ort"], &[]),
        "lc-whisper-features" => (&["lc-asr-core", "lc-asr-dsp"], &[]),
        "lc-endpoint-smart-turn" => (
            &["lc-asr-core", "lc-ort", "lc-whisper-features"],
            &["parking_lot"],
        ),
        "lc-asr-segment" => (&["lc-asr-core", "lc-asr-dsp", "lc-pycompat"], &[]),
        "lc-asr-pipeline" => (
            &[
                "lc-asr-core",
                "lc-asr-segment",
                "lc-asr-text",
                "lc-asr-audio-file",
                "lc-pycompat",
            ],
            &["parking_lot"],
        ),
        "lc-capture" => (
            &["lc-asr-core", "lc-asr-dsp", "lc-pycompat"],
            &["parking_lot", "crossbeam-channel"],
        ),
        "lc-capture-wasapi" => (&["lc-capture", "lc-asr-core"], &["windows"]),
        "lc-translation" => (&["lc-pycompat"], &["parking_lot", "serde"]),
        "lc-meetings" => (
            &["lc-pycompat"],
            &[
                "rusqlite",
                "serde",
                "serde_json",
                "thiserror",
                "parking_lot",
                "uuid",
                "chrono",
                "windows-sys",
            ],
        ),
        "lc-voice" => (&[], &["serde"]),
        "lc-service" => (
            &[
                "lc-asr-core",
                "lc-asr-text",
                "lc-asr-audio-file",
                "lc-asr-native",
                "lc-ort",
                "lc-vad-silero",
                "lc-endpoint-smart-turn",
                "lc-asr-segment",
                "lc-asr-pipeline",
                "lc-capture",
                "lc-capture-wasapi",
                "lc-meetings",
                "lc-translation",
                "lc-voice",
                "lc-pycompat",
            ],
            &[
                "serde",
                "serde_json",
                "thiserror",
                "parking_lot",
                "crossbeam-channel",
                "uuid",
                "chrono",
                "rusqlite",
                "windows",
                "windows-sys",
            ],
        ),
        "lc-backend" => (
            &[
                "lc-service",
                "lc-meetings",
                "lc-asr-core",
                "lc-capture",
                "lc-pycompat",
            ],
            &[
                "serde",
                "serde_json",
                "parking_lot",
                "crossbeam-channel",
                "windows-sys",
            ],
        ),
        "lc-tools" => (&[], &["serde_json", "windows-sys"]),
        _ => return None,
    };
    Some(Dependencies { internal, external })
}

const DETECTORS: &[&str] = &["lc-vad-silero", "lc-endpoint-smart-turn"];
const MODELS: &[&str] = &[
    "lc-asr-native",
    "lc-ort",
    "lc-vad-silero",
    "lc-whisper-features",
    "lc-endpoint-smart-turn",
];
const DESKTOP: &[&str] = &["lc-meetings", "lc-translation", "lc-service", "lc-backend"];
const POLICIES: &[&str] = &["lc-asr-segment", "lc-asr-pipeline", "lc-capture"];

fn forbidden(source: &str, target: &str, direct: bool) -> bool {
    source == "lc-voice"
        || (DETECTORS.contains(&source) && DETECTORS.contains(&target))
        || (POLICIES.contains(&source) && MODELS.contains(&target))
        || (MODELS.contains(&source) && POLICIES.contains(&target))
        || (source.starts_with("lc-asr-")
            && (target.starts_with("lc-capture") || target == "lc-tools"))
        || (source == "lc-translation" && target != "lc-pycompat")
        || (source == "lc-meetings"
            && (target.starts_with("lc-asr-")
                || target.starts_with("lc-capture")
                || MODELS.contains(&target)
                || matches!(target, "lc-translation" | "lc-service" | "lc-backend")))
        || ((source.starts_with("lc-asr-") || source.starts_with("lc-capture"))
            && DESKTOP.contains(&target))
        // Service owns model composition. Only the direct backend edge is forbidden.
        || (direct && source == "lc-backend"
            && (MODELS.contains(&target) || target == "lc-capture-wasapi"))
}

type InternalGraph<'a> = BTreeMap<&'a str, BTreeSet<&'a str>>;

fn check_transitive_edges(graph: &InternalGraph<'_>, findings: &mut BTreeSet<String>) {
    for (&source, direct) in graph {
        let mut visited = BTreeSet::from([source]);
        let mut pending: Vec<_> = direct.iter().map(|&target| vec![source, target]).collect();
        while let Some(path) = pending.pop() {
            let target = *path.last().unwrap();
            if forbidden(source, target, path.len() == 2) {
                findings.insert(format!("forbidden dependency path {}", path.join(" -> ")));
            }
            if !visited.insert(target) {
                continue;
            }
            for &next in &graph[target] {
                let mut path = path.clone();
                path.push(next);
                pending.push(path);
            }
        }
    }
}

#[test]
fn normal_dependencies_follow_workspace_contract() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| env!("CARGO").into());
    let output = Command::new(cargo)
        .current_dir(workspace)
        .args(["metadata", "--format-version", "1", "--offline", "--locked"])
        .output()
        .expect("run cargo metadata");
    assert!(
        output.status.success(),
        "cargo metadata failed:\n{}",
        String::from_utf8_lossy(&output.stderr),
    );
    let metadata: Value = serde_json::from_slice(&output.stdout).expect("parse cargo metadata");
    let packages: BTreeMap<_, _> = metadata["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|package| (package["id"].as_str().unwrap(), package))
        .collect();
    let members: BTreeSet<_> = metadata["workspace_members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| member.as_str().unwrap())
        .collect();
    let names: BTreeMap<_, _> = members
        .iter()
        .map(|&id| (packages[id]["name"].as_str().unwrap(), id))
        .collect();
    assert_eq!(names.len(), 20, "workspace crate inventory");

    let mut findings = BTreeSet::new();
    let mut graph: InternalGraph<'_> = names.keys().map(|&name| (name, BTreeSet::new())).collect();
    for node in metadata["resolve"]["nodes"].as_array().unwrap() {
        let id = node["id"].as_str().unwrap();
        if !members.contains(id) {
            continue;
        }
        let source = packages[id]["name"].as_str().unwrap();
        let Some(policy) = allowed(source) else {
            findings.insert(format!("no dependency policy for {source}"));
            continue;
        };

        for dependency in node["deps"].as_array().unwrap() {
            if !dependency["dep_kinds"]
                .as_array()
                .unwrap()
                .iter()
                .any(|kind| kind["kind"].is_null())
            {
                continue;
            }
            let target_id = dependency["pkg"].as_str().unwrap();
            let target = packages[target_id]["name"].as_str().unwrap();
            if members.contains(target_id) {
                graph.get_mut(source).unwrap().insert(target);
                if source != "lc-tools" && !policy.internal.contains(&target) {
                    findings.insert(format!(
                        "unapproved internal dependency {source} -> {target}"
                    ));
                }
            } else if !policy.external.contains(&target) {
                findings.insert(format!(
                    "unapproved external dependency {source} -> {target}"
                ));
            }
        }

        // Inactive optional normal dependencies still broaden the frozen
        // interface when a later feature activates them.
        for dependency in packages[id]["dependencies"].as_array().unwrap() {
            if !dependency["kind"].is_null() || dependency["optional"].as_bool() != Some(true) {
                continue;
            }
            let target = dependency["name"].as_str().unwrap();
            let internal = dependency["source"].is_null() && names.contains_key(target);
            if internal {
                graph.get_mut(source).unwrap().insert(target);
            }
            let approved = if internal {
                source == "lc-tools" || policy.internal.contains(&target)
            } else {
                policy.external.contains(&target)
            };
            if !approved {
                findings.insert(format!(
                    "unapproved optional dependency {source} -> {target}"
                ));
            }
        }
    }
    check_transitive_edges(&graph, &mut findings);
    assert!(
        findings.is_empty(),
        "dependency contract violations:\n{}",
        findings.into_iter().collect::<Vec<_>>().join("\n"),
    );
}

#[test]
fn voice_is_composed_only_by_outer_layers() {
    let voice = allowed("lc-voice").unwrap();
    assert!(voice.internal.is_empty());
    assert!(forbidden("lc-voice", "lc-service", true));
    assert!(allowed("lc-service").unwrap().internal.contains(&"lc-voice"));
    assert!(!allowed("lc-asr-core").unwrap().internal.contains(&"lc-voice"));
}
