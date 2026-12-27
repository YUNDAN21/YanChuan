//! Pinned endpoint assets, fixed-length downloads and ONNX input validation.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use parking_lot::Mutex;

use crate::models::{AssetDownload, asset_file_size, download_io};
use crate::{DownloadProgress, Result, ServiceError};

#[derive(Debug, Clone, Copy)]
pub struct EndpointAsset {
    pub id: &'static str,
    pub name: &'static str,
    pub filename: &'static str,
    pub url: &'static str,
    pub size: u64,
    pub required_inputs: &'static [&'static str],
}

pub const ENDPOINT_CATALOG: &[EndpointAsset] = &[
    EndpointAsset {
        id: "silero",
        name: "Silero VAD · 人声检测",
        filename: "silero_vad.onnx",
        url: "https://raw.githubusercontent.com/snakers4/silero-vad/066409f3d9db45a30d21dfcbf9147826ffdd7052/src/silero_vad/data/silero_vad.onnx",
        size: 2_327_524,
        required_inputs: &["input", "state", "sr"],
    },
    EndpointAsset {
        id: "smart-turn",
        name: "Smart Turn v3.2 · 语义断句",
        filename: "smart-turn-v3.2-cpu.onnx",
        url: "https://huggingface.co/pipecat-ai/smart-turn-v3/resolve/f766f81d3cfdf7737ac64aad813d91bbfd56bf93/smart-turn-v3.2-cpu.onnx",
        size: 8_679_182,
        required_inputs: &["input_features"],
    },
];

#[derive(PartialEq, Eq)]
struct EndpointVersion {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
    inputs: &'static [&'static str],
}

pub struct EndpointValidator {
    ort_library: PathBuf,
    cache: Mutex<VecDeque<(EndpointVersion, bool)>>,
}

impl EndpointValidator {
    pub fn new(ort_library: PathBuf) -> Self {
        Self {
            ort_library,
            cache: Mutex::new(VecDeque::new()),
        }
    }

    /// The same absolute DLL path is used for inspection and endpoint runtime assembly.
    pub fn ort_library(&self) -> &Path {
        &self.ort_library
    }

    /// Runtime errors remain available to the service. Only completed schema checks are cached.
    pub fn validate_endpoint(&self, asset: &EndpointAsset, path: &Path) -> Result<bool> {
        self.validate_with(asset, path, |path, inputs| {
            Ok(lc_ort::cpu_session(path, &self.ort_library, 1)?.has_inputs(inputs))
        })
    }

    fn validate_with(
        &self,
        asset: &EndpointAsset,
        path: &Path,
        inspect: impl FnOnce(&Path, &[&str]) -> Result<bool>,
    ) -> Result<bool> {
        let Ok(metadata) = fs::metadata(path) else {
            return Ok(false);
        };
        if !metadata.is_file() || metadata.len() != asset.size {
            return Ok(false);
        }
        let version = EndpointVersion {
            path: path.to_owned(),
            size: metadata.len(),
            modified: metadata.modified().map_err(download_io)?,
            inputs: asset.required_inputs,
        };
        {
            let mut cache = self.cache.lock();
            if let Some(index) = cache.iter().position(|(old, _)| *old == version) {
                let entry = cache.remove(index).expect("found cached file version");
                let valid = entry.1;
                cache.push_back(entry);
                return Ok(valid);
            }
        }
        let valid = inspect(path, asset.required_inputs)?;
        let mut cache = self.cache.lock();
        cache.retain(|(old, _)| *old != version);
        if cache.len() == 16 {
            cache.pop_front();
        }
        cache.push_back((version, valid));
        Ok(valid)
    }
}

pub fn local_endpoint_asset(
    asset: &EndpointAsset,
    storage: &Path,
    validate: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let path = storage.join("endpoint").join(asset.filename);
    (asset_file_size(&path) == Some(asset.size) && validate(&path)).then_some(path)
}

pub fn download_endpoint_asset(
    asset: &EndpointAsset,
    storage: &Path,
    download: &AssetDownload<'_>,
    validate: &dyn Fn(&Path) -> bool,
) -> Result<PathBuf> {
    download.check_cancelled()?;
    if let Some(path) = local_endpoint_asset(asset, storage, validate) {
        download.progress(&format!("{} 已在本地，跳过下载", asset.name), None)?;
        return Ok(path);
    }
    let directory = storage.join("endpoint");
    fs::create_dir_all(&directory).map_err(download_io)?;
    let destination = directory.join(asset.filename);
    let _owner = crate::models::lock_destination(&destination)?;
    if let Some(path) = local_endpoint_asset(asset, storage, validate) {
        return Ok(path);
    }
    crate::models::require_empty(&destination)?;
    let (mut response, _cancellation) = download.send(asset.url, Vec::new())?;
    if !(200..300).contains(&response.status) {
        return Err(ServiceError::request_failed("不支持的下载响应"));
    }
    let staging = directory.join(format!("{}.download", uuid::Uuid::new_v4()));
    let mut output = File::create_new(&staging).map_err(download_io)?;
    let temporary = TemporaryFile(staging);
    let mut current = 0;
    download.read_chunks(&mut response.body, |chunk| {
        current += chunk.len() as u64;
        if current > asset.size {
            return Err(ServiceError::request_failed("检测模型下载超过声明大小"));
        }
        output.write_all(chunk).map_err(download_io)?;
        download.progress(
            asset.filename,
            Some(DownloadProgress::Endpoint {
                current,
                total: asset.size,
            }),
        )
    })?;
    drop(output);
    if current != asset.size || !validate(&temporary.0) {
        return Err(ServiceError::request_failed("下载校验失败，请重试"));
    }
    download.check_cancelled()?;
    fs::hard_link(&temporary.0, &destination).map_err(download_io)?;
    Ok(destination)
}

struct TemporaryFile(PathBuf);

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use std::fs::FileTimes;
    use std::time::Duration;

    use super::*;
    use crate::models::test_support;

    #[cfg(windows)]
    #[test]
    fn missing_ort_is_reported_only_when_inspecting_a_candidate() {
        let scratch = test_support::Scratch::new();
        let library = scratch.path().join("missing-onnxruntime.dll");
        let validator = EndpointValidator::new(library.clone());
        assert_eq!(validator.ort_library(), library);
        let path = scratch.path().join("fixture.onnx");
        let asset = EndpointAsset {
            size: 7,
            ..ENDPOINT_CATALOG[0]
        };
        assert!(!validator.validate_endpoint(&asset, &path).unwrap());
        fs::write(&path, b"fixture").unwrap();
        assert_eq!(
            validator.validate_endpoint(&asset, &path).unwrap_err(),
            ServiceError::new("dependency_missing", "请安装 livecaptions-asr[endpoint]。")
        );
    }

    #[test]
    fn endpoint_schema_check_is_cached_until_the_file_changes() {
        let scratch = test_support::Scratch::new();
        let path = scratch.path().join("fixture.onnx");
        let validator = EndpointValidator::new(scratch.path().join("onnxruntime.dll"));
        let asset = EndpointAsset {
            size: 7,
            ..ENDPOINT_CATALOG[0]
        };
        fs::write(&path, b"short").unwrap();
        let unexpected = |_: &Path, _: &[&str]| panic!("incorrect size or cached file");
        assert!(!validator.validate_with(&asset, &path, unexpected).unwrap());

        fs::write(&path, b"fixture").unwrap();
        let missing = ServiceError::new("dependency_missing", "fixture ORT missing");
        assert_eq!(
            validator.validate_with(&asset, &path, |_, _| Err(missing.clone())),
            Err(missing),
        );
        let verify = |file: &Path, required: &[&str]| {
            assert_eq!(file, path);
            assert_eq!(required, ["input", "state", "sr"]);
            Ok(true)
        };
        assert!(validator.validate_with(&asset, &path, verify).unwrap());
        assert!(validator.validate_with(&asset, &path, unexpected).unwrap());

        let file = File::options().write(true).open(&path).unwrap();
        let changed = file.metadata().unwrap().modified().unwrap() + Duration::from_secs(10);
        file.set_times(FileTimes::new().set_modified(changed))
            .unwrap();
        assert!(
            !validator
                .validate_with(&asset, &path, |_, _| Ok(false))
                .unwrap()
        );
        assert!(!validator.validate_with(&asset, &path, unexpected).unwrap());
    }
}
