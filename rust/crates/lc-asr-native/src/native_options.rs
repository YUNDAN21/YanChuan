use std::path::PathBuf;

use lc_asr_core::{AsrError, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeQwenOptions {
    pub model_path: PathBuf,
    pub library_path: PathBuf,
    pub model_id: String,
    pub device: String,
    pub precision: String,
    pub threads: i32,
    pub max_new_tokens: i32,
}

impl NativeQwenOptions {
    pub fn new(model_path: impl Into<PathBuf>, library_path: impl Into<PathBuf>) -> Self {
        Self {
            model_path: model_path.into(),
            library_path: library_path.into(),
            model_id: "Qwen/Qwen3-ASR-0.6B".into(),
            device: "vulkan".into(),
            precision: "q8_0".into(),
            threads: 4,
            max_new_tokens: 512,
        }
    }

    pub fn validate(&self) -> Result<()> {
        if !matches!(self.device.as_str(), "cpu" | "vulkan")
            && !self
                .device
                .strip_prefix("Vulkan")
                .is_some_and(|suffix| !suffix.is_empty() && suffix.chars().all(is_python_digit))
        {
            return Err(AsrError::new(
                "invalid_options",
                "原生设备须为 vulkan、VulkanN 或 cpu。",
            ));
        }
        if !matches!(self.precision.as_str(), "q8_0" | "f16") {
            return Err(AsrError::new("invalid_options", "不支持的模型精度。"));
        }
        if self.threads < 1 || !(1..=4096).contains(&self.max_new_tokens) {
            return Err(AsrError::new(
                "invalid_options",
                "线程数须为正整数，生成上限须为 1–4096。",
            ));
        }
        Ok(())
    }
}

fn is_python_digit(character: char) -> bool {
    let code = u32::from(character);
    let index = PYTHON_DIGITS.partition_point(|&(_, last)| last < code);
    PYTHON_DIGITS
        .get(index)
        .is_some_and(|&(first, _)| first <= code)
}

// Inclusive ranges from Python 3.12 str.isdigit() (Unicode 15.0).
// This includes decimal digits and characters such as superscript two.
const PYTHON_DIGITS: &[(u32, u32)] = &[
    (0x30, 0x39),
    (0xb2, 0xb3),
    (0xb9, 0xb9),
    (0x660, 0x669),
    (0x6f0, 0x6f9),
    (0x7c0, 0x7c9),
    (0x966, 0x96f),
    (0x9e6, 0x9ef),
    (0xa66, 0xa6f),
    (0xae6, 0xaef),
    (0xb66, 0xb6f),
    (0xbe6, 0xbef),
    (0xc66, 0xc6f),
    (0xce6, 0xcef),
    (0xd66, 0xd6f),
    (0xde6, 0xdef),
    (0xe50, 0xe59),
    (0xed0, 0xed9),
    (0xf20, 0xf29),
    (0x1040, 0x1049),
    (0x1090, 0x1099),
    (0x1369, 0x1371),
    (0x17e0, 0x17e9),
    (0x1810, 0x1819),
    (0x1946, 0x194f),
    (0x19d0, 0x19da),
    (0x1a80, 0x1a89),
    (0x1a90, 0x1a99),
    (0x1b50, 0x1b59),
    (0x1bb0, 0x1bb9),
    (0x1c40, 0x1c49),
    (0x1c50, 0x1c59),
    (0x2070, 0x2070),
    (0x2074, 0x2079),
    (0x2080, 0x2089),
    (0x2460, 0x2468),
    (0x2474, 0x247c),
    (0x2488, 0x2490),
    (0x24ea, 0x24ea),
    (0x24f5, 0x24fd),
    (0x24ff, 0x24ff),
    (0x2776, 0x277e),
    (0x2780, 0x2788),
    (0x278a, 0x2792),
    (0xa620, 0xa629),
    (0xa8d0, 0xa8d9),
    (0xa900, 0xa909),
    (0xa9d0, 0xa9d9),
    (0xa9f0, 0xa9f9),
    (0xaa50, 0xaa59),
    (0xabf0, 0xabf9),
    (0xff10, 0xff19),
    (0x104a0, 0x104a9),
    (0x10a40, 0x10a43),
    (0x10d30, 0x10d39),
    (0x10e60, 0x10e68),
    (0x11052, 0x1105a),
    (0x11066, 0x1106f),
    (0x110f0, 0x110f9),
    (0x11136, 0x1113f),
    (0x111d0, 0x111d9),
    (0x112f0, 0x112f9),
    (0x11450, 0x11459),
    (0x114d0, 0x114d9),
    (0x11650, 0x11659),
    (0x116c0, 0x116c9),
    (0x11730, 0x11739),
    (0x118e0, 0x118e9),
    (0x11950, 0x11959),
    (0x11c50, 0x11c59),
    (0x11d50, 0x11d59),
    (0x11da0, 0x11da9),
    (0x11f50, 0x11f59),
    (0x16a60, 0x16a69),
    (0x16ac0, 0x16ac9),
    (0x16b50, 0x16b59),
    (0x1d7ce, 0x1d7ff),
    (0x1e140, 0x1e149),
    (0x1e2f0, 0x1e2f9),
    (0x1e4f0, 0x1e4f9),
    (0x1e950, 0x1e959),
    (0x1f100, 0x1f10a),
    (0x1fbf0, 0x1fbf9),
];
