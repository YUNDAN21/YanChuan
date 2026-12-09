"""Shared paths, startup checks and wire formats for the Python oracle."""

import ctypes
import importlib
import json
import os
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
TOOLS = ROOT / "rust/tools/oracle"
TESTDATA = ROOT / "rust/testdata"
ORACLE = ROOT / "work/rust/oracle"
SYNTHETIC = TESTDATA / "synthetic"
RATE = 16000
PACKET = 1600
THREADS = 4
SILENCE = 16000
CASES = {
    "C1": ("asr_zh.wav", "zh"),
    "C2": ("asr_ja.wav", "ja"),
    "C3": ("asr_en.wav", "en"),
    "C4": ("long-public-zh.wav", "zh"),
}
MODES = ("M1", "M3", "M4", "M5")
SYNTHETIC_NAMES = (
    "silence-3s.wav.fixture",
    "short-50ms.wav.fixture",
    "stereo-44100.wav.fixture",
    "pcm-u8.wav.fixture",
    "wavex.wav.fixture",
    "pcm-24-48000.wav.fixture",
    "tone.flac.fixture",
)


def initialize():
    ctypes.windll.kernel32.SetErrorMode(0x0001 | 0x0002 | 0x8000)
    for name in ("livecaptions_asr", "livecaptions_audio", "livecaptions_backend"):
        source = Path(importlib.import_module(name).__file__).resolve()
        assert source.is_relative_to(ROOT), f"{name} is outside this checkout: {source}"


def samples_dir():
    return Path(os.environ.get("LC_SAMPLES", ROOT / "data/samples")).resolve()


def source_for(case, source=None):
    if case in CASES:
        if source is not None:
            raise ValueError("--input is only supported for C5 and C6")
        return samples_dir() / CASES[case][0]
    if source is None:
        raise ValueError("--input is required for C5 and C6")
    source = Path(source).resolve()
    allowed = samples_dir() / "fleurs" if case == "C5" else SYNTHETIC
    if not source.is_relative_to(allowed):
        raise ValueError(f"{case} input must be under {allowed}")
    if case == "C5" and source.suffix.lower() != ".wav":
        raise ValueError("C5 requires a WAV file")
    if case == "C6" and source.name not in SYNTHETIC_NAMES:
        raise ValueError("C6 requires a generated synthetic fixture")
    return source


def input_name(source):
    if source.is_relative_to(SYNTHETIC):
        return (Path("synthetic") / source.relative_to(SYNTHETIC)).as_posix()
    return source.relative_to(samples_dir()).as_posix()


def input_path(name):
    base = SYNTHETIC if name.startswith("synthetic/") else samples_dir()
    relative = name.removeprefix("synthetic/")
    path = (base / relative).resolve()
    if not path.is_relative_to(base):
        raise ValueError(f"input path escapes its fixture directory: {name}")
    return path


def run_name(case, mode, language, source):
    name = case
    if case == "C5":
        parts = source.relative_to(samples_dir() / "fleurs").with_suffix("").parts
        # Escape the separator and percent sign to keep distinct paths distinct.
        name += "--" + "--".join(part.replace("%", "%25").replace("-", "%2D") for part in parts)
    if case == "C6":
        name += "--" + source.name.removesuffix(".fixture").rsplit(".", 1)[0]
    return f"{name}__{mode}__{language}"


def validate_device(device):
    if device not in ("cpu", "vulkan") and not (
        device.startswith("Vulkan") and device[6:].isascii() and device[6:].isdigit()
    ):
        raise ValueError("device must be cpu, vulkan or VulkanN")
    return device


def as_json(value):
    return json.dumps(value, ensure_ascii=False, allow_nan=False)


def write_json(destination, value):
    destination.parent.mkdir(parents=True, exist_ok=True)
    destination.write_text(as_json(value) + "\n", encoding="utf-8")


def write_array(destination, array, dtype):
    import numpy as np

    destination.parent.mkdir(parents=True, exist_ok=True)
    data = np.asarray(array, dtype={"f32": "<f4", "f64": "<f8", "i16": "<i2"}[dtype])
    data.tofile(destination)
    write_json(destination.with_suffix(".json"), {"dtype": dtype, "shape": list(data.shape)})


def error_record(error):
    from livecaptions_asr.domain import ASRError

    if isinstance(error, ASRError):
        return {"ok": False, "error_code": error.code, "error_message": error.message}
    return {"ok": False, "error_code": "oracle_error", "error_message": str(error)}


# Initialize before any entry point imports NumPy or a model adapter.
initialize()
