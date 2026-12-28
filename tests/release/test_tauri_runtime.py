"""Exercise the Tauri packaging rules with synthetic PE sections only."""

import importlib
import struct
from pathlib import Path

import pytest


@pytest.fixture
def packager(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[2] / "scripts"))
    return importlib.import_module("package_desktop_tauri")


def test_project_license_is_included_with_third_party_notices(packager):
    assert {"LICENSE.txt", "THIRD-PARTY-UI-NOTICES.txt", "THIRD-PARTY-RUST-NOTICES.txt"} <= (
        packager.PAYLOAD_FILES
    )
    assert "GPL-3.0-only" in packager.usage_notes("0.6.2")
    assert "END OF TERMS AND CONDITIONS" in (packager.ROOT / "LICENSE").read_text("utf-8")


def fixture_image():
    data = bytearray(17_411_072)
    data[:2] = b"MZ"
    pe = 128
    struct.pack_into("<I", data, 60, pe)
    struct.pack_into("<4sHH", data, pe, b"PE", 0x8664, 1)
    struct.pack_into("<H", data, pe + 20, 240)
    struct.pack_into("<H", data, pe + 24, 0x20B)
    section = pe + 264
    struct.pack_into("<8s8xII12xI", data, section, b".rdata", 6_174_720, 10_620_928, 0x40000040)
    for location, label in ((10_665_936, b"CERTIFICATE"), (10_666_700, b"PRIVATE KEY")):
        placeholder = b"-----BEGIN " + label + b"-----\nAAAA\n-----END " + label + b"-----"
        data[location : location + len(placeholder)] = placeholder
    return data


def test_demo_identity_is_omitted_only_in_copy(tmp_path, packager):
    source = tmp_path / "crispasr.dll"
    destination = tmp_path / "output" / source.name
    image = fixture_image()
    source.write_bytes(image)
    packager.copy_native_asset(source, destination)
    assert source.read_bytes() == image
    image[10_665_936:10_668_000] = bytes(2064)
    assert destination.read_bytes() == image


@pytest.mark.parametrize("field", [128 + 24 + 112 + 32, 128 + 264 + 36, 10_665_936])
def test_never_rewrite_signed_or_unknown_layout(tmp_path, packager, field):
    source = tmp_path / "crispasr.dll"
    destination = tmp_path / "output" / source.name
    image = fixture_image()
    image[field] = 1
    source.write_bytes(image)
    with pytest.raises(ValueError, match="Unexpected CrispASR"):
        packager.copy_native_asset(source, destination)
    assert not destination.exists()


def test_clean_runtime_is_copied_as_is(tmp_path, packager):
    source = tmp_path / "crispasr.dll"
    destination = tmp_path / "output" / source.name
    source.write_bytes(b"runtime fixture")
    packager.copy_native_asset(source, destination)
    assert destination.read_bytes() == source.read_bytes()


def program_image(dll=False):
    data = bytearray(1024)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 60, 128)
    struct.pack_into("<4sHH", data, 128, b"PE", 0x8664, 1)
    struct.pack_into("<HHH", data, 148, 240, 0x2002 if dll else 2, 0x20B)
    struct.pack_into("<II", data, 408, 512, 512)
    struct.pack_into("<I", data, 428, 0x60000020)
    return data


def test_prepare_tauri_runtime(tmp_path, packager):
    from prepare_tauri_runtime import prepare

    frontend = tmp_path / packager.FRONTEND
    frontend.write_bytes(b"MZ/assets/app.js /assets/app.css")
    index = tmp_path / "index.html"
    index.write_text("/assets/app.js /assets/app.css")
    backend = tmp_path / "backend.exe"
    backend.write_bytes(program_image())
    worker = tmp_path / "voice-worker.exe"
    runtime = tmp_path / "runtime"
    runtime.mkdir()
    for name in packager.VOICE_FILES:
        if name != worker.name:
            (runtime / name).write_bytes(
                program_image(True) if name.endswith(".dll") else b"fixture"
            )
    with pytest.raises(FileNotFoundError, match="worker"):
        prepare(frontend, index, backend, worker, runtime)
    worker.write_bytes(program_image())
    dll = runtime / packager.VOICE_DLLS[0]
    dll.unlink()
    with pytest.raises(FileNotFoundError, match="dll"):
        prepare(frontend, index, backend, worker, runtime)
    dll.write_bytes(program_image(True))
    (runtime / "unrelated.dll").write_bytes(b"ignored")
    prepare(frontend, index, backend, worker, runtime)
    packager.verify_build_stamp(tmp_path)
    assert {p.name for p in (tmp_path / "voice").iterdir()} == set(packager.VOICE_FILES)
    with pytest.raises(FileExistsError):
        prepare(frontend, index, backend, worker, runtime)


def test_tauri_dependency_graph(tmp_path, packager):
    from rust_release_assets import write_rust_licenses

    def metadata(roots, deps):
        packages, nodes = [], []
        for key in roots + deps:
            name, version = key.split("@")
            folder = tmp_path / key
            folder.mkdir(exist_ok=True)
            (folder / "LICENSE").write_text(key)
            packages.append(
                {
                    "id": key,
                    "name": name,
                    "version": version,
                    "license": "MIT",
                    "source": "registry",
                    "manifest_path": str(folder / "Cargo.toml"),
                }
            )
            edges = (
                [{"pkg": d, "dep_kinds": [{"kind": None}]} for d in deps] if key in roots else []
            )
            nodes.append({"id": key, "deps": edges})
        return {"packages": packages, "workspace_members": roots, "resolve": {"nodes": nodes}}

    records = write_rust_licenses(
        tmp_path,
        tmp_path,
        tauri=True,
        backend_metadata=metadata(["lc-backend@1", "lc-voice@1"], ["backend@1", "common@1"]),
        shell_metadata=metadata(["desktop-tauri@1"], ["tauri@1", "common@1", "common@2"]),
    )
    notices = (tmp_path / "THIRD-PARTY-RUST-NOTICES.txt").read_text()
    assert len(records) == 4
    for key in ("backend@1", "tauri@1", "common@1", "common@2"):
        assert notices.count(key) == 1


def test_tauri_legacy_preservation_and_public_sources(tmp_path, packager):
    from check_publication import scan_paths

    root = Path(__file__).resolve().parents[2]
    installer = (root / "installer/YanChuan-tauri.nsi").read_text("utf-8")
    assert "rmdir /r" not in installer.lower()
    worker = "rust/crates/lc-voice/src/bin/voice-worker.rs"
    assert scan_paths(root, [worker, "experiments/speaker-lab/analyze.rs"])["passed"]
    neighbor = worker.replace("voice-worker", "other")
    (tmp_path / neighbor).parent.mkdir(parents=True)
    (tmp_path / neighbor).write_text("fn main() {}")
    assert not scan_paths(tmp_path, [neighbor])["passed"]


def test_backend_images_must_have_x64_code(tmp_path, packager):
    backend = tmp_path / "backend.exe"
    files = {name: tmp_path / name for name in packager.VOICE_FILES}
    for name, path in files.items():
        path.write_bytes(program_image(name.endswith(".dll")))
    backend.write_bytes(program_image())
    packager.validate_backend_files(backend, files)
    for path in (backend, files["voice-worker.exe"], files["onnxruntime.dll"]):
        data = path.read_bytes()
        for invalid in (b"", b"MZ", data[:132] + b"\x4c\x01" + data[134:]):
            path.write_bytes(invalid)
            with pytest.raises((FileNotFoundError, ValueError)):
                packager.validate_backend_files(backend, files)
        path.write_bytes(data)


def test_uninstall_retains_retry_path_until_checked_deletes_pass(tmp_path, packager):
    from package_installer import payload_include

    source = (packager.ROOT / "installer/YanChuan-tauri.nsi").read_text("utf-8")
    uninstall = source.split('Section "Uninstall"')[1]
    assert uninstall.index("!insertmacro UninstallPayload") < uninstall.index("DeleteRegKey")
    for name in (*packager.VOICE_DLLS, "voice-worker.exe"):
        assert source.count('CheckFileUnlocked "$INSTDIR\\backend\\voice\\' + name + '"') == 2
    files = [{"path": packager.MARKER}, {"path": "backend/voice/voice-worker.exe"}]
    text = payload_include(
        tmp_path,
        "test.exe",
        {"version": "1.2.3"},
        {"bytes": 2, "files": files},
        checked_uninstall=True,
    )
    delete = text.split("!macro UninstallPayload")[1]
    assert delete.count("Abort") == 2
    assert delete.count("${FileExists}") == 2
    assert delete.index("voice-worker.exe") < delete.index("Abort") < delete.index(packager.MARKER)


def test_resumed_native_tree_rejects_leftover_dll(tmp_path, packager):
    import json

    from package_desktop import NATIVE_FILES, validate_native_tree

    folder = tmp_path / "backend/native"
    folder.mkdir(parents=True)
    for name in NATIVE_FILES:
        (folder / name).write_bytes(b"x")
    (folder / "runtime-manifest.json").write_text(
        json.dumps({"files": [{"name": name, "bytes": 1} for name in NATIVE_FILES]})
    )
    validate_native_tree(tmp_path)
    stale = folder / "obsolete.dll"
    stale.write_bytes(b"keep")
    with pytest.raises(ValueError, match="Unexpected"):
        validate_native_tree(tmp_path)
    assert stale.read_bytes() == b"keep"


def test_offline_models_and_shutdown(tmp_path, packager):
    import subprocess
    from types import SimpleNamespace

    from verify_portable_desktop import configure_offline, confirm_shutdown

    calls = []
    assets = [
        {"id": name, "path": str(tmp_path / name), "ready": True}
        for name in ("silero", "smart-turn", "qwen-0.6b")
    ]

    def call(method, **params):
        calls.append(method)
        return {"assets": assets}

    configure_offline(call, tmp_path)
    assets[0]["ready"] = False
    with pytest.raises(RuntimeError, match="silero"):
        configure_offline(call, tmp_path)
    assert calls == ["models.configure", "models.list"] * 2
    confirm_shutdown(lambda _: True, SimpleNamespace(wait=lambda timeout: 0))
    with pytest.raises(RuntimeError, match="refused"):
        confirm_shutdown(lambda _: False, None)
    with pytest.raises(RuntimeError, match="code 1"):
        confirm_shutdown(lambda _: True, SimpleNamespace(wait=lambda timeout: 1))

    def timed_out(timeout):
        raise subprocess.TimeoutExpired("fixture", timeout)

    with pytest.raises(subprocess.TimeoutExpired):
        confirm_shutdown(lambda _: True, SimpleNamespace(wait=timed_out))


def test_detection_report_creates_its_directory(tmp_path, monkeypatch, packager):
    import sys
    from types import SimpleNamespace

    import verify_detection_apis as detection

    monkeypatch.chdir(tmp_path)
    monkeypatch.setattr(sys, "argv", ["test"])
    monkeypatch.setattr(detection.subprocess, "run", lambda *a, **kw: SimpleNamespace(stdout="{}"))
    detection.main()
    assert len(list((tmp_path / "data/verification").glob("*.json"))) == 1


@pytest.mark.parametrize("fail", [False, True])
def test_segmentation_report_and_close(tmp_path, monkeypatch, fail):
    from dataclasses import dataclass
    from types import SimpleNamespace

    import numpy as np

    from scripts import verify_model_segmentation as segmentation

    @dataclass
    class Status:
        load_count: int = 1

    def prepare():
        if fail:
            raise RuntimeError("prepare failed")

    monkeypatch.chdir(tmp_path)
    closed = []
    model = SimpleNamespace(prepare=lambda: None, providers=[], create_detector=lambda: None)
    adapter = SimpleNamespace(from_path=lambda _: model)
    for name in ("SileroVADModel", "SmartTurnEndpoint"):
        monkeypatch.setattr(segmentation, name, adapter)
    for name in ("NativeQwenOptions", "NativeQwenEngine"):
        monkeypatch.setattr(segmentation, name, lambda *args: None)
    audio = SimpleNamespace(samples=np.zeros(1600, dtype=np.float32), sample_rate=16000)
    decoder = SimpleNamespace(chunks=lambda _: iter([SimpleNamespace(audio=audio)]))
    monkeypatch.setattr(segmentation, "AudioDecoder", lambda: decoder)
    segmenter = SimpleNamespace(buffered_seconds=0, endpoint_calls=1, last_endpoint_probability=1)
    monkeypatch.setattr(segmentation, "ModelSegmenter", lambda *args: segmenter)
    segment = SimpleNamespace(text="fixture", to_dict=dict)
    event = SimpleNamespace(kind="final", segment=segment, to_dict=dict)
    stream = SimpleNamespace(
        buffered_seconds=0, duration_seconds=1.1, feed=lambda _: [], finish=lambda: [event]
    )
    recognizer = SimpleNamespace(
        prepare=prepare,
        create_stream=lambda *a, **kw: stream,
        status=Status,
        close=lambda: closed.append(True),
    )
    monkeypatch.setattr(segmentation, "Recognizer", lambda _: recognizer)
    if fail:
        with pytest.raises(RuntimeError, match="prepare failed"):
            segmentation.main()
    else:
        segmentation.main()
        assert len(list((tmp_path / "data/verification").glob("*.json"))) == 1
    assert closed == [True]
