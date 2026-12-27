"""Prepare a Tauri build stamp and an isolated, allowlisted voice runtime."""

import argparse
import json
import shutil
from datetime import UTC, datetime
from pathlib import Path
from tempfile import TemporaryDirectory

from package_desktop_tauri import ASSET, FRONTEND, STAMP, VOICE_FILES, validate_backend_files


def prepare(frontend: Path, index: Path, backend: Path, worker: Path, runtime: Path):
    if frontend.name != FRONTEND or not backend.is_file():
        raise ValueError("Expected YanChuan.exe and an existing backend executable")
    assets = sorted(set(ASSET.findall(index.read_text("utf-8"))))
    stat = frontend.stat()
    image = frontend.read_bytes()
    if not image.startswith(b"MZ") or not any(a.endswith(".js") for a in assets):
        raise ValueError("Missing frontend image or JavaScript entry")
    if any(asset.encode("ascii") not in image for asset in assets):
        raise ValueError("Entry assets do not match the embedded frontend")
    seconds, nanos = divmod(stat.st_mtime_ns, 1_000_000_000)
    timestamp = datetime.fromtimestamp(seconds, UTC).strftime("%Y-%m-%dT%H:%M:%S")
    stamp = {
        "exe_size": stat.st_size,
        "exe_last_write_utc": f"{timestamp}.{nanos // 100:07d}Z",
        "entry_assets": assets,
    }
    sources = {
        name: worker if name == "voice-worker.exe" else runtime / name for name in VOICE_FILES
    }
    validate_backend_files(backend, sources)
    destination = backend.parent / "voice"
    if destination.exists() or destination.is_symlink():
        raise FileExistsError("Use a fresh backend output directory without a voice subdirectory")
    with (
        TemporaryDirectory(dir=backend.parent) as staging,
        TemporaryDirectory(dir=frontend.parent) as metadata,
    ):
        voice = Path(staging) / "voice"
        voice.mkdir()
        for name, path in sources.items():
            shutil.copy2(path, voice / name)
        temporary = Path(metadata) / STAMP
        temporary.write_text(json.dumps(stamp, indent=2) + "\n", "utf-8")
        voice.rename(destination)
        try:
            temporary.replace(frontend.with_name(STAMP))
        except OSError:
            destination.rename(voice)
            raise


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for argument in ("frontend", "index", "backend", "worker", "runtime"):
        parser.add_argument("--" + argument, type=Path, required=True)
    prepare(**vars(parser.parse_args()))
