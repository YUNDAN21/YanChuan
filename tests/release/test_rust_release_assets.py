import ctypes
import importlib.util
import json
from ctypes import wintypes
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/rust_release_assets.py"
spec = importlib.util.spec_from_file_location("rust_release_assets", SCRIPT)
assets = importlib.util.module_from_spec(spec)
spec.loader.exec_module(assets)


@pytest.fixture
def cargo_metadata(tmp_path, monkeypatch):
    packages = []
    nodes = []
    members = ["lc-backend", "lc-service", "lc-tools"]

    def edge(name, *kinds):
        return {"pkg": name, "dep_kinds": [{"kind": kind, "target": None} for kind in kinds]}

    dependencies = {
        "lc-backend": [
            edge("lc-service", None),
            edge("zeta", "dev", None),
            edge("dev-only", "dev"),
        ],
        "lc-service": [edge("alpha", "build")],
        "lc-tools": [edge("tools-only", None)],
        "alpha": [edge("build-child", None), edge("dev-only", "dev")],
        "zeta": [edge("alpha", None)],
    }
    for name in [*members, "zeta", "alpha", "build-child", "dev-only", "tools-only"]:
        directory = tmp_path / "registry" / name
        directory.mkdir(parents=True)
        package = {
            "id": name,
            "name": name,
            "version": "1.2.3",
            "manifest_path": str(directory / "Cargo.toml"),
            "license": None,
            "license_file": None,
        }
        packages.append(package)
        nodes.append({"id": name, "deps": dependencies.get(name, [])})
        if name in {"alpha", "zeta", "build-child"}:
            package["license"] = "MIT OR Apache-2.0"
            package["authors"] = ["Fixture Author"]
            package["repository"] = "https://example.org/crate"
            (directory / "LICENSE-MIT").write_text(f"{name} MIT terms\nCopyright fixture", "utf-8")
    alpha = next(package for package in packages if package["id"] == "alpha")
    declared = tmp_path / "registry/alpha/doc/terms.txt"
    declared.parent.mkdir()
    declared.write_text("Additional alpha terms", "utf-8")
    alpha["license_file"] = str(declared)
    (tmp_path / "registry/alpha/NOTICE").write_text("Alpha attribution", "utf-8")
    metadata = {"packages": packages, "workspace_members": members, "resolve": {"nodes": nodes}}
    calls = []

    def run(command, **kwargs):
        calls.append((command, kwargs))
        return SimpleNamespace(stdout=json.dumps(metadata))

    monkeypatch.setattr(assets.subprocess, "run", run)
    return alpha, declared, calls


def test_writes_sorted_offline_windows_dependency_closure(tmp_path, cargo_metadata, monkeypatch):
    _, _, calls = cargo_metadata
    output = tmp_path / "payload"
    cargo_home = tmp_path / "cargo-home"
    monkeypatch.setenv("CARGO_HOME", str(tmp_path / "other-cargo-home"))
    result = assets.write_rust_licenses(tmp_path, output, cargo_home=cargo_home)
    command, kwargs = calls[0]
    assert command == [
        "cargo",
        "metadata",
        "--format-version",
        "1",
        "--offline",
        "--locked",
        "--filter-platform",
        "x86_64-pc-windows-msvc",
        "--manifest-path",
        str(tmp_path / "rust/Cargo.toml"),
    ]
    assert kwargs["cwd"] == tmp_path / "rust"
    assert kwargs["env"]["CARGO_HOME"] == str(cargo_home)
    assert kwargs["check"]
    assert [record["name"] for record in result] == ["alpha", "build-child", "zeta"]
    assert result[0] == {
        "name": "alpha",
        "version": "1.2.3",
        "license": "MIT OR Apache-2.0",
        "license_file": "doc/terms.txt",
        "repository": "https://example.org/crate",
        "authors": ["Fixture Author"],
    }
    inventory = (output / "THIRD-PARTY-RUST.json").read_text("utf-8")
    notices = (output / "THIRD-PARTY-RUST-NOTICES.txt").read_text("utf-8")
    assert json.loads(inventory) == result
    assert "=== alpha 1.2.3 (MIT OR Apache-2.0) ===" in notices
    assert "alpha MIT terms\nCopyright fixture" in notices
    assert "Additional alpha terms" in notices
    assert "Alpha attribution" in notices
    for text in (inventory, notices):
        assert "manifest_path" not in text
        assert "sha256" not in text
        assert str(tmp_path) not in text and tmp_path.as_posix() not in text

    assets.write_rust_licenses(tmp_path, output)
    assert calls[1][1]["env"]["CARGO_HOME"] == str(tmp_path / "other-cargo-home")
    assert (output / "THIRD-PARTY-RUST.json").read_text("utf-8") == inventory
    assert (output / "THIRD-PARTY-RUST-NOTICES.txt").read_text("utf-8") == notices


def test_missing_license_field_fails_even_with_declared_license_file(tmp_path, cargo_metadata):
    package, _, _ = cargo_metadata
    package["license"] = None
    output = tmp_path / "payload"
    with pytest.raises(ValueError, match="Missing Cargo license field for alpha 1.2.3"):
        assets.write_rust_licenses(tmp_path, output)
    assert not output.exists()


def test_missing_declared_license_file_fails(tmp_path, cargo_metadata):
    _, declared, _ = cargo_metadata
    declared.unlink()
    with pytest.raises(ValueError, match="Missing or out-of-crate license_file for alpha"):
        assets.write_rust_licenses(tmp_path, tmp_path / "payload")


def test_missing_bundled_license_text_fails(tmp_path, cargo_metadata):
    (tmp_path / "registry/zeta/LICENSE-MIT").unlink()
    with pytest.raises(ValueError, match="Missing bundled license text for zeta"):
        assets.write_rust_licenses(tmp_path, tmp_path / "payload")


@pytest.mark.parametrize(
    "source_text", ["/tmp/private/path", "file:///tmp/source", r"\\build-host\share", "a" * 40]
)
def test_rejects_paths_and_digests_in_license_metadata(tmp_path, cargo_metadata, source_text):
    package, _, _ = cargo_metadata
    package["repository"] = source_text
    with pytest.raises(ValueError, match="Absolute path or digest"):
        assets.write_rust_licenses(tmp_path, tmp_path / "payload")


def test_pe_file_version_reads_fixed_file_version_from_version_resource(tmp_path, monkeypatch):
    file = tmp_path / "onnxruntime.dll"
    fixed_info = (wintypes.DWORD * 13)(0xFEEF04BD, 0x10000, (1 << 16) | 31, (2 << 16) | 3)

    def query(buffer, subblock, value, length):
        assert subblock == "\\"
        ctypes.cast(value, ctypes.POINTER(wintypes.LPVOID))[0] = ctypes.addressof(fixed_info)
        ctypes.cast(length, ctypes.POINTER(wintypes.UINT))[0] = ctypes.sizeof(fixed_info)
        return True

    version_api = SimpleNamespace(
        GetFileVersionInfoSizeW=Mock(return_value=128),
        GetFileVersionInfoW=Mock(return_value=True),
        VerQueryValueW=Mock(side_effect=query),
    )
    monkeypatch.setattr(assets.ctypes, "WinDLL", lambda _: version_api, raising=False)
    assert assets._pe_file_version(file) == (1, 31, 2, 3)
    version_api.GetFileVersionInfoSizeW.assert_called_once_with(str(file.resolve()), None)
    fixed_info[0] = 0
    with pytest.raises(ValueError, match="Invalid fixed PE version"):
        assets._pe_file_version(file)


@pytest.fixture
def ort_wheel(tmp_path, monkeypatch):
    site = tmp_path / "apps/desktop-backend/.venv/Lib/site-packages"
    source = site / "onnxruntime"
    capi = source / "capi"
    capi.mkdir(parents=True)
    for name in assets.ORT_DLLS:
        (capi / name).write_bytes(name.encode("ascii"))
    (capi / "unused.dll").write_bytes(b"extra")
    (source / "LICENSE").write_bytes(b"MIT license\r\n")
    (source / "ThirdPartyNotices.txt").write_bytes(
        b"Third-party library\r\nCommit: " + b"a" * 40 + b"\r\nMIT terms\r\nCopyright fixture\r\n"
    )
    metadata = site / "onnxruntime-1.31.1.dist-info/METADATA"
    metadata.parent.mkdir()
    metadata.write_text("Name: onnxruntime\nVersion: 1.31.1\n", "utf-8")

    def file_version(path):
        assert path == capi / "onnxruntime.dll"
        return (1, 31, 1, 0)

    monkeypatch.setattr(assets, "_pe_file_version", file_version)
    return source, metadata


def test_copies_ort_wheel_files_and_keeps_notice_terms(tmp_path, ort_wheel):
    source, _ = ort_wheel
    backend = tmp_path / "payload/backend"
    assert assets.copy_ort_runtime(tmp_path, backend) == (1, 31, 1, 0)
    assert {path.name for path in backend.iterdir()} == {
        "onnxruntime.dll",
        "onnxruntime_providers_shared.dll",
        "ONNXRUNTIME-LICENSE",
        "ONNXRUNTIME-ThirdPartyNotices.txt",
    }
    for name in assets.ORT_DLLS:
        assert (backend / name).read_bytes() == (source / "capi" / name).read_bytes()
    assert (backend / "ONNXRUNTIME-LICENSE").read_bytes() == b"MIT license\r\n"
    assert (backend / "ONNXRUNTIME-ThirdPartyNotices.txt").read_bytes() == (
        b"Third-party library\r\nMIT terms\r\nCopyright fixture\r\n"
    )


def test_copies_flat_ort_override_without_wheel_metadata(tmp_path, ort_wheel, monkeypatch):
    source, metadata = ort_wheel
    metadata.unlink()
    for name in assets.ORT_DLLS:
        (source / "capi" / name).rename(source / name)
    (source / "capi/unused.dll").unlink()
    (source / "capi").rmdir()
    monkeypatch.setattr(assets, "_pe_file_version", lambda _: (1, 31, 3, 0))
    backend = tmp_path / "backend"
    assert assets.copy_ort_runtime(tmp_path, backend, ort_dir=source) == (1, 31, 3, 0)
    assert (backend / "onnxruntime_providers_shared.dll").is_file()


def test_rejects_non_131_pe_version(tmp_path, ort_wheel, monkeypatch):
    monkeypatch.setattr(assets, "_pe_file_version", lambda _: (1, 30, 1, 0))
    backend = tmp_path / "backend"
    with pytest.raises(ValueError, match=r"PE file version 1\.31\.x"):
        assets.copy_ort_runtime(tmp_path, backend)
    assert not backend.exists()


def test_rejects_wrong_wheel_metadata_version(tmp_path, ort_wheel):
    _, metadata = ort_wheel
    metadata.write_text("Name: onnxruntime\nVersion: 1.310.1\n", "utf-8")
    with pytest.raises(ValueError, match=r"METADATA must declare Version 1\.31\.x"):
        assets.copy_ort_runtime(tmp_path, tmp_path / "backend")


def test_missing_provider_fails_before_copying(tmp_path, ort_wheel):
    source, _ = ort_wheel
    (source / "capi/onnxruntime_providers_shared.dll").unlink()
    backend = tmp_path / "backend"
    with pytest.raises(ValueError, match="Missing ORT asset: onnxruntime_providers_shared.dll"):
        assets.copy_ort_runtime(tmp_path, backend)
    assert not backend.exists()


def write_crt(version_dir, *, arch="x64", omit=None):
    directory = version_dir / arch / "Microsoft.VC143.CRT"
    directory.mkdir(parents=True)
    for name in assets.VC_CRT_DLLS:
        if name != omit:
            (directory / name).write_bytes(version_dir.name.encode("ascii"))
    return directory


def test_copies_four_crt_dlls_and_notice_from_explicit_selection(tmp_path, monkeypatch):
    explicit = write_crt(tmp_path / "14.42.1")
    environment = write_crt(tmp_path / "14.44.1")
    monkeypatch.setenv("VCToolsRedistDir", str(environment))
    (explicit / "extra.dll").write_bytes(b"not in the allowlist")
    notice = tmp_path / "runtime/native/win-x64/VC-REDIST.txt"
    notice.parent.mkdir(parents=True)
    notice.write_bytes(b"VS2022 Redist notice\r\n")
    backend = tmp_path / "payload/backend"
    assert assets.copy_vc_runtime(tmp_path, backend, vc_redist=explicit) == explicit
    assert {path.name for path in backend.iterdir()} == {*assets.VC_CRT_DLLS, notice.name}
    assert all((backend / name).read_bytes() == b"14.42.1" for name in assets.VC_CRT_DLLS)
    assert (backend / notice.name).read_bytes() == notice.read_bytes()


def test_uses_vctoolsredistdir_without_calling_vswhere(tmp_path, monkeypatch):
    version_dir = tmp_path / "14.44.1"
    directory = write_crt(version_dir)
    monkeypatch.setenv("VCToolsRedistDir", str(version_dir))
    monkeypatch.setattr(assets.shutil, "which", lambda _: pytest.fail("vswhere discovery ran"))
    assert assets.find_vc_redist() == directory


def test_finds_latest_complete_x64_crt_from_vswhere(tmp_path, monkeypatch):
    monkeypatch.setenv("VCToolsRedistDir", str(tmp_path / "missing"))
    monkeypatch.setattr(assets.shutil, "which", lambda name: None)
    monkeypatch.setenv("ProgramFiles(x86)", str(tmp_path))
    vswhere = tmp_path / "Microsoft Visual Studio/Installer/vswhere.exe"
    vswhere.parent.mkdir(parents=True)
    vswhere.touch()
    install = tmp_path / "VS 2022"
    redist = install / "VC/Redist/MSVC"
    write_crt(redist / "14.9.0")
    expected = write_crt(redist / "14.10.0")
    write_crt(redist / "14.11.0", omit="msvcp140_1.dll")

    def run(command, **kwargs):
        assert command[0] == str(vswhere)
        assert command[command.index("-version") + 1] == "[17.0,18.0)"
        assert command[command.index("-property") + 1] == "installationPath"
        return SimpleNamespace(stdout=f"{tmp_path / 'Incomplete VS'}\n{install}\n")

    monkeypatch.setattr(assets.subprocess, "run", run)
    assert assets.find_vc_redist() == expected


@pytest.mark.parametrize(
    ("arch", "omit"),
    [("x86", None), ("x64", "msvcp140_1.dll")],
)
def test_invalid_explicit_crt_directory_fails_without_fallback(tmp_path, monkeypatch, arch, omit):
    explicit = write_crt(tmp_path / "14.44.1", arch=arch, omit=omit)
    valid_crt = write_crt(tmp_path / "14.44.2")
    monkeypatch.setenv("VCToolsRedistDir", str(valid_crt))
    with pytest.raises(ValueError, match="--vc-redist must select a complete x64"):
        assets.find_vc_redist(explicit)
