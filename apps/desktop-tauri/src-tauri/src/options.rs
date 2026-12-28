use crate::bridge::Launch;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
};

const RUST_BACKEND: &str = "yanchuan-backend.exe";
const BACKEND_ARGUMENT_ERROR: &str = "--backend 须指定 python、rust 或后端 exe 的完整路径。";
const BACKEND_SELECTION_ERROR: &str = "后端须指定为 python、rust 或后端 exe 的完整路径。";

#[derive(Clone)]
pub struct Options {
    pub launch: Launch,
    pub startup: bool,
    pub exit: bool,
    pub report: Option<PathBuf>,
    pub scene: Option<String>,
}

impl Options {
    pub fn read() -> Result<Self, String> {
        Self::parse(
            env::args().skip(1).collect(),
            &env::current_exe().map_err(|error| error.to_string())?,
            env::var("YANCHUAN_BACKEND").ok().as_deref(),
            env::var_os("LOCALAPPDATA").as_deref().map(Path::new),
        )
    }

    fn parse(
        args: Vec<String>,
        exe: &Path,
        environment_backend: Option<&str>,
        local_app_data: Option<&Path>,
    ) -> Result<Self, String> {
        let mut values = HashMap::new();
        let mut flags = HashSet::new();
        let mut iter = args.into_iter();
        while let Some(name) = iter.next() {
            match name.as_str() {
                "--verify-startup" | "--verify-exit" => {
                    flags.insert(name);
                }
                "--root" | "--data-root" | "--backend" | "--backend-python"
                | "--native-library" | "--verify-pcm" | "--report" | "--scene" => {
                    let value = iter
                        .next()
                        .filter(|value| !value.is_empty() && !value.starts_with("--"));
                    if name == "--backend" {
                        let value = value
                            .filter(|value| !value.trim().is_empty())
                            .ok_or(BACKEND_ARGUMENT_ERROR)?;
                        values.entry(name).or_insert(value);
                    } else {
                        let value = value.ok_or_else(|| format!("参数 {name} 缺少路径"))?;
                        if values.insert(name.clone(), value).is_some() {
                            return Err(format!("参数 {name} 重复"));
                        }
                    }
                }
                _ => return Err(format!("未知参数：{name}")),
            }
        }

        let root = values
            .get("--root")
            .map(PathBuf::from)
            .or_else(|| find_root(exe))
            .ok_or("请通过项目启动脚本运行应用，或指定 --root。")?;
        let root =
            std::path::absolute(root).map_err(|error| format!("无法打开应用目录：{error}"))?;
        let marker = find_marker(&root);

        let runtime: Value = match marker.as_ref() {
            Some(path) => {
                let contents =
                    fs::read(path).map_err(|error| format!("无法读取运行时配置：{error}"))?;
                let json = contents
                    .strip_prefix(&[0xef, 0xbb, 0xbf])
                    .unwrap_or(&contents);
                serde_json::from_slice(json).map_err(|error| format!("运行时配置无效：{error}"))?
            }
            None => Value::Null,
        };
        let portable = match runtime.get("portable_data") {
            Some(Value::Bool(flag)) => *flag,
            Some(_) => return Err("运行时配置项 portable_data 须为布尔值。".into()),
            None => false,
        };
        let data = if let Some(path) = values.get("--data-root") {
            PathBuf::from(path)
        } else if portable {
            root.join("local-data")
        } else if marker.is_some() {
            let local = local_app_data.ok_or("找不到本地应用数据目录，请指定 --data-root。")?;
            let legacy = local.join("LiveCaptions");
            if legacy.is_dir() {
                legacy
            } else {
                local.join("YanChuan")
            }
        } else {
            return Err("开发模式必须指定独立的 --data-root。".into());
        };
        let runtime_value = |name| runtime[name].as_str().filter(|value| !value.is_empty());
        let (backend, is_python) = resolve_backend(
            &root,
            marker.is_some(),
            values.get("--backend").map(String::as_str),
            if portable { None } else { environment_backend },
            runtime_value("backend"),
            values.get("--backend-python").map(Path::new),
        )?;
        let native = values
            .get("--native-library")
            .map(PathBuf::from)
            .or_else(|| runtime_value("native_runtime").map(|value| root.join(value)));
        let scene = values.get("--scene").cloned();
        if scene
            .as_deref()
            .is_some_and(|value| !["meeting", "captions"].contains(&value))
        {
            return Err("场景须为 meeting 或 captions".into());
        }

        fs::create_dir_all(&data).map_err(|error| error.to_string())?;
        let data = data.canonicalize().map_err(|error| error.to_string())?;
        Ok(Self {
            launch: Launch {
                root,
                data,
                backend,
                is_python,
                native,
                pcm: values.get("--verify-pcm").map(PathBuf::from),
                #[cfg(test)]
                script: None,
            },
            startup: flags.contains("--verify-startup"),
            exit: flags.contains("--verify-exit"),
            report: values.get("--report").map(PathBuf::from),
            scene,
        })
    }

    pub fn verifying(&self) -> bool {
        self.startup || self.exit || self.launch.pcm.is_some()
    }
}

fn find_marker(root: &Path) -> Option<PathBuf> {
    ["yanchuan.runtime.json", "livecaptions.runtime.json"]
        .into_iter()
        .map(|name| root.join(name))
        .find(|path| path.is_file())
}

fn find_root(exe: &Path) -> Option<PathBuf> {
    let directory = exe.parent()?;
    if find_marker(directory).is_some() {
        return Some(directory.to_owned());
    }
    directory
        .ancestors()
        .find(|path| {
            path.join("pyproject.toml").is_file() && path.join("src/livecaptions_asr").is_dir()
        })
        .map(Path::to_owned)
}

fn resolve_backend(
    root: &Path,
    bundled: bool,
    argument: Option<&str>,
    environment: Option<&str>,
    marker: Option<&str>,
    python_override: Option<&Path>,
) -> Result<(PathBuf, bool), String> {
    let explicit = argument
        .filter(|value| !value.trim().is_empty())
        .or_else(|| environment.filter(|value| !value.trim().is_empty()));
    let selection = explicit.or(marker).unwrap_or("rust");
    if selection.eq_ignore_ascii_case("python") {
        let bundled_python = root.join("backend/python/python.exe");
        let path = python_override.map(Path::to_owned).unwrap_or_else(|| {
            if bundled_python.is_file() {
                bundled_python
            } else {
                root.join("apps/desktop-backend/.venv/Scripts/python.exe")
            }
        });
        return Ok((path, true));
    }

    if selection.eq_ignore_ascii_case("rust") {
        let executable = if bundled {
            root.join("backend").join(RUST_BACKEND)
        } else {
            let target = root.join("rust/target");
            let release = target.join("release").join(RUST_BACKEND);
            let debug = target.join("debug").join(RUST_BACKEND);
            if release.is_file() || !debug.is_file() {
                release
            } else {
                debug
            }
        };
        return Ok((executable, false));
    }

    let path = Path::new(selection);
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
        || (explicit.is_some() && !path.is_absolute())
    {
        return Err(BACKEND_SELECTION_ERROR.into());
    }
    let executable = if explicit.is_some() {
        path.to_owned()
    } else {
        std::path::absolute(root.join(path)).map_err(|error| error.to_string())?
    };
    let is_python = executable.file_name().is_some_and(|name| {
        name.eq_ignore_ascii_case("python.exe") || name.eq_ignore_ascii_case("pythonw.exe")
    });
    let executable = if explicit.is_none() && is_python {
        python_override.map(Path::to_owned).unwrap_or(executable)
    } else {
        executable
    };
    Ok((executable, is_python))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn development_requires_a_data_root_and_finds_the_python_project_marker() {
        let root = crate::test_data_dir();
        fs::write(root.join("pyproject.toml"), "").unwrap();
        fs::create_dir_all(root.join("src/livecaptions_asr")).unwrap();
        let exe = root.join("build/bin/YanChuan.exe");
        assert_eq!(find_root(&exe), Some(root.clone()));
        assert!(
            Options::parse(vec![], &exe, None, None)
                .err()
                .unwrap()
                .contains("--data-root")
        );
        assert_eq!(
            Options::parse(vec!["--backend".into(), "  ".into()], &exe, None, None)
                .err()
                .unwrap(),
            BACKEND_ARGUMENT_ERROR,
        );
        let options = Options::parse(
            vec![
                "--data-root".into(),
                root.join("isolated").to_string_lossy().into_owned(),
            ],
            &exe,
            None,
            None,
        )
        .unwrap();
        assert!(options.launch.native.is_none());
    }

    #[test]
    fn bundled_marker_priority_native_library_and_legacy_data_directory() {
        let root = crate::test_data_dir();
        let local = root.join("local");
        fs::write(
            root.join("livecaptions.runtime.json"),
            r#"{"backend":"python"}"#,
        )
        .unwrap();
        fs::write(
            root.join("yanchuan.runtime.json"),
            r#"{"backend":"rust","native_runtime":"backend/native/crispasr.dll"}"#,
        )
        .unwrap();
        let exe = root.join("YanChuan.exe");
        let options = Options::parse(vec![], &exe, None, Some(&local)).unwrap();
        assert_eq!(
            options.launch.backend,
            options.launch.root.join("backend/yanchuan-backend.exe")
        );
        assert_eq!(
            options.launch.native,
            Some(options.launch.root.join("backend/native/crispasr.dll"))
        );
        assert_eq!(
            options.launch.data,
            local.join("YanChuan").canonicalize().unwrap()
        );
        fs::create_dir_all(local.join("LiveCaptions")).unwrap();
        let options = Options::parse(vec![], &exe, None, Some(&local)).unwrap();
        assert_eq!(
            options.launch.data,
            local.join("LiveCaptions").canonicalize().unwrap()
        );
    }

    #[test]
    fn portable_data_stays_beside_executable_unless_explicitly_redirected() {
        let root = crate::test_data_dir();
        let local = root.join("daily");
        fs::create_dir_all(local.join("LiveCaptions")).unwrap();
        let marker = root.join("yanchuan.runtime.json");
        fs::write(&marker, r#"{"backend":"rust","portable_data":true}"#).unwrap();
        let exe = root.join("YanChuan.exe");
        let options = Options::parse(vec![], &exe, Some("python"), Some(&local)).unwrap();
        assert_eq!(
            options.launch.data,
            root.join("local-data").canonicalize().unwrap()
        );
        assert_eq!(
            options.launch.backend,
            root.join("backend").join(RUST_BACKEND)
        );
        assert!(!options.launch.is_python);
        let isolated = root.join("validation");
        let redirected = Options::parse(
            vec![
                "--data-root".into(),
                isolated.to_string_lossy().into_owned(),
            ],
            &exe,
            None,
            None,
        )
        .unwrap();
        assert_eq!(redirected.launch.data, isolated.canonicalize().unwrap());
        fs::write(&marker, r#"{"portable_data":"true"}"#).unwrap();
        assert!(Options::parse(vec![], &exe, None, Some(&local)).is_err());
        assert!(!local.join("YanChuan").exists());
    }

    #[test]
    fn backend_precedence_and_python_override_match_winui() {
        let root = crate::test_data_dir();
        let python = root.join("override/python.exe");
        let explicit = root.join("explicit/PYTHONW.EXE");
        let resolve = |argument, environment, marker| {
            resolve_backend(&root, true, argument, environment, marker, Some(&python)).unwrap()
        };
        assert_eq!(
            resolve(explicit.to_str(), Some("rust"), Some("backend/python.exe")),
            (explicit.clone(), true),
        );
        assert_eq!(
            resolve(None, Some("RUST"), Some("python")),
            (root.join("backend").join(RUST_BACKEND), false)
        );
        assert_eq!(
            resolve(None, Some(" "), Some("backend/python.exe")),
            (python.clone(), true)
        );
        assert_eq!(resolve(Some("python"), None, None), (python, true));
        assert_eq!(
            resolve_backend(&root, false, None, Some("relative.exe"), None, None).unwrap_err(),
            BACKEND_SELECTION_ERROR,
        );
    }

    #[test]
    fn development_rust_prefers_release_then_debug() {
        let root = crate::test_data_dir();
        let release = root.join("rust/target/release").join(RUST_BACKEND);
        let debug = root.join("rust/target/debug").join(RUST_BACKEND);
        let resolve = || resolve_backend(&root, false, None, None, None, None).unwrap();
        assert_eq!(resolve(), (release.clone(), false));
        for path in [&debug, &release] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
            assert_eq!(resolve(), (path.clone(), false));
        }
    }
}
