use serde_json::{Value, json};
use tauri::Manager;

// Wry 0.58.2 defaults. additional_browser_args replaces rather than appends them.
const DEFAULT_BROWSER_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required";
pub fn browser_args(extra: &str) -> String {
    if extra.is_empty() {
        DEFAULT_BROWSER_ARGS.to_owned()
    } else {
        format!("{DEFAULT_BROWSER_ARGS} {extra}")
    }
}
pub fn configured_browser_args() -> String {
    browser_args(&std::env::var("YANCHUAN_WEBVIEW2_ARGS").unwrap_or_default())
}
pub fn accent_colors() -> Result<Value, String> {
    #[cfg(windows)]
    {
        use windows::UI::ViewManagement::{UIColorType, UISettings};
        let settings = UISettings::new().map_err(|e| e.to_string())?;
        let color = |kind| -> Result<String, String> {
            let c = settings.GetColorValue(kind).map_err(|e| e.to_string())?;
            Ok(format!("#{:02x}{:02x}{:02x}", c.R, c.G, c.B))
        };
        Ok(
            json!({"light":color(UIColorType::AccentDark1)?,"dark":color(UIColorType::AccentLight2)?}),
        )
    }
    #[cfg(not(windows))]
    {
        Ok(json!({"light":"#005fb8","dark":"#60cdff"}))
    }
}
pub fn memory_target(window: &tauri::WebviewWindow, low: bool) {
    #[cfg(windows)]
    {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL, ICoreWebView2_19,
        };
        use windows::core::Interface;
        let app = window.app_handle().clone();
        let label = window.label().to_owned();
        if let Err(error) = window.with_webview(move |view| {
            let result = (|| unsafe {
                let webview = view
                    .controller()
                    .CoreWebView2()?
                    .cast::<ICoreWebView2_19>()?;
                webview.SetMemoryUsageTargetLevel(if low {
                    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
                } else {
                    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
                })
            })();
            match result {
                Ok(()) => {
                    app.state::<crate::AppState>().metrics.record(&format!(
                        "memory_{label}_{}",
                        if low { "low" } else { "normal" }
                    ));
                }
                Err(error) => eprintln!("WebView2 内存目标设置失败 ({label}): {error}"),
            }
        }) {
            eprintln!("WebView2 内存目标调度失败: {error}");
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn browser_arguments_keep_defaults_and_preserve_extra_verbatim() {
        let extra = " --in-process-gpu  --renderer-process-limit=1 ";
        assert_eq!(
            browser_args(extra),
            format!("{DEFAULT_BROWSER_ARGS} {extra}")
        );
        assert!(
            browser_args("")
                .contains("--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection")
        );
    }
}
