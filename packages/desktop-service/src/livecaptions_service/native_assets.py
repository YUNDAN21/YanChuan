"""Pinned native Qwen catalogue and resumable downloads."""

import re
import shutil
from dataclasses import dataclass
from pathlib import Path
from urllib.request import Request, urlopen
from uuid import uuid4

from ._files import ModelConflict, destination_lock, require_empty


@dataclass(frozen=True)
class NativeAsset:
    id: str
    name: str
    repository: str
    revision: str
    filename: str
    size: int
    runtime: str = "crispasr-0.8.45-lc1"
    precision: str = "q8_0"
    source: str = "huggingface"
    kind: str = "asr"

    @property
    def url(self):
        return f"https://huggingface.co/{self.repository}/resolve/{self.revision}/{self.filename}?download=true"


NATIVE_CATALOG = (
    NativeAsset(
        "qwen-0.6b",
        "Qwen3-ASR 0.6B Q8 · 推荐",
        "cstr/qwen3-asr-0.6b-GGUF",
        "58bd3202f835f46b24b17142cb503b0860c737a5",
        "qwen3-asr-0.6b-q8_0.gguf",
        1006809760,
    ),
    NativeAsset(
        "qwen-1.7b",
        "Qwen3-ASR 1.7B Q8 · 更高资源占用",
        "cstr/qwen3-asr-1.7b-GGUF",
        "674df5d44b50a63e7102a18895ed20e3f91de301",
        "qwen3-asr-1.7b-q8_0.gguf",
        2506723200,
    ),
)


def verified_file(path, size, validate):
    if not path.is_file() or path.stat().st_size != size:
        return False
    return validate(path)


def download_verified(url, destination, size, progress, *, validate):
    """Resume a public file; check ranges, byte count and format before publication."""
    destination = Path(destination)
    with destination_lock(destination):
        return _download_locked(url, destination, size, progress, validate)


def _download_locked(url, destination, size, progress, validate):
    if verified_file(destination, size, validate):
        progress({"current": size, "total": size, "message": "模型已就绪，跳过下载"})
        return destination
    require_empty(destination)
    # Preserve legacy partials in user-selected folders, including on failed retries.
    legacy = destination.with_suffix(destination.suffix + ".download")
    cache = destination.parent / ".lc-downloads"
    cache.mkdir(exist_ok=True)
    if cache.is_symlink() or getattr(cache, "is_junction", lambda: False)():
        raise ModelConflict()
    partial = cache / legacy.name
    invalid = partial.with_suffix(".invalid")
    if (
        not partial.exists()
        and not invalid.exists()
        and not legacy.is_symlink()
        and legacy.is_file()
        and 0 < legacy.stat().st_size <= size
    ):
        with legacy.open("rb") as seed, partial.open("xb") as target:
            shutil.copyfileobj(seed, target)

    if partial.is_symlink() or (partial.exists() and not partial.is_file()):
        raise ModelConflict()
    offset = partial.stat().st_size if partial.exists() else 0
    if offset > size:
        raise ModelConflict()
    if offset < size:
        headers = {"Accept-Encoding": "identity"}
        if offset:
            headers["Range"] = f"bytes={offset}-"
        request = Request(url, headers=headers)
        with urlopen(request, timeout=30) as response:
            if response.status == 206:
                match = re.fullmatch(
                    r"bytes (\d+)-(\d+)/(\d+)", response.headers.get("Content-Range", "")
                )
                if (
                    not match
                    or int(match[1]) != offset
                    or int(match[3]) != size
                    or int(match[2]) < offset
                    or int(match[2]) >= size
                ):
                    raise ValueError("下载响应的分段范围不匹配")
            elif response.status == 200:
                offset = 0  # server ignored Range: replace the partial, never append a second file
            else:
                raise ValueError("不支持的下载响应")
            current = offset
            with partial.open("ab" if offset else "wb") as output:
                while chunk := response.read(256 * 1024):
                    if current + len(chunk) > size:
                        raise ValueError("下载数据超过声明大小")
                    output.write(chunk)
                    current += len(chunk)
                    progress({"current": current, "total": size, "message": destination.name})
    if not verified_file(partial, size, validate):
        # A short transfer remains resumable. A complete but corrupt one must restart.
        if partial.stat().st_size == size:
            if invalid.exists():
                invalid = cache / f"{uuid4().hex}.invalid"
            invalid.hardlink_to(partial)
            partial.unlink()
        raise ValueError("模型下载校验失败，请重试")
    destination.hardlink_to(partial)
    partial.unlink()
    progress({"current": size, "total": size, "message": "模型下载校验完成"})
    return destination


def locate_native(asset, storage):
    """Locate only structurally compatible GGUF; old safetensors never count as ready."""
    storage = Path(storage)
    preferred = (
        [storage]
        if storage.is_file()
        else [storage / "native" / asset.filename, storage / asset.filename]
    )
    others = (
        []
        if storage.is_file()
        else sorted(storage.glob("*.gguf")) + sorted((storage / "native").glob("*.gguf"))
    )
    for path in dict.fromkeys([*preferred, *others]):
        if not path.is_file():
            continue
        if path.name == asset.filename:
            stat = path.stat()
            if stat.st_size != asset.size:
                continue
        if compatible_native(asset, path):
            return path
    return None


def download_native_asset(asset, storage, source, progress):
    if source != "huggingface":
        raise ValueError("原生 GGUF 当前仅提供已验证的 Hugging Face 源")
    existing = locate_native(asset, storage)
    if existing:
        progress({"message": "兼容 GGUF 已就绪，跳过下载"})
        return existing
    if Path(storage).suffix.lower() == ".gguf":
        raise ValueError("所选 GGUF 不兼容或不存在；请重新选择文件或清空文件选择后下载。")
    return download_verified(
        asset.url,
        Path(storage) / "native" / asset.filename,
        asset.size,
        progress,
        validate=lambda path: compatible_native(asset, path),
    )


def compatible_native(asset, path):
    """Inspect format and architecture even when a temporary file has a different name."""
    from livecaptions_asr import ASRError
    from livecaptions_asr.engines.gguf_model import inspect_qwen_gguf

    try:
        info = inspect_qwen_gguf(path)
    except ASRError:
        return False
    expected = "1.7B" if asset.id == "qwen-1.7b" else "0.6B"
    return info["model_size"] == expected and info["precision"] == asset.precision
