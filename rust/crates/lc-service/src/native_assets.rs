//! Pinned Qwen catalogue, local GGUF inspection and resumable downloads.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use lc_asr_native::inspect_qwen_gguf;
use serde::Deserialize;

use crate::models::{AssetDownload, asset_file_size, download_io};
use crate::{DownloadProgress, Result, ServiceError};

pub const RUNTIME: &str = "crispasr-0.8.45-lc1";

#[derive(Debug, Clone, Copy)]
pub struct NativeAsset {
    pub id: &'static str,
    pub name: &'static str,
    pub repository: &'static str,
    pub revision: &'static str,
    pub filename: &'static str,
    pub size: u64,
    pub model_size: &'static str,
}

impl NativeAsset {
    pub fn url(&self) -> String {
        format!(
            "https://huggingface.co/{}/resolve/{}/{}?download=true",
            self.repository, self.revision, self.filename
        )
    }
}

pub const NATIVE_CATALOG: &[NativeAsset] = &[
    NativeAsset {
        id: "qwen-0.6b",
        name: "Qwen3-ASR 0.6B Q8 · 推荐",
        repository: "cstr/qwen3-asr-0.6b-GGUF",
        revision: "58bd3202f835f46b24b17142cb503b0860c737a5",
        filename: "qwen3-asr-0.6b-q8_0.gguf",
        size: 1_006_809_760,
        model_size: "0.6B",
    },
    NativeAsset {
        id: "qwen-1.7b",
        name: "Qwen3-ASR 1.7B Q8 · 更高资源占用",
        repository: "cstr/qwen3-asr-1.7b-GGUF",
        revision: "674df5d44b50a63e7102a18895ed20e3f91de301",
        filename: "qwen3-asr-1.7b-q8_0.gguf",
        size: 2_506_723_200,
        model_size: "1.7B",
    },
];

pub fn compatible_native(asset: &NativeAsset, path: &Path) -> bool {
    inspect_qwen_gguf(path).is_ok_and(|metadata| {
        metadata.model_size == asset.model_size && metadata.precision == "q8_0"
    })
}

pub fn locate_native(asset: &NativeAsset, storage: &Path) -> Option<PathBuf> {
    locate_native_with(asset, storage, &|path| compatible_native(asset, path))
}

pub(crate) fn locate_native_with(
    asset: &NativeAsset,
    storage: &Path,
    validate: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let is_compatible = |path: &Path| {
        asset_file_size(path).is_some_and(|size| {
            (path.file_name().is_none_or(|name| name != asset.filename) || size == asset.size)
                && validate(path)
        })
    };
    if storage.is_file() {
        return is_compatible(storage).then(|| storage.to_owned());
    }
    let native = storage.join("native");
    let preferred = [native.join(asset.filename), storage.join(asset.filename)];
    preferred
        .iter()
        .find(|path| is_compatible(path))
        .cloned()
        .or_else(|| {
            gguf_files(storage)
                .into_iter()
                .chain(gguf_files(&native))
                .find(|path| !preferred.contains(path) && is_compatible(path))
        })
}

fn gguf_files(directory: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<_> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(|item| item.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    if cfg!(windows) {
                        extension.eq_ignore_ascii_case("gguf")
                    } else {
                        extension == "gguf"
                    }
                })
        })
        .collect();
    if cfg!(windows) {
        paths.sort_by_cached_key(|path| path.to_string_lossy().to_lowercase());
    } else {
        paths.sort();
    }
    paths
}

pub fn download_native_asset(
    asset: &NativeAsset,
    storage: &Path,
    source: &str,
    download: &AssetDownload<'_>,
    validate: &dyn Fn(&Path) -> bool,
) -> Result<PathBuf> {
    if source != "huggingface" {
        return Err(ServiceError::request_failed(
            "原生 GGUF 当前仅提供已验证的 Hugging Face 源",
        ));
    }
    if let Some(path) = locate_native_with(asset, storage, validate) {
        download.progress("兼容 GGUF 已就绪，跳过下载", None)?;
        return Ok(path);
    }
    if storage
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("gguf"))
    {
        return Err(ServiceError::request_failed(
            "所选 GGUF 不兼容或不存在；请重新选择文件或清空文件选择后下载。",
        ));
    }
    download_verified(
        &asset.url(),
        &storage.join("native").join(asset.filename),
        asset.size,
        download,
        validate,
    )
}

pub fn download_verified(
    url: &str,
    destination: &Path,
    size: u64,
    download: &AssetDownload<'_>,
    validate: &dyn Fn(&Path) -> bool,
) -> Result<PathBuf> {
    let progress = |message: &str, current| {
        download.progress(
            message,
            Some(DownloadProgress::Native {
                current,
                total: size,
            }),
        )
    };
    let verified = |path: &Path| asset_file_size(path) == Some(size) && validate(path);
    download.check_cancelled()?;
    if verified(destination) {
        progress("模型已就绪，跳过下载", size)?;
        return Ok(destination.to_owned());
    }
    if let Some(parent) = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(download_io)?;
    }
    let _owner = crate::models::lock_destination(destination)?;
    if verified(destination) {
        progress("模型已就绪，跳过下载", size)?;
        return Ok(destination.to_owned());
    }
    crate::models::require_empty(destination)?;
    let mut extension = destination
        .extension()
        .map_or_else(std::ffi::OsString::new, |extension| {
            let mut value = extension.to_owned();
            value.push(".");
            value
        });
    extension.push("download");
    // A fixed-name partial in a user-selected directory could belong to another
    // program. Use it only as a read-only seed, never truncate or publish it.
    let legacy = destination.with_extension(extension);
    let cache = destination.with_file_name(".lc-downloads");
    fs::create_dir_all(&cache).map_err(download_io)?;
    if !fs::symlink_metadata(&cache).map_err(download_io)?.is_dir() {
        return Err(ServiceError::request_failed(crate::models::CONFLICT));
    }
    let partial = cache.join(legacy.file_name().unwrap_or_default());
    let invalid = partial.with_extension("invalid");
    if !partial.try_exists().map_err(download_io)?
        && !invalid.try_exists().map_err(download_io)?
        && let Ok(meta) = fs::symlink_metadata(&legacy)
        && meta.is_file()
        && meta.len() > 0
        && meta.len() <= size
    {
        let mut input = File::open(&legacy).map_err(download_io)?;
        let mut staging = File::create_new(&partial).map_err(download_io)?;
        io::copy(&mut input, &mut staging).map_err(download_io)?;
    }
    let mut offset = match fs::symlink_metadata(&partial) {
        Ok(info) if info.is_file() => info.len(),
        Ok(_) => return Err(ServiceError::request_failed(crate::models::CONFLICT)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(error) => return Err(download_io(error)),
    };
    if offset > size {
        return Err(ServiceError::request_failed(crate::models::CONFLICT));
    }
    if offset < size {
        let mut headers = vec![("Accept-Encoding".into(), "identity".into())];
        if offset != 0 {
            headers.push(("Range".into(), format!("bytes={offset}-")));
        }
        let (mut response, _cancellation) = download.send(url, headers)?;
        let response_end = match response.status {
            206 => response
                .header("Content-Range")
                .and_then(|header| parse_content_range(header, offset, size))
                .ok_or_else(range_error)?,
            200 => {
                offset = 0;
                size
            }
            _ => return Err(ServiceError::request_failed("不支持的下载响应")),
        };
        let mut output = OpenOptions::new()
            .create(true)
            .write(true)
            .append(offset != 0)
            .truncate(offset == 0)
            .open(&partial)
            .map_err(download_io)?;
        let mut current = offset;
        let filename = destination
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        download.read_chunks(&mut response.body, |chunk| {
            let next = current + chunk.len() as u64;
            if next > size {
                return Err(ServiceError::request_failed("下载数据超过声明大小"));
            }
            if next > response_end {
                return Err(range_error());
            }
            output.write_all(chunk).map_err(download_io)?;
            current = next;
            progress(&filename, current)
        })?;
        if response.status == 206 && current != response_end {
            return Err(range_error());
        }
    }
    if !verified(&partial) {
        if asset_file_size(&partial) == Some(size) {
            download.check_cancelled()?;
            let rejected = if invalid.exists() {
                cache.join(format!("{}.invalid", uuid::Uuid::new_v4()))
            } else {
                invalid
            };
            fs::hard_link(&partial, &rejected).map_err(download_io)?;
            fs::remove_file(&partial).map_err(download_io)?;
        }
        return Err(ServiceError::request_failed("模型下载校验失败，请重试"));
    }
    download.check_cancelled()?;
    fs::hard_link(&partial, destination).map_err(download_io)?;
    let _ = fs::remove_file(&partial);
    progress("模型下载校验完成", size)?;
    Ok(destination.to_owned())
}

fn range_error() -> ServiceError {
    ServiceError::request_failed("下载响应的分段范围不匹配")
}

/// The returned end is exclusive so that it can be compared with file lengths.
fn parse_content_range(header: &str, offset: u64, size: u64) -> Option<u64> {
    let (range, total) = header.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let number = |value: &str| {
        (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| value.parse::<u64>().ok())
            .flatten()
    };
    let (start, end, total) = (number(start)?, number(end)?, number(total)?);
    (start == offset && end >= offset && end < size && total == size).then(|| end + 1)
}

const NATIVE_FILES: &[&str] = &[
    "crispasr.dll",
    "ggml.dll",
    "ggml-base.dll",
    "ggml-cpu.dll",
    "ggml-vulkan.dll",
    "msvcp140.dll",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
    "vcomp140.dll",
    "LICENSE",
    "GGML-LICENSE",
    "THIRD_PARTY_NOTICES.txt",
    "VC-REDIST.txt",
];

/// Validate the file list and lengths in the existing native release manifest.
pub fn validate_native_manifest(directory: &Path) -> Result<()> {
    #[derive(Deserialize)]
    struct Manifest {
        files: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        name: String,
        bytes: u64,
    }
    let invalid = || {
        ServiceError::new(
            "native_library_invalid",
            "原生运行库或必要 DLL 缺失／不兼容。",
        )
    };
    let bytes = fs::read(directory.join("runtime-manifest.json")).map_err(|_| invalid())?;
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let mut seen = HashSet::new();
    if manifest.files.len() != NATIVE_FILES.len() {
        return Err(invalid());
    }
    for entry in &manifest.files {
        if !NATIVE_FILES.contains(&entry.name.as_str())
            || !seen.insert(&entry.name)
            || asset_file_size(&directory.join(&entry.name)) != Some(entry.bytes)
        {
            return Err(invalid());
        }
    }
    Ok(())
}
