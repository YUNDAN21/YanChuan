use std::path::Path;

use lc_pycompat::JsonOptions;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::read_settings;
use crate::{Result, ServiceError};

const INVALID_MODE: &str = "外观模式须为 light 或 dark";
const INVALID_TRAY: &str = "关闭后保留在托盘须为布尔值";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppearanceSettings {
    pub mode: String,
    #[serde(default)]
    pub close_to_tray: bool,
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            mode: "light".into(),
            close_to_tray: false,
        }
    }
}

impl AppearanceSettings {
    pub fn load(path: &Path) -> Result<Self> {
        let Some(fields) = read_settings(path)? else {
            return Ok(Self::default());
        };
        let mode = fields
            .get("mode")
            .ok_or_else(|| ServiceError::request_failed("'mode'"))?;
        let mode = crate::config::checked_choice(mode, &["light", "dark"], INVALID_MODE)?;
        let close_to_tray = fields
            .get("close_to_tray")
            .map_or(Some(false), Value::as_bool)
            .ok_or_else(|| ServiceError::request_failed(INVALID_TRAY))?;
        Ok(Self {
            mode: mode.into(),
            close_to_tray,
        })
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        crate::config::write_settings(path, self, JsonOptions::default())
    }

    pub fn validate(&self) -> Result<()> {
        if !matches!(self.mode.as_str(), "light" | "dark") {
            return Err(ServiceError::request_failed(INVALID_MODE));
        }
        Ok(())
    }
}
