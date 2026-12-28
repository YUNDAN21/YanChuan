mod bridge;
mod caption;
mod diagnostics;
mod metrics;
mod options;
mod platform;
mod playback;
mod system;
use bridge::Bridge;
use metrics::Metrics;
use options::Options;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri::{
    Emitter, Manager, State, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    webview::NewWindowResponse,
};

struct AppState {
    bridge: Arc<Bridge>,
    options: Options,
    metrics: Metrics,
    editor_ready: AtomicBool,
    exiting: AtomicBool,
    finished: AtomicBool,
    close_to_tray: AtomicBool,
    caption: Mutex<caption::CaptionFeed>,
    caption_session: tokio::sync::Mutex<()>,
    theme: Mutex<String>,
    caption_presentation: Mutex<Value>,
    accent: Value,
    _instance_lock: fs::File,
}
fn trace(state: &AppState, stage: &str) {
    state.metrics.record(stage);
}

fn same_app_origin(url: &Url, app_url: &Url) -> bool {
    url.scheme() == app_url.scheme()
        && url.host() == app_url.host()
        && url.port_or_known_default() == app_url.port_or_known_default()
        && url.username().is_empty()
        && url.password().is_none()
}

fn app_webview<'a>(
    app: &'a tauri::AppHandle,
    label: &str,
) -> WebviewWindowBuilder<'a, tauri::Wry, tauri::AppHandle> {
    let app_url = if tauri::is_dev() {
        app.config().build.dev_url.clone()
    } else {
        None
    }
    .unwrap_or_else(|| {
        let url = if cfg!(windows) || cfg!(target_os = "android") {
            "http://tauri.localhost/"
        } else {
            "tauri://localhost/"
        };
        Url::parse(url).expect("valid Tauri application origin")
    });
    WebviewWindowBuilder::new(app, label, WebviewUrl::App("index.html".into()))
        .on_navigation(move |url| same_app_origin(url, &app_url))
        .on_new_window(|_, _| NewWindowResponse::Deny)
}

fn window_check_marker(options: &Options) -> Option<String> {
    let token = std::env::var("YANCHUAN_WINDOW_CHECK_TOKEN").ok()?;
    (options.scene.as_deref() == Some("meeting")
        && token.len() == 32
        && token.bytes().all(|byte| byte.is_ascii_hexdigit()))
    .then(|| {
        format!(
            "Object.defineProperty(window, '__YANCHUAN_WINDOW_CHECK__', {{ value: '{token}' }});"
        )
    })
}
fn theme_path(data: &Path) -> PathBuf {
    data.join("data/desktop-tauri/theme.txt")
}
fn cached_theme(data: &Path) -> String {
    let theme = fs::read_to_string(theme_path(data)).or_else(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            fs::read_to_string(data.join("data/desktop-winui/theme.txt"))
        } else {
            Err(error)
        }
    });
    match theme.as_deref().map(str::trim) {
        Ok(mode @ ("light" | "dark")) => mode.to_owned(),
        _ => "light".into(),
    }
}
fn current_theme(state: &AppState) -> tauri::Theme {
    if *state.theme.lock().unwrap() == "dark" {
        tauri::Theme::Dark
    } else {
        tauri::Theme::Light
    }
}
fn fit_window(window: &tauri::WebviewWindow, width: f64, height: f64) -> Result<(), String> {
    if let Some(monitor) = window.current_monitor().map_err(|e| e.to_string())? {
        let work = monitor.work_area();
        let width =
            ((width * monitor.scale_factor()) as u32).min(work.size.width.saturating_sub(40));
        let height =
            ((height * monitor.scale_factor()) as u32).min(work.size.height.saturating_sub(40));
        window
            .set_size(tauri::PhysicalSize::new(width, height))
            .map_err(|e| e.to_string())?;
        window
            .set_position(tauri::PhysicalPosition::new(
                work.position.x + (work.size.width.saturating_sub(width) / 2) as i32,
                work.position.y + (work.size.height.saturating_sub(height) / 2) as i32,
            ))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}
fn apply_theme(app: &tauri::AppHandle, dark: bool) -> Result<(), String> {
    for window in app.webview_windows().values() {
        window
            .set_theme(Some(if dark {
                tauri::Theme::Dark
            } else {
                tauri::Theme::Light
            }))
            .map_err(|e| e.to_string())?;
    }
    #[cfg(windows)]
    if let Some(main) = app.get_webview_window("main") {
        match window_vibrancy::apply_mica(&main, Some(dark)) {
            Ok(()) | Err(window_vibrancy::Error::UnsupportedPlatform(_)) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}
fn restore(app: &tauri::AppHandle) {
    if let Some(main) = app.get_webview_window("main") {
        platform::memory_target(&main, false);
        let _ = main.show();
        let _ = main.unminimize();
        let _ = main.set_focus();
    }
}
fn sync_tray(app: &tauri::AppHandle, state: &AppState) -> Result<(), String> {
    if let Some(tray) = app.tray_by_id("main-tray") {
        let visible =
            state.close_to_tray.load(Ordering::SeqCst) && !state.exiting.load(Ordering::SeqCst);
        tray.set_visible(visible)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}
fn connected(app: &tauri::AppHandle, state: &AppState, hello: &Value) -> Result<(), String> {
    state.close_to_tray.store(
        hello["configuration"]["close_to_tray"]
            .as_bool()
            .unwrap_or(false),
        Ordering::SeqCst,
    );
    trace(state, "backend_ready");
    sync_tray(app, state)
}
fn quit(app: tauri::AppHandle) {
    // Tray exit, the native close button and ExitRequested share the main
    // editor's save barrier. A tray hide never enters this path.
    if app.state::<AppState>().exiting.load(Ordering::SeqCst) {
        return;
    }
    if !app.state::<AppState>().editor_ready.load(Ordering::SeqCst) {
        tauri::async_runtime::spawn(async move {
            let _ = finish_exit(app).await;
        });
        return;
    }
    restore(&app);
    if app.emit_to("main", "exit-requested", ()).is_err() {
        app.state::<AppState>().bridge.inbox.push(json!({
            "type": "timeout", "message": "无法通知编辑器保存，已取消退出。"
        }));
    }
}
const WINDOW_DENIED: &str = "此窗口无权执行该操作";

fn require_main(label: &str) -> Result<(), String> {
    if label == "main" {
        Ok(())
    } else {
        Err(WINDOW_DENIED.into())
    }
}

fn require_app_window(label: &str) -> Result<(), String> {
    if matches!(label, "main" | "captions") {
        Ok(())
    } else {
        Err(WINDOW_DENIED.into())
    }
}

#[tauri::command]
async fn backend_connect(
    window: WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    reconnect: bool,
) -> Result<Value, String> {
    require_main(window.label())?;
    if state.exiting.load(Ordering::SeqCst) {
        return Err("应用正在退出".into());
    }
    let (value, fresh) = state.bridge.connect(reconnect).await?;
    if fresh {
        connected(&app, &state, &value)?;
        let visible = state.caption.lock().unwrap().visible;
        if visible {
            state
                .bridge
                .call("captions.watch", json!({"enabled":true}))
                .await?;
        }
    }
    Ok(value)
}
const BACKEND_METHODS: &[&str] = &[
    "appearance.set",
    "captions.configure",
    "captions.watch",
    "chat.cancel",
    "chat.compress",
    "chat.configure",
    "chat.context.reset",
    "chat.list",
    "chat.send",
    "chat.usage",
    "configuration.get",
    "devices.list",
    "meetings.content",
    "meetings.delete",
    "meetings.export",
    "meetings.list",
    "meetings.open",
    "meetings.rename",
    "models.cancel",
    "lexicon.get",
    "lexicon.book",
    "lexicon.saveBook",
    "lexicon.review",
    "lexicon.save",
    "models.configure",
    "models.download",
    "models.list",
    "notes.create",
    "notes.delete",
    "notes.from_chat",
    "notes.group.create",
    "notes.group.delete",
    "notes.group.rename",
    "notes.groups",
    "notes.list",
    "notes.meeting_group",
    "notes.tree",
    "notes.update",
    "profiles.agent_catalog",
    "profiles.models",
    "profiles.save",
    "recordings.configure",
    "recordings.preview",
    "schedule.set",
    "session.source",
    "session.start",
    "session.stop",
    "snapshot",
    "transcript.review",
    "transcript.edit",
    "transcript.segments",
    "speakers.update",
    "speakers.correct",
    "speakers.analyze",
    "speakers.cancel",
    "voiceprints.list",
    "voiceprints.configure",
    "voiceprints.download",
    "voiceprints.recordings",
    "voiceprints.excerpts",
    "voiceprints.recommendations",
    "voiceprints.preview",
    "voiceprints.release",
    "voiceprints.add",
    "voiceprints.enroll",
    "voiceprints.clip",
    "voiceprints.undo",
    "voiceprints.rename",
    "voiceprints.forget",
    "subtitle.split",
    "summary.request",
    "templates.defaults",
    "templates.save",
    "window.configure",
];

fn validate_backend_call(label: &str, method: &str, params: &Value) -> Result<(), String> {
    require_app_window(label)?;
    if label == "captions" {
        let allowed = match method {
            "session.start" => params["mode"] == "captions",
            "session.stop" | "subtitle.split" | "captions.configure" => true,
            _ => false,
        };
        if !allowed {
            return Err(WINDOW_DENIED.into());
        }
    }
    if !BACKEND_METHODS.contains(&method) {
        return Err("未开放该后端方法。".into());
    }
    if !params.is_object() {
        return Err("请求参数必须是对象".into());
    }
    Ok(())
}
#[tauri::command]
async fn backend_call(
    window: WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    method: String,
    params: Value,
) -> Result<Value, String> {
    validate_backend_call(window.label(), &method, &params)?;
    // Serialize standalone starts with both close paths, even before the
    // corresponding caption-state projection has reached the webview.
    let _caption_session = if method == "session.start" && window.label() == "captions" {
        let guard = state.caption_session.lock().await;
        if !state.caption.lock().unwrap().visible {
            return Err("字幕窗口已关闭。".into());
        }
        Some(guard)
    } else {
        None
    };
    let close_to_tray = (method == "window.configure")
        .then(|| params["close_to_tray"].as_bool())
        .flatten();
    let result = state.bridge.call(&method, params).await?;
    if let Some(enabled) = close_to_tray {
        state.close_to_tray.store(enabled, Ordering::SeqCst);
        sync_tray(&app, &state)?;
    }
    Ok(result)
}
#[tauri::command]
async fn backend_subscribe(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    require_main(window.label())?;
    state.bridge.subscribe().await
}
#[tauri::command]
fn startup_info(
    window: WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    require_app_window(window.label())?;
    Ok(
        json!({"theme":state.theme.lock().unwrap().clone(),"supports_file_resume":!state.options.launch.is_python,"verify_startup":state.options.startup,"verify_exit":state.options.exit,"verify_pcm":state.options.launch.pcm,"scene":state.options.scene,"accent":state.accent,"version":app.package_info().version.to_string()}),
    )
}
#[tauri::command]
fn startup_stage(
    window: WebviewWindow,
    state: State<'_, AppState>,
    name: String,
) -> Result<(), String> {
    require_app_window(window.label())?;
    if name == "editor_ready" && window.label() == "main" {
        state.editor_ready.store(true, Ordering::SeqCst);
    }
    if [
        "window_activated",
        "meetings_ready",
        "scene_ready",
        "first_caption",
    ]
    .contains(&name.as_str())
    {
        trace(&state, &name);
    }
    Ok(())
}
#[tauri::command]
fn set_theme(
    window: WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    mode: String,
) -> Result<(), String> {
    require_main(window.label())?;
    save_theme(&app, &state, &mode)
}
fn save_theme(app: &tauri::AppHandle, state: &AppState, mode: &str) -> Result<(), String> {
    if mode != "light" && mode != "dark" {
        return Err("无效主题".into());
    }
    *state.theme.lock().unwrap() = mode.to_owned();
    let path = theme_path(&state.options.launch.data);
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(path, mode).map_err(|e| e.to_string())?;
    apply_theme(app, mode == "dark")
}
#[tauri::command]
async fn captions_open(
    window: WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    require_main(window.label())?;
    let _guard = state.caption_session.lock().await;
    if let Some(window) = app.get_webview_window("captions") {
        platform::memory_target(&window, false);
        window
            .set_ignore_cursor_events(false)
            .map_err(|e| e.to_string())?;
        let _ = window.emit("watch-mode", false);
    } else {
        let mut builder = app_webview(&app, "captions")
            .title("言川 · 实时字幕")
            .visible(false)
            .inner_size(780.0, 290.0)
            .min_inner_size(520.0, 240.0)
            .center()
            .background_color(tauri::webview::Color(0, 0, 0, 0))
            .theme(Some(current_theme(&state)))
            .transparent(true)
            .decorations(false)
            .resizable(true)
            .shadow(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .additional_browser_args(&platform::configured_browser_args())
            .data_directory(state.options.launch.data.join("webview2"));
        if let Some(script) = window_check_marker(&state.options) {
            builder = builder.initialization_script(script);
        }
        let window = builder.build().map_err(|e| e.to_string())?;
        fit_window(&window, 780.0, 290.0)?;
    }
    *state.caption_presentation.lock().unwrap() = json!({});
    let visibility = state.caption.lock().unwrap().transition(true);
    app.emit_to("main", "caption-visibility", visibility)
        .map_err(|e| e.to_string())?;
    state
        .bridge
        .call("captions.watch", json!({"enabled":true}))
        .await?;
    Ok(())
}
#[tauri::command]
async fn captions_close(
    window: WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    require_main(window.label())?;
    hide_captions(&app, &state).await
}
async fn hide_captions(app: &tauri::AppHandle, state: &AppState) -> Result<(), String> {
    let _guard = match caption::begin_close(
        &state.caption_session,
        &state.caption,
        |method, params| state.bridge.call(method, params),
        state.bridge.backend_exited(),
    )
    .await
    {
        Ok(Some(guard)) => guard,
        Ok(None) => return Ok(()),
        Err(error) => {
            let _ = app.emit_to("captions", "caption-close-error", &error);
            return Err(error);
        }
    };
    if let Some(window) = app.get_webview_window("captions") {
        platform::memory_target(&window, true);
        window.hide().map_err(|e| e.to_string())?;
    }
    let visibility = state.caption.lock().unwrap().transition(false);
    let _ = app.emit_to("main", "caption-visibility", visibility);
    if !state.bridge.backend_exited().await {
        state
            .bridge
            .call("captions.watch", json!({"enabled":false}))
            .await?;
    }
    Ok(())
}
#[tauri::command]
fn captions_set_watch(
    window: WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<(), String> {
    require_app_window(window.label())?;
    if let Some(window) = app.get_webview_window("captions") {
        window
            .set_ignore_cursor_events(enabled)
            .map_err(|e| e.to_string())?;
        window
            .emit("watch-mode", enabled)
            .map_err(|e| e.to_string())?;
    }
    let mut caption = state.caption.lock().unwrap();
    caption.watch(enabled);
    if caption.visible && caption.current.is_object() {
        let _ = app.emit_to("captions", "caption-state", &caption.current);
    }
    Ok(())
}
#[tauri::command]
fn captions_visibility(window: WebviewWindow, state: State<'_, AppState>) -> Result<Value, String> {
    require_main(window.label())?;
    Ok(state.caption.lock().unwrap().visibility())
}
#[tauri::command]
fn captions_ready(
    window: WebviewWindow,
    state: State<'_, AppState>,
    epoch: u64,
) -> Result<(), String> {
    if window.label() != "captions" {
        return Err(WINDOW_DENIED.into());
    }
    // Only reveal the retained WebView after it has accepted this open.
    let current = {
        let feed = state.caption.lock().unwrap();
        feed.visible && feed.epoch == epoch && feed.current.is_object()
    };
    if current {
        window.show().map_err(|e| e.to_string())?;
        window.set_focus().map_err(|e| e.to_string())?;
    }
    Ok(())
}
#[tauri::command]
fn captions_status(
    window: WebviewWindow,
    app: tauri::AppHandle,
    status: String,
) -> Result<(), String> {
    require_main(window.label())?;
    if let Some(tray) = app.tray_by_id("main-tray") {
        let text: String = format!("言川 · {status}").chars().take(120).collect();
        let _ = tray.set_tooltip(Some(text));
    }
    Ok(())
}
#[tauri::command]
fn captions_state(
    window: WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    value: Option<Value>,
) -> Result<Value, String> {
    require_app_window(window.label())?;
    if let Some(value) = value {
        require_main(window.label())?;
        if !value.is_object() {
            return Err("字幕状态必须是对象".into());
        }
        let mut feed = state.caption.lock().unwrap();
        if feed.replace(value) {
            app.emit_to("captions", "caption-state", &feed.current)
                .map_err(|e| e.to_string())?;
        }
        return Ok(Value::Null);
    }
    Ok(state.caption.lock().unwrap().current.clone())
}
#[tauri::command]
fn captions_resize(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    expanded: bool,
    history: Option<bool>,
    epoch: Option<u64>,
) -> Result<(), String> {
    if window.label() != "captions" {
        return Err(WINDOW_DENIED.into());
    }
    if let (Some(history), Some(epoch)) = (history, epoch) {
        let mut feed = state.caption.lock().unwrap();
        if !feed.visible || feed.epoch != epoch {
            return Ok(());
        }
        if feed.history != history {
            feed.history = history;
            feed.view += 1;
            app.emit_to("main", "caption-visibility", feed.visibility())
                .map_err(|e| e.to_string())?;
        }
    }
    let width = window
        .inner_size()
        .map_err(|e| e.to_string())?
        .to_logical::<f64>(window.scale_factor().map_err(|e| e.to_string())?)
        .width;
    window
        .set_size(tauri::LogicalSize::new(
            width,
            if expanded { 600.0 } else { 290.0 },
        ))
        .map_err(|e| e.to_string())
}
#[tauri::command]
fn captions_presentation(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    value: Option<Value>,
) -> Result<Value, String> {
    require_app_window(window.label())?;
    if let Some(value) = value {
        if window.label() != "captions" {
            return Err(WINDOW_DENIED.into());
        }
        if !value.is_object() {
            return Err("字幕呈现状态必须是对象。".into());
        }
        *state.caption_presentation.lock().unwrap() = value;
        return Ok(Value::Null);
    }
    Ok(state.caption_presentation.lock().unwrap().clone())
}
#[tauri::command]
fn verification_report(
    window: WebviewWindow,
    state: State<'_, AppState>,
    value: Value,
) -> Result<(), String> {
    require_main(window.label())?;
    if let Some(path) = &state.options.report {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(
            path,
            serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}
#[tauri::command]
fn hide_to_tray(window: WebviewWindow, app: tauri::AppHandle) -> Result<(), String> {
    require_main(window.label())?;
    let tray = app
        .tray_by_id("main-tray")
        .ok_or("托盘不可用，请保持窗口打开。")?;
    tray.set_visible(true).map_err(|e| e.to_string())?;
    window.hide().map_err(|e| e.to_string())
}

#[tauri::command]
async fn app_exit(window: WebviewWindow, app: tauri::AppHandle) -> Result<(), String> {
    require_main(window.label())?;
    finish_exit(app).await
}

async fn finish_exit(app: tauri::AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    if state.exiting.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let _ = sync_tray(&app, &state);
    if let Err(message) = state.bridge.close().await {
        state.exiting.store(false, Ordering::SeqCst);
        let _ = sync_tray(&app, &state);
        restore(&app);
        return Err(message);
    }
    // Let the normal app exit tear down both WebViews together. Destroying the
    // caption window separately can race the exit request after a file session.
    state.caption.lock().unwrap().transition(false);
    trace(&state, "backend_closed");
    state.finished.store(true, Ordering::SeqCst);
    app.exit(0);
    Ok(())
}

pub fn run() {
    let options = match Options::read() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let Ok(instance_lock) = system::lock_instance(&options.launch.data) else {
        return;
    };
    let metrics = match Metrics::new() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let bridge = Arc::new(Bridge::new(options.launch.clone()));
    let state = AppState {
        bridge: bridge.clone(),
        options: options.clone(),
        metrics,
        editor_ready: AtomicBool::new(false),
        exiting: AtomicBool::new(false),
        finished: AtomicBool::new(false),
        close_to_tray: AtomicBool::new(false),
        caption: Mutex::default(),
        caption_session: tokio::sync::Mutex::default(),
        theme: Mutex::new(cached_theme(&options.launch.data)),
        caption_presentation: Mutex::new(json!({})),
        accent: platform::accent_colors().unwrap_or_else(|error| {
            eprintln!("读取系统强调色失败: {error}");
            json!({"light":"#005fb8","dark":"#60cdff"})
        }),
        _instance_lock: instance_lock,
    };
    let shutdown_bridge = bridge.clone();
    let app = playback::register(tauri::Builder::default())
        .manage(state)
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            backend_connect,
            backend_call,
            backend_subscribe,
            startup_info,
            startup_stage,
            diagnostics::ui_diagnostic,
            set_theme,
            captions_open,
            captions_close,
            captions_set_watch,
            captions_state,
            captions_visibility,
            captions_ready,
            captions_status,
            captions_resize,
            captions_presentation,
            verification_report,
            app_exit,
            hide_to_tray,
            system::recording_open,
            system::lexicon_export,
            system::export_text,
            system::clipboard_write,
            system::verification_clipboard,
            system::open_directory,
            system::reveal_file,
            system::open_backend_log,
            system::pick_folder,
            system::pick_model_file
        ])
        .setup(move |app| {
            let open = MenuItem::with_id(app, "open", "打开言川", true, None::<&str>)?;
            let exit = MenuItem::with_id(app, "exit", "退出", true, None::<&str>)?;
            let separator = PredefinedMenuItem::separator(app)?;
            let menu = Menu::with_items(app, &[&open, &separator, &exit])?;
            let tray = TrayIconBuilder::with_id("main-tray")
                .icon(app.default_window_icon().unwrap().clone())
                .tooltip("言川")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => restore(app),
                    "exit" => quit(app.clone()),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if matches!(
                        event,
                        TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } | TrayIconEvent::DoubleClick {
                            button: MouseButton::Left,
                            ..
                        }
                    ) {
                        restore(tray.app_handle());
                    }
                })
                .build(app)?;
            tray.set_visible(false)?;
            let handle = app.handle().clone();
            let events = handle.clone();
            bridge.inbox.set_sink(Arc::new(move |value| {
                events
                    .emit_to("main", "backend-event", value)
                    .map_err(|e| e.to_string())
            }));
            // Starts before WebView construction; the inbox retains all early events.
            tauri::async_runtime::spawn(async move {
                if let Ok((hello, true)) = bridge.connect(false).await {
                    let _ = connected(&handle, &handle.state::<AppState>(), &hello);
                    if let Some(theme) = hello["configuration"]["appearance"].as_str() {
                        let theme = theme.to_owned();
                        let theme_app = handle.clone();
                        let _ = handle.run_on_main_thread(move || {
                            let _ = save_theme(&theme_app, &theme_app.state::<AppState>(), &theme);
                        });
                    }
                }
            });
            let mut main_builder = app_webview(app.handle(), "main")
                .title("言川 · 会议转写")
                .inner_size(1360.0, 880.0)
                .min_inner_size(1040.0, 640.0)
                .visible(false)
                .decorations(false)
                .resizable(true)
                .transparent(true)
                .background_color(tauri::webview::Color(0, 0, 0, 0))
                .theme(Some(current_theme(&app.state::<AppState>())))
                .additional_browser_args(&platform::configured_browser_args())
                .data_directory(options.launch.data.join("webview2"));
            if let Some(script) = window_check_marker(&options) {
                main_builder = main_builder.initialization_script(script);
            }
            let main = main_builder.build()?;
            trace(&app.state::<AppState>(), "window_created");
            fit_window(&main, 1360.0, 880.0)?;
            apply_theme(
                app.handle(),
                current_theme(&app.state::<AppState>()) == tauri::Theme::Dark,
            )?;
            main.show()?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::Resized(_))
                && let Some(view) = window.app_handle().get_webview_window(window.label())
            {
                let low =
                    window.is_minimized().unwrap_or(false) || !window.is_visible().unwrap_or(true);
                platform::memory_target(&view, low);
            }
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<AppState>();
                if state.exiting.load(Ordering::SeqCst) {
                    api.prevent_close();
                    return;
                }
                api.prevent_close();
                if window.label() == "captions" {
                    let handle = window.app_handle().clone();
                    tauri::async_runtime::spawn(async move {
                        let state = handle.state::<AppState>();
                        let _ = hide_captions(&handle, &state).await;
                    });
                } else if !state.options.verifying() && state.close_to_tray.load(Ordering::SeqCst) {
                    if let Some(tray) = window.app_handle().tray_by_id("main-tray") {
                        let _ = tray.set_visible(true);
                    }
                    if let Some(view) = window.app_handle().get_webview_window(window.label()) {
                        platform::memory_target(&view, true);
                    }
                    let _ = window.hide();
                } else {
                    quit(window.app_handle().clone());
                }
            }
        })
        .build(tauri::generate_context!());
    let app = match app {
        Ok(app) => app,
        Err(error) => {
            eprintln!("无法初始化 Tauri / WebView2 / 托盘：{error}");
            let _ = tauri::async_runtime::block_on(shutdown_bridge.close());
            std::process::exit(1);
        }
    };
    app.run(|app, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event
            && !app.state::<AppState>().finished.load(Ordering::SeqCst)
        {
            api.prevent_exit();
            quit(app.clone());
        }
    });
}

#[cfg(test)]
fn test_data_dir() -> PathBuf {
    use std::{
        sync::atomic::AtomicU64,
        time::{SystemTime, UNIX_EPOCH},
    };
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap();
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let data = root
        .join("work/tauri/t1a/tmp")
        .join(format!("{}-{time}-{seq}", std::process::id()));
    fs::create_dir_all(&data).unwrap();
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webview_navigation_only_allows_the_application_origin() {
        let app_url = Url::parse("http://tauri.localhost/").unwrap();
        for allowed in [
            "http://tauri.localhost/",
            "http://tauri.localhost:80/index.html#meeting",
        ] {
            assert!(
                same_app_origin(&Url::parse(allowed).unwrap(), &app_url),
                "{allowed}"
            );
        }
        for denied in [
            "file:///D:/ui-dist/",
            r"D:\ui-dist\",
            "https://example.com/",
            "http://tauri.localhost.example.com/",
            "http://tauri.localhost@elsewhere.test/",
            "http://user@tauri.localhost/",
            "https://tauri.localhost/",
            "http://tauri.localhost:5174/",
            "blob:http://tauri.localhost/id",
            "about:blank",
            "mailto:user@example.com",
        ] {
            assert!(
                !same_app_origin(&Url::parse(denied).unwrap(), &app_url),
                "{denied}"
            );
        }
    }

    #[test]
    fn development_navigation_matches_the_configured_dev_server_origin() {
        let dev_url = Url::parse("http://localhost:5174/").unwrap();
        for (address, allowed) in [
            ("http://localhost:5174/index.html", true),
            ("http://localhost:5175/", false),
            ("http://127.0.0.1:5174/", false),
        ] {
            assert_eq!(
                same_app_origin(&Url::parse(address).unwrap(), &dev_url),
                allowed
            );
        }
    }

    #[test]
    fn main_accepts_recording_preview_and_rejects_internal_methods() {
        let client = include_str!("../../src/protocol/client.ts");
        let methods = client
            .split_once("export interface BackendMethods {")
            .unwrap()
            .1
            .split_once("\n}")
            .unwrap()
            .0;
        let declared: Vec<_> = methods
            .lines()
            .filter_map(|line| {
                line.split_once(": Method<")
                    .map(|(key, _)| key.trim().trim_matches('\''))
            })
            .collect();
        assert_eq!(declared.len(), BACKEND_METHODS.len());
        for method in declared {
            assert!(
                validate_backend_call("main", method, &json!({})).is_ok(),
                "{method}"
            );
        }
        for method in [
            "notes.tree",
            "recordings.preview",
            "configuration.get",
            "meetings.delete",
            "lexicon.get",
            "lexicon.book",
            "lexicon.saveBook",
            "lexicon.save",
            "lexicon.review",
            "transcript.review",
            "transcript.edit",
            "transcript.segments",
            "speakers.update",
        ] {
            assert!(validate_backend_call("main", method, &json!({})).is_ok());
        }
        for method in ["shutdown", "hello", ""] {
            assert!(validate_backend_call("main", method, &json!({})).is_err());
        }
        assert!(validate_backend_call("main", "snapshot", &Value::Null).is_err());
    }

    #[test]
    fn captions_can_only_call_the_four_caption_methods() {
        let params = json!({"mode":"captions"});
        for method in BACKEND_METHODS {
            let allowed = matches!(
                *method,
                "session.start" | "session.stop" | "subtitle.split" | "captions.configure"
            );
            assert_eq!(
                validate_backend_call("captions", method, &params).is_ok(),
                allowed,
                "{method}"
            );
        }
        for params in [json!({"mode":"meeting"}), json!({"mode":"file"}), json!({})] {
            assert_eq!(
                validate_backend_call("captions", "session.start", &params).unwrap_err(),
                WINDOW_DENIED
            );
        }
        for method in ["configuration.get", "meetings.delete"] {
            assert_eq!(
                validate_backend_call("captions", method, &params).unwrap_err(),
                WINDOW_DENIED
            );
        }
        assert_eq!(
            validate_backend_call("unexpected", "session.start", &params).unwrap_err(),
            WINDOW_DENIED
        );
    }

    #[test]
    fn theme_seeds_from_winui_only_when_tauri_cache_is_missing() {
        let data = test_data_dir();
        let legacy = data.join("data/desktop-winui/theme.txt");
        assert_eq!(cached_theme(&data), "light");
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(&legacy, "dark\n").unwrap();
        assert_eq!(cached_theme(&data), "dark");
        let path = theme_path(&data);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "light").unwrap();
        assert_eq!(cached_theme(&data), "light");
    }
}
