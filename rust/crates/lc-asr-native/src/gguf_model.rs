use std::collections::{HashSet, VecDeque};
use std::fmt::Display;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::str::Utf8Error;

use lc_asr_core::{AsrError, Result};
use parking_lot::Mutex;

const CACHE_SIZE: usize = 16;
const MAX_STRING_BYTES: u64 = 16 * 1024 * 1024;
const REQUIRED_TENSORS: [&str; 3] = ["audio.mel_filters", "audio.mel_window", "token_embd.weight"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QwenGgufMetadata {
    pub architecture: &'static str,
    pub precision: &'static str,
    pub model_size: &'static str,
    pub tensors: u64,
    pub bytes: u64,
}

#[derive(Debug, PartialEq, Eq)]
struct FileKey {
    path: PathBuf,
    size: u64,
    modified: i128,
    changed: i128,
    volume: u64,
    identity: u128,
}

static INSPECTIONS: Mutex<VecDeque<(FileKey, QwenGgufMetadata)>> = Mutex::new(VecDeque::new());

/// Inspect the supported CrispASR Qwen GGUF layouts without reading the weights.
/// Successful inspections are cached while the path, file identity and timestamps match.
pub fn inspect_qwen_gguf(path: impl AsRef<Path>) -> Result<QwenGgufMetadata> {
    let path = path.as_ref();
    let path = path
        .canonicalize()
        .map_err(|error| file_error(path, error))?;
    let file = File::open(&path).map_err(|error| file_error(&path, error))?;
    let key = file_key(&file, path)?;
    {
        let mut cache = INSPECTIONS.lock();
        if let Some(index) = cache.iter().position(|(cached, _)| *cached == key) {
            let entry = cache.remove(index).expect("found cache entry");
            let metadata = entry.1;
            cache.push_back(entry);
            return Ok(metadata);
        }
    }
    let metadata = inspect(file, key.size)?;
    let mut cache = INSPECTIONS.lock();
    cache.retain(|(cached, _)| *cached != key);
    if cache.len() == CACHE_SIZE {
        cache.pop_front();
    }
    cache.push_back((key, metadata));
    Ok(metadata)
}

#[cfg(windows)]
fn file_key(file: &File, path: PathBuf) -> Result<FileKey> {
    use std::os::windows::fs::MetadataExt;

    let metadata = file.metadata().map_err(|error| file_error(&path, error))?;
    let (volume, identity) = std::panic::catch_unwind(|| crate::windows::file_identity(file))
        .unwrap_or_else(|_| Err(io::Error::other("file identity query panicked")))
        .map_err(|error| file_error(&path, error))?;
    Ok(FileKey {
        path,
        size: metadata.file_size(),
        modified: i128::from(metadata.last_write_time()),
        // Python 3.12 exposes Windows creation time as st_ctime_ns.
        changed: i128::from(metadata.creation_time()),
        volume,
        identity,
    })
}

#[cfg(unix)]
fn file_key(file: &File, path: PathBuf) -> Result<FileKey> {
    use std::os::unix::fs::MetadataExt;

    let metadata = file.metadata().map_err(|error| file_error(&path, error))?;
    Ok(FileKey {
        path,
        size: metadata.size(),
        modified: i128::from(metadata.mtime()) * 1_000_000_000 + i128::from(metadata.mtime_nsec()),
        changed: i128::from(metadata.ctime()) * 1_000_000_000 + i128::from(metadata.ctime_nsec()),
        volume: metadata.dev(),
        identity: u128::from(metadata.ino()),
    })
}

fn invalid_model(reason: impl Display) -> AsrError {
    AsrError::new(
        "invalid_model",
        format!("不兼容或不完整的 Qwen GGUF：{reason}"),
    )
}

fn file_error(path: &Path, error: io::Error) -> AsrError {
    invalid_model(format_args!("{error}: {}", path.display()))
}

fn read_error(error: io::Error) -> AsrError {
    if error.kind() == io::ErrorKind::UnexpectedEof {
        invalid_model("truncated metadata")
    } else {
        invalid_model(error)
    }
}

fn inspect(file: File, size: u64) -> Result<QwenGgufMetadata> {
    let mut gguf = GgufReader {
        file: BufReader::new(file),
        size,
    };
    if &gguf.bytes::<4>()? != b"GGUF" || gguf.u32()? != 3 {
        return Err(invalid_model("requires GGUF v3"));
    }
    let count = gguf.u64()?;
    let metadata_count = gguf.u64()?;
    if !(1..=2000).contains(&count) || !(1..=1000).contains(&metadata_count) {
        return Err(invalid_model("invalid metadata count"));
    }

    let mut architecture = Value::Other;
    let mut file_type = Value::Other;
    let mut model_dimension = Value::Other;
    let mut alignment = Value::Integer(32);
    for _ in 0..metadata_count {
        let key = gguf.string(true)?;
        let kind = gguf.u32()?;
        let field = match key.as_str() {
            "general.architecture" => Some(&mut architecture),
            "general.file_type" => Some(&mut file_type),
            "general.alignment" => Some(&mut alignment),
            "qwen3asr.llm.d_model" => Some(&mut model_dimension),
            _ => None,
        };
        let value = gguf.value(kind, field.is_some(), false)?;
        if let Some(field) = field {
            *field = value;
        }
    }
    if !matches!(architecture, Value::Text(text) if text == "qwen3asr") {
        return Err(invalid_model("requires CrispASR qwen3asr layout"));
    }
    let precision = if file_type.equals_integer(1) {
        "f16"
    } else if file_type.equals_integer(7) {
        "q8_0"
    } else {
        return Err(invalid_model("requires F16 or Q8_0"));
    };
    let model_size = if model_dimension.equals_integer(1024) {
        "0.6B"
    } else if model_dimension.equals_integer(2048) {
        "1.7B"
    } else {
        return Err(invalid_model("requires Qwen3-ASR 0.6B or 1.7B"));
    };

    let mut names = HashSet::new();
    let mut end = 0_u128;
    for _ in 0..count {
        let name = gguf.string(true)?;
        let dimensions = gguf.u32()?;
        if !(1..=4).contains(&dimensions) || !names.insert(name) {
            return Err(invalid_model("invalid tensor"));
        }
        let mut elements = 1_u64;
        for _ in 0..dimensions {
            elements = elements.saturating_mul(gguf.u64()?);
        }
        if !(1..=1 << 34).contains(&elements) {
            return Err(invalid_model("invalid shape"));
        }
        let kind = gguf.u32()?;
        let offset = gguf.u64()?;
        let length = match kind {
            0 => elements * 4,
            1 | 30 => elements * 2,
            8 if elements.is_multiple_of(32) => elements / 32 * 34,
            _ => return Err(invalid_model("unsupported tensor type")),
        };
        end = end.max(u128::from(offset) + u128::from(length));
    }
    let Value::Integer(alignment @ 1..=4096) = alignment else {
        return Err(invalid_model("invalid alignment"));
    };
    let alignment = alignment as u128;
    let start = u128::from(gguf.position()?).div_ceil(alignment) * alignment;
    if start + end > u128::from(size) {
        return Err(invalid_model("truncated weights"));
    }
    if !REQUIRED_TENSORS.iter().all(|name| names.contains(*name)) {
        return Err(invalid_model("missing required tensors"));
    }
    Ok(QwenGgufMetadata {
        architecture: "qwen3asr",
        precision,
        model_size,
        tensors: count,
        bytes: size,
    })
}

enum Value {
    Integer(i128),
    Float(f64),
    Text(String),
    Other,
}

impl Value {
    fn equals_integer(&self, expected: i32) -> bool {
        match self {
            Self::Integer(number) => *number == i128::from(expected),
            Self::Float(number) => *number == f64::from(expected),
            _ => false,
        }
    }
}

struct GgufReader {
    file: BufReader<File>,
    size: u64,
}

impl GgufReader {
    fn read_exact(&mut self, buffer: &mut [u8]) -> Result<()> {
        self.file.read_exact(buffer).map_err(read_error)
    }

    fn bytes<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut data = [0; N];
        self.read_exact(&mut data)?;
        Ok(data)
    }

    fn position(&mut self) -> Result<u64> {
        self.file.stream_position().map_err(read_error)
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes()?))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes()?))
    }

    fn skip(&mut self, length: u64) -> Result<()> {
        self.file.seek_relative(length as i64).map_err(read_error)
    }

    fn string(&mut self, keep: bool) -> Result<String> {
        let length = self.u64()?;
        if length > MAX_STRING_BYTES
            || u128::from(self.position()?) + u128::from(length) > u128::from(self.size)
        {
            return Err(invalid_model("invalid string size"));
        }
        if keep {
            let mut bytes = vec![0; length as usize];
            self.read_exact(&mut bytes)?;
            String::from_utf8(bytes)
                .map_err(|error| invalid_model(utf8_reason(error.as_bytes(), error.utf8_error())))
        } else {
            self.skip(length)?;
            Ok(String::new())
        }
    }

    fn value(&mut self, kind: u32, keep: bool, nested: bool) -> Result<Value> {
        Ok(match kind {
            0 => Value::Integer(u8::from_le_bytes(self.bytes()?).into()),
            1 => Value::Integer(i8::from_le_bytes(self.bytes()?).into()),
            2 => Value::Integer(u16::from_le_bytes(self.bytes()?).into()),
            3 => Value::Integer(i16::from_le_bytes(self.bytes()?).into()),
            4 => Value::Integer(self.u32()?.into()),
            5 => Value::Integer(i32::from_le_bytes(self.bytes()?).into()),
            6 => Value::Float(f32::from_le_bytes(self.bytes()?).into()),
            7 => Value::Integer(i128::from(self.bytes::<1>()?[0] != 0)),
            8 => Value::Text(self.string(keep)?),
            9 if !nested => {
                let element = self.u32()?;
                let count = self.u64()?;
                if count > 2_000_000 {
                    return Err(invalid_model("invalid array size"));
                }
                let scalar_size = match element {
                    0 | 1 | 7 => Some(1),
                    2 | 3 => Some(2),
                    4..=6 => Some(4),
                    10..=12 => Some(8),
                    _ => None,
                };
                if let Some(width) = scalar_size {
                    let length = width * count;
                    if u128::from(self.position()?) + u128::from(length) > u128::from(self.size) {
                        return Err(invalid_model("truncated array"));
                    }
                    self.skip(length)?;
                } else {
                    for _ in 0..count {
                        self.value(element, false, true)?;
                    }
                }
                Value::Other
            }
            10 => Value::Integer(self.u64()?.into()),
            11 => Value::Integer(i64::from_le_bytes(self.bytes()?).into()),
            12 => Value::Float(f64::from_le_bytes(self.bytes()?)),
            _ => return Err(invalid_model("unsupported metadata type")),
        })
    }
}

fn utf8_reason(bytes: &[u8], error: Utf8Error) -> String {
    let start = error.valid_up_to();
    let length = error.error_len().unwrap_or(bytes.len() - start);
    let reason = match error.error_len() {
        None => "unexpected end of data",
        Some(1) if !(0xc2..=0xf4).contains(&bytes[start]) => "invalid start byte",
        Some(_) => "invalid continuation byte",
    };
    let position = if length == 1 {
        format!("byte 0x{:02x} in position {start}", bytes[start])
    } else {
        format!("bytes in position {start}-{}", start + length - 1)
    };
    format!("'utf-8' codec can't decode {position}: {reason}")
}
