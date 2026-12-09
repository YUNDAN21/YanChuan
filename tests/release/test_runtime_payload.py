import importlib.util
import json
import struct
from pathlib import Path
from types import SimpleNamespace

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/package_desktop.py"
spec = importlib.util.spec_from_file_location("package_runtime", SCRIPT)
packaging = importlib.util.module_from_spec(spec)
spec.loader.exec_module(packaging)


def put(root, name):
    path = root / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("fixture", "utf-8")
    return path


def test_python_payload_keeps_inference_audio_tls_sqlite_and_licenses(tmp_path, monkeypatch):
    base, installed, output = (tmp_path / name for name in ("base", "installed", "output"))
    retained = [
        "Lib/ssl.py",
        "Lib/sqlite3/__init__.py",
        "DLLs/_ssl.pyd",
        "DLLs/libcrypto-3-x64.dll",
        "DLLs/sqlite3.dll",
        "python.exe",
        "pythonw.exe",
        "python312.dll",
        "LICENSE.txt",
    ]
    excluded = [
        "Lib/tkinter/__init__.py",
        "Lib/idlelib/idle.py",
        "Lib/turtle.py",
        "Lib/turtledemo/demo.py",
        "DLLs/_testcapi.pyd",
        "DLLs/_ctypes_test.pyd",
        "DLLs/_tkinter.pyd",
        "DLLs/tcl86t.dll",
        "DLLs/tk86t.dll",
    ]
    for name in retained + excluded:
        put(base, name)
    runtime = [
        "numpy/__init__.py",
        "numpy/_typing/__init__.py",
        "numpy/_core/_multiarray_umath.pyd",
        "numpy.libs/openblas.dll",
        "onnxruntime/__init__.py",
        "onnxruntime/capi/binding.pyd",
        "onnxruntime/capi/onnxruntime.dll",
        "_soundfile_data/libsndfile_x64.dll",
        "fixture.dist-info/licenses/LICENSE",
        "fixture.dist-info/METADATA",
        "protobuf.dist-info/licenses/LICENSE",
        "google/unrelated/__init__.py",
    ]
    development = [
        "numpy/f2py/__init__.py",
        "numpy/_core/tests/test_numeric.py",
        "numpy/array.pyi",
        "google/protobuf/__init__.py",
        "google/_upb/_message.pyd",
        "numpy/_core/_multiarray_tests.pyd",
        "numpy/_core/include/numpy.h",
        "numpy/_core/lib/npymath.lib",
        "onnxruntime/transformers/model.py",
        "onnxruntime/tools/convert.py",
        "onnxruntime/quantization/quantize.py",
        "onnxruntime/datasets/model.py",
        "onnxruntime/backend/backend.py",
    ]
    for name in runtime + development:
        put(installed, name)
    distribution = SimpleNamespace(
        metadata={"Name": "fixture"},
        version="1",
        files=[Path(p) for p in runtime + development],
        locate_file=lambda relative: installed / relative,
    )
    monkeypatch.setattr(packaging.sys, "base_prefix", str(base))
    monkeypatch.setattr(packaging, "runtime_distributions", lambda _: [distribution])
    packaging.copy_python(tmp_path, output)
    python = output / "backend/python"
    assert all((python / name).is_file() for name in retained)
    assert not any((python / name).exists() for name in excluded)
    site = python / "Lib/site-packages"
    assert all((site / name).is_file() for name in runtime)
    assert not any((site / name).exists() for name in development)


def test_frontend_pruning_preserves_native_rendering_bootstrap_and_resources(tmp_path):
    source, output = tmp_path / "source", tmp_path / "output"
    retained = [
        "libSkiaSharp.dll",
        "Microsoft.ui.xaml.dll",
        "DWriteCore.dll",
        "YanChuan.dll",
        "YanChuan.pri",
        "Microsoft.WindowsAppRuntime.Bootstrap.dll",
        "zh-CN/resources.dll",
        "fr/resources.dll",
    ]
    removed = [
        "YanChuan.pdb",
        "createdump.exe",
        "mscordbi.dll",
        "mscordaccore.dll",
        "mscordaccore_amd64_amd64_10.0.14.dll",
        "Microsoft.DiaSymReader.Native.amd64.dll",
    ]
    for name in retained + removed:
        put(source, name)
    packaging.copy_tree(source, output, include=packaging.frontend_runtime_file)
    assert sorted(
        p.relative_to(output).as_posix() for p in output.rglob("*") if p.is_file()
    ) == sorted(retained)


def test_release_compares_local_credentials_without_exposing_values(tmp_path):
    import pytest

    secret = "fixture-local-credential"
    put(tmp_path, "data/meeting-settings.json").write_text(json.dumps({"api_key": secret}), "utf-8")
    output = tmp_path / "payload"
    put(output, "runtime.txt").write_text(secret, "utf-8")
    with pytest.raises(ValueError, match="credentials") as failure:
        packaging.release_manifest(output, packaging.local_secrets(tmp_path))
    assert secret not in str(failure.value)


def test_precompiled_modules_use_timestamp_invalidation_and_keep_source(tmp_path, monkeypatch):
    source = put(tmp_path, "backend/python/Lib/fixture.py")
    source.write_text("value = 1\n", "utf-8")
    calls = []

    def probe(arguments, **kwargs):
        calls.append(arguments)
        return SimpleNamespace(stdout=json.dumps(["Lib/fixture.py"]))

    monkeypatch.setattr(packaging.subprocess, "run", probe)
    report = packaging.compile_runtime_bytecode(tmp_path)
    files = list(source.parent.glob("__pycache__/*.pyc"))
    assert len(files) == 1 and source.is_file()
    # PEP 552 flags=0 means timestamp/size validation; neither hashed mode is used.
    assert struct.unpack("<I", files[0].read_bytes()[4:8])[0] == 0
    assert report == {"modules": 1, "bytes": files[0].stat().st_size, "invalidation": "timestamp"}
    assert "-I" in calls[0] and "-B" in calls[0]
