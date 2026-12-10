use crate::{AppState, bridge::backend_log_path, require_main};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use tauri::{State, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, FilePath};

const PATH_OUTSIDE_DATA: &str = "只能打开数据目录内的路径。";
const NETWORK_PATH: &str = "不支持打开网络路径。";
const MISSING_LOG: &str = "启动本地后端后会生成诊断日志。";

pub fn lock_instance(data: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    options.open(data.join(".desktop.instance.lock"))
}

#[derive(Clone, Copy)]
enum PathKind {
    Directory,
    File,
}

fn reject_network_path(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next() {
        use std::path::Prefix;
        use windows::{Win32::Storage::FileSystem::GetDriveTypeW, core::PCWSTR};

        match prefix.kind() {
            Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => {
                const DRIVE_REMOTE: u32 = 4;
                let root = [u16::from(drive), b':' as u16, b'\\' as u16, 0];
                if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } == DRIVE_REMOTE {
                    return Err(NETWORK_PATH.into());
                }
            }
            _ => return Err(NETWORK_PATH.into()),
        }
    }
    #[cfg(not(windows))]
    if path.to_string_lossy().starts_with("//") {
        return Err(NETWORK_PATH.into());
    }
    Ok(())
}

fn same_component(left: std::path::Component<'_>, right: std::path::Component<'_>) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
        let left: Vec<_> = left.as_os_str().encode_wide().collect();
        let right: Vec<_> = right.as_os_str().encode_wide().collect();
        unsafe { CompareStringOrdinal(&left, &right, true) == CSTR_EQUAL }
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn within_data(data: &Path, target: &Path) -> bool {
    let mut target_components = target.components();
    data.components().all(|component| {
        target_components
            .next()
            .is_some_and(|other| same_component(component, other))
    })
}

fn checked_path(data: &Path, target: &Path, kind: PathKind) -> Result<PathBuf, String> {
    reject_network_path(data)?;
    reject_network_path(target)?;
    let data = data.canonicalize().map_err(|_| "无法访问数据目录。")?;
    let target = target.canonicalize().map_err(|_| "找不到指定路径。")?;
    reject_network_path(&data)?;
    reject_network_path(&target)?;
    if !within_data(&data, &target) {
        return Err(PATH_OUTSIDE_DATA.into());
    }
    let metadata = target.metadata().map_err(|_| "无法访问指定路径。")?;
    match kind {
        PathKind::Directory if !metadata.is_dir() => return Err("指定路径不是目录。".into()),
        PathKind::File if !metadata.is_file() => return Err("指定路径不是普通文件。".into()),
        _ => {}
    }
    Ok(target)
}

fn checked_log(data: &Path) -> Result<PathBuf, String> {
    reject_network_path(data)?;
    let log = backend_log_path(data);
    let metadata = match log.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(MISSING_LOG.into());
        }
        Err(_) => return Err("无法访问诊断日志。".into()),
    };
    if metadata.file_type().is_symlink() {
        return Err("诊断日志不能是符号链接。".into());
    }
    checked_path(data, &log, PathKind::File)
}

fn explorer(path: &Path, select: bool) -> Result<(), String> {
    let mut command = Command::new("explorer.exe");
    #[cfg(windows)]
    {
        use std::{
            ffi::OsString,
            os::windows::{
                ffi::{OsStrExt, OsStringExt},
                process::CommandExt,
            },
        };
        let wide: Vec<_> = path.as_os_str().encode_wide().collect();
        let verbatim: Vec<_> = r"\\?\".encode_utf16().collect();
        let wide = wide.strip_prefix(verbatim.as_slice()).unwrap_or(&wide);
        if wide.contains(&u16::from(b'"')) {
            return Err("指定路径含有无效字符。".into());
        }
        let path = OsString::from_wide(wide);
        if select || wide.contains(&u16::from(b',')) {
            let mut argument = OsString::from(if select { "/select,\"" } else { "\"" });
            argument.push(path);
            argument.push("\"");
            command.raw_arg(argument);
        } else {
            command.arg(path);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = select;
        command.arg(path);
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("无法打开指定路径：{error}"))
}

#[tauri::command]
pub fn open_directory(
    window: WebviewWindow,
    state: State<'_, AppState>,
    path: String,
) -> Result<(), String> {
    require_main(window.label())?;
    let target = checked_path(
        &state.options.launch.data,
        Path::new(&path),
        PathKind::Directory,
    )?;
    explorer(&target, false)
}

#[tauri::command]
pub fn reveal_file(
    window: WebviewWindow,
    state: State<'_, AppState>,
    path: String,
) -> Result<(), String> {
    require_main(window.label())?;
    let target = checked_path(&state.options.launch.data, Path::new(&path), PathKind::File)?;
    explorer(&target, true)
}

#[tauri::command]
pub fn open_backend_log(window: WebviewWindow, state: State<'_, AppState>) -> Result<(), String> {
    require_main(window.label())?;
    explorer(&checked_log(&state.options.launch.data)?, false)
}

#[tauri::command]
pub fn clipboard_write(window: WebviewWindow, text: String) -> Result<(), String> {
    require_main(window.label())?;
    #[cfg(windows)]
    return write_unicode_clipboard(&window, &text);
    #[cfg(not(windows))]
    {
        let _ = text;
        Err("当前平台不支持系统剪贴板。".into())
    }
}

#[cfg(windows)]
fn write_unicode_clipboard(window: &WebviewWindow, text: &str) -> Result<(), String> {
    use std::{mem::size_of_val, ptr, thread, time::Duration};
    use windows::Win32::{
        Foundation::{GlobalFree, HANDLE},
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        },
    };

    if text.contains('\0') {
        return Err("剪贴板文本不能包含空字符。".into());
    }
    let owner = window.hwnd().map_err(|error| error.to_string())?;
    let text: Vec<_> = text.encode_utf16().chain([0]).collect();

    // The clipboard owns the movable allocation after SetClipboardData succeeds.
    let result = unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, size_of_val(text.as_slice()))
            .map_err(|error| format!("无法写入剪贴板：{error}"))?;
        let destination = GlobalLock(memory).cast::<u16>();
        let result = if destination.is_null() {
            Err(windows::core::Error::from_thread())
        } else {
            ptr::copy_nonoverlapping(text.as_ptr(), destination, text.len());
            let _ = GlobalUnlock(memory);
            let mut opened = OpenClipboard(Some(owner));
            for _ in 0..5 {
                if opened.is_ok() {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
                opened = OpenClipboard(Some(owner));
            }
            opened.and_then(|()| {
                const CF_UNICODETEXT: u32 = 13;
                let result = EmptyClipboard().and_then(|()| {
                    SetClipboardData(CF_UNICODETEXT, Some(HANDLE(memory.0))).map(|_| ())
                });
                let _ = CloseClipboard();
                result
            })
        };
        if result.is_err() {
            let _ = GlobalFree(Some(memory));
        }
        result
    };
    result.map_err(|error| format!("无法写入剪贴板：{error}"))
}

fn dialog_result(file: Option<FilePath>) -> Result<Option<PathBuf>, String> {
    file.map(|file| file.into_path().map_err(|error| error.to_string()))
        .transpose()
}

#[tauri::command]
pub async fn recording_open(window: WebviewWindow) -> Result<Option<PathBuf>, String> {
    require_main(window.label())?;
    let (send, receive) = tokio::sync::oneshot::channel();
    window
        .dialog()
        .file()
        .set_parent(&window)
        .add_filter("录音", &["wav", "flac"])
        .pick_file(move |file| {
            let _ = send.send(dialog_result(file));
        });
    receive.await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn pick_folder(window: WebviewWindow) -> Result<Option<PathBuf>, String> {
    require_main(window.label())?;
    let (send, receive) = tokio::sync::oneshot::channel();
    window
        .dialog()
        .file()
        .set_parent(&window)
        .pick_folder(move |folder| {
            let _ = send.send(dialog_result(folder));
        });
    receive.await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn pick_model_file(window: WebviewWindow) -> Result<Option<PathBuf>, String> {
    require_main(window.label())?;
    let (send, receive) = tokio::sync::oneshot::channel();
    window
        .dialog()
        .file()
        .set_parent(&window)
        .add_filter("GGUF", &["gguf"])
        .pick_file(move |file| {
            let _ = send.send(dialog_result(file));
        });
    let file = receive.await.map_err(|error| error.to_string())??;
    if file.as_ref().is_some_and(|path| {
        !path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("gguf"))
    }) {
        return Err("请选择 GGUF 模型文件。".into());
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn instance_lock_is_exclusive_and_released_with_the_handle() {
        let data = crate::test_data_dir();
        let first = lock_instance(&data).unwrap();
        assert!(lock_instance(&data).is_err());
        drop(first);
        assert!(lock_instance(&data).is_ok());
    }

    #[test]
    fn rejects_parent_traversal_and_sibling_prefix() {
        let root = crate::test_data_dir();
        let data = root.join("data");
        let sibling = root.join("data2");
        fs::create_dir(&data).unwrap();
        fs::create_dir(&sibling).unwrap();
        for outside in [&sibling, &data.join("../data2")] {
            assert_eq!(
                checked_path(&data, outside, PathKind::Directory).unwrap_err(),
                PATH_OUTSIDE_DATA
            );
        }
    }

    #[test]
    fn validates_existence_and_type() {
        let data = crate::test_data_dir();
        let file = data.join("recording.wav");
        fs::write(&file, "").unwrap();
        assert!(checked_path(&data, &file, PathKind::File).is_ok());
        assert!(checked_path(&data, &data, PathKind::Directory).is_ok());
        assert!(checked_path(&data, &file, PathKind::Directory).is_err());
        assert!(checked_path(&data, &data, PathKind::File).is_err());
        assert!(checked_path(&data, &data.join("missing"), PathKind::File).is_err());
        assert_eq!(checked_log(&data).unwrap_err(), MISSING_LOG);
    }

    #[cfg(windows)]
    #[test]
    fn path_components_ignore_case_and_network_paths_are_rejected() {
        assert!(within_data(
            Path::new(r"\\?\C:\Data\Étage"),
            Path::new(r"\\?\c:\DATA\étage\file.txt")
        ));
        assert!(!within_data(
            Path::new(r"\\?\C:\Data"),
            Path::new(r"\\?\C:\Data2\file.txt")
        ));
        let data = crate::test_data_dir();
        for path in [
            r"\\server\share\file",
            r"\\?\UNC\server\share\file",
            r"\\.\pipe\file",
        ] {
            assert_eq!(
                checked_path(&data, Path::new(path), PathKind::File).unwrap_err(),
                NETWORK_PATH
            );
        }
    }

    #[test]
    fn rejects_symlink_escape_and_symlink_log_even_when_it_points_inside() {
        #[cfg(unix)]
        use std::os::unix::fs::symlink as symlink_file;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_file;

        let root = crate::test_data_dir();
        let data = root.join("data");
        fs::create_dir(&data).unwrap();
        let outside = root.join("outside.txt");
        fs::write(&outside, "").unwrap();
        let link = data.join("link.txt");
        symlink_file(&outside, &link).unwrap();
        assert_eq!(
            checked_path(&data, &link, PathKind::File).unwrap_err(),
            PATH_OUTSIDE_DATA
        );

        let inside = data.join("inside.txt");
        fs::write(&inside, "").unwrap();
        let log = backend_log_path(&data);
        fs::create_dir_all(log.parent().unwrap()).unwrap();
        symlink_file(&inside, &log).unwrap();
        assert_eq!(checked_log(&data).unwrap_err(), "诊断日志不能是符号链接。");
    }
}
