import importlib
import json
import re
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]


@pytest.fixture
def installer(monkeypatch):
    monkeypatch.syspath_prepend(str(ROOT / "scripts"))
    return importlib.import_module("package_installer_rust")


def write_manifest(package):
    files = [
        {"path": path.relative_to(package).as_posix(), "bytes": path.stat().st_size}
        for path in sorted(package.rglob("*"))
        if path.is_file() and path.name != "release-manifest.json"
    ]
    (package / "release-manifest.json").write_text(json.dumps({"files": files}), "utf-8")


@pytest.fixture
def package(tmp_path):
    package = tmp_path / "言川 $PAYLOAD"
    for relative, data in {
        "YanChuan.exe": b"frontend fixture",
        "backend/yanchuan-backend.exe": b"backend fixture",
        "backend/native/crispasr.dll": b"native fixture",
        "Assets/AppIcon.ico": b"icon fixture",
        "Assets/file$NAME.txt": b"asset fixture",
    }.items():
        path = package / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    (package / "yanchuan.runtime.json").write_text(
        json.dumps(
            {
                "format": 1,
                "version": "0.1.0",
                "backend": "backend/yanchuan-backend.exe",
                "architecture": "win-x64",
                "native_runtime": "backend/native/crispasr.dll",
            }
        ),
        "utf-8",
    )
    write_manifest(package)
    return package


@pytest.mark.parametrize("use_defaults", [False, True])
def test_makensis_arguments_paths_and_report(
    installer, package, tmp_path, monkeypatch, use_defaults
):
    root = tmp_path / "repo"
    compiler = tmp_path / "NSIS 3.13" / "makensis.exe"
    monkeypatch.setattr(installer, "__file__", str(root / "scripts/package_installer_rust.py"))
    arguments = ["--package", str(package), "--compiler", str(compiler)]
    if use_defaults:
        output = root / "dist/YanChuan-0.1.0-rust-Setup-x64.exe"
        build = root / "work/installer-build" / output.stem
        dictionary = 128
    else:
        output = tmp_path / "输出" / "Setup $OUTPUT.exe"
        build = tmp_path / "构建 $BUILD"
        dictionary = 64
        arguments += [
            "--output",
            str(output),
            "--build-directory",
            str(build),
            "--compression-dictionary",
            str(dictionary),
        ]

    def read_local_settings(_root):
        pytest.fail("Rust installer must not load local settings")

    def version(command, *, text):
        assert command == [str(compiler), "/VERSION"] and text is True
        return "v3.13\n"

    def compile(command, *, check, stdout, stderr, cwd):
        assert command == [
            str(compiler),
            "/INPUTCHARSET",
            "UTF8",
            "/V3",
            f"/DCOMPRESSION_DICTIONARY={dictionary}",
            f"/DPAYLOAD_INCLUDE={build / 'payload.nsh'}",
            str(root / "installer/YanChuan-rust.nsi"),
        ]
        assert check and stderr == subprocess.STDOUT and cwd == root
        stdout.write("mock compile log")
        output.write_bytes(b"compiled fixture")

    for module in ("package_desktop", "package_installer", "check_publication"):
        monkeypatch.setattr(importlib.import_module(module), "local_secrets", read_local_settings)
    monkeypatch.setattr(installer.subprocess, "check_output", version)
    monkeypatch.setattr(installer.subprocess, "run", compile)
    installer.main(arguments)

    include = (build / "payload.nsh").read_text("utf-8-sig")
    assert "言川 $$PAYLOAD" in include
    if not use_defaults:
        assert "Setup $$OUTPUT.exe" in include
    assert 'File "' in include and 'file$$NAME.txt"' in include
    assert r'Delete "$INSTDIR\Assets\file$$NAME.txt"' in include
    assert r'Delete "$INSTDIR\backend\yanchuan-backend.exe"' in include
    assert "RMDir /r" not in include and "File /r" not in include
    assert "*" not in include
    assert (build / "compile.log").read_text("utf-8") == "mock compile log"
    report = json.loads(output.with_suffix(".json").read_text("utf-8"))
    assert report["compiler"] == "v3.13"
    assert report["compression_dictionary_mib"] == dictionary
    assert report["credentials_scan_passed"] is True
    assert report["payload_files"] == 7
    assert report["bytes"] == len(b"compiled fixture")


def test_rejects_wrong_nsis_without_creating_output(installer, package, tmp_path, monkeypatch):
    def compile(*args, **kwargs):
        pytest.fail("Unsupported NSIS compiler reached the compile step")

    monkeypatch.setattr(installer.subprocess, "check_output", lambda *args, **kwargs: "v3.12\n")
    monkeypatch.setattr(installer.subprocess, "run", compile)
    build = tmp_path / "build"
    output = tmp_path / "output/Setup.exe"
    with pytest.raises(ValueError, match="NSIS 3.13"):
        installer.main(
            [
                "--package",
                str(package),
                "--compiler",
                str(tmp_path / "makensis.exe"),
                "--output",
                str(output),
                "--build-directory",
                str(build),
            ]
        )
    assert not build.exists() and not output.parent.exists()


@pytest.mark.parametrize(
    "relative",
    [
        "backend/PYTHON312.DLL",
        "Assets/addon.PyD",
        "Assets/nested/script.Py",
        "Assets/nested/bytecode.PyC",
        "Assets/__PyCaChE__",
        "Assets/pythonw.exe",
        "BackEnd/Python",
        "backend/python/Lib/example.py",
    ],
)
def test_rejects_python_paths_including_empty_runtime_directory(installer, package, relative):
    path = package / relative
    if path.suffix:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"fixture")
    else:
        path.mkdir()
    write_manifest(package)
    with pytest.raises(ValueError, match="Python runtime"):
        installer.verified_rust_payload(package)


def test_rejects_legacy_dependency_list_at_payload_root(installer, package):
    (package / "THIRD-PARTY.json").write_text("[]", "utf-8")
    with pytest.raises(ValueError, match="legacy Python dependency list"):
        installer.validate_payload_paths(package)


@pytest.mark.parametrize("relative", ["backend/Data", "Assets/nested/MODELS"])
def test_rejects_nested_local_directories(installer, package, relative):
    (package / relative).mkdir(parents=True)
    with pytest.raises(ValueError, match="excluded asset"):
        installer.validate_payload_paths(package)


@pytest.mark.parametrize(
    "relative",
    [
        "weights.GGUF",
        "Assets/nested/weights.ONNX",
        "backend/native/weights.gguf",
        "backend/onnxruntime.onnx",
        "backend/silero.ort",
        "Assets/weights.tflite",
    ],
)
def test_rejects_model_files(installer, package, relative):
    path = package / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.touch()
    with pytest.raises(ValueError, match="excluded asset"):
        installer.validate_payload_paths(package)


def test_allows_runtime_dlls_and_rejects_an_unlisted_native_dll(installer, package):
    assets = importlib.import_module("rust_release_assets")
    for name in (*assets.ORT_DLLS, *assets.VC_CRT_DLLS):
        (package / "backend" / name).write_bytes(b"runtime fixture")
    (package / "backend/native/ggml-vulkan.dll").write_bytes(b"native fixture")
    write_manifest(package)
    installer.verified_rust_payload(package)

    (package / "backend/native/unlisted.dll").write_bytes(b"unexpected fixture")
    write_manifest(package)
    with pytest.raises(ValueError, match="native runtime allowlist"):
        installer.verified_rust_payload(package)


def test_aborts_before_shared_audit_when_walk_fails(installer, package, monkeypatch):
    def walk(self, *, on_error):
        assert self == package
        yield self, ["Assets"], []
        on_error(PermissionError("unreadable fixture"))

    def verify(*args, **kwargs):
        pytest.fail("A failed traversal must abort before reading payload contents")

    monkeypatch.setattr(Path, "walk", walk)
    monkeypatch.setattr(installer, "verified_payload", verify)
    with pytest.raises(PermissionError, match="unreadable fixture"):
        installer.verified_rust_payload(package)


@pytest.mark.parametrize("name", ["meeting-settings.json", "settings.local.json", "secrets.json"])
def test_rejects_settings_before_shared_audit_reads_contents(installer, package, monkeypatch, name):
    (package / "Assets" / name).write_bytes(b"fixture")

    def verify(*args, **kwargs):
        pytest.fail("The shared audit must not open local settings")

    monkeypatch.setattr(installer, "verified_payload", verify)
    with pytest.raises(ValueError, match="excluded asset"):
        installer.verified_rust_payload(package)


@pytest.mark.parametrize("change", ["marker", "missing", "manifest"])
def test_checks_rust_marker_binary_and_manifest(installer, package, change):
    backend = package / "backend/yanchuan-backend.exe"
    if change == "marker":
        marker = package / "yanchuan.runtime.json"
        values = json.loads(marker.read_text("utf-8"))
        values["backend"] = "backend/python/python.exe"
        marker.write_text(json.dumps(values), "utf-8")
        write_manifest(package)
        expected = "marker must point"
    elif change == "missing":
        backend.unlink()
        write_manifest(package)
        expected = "missing backend/yanchuan-backend.exe"
    else:
        backend.write_bytes(b"changed after packaging")
        expected = "manifest"
    with pytest.raises(ValueError, match=expected):
        installer.verified_rust_payload(package)


def test_rejects_credential_in_binary_without_printing_it(installer, package):
    secret = b"sk-" + b"a" * 24
    boundary = 4 * 1024 * 1024
    binary = package / "backend/yanchuan-backend.exe"
    binary.write_bytes(b"MZ" + b"\xff" * (boundary - 3) + secret + b"\x00")
    write_manifest(package)
    with pytest.raises(ValueError, match="yanchuan-backend.exe.*possible_api_token") as raised:
        installer.verified_rust_payload(package)
    assert secret.decode("ascii") not in str(raised.value)


def test_compiler_source_path_is_allowed_in_pe_but_rejected_in_text(installer, package):
    source_path = b"D:" + rb"\project\fixture\main.rs"
    (package / "backend/yanchuan-backend.exe").write_bytes(b"MZ\x00" + source_path + b"\x00")
    write_manifest(package)
    installer.verified_rust_payload(package)

    (package / "Assets/notes.txt").write_bytes(source_path)
    write_manifest(package)
    with pytest.raises(ValueError, match="notes.txt.*personal_absolute_path"):
        installer.verified_rust_payload(package)


def test_installer_branding_and_occupancy_checks():
    original = (ROOT / "installer/YanChuan.nsi").read_text("utf-8")
    source = (ROOT / "installer/YanChuan-rust.nsi").read_text("utf-8")
    assert (
        source.replace("package_installer_rust.py", "package_installer.py", 1).split(
            'Section "言川（必选）"', 1
        )[0]
        == original.split('Section "言川（必选）"', 1)[0]
    )
    install = source.split('Section "言川（必选）"', 1)[1].split("SectionEnd", 1)[0]
    uninit = source.split("Function un.onInit", 1)[1].split("FunctionEnd", 1)[0]
    for path in (
        r"YanChuan.exe",
        r"backend\yanchuan-backend.exe",
        r"backend\onnxruntime.dll",
        r"backend\native\crispasr.dll",
    ):
        check = rf'!insertmacro CheckFileUnlocked "$INSTDIR\{path}"'
        assert check in install.split("!insertmacro InstallPayload", 1)[0]
        assert check in uninit
    assert r'!insertmacro CheckFileUnlocked "$INSTDIR\backend\python\python.exe"' in install
    assert r"backend\python\python.exe" not in uninit
    uninstall = source.split('Section "Uninstall"', 1)[1]
    assert uninstall == original.split('Section "Uninstall"', 1)[1]
    assert "RMDir /r" not in uninstall


def test_recursive_cleanup_is_fixed_and_guarded_by_legacy_evidence_and_extraction():
    source = (ROOT / "installer/YanChuan-rust.nsi").read_text("utf-8")
    install = source.split('Section "言川（必选）"', 1)[1].split("SectionEnd", 1)[0]
    preflight, extraction = install.split("InstallRustPayload:\n", 1)
    assert preflight.count("StrCpy $R0 1") == 1
    assert preflight.index(r'CheckFileUnlocked "$INSTDIR\backend\python\python.exe"') < (
        preflight.index("StrCpy $R0 0")
    )
    guards = [
        '${If} $INSTDIR == ""',
        r'''${IfNot} ${FileExists} "$INSTDIR\yanchuan.runtime.json"
  ${AndIfNot} ${FileExists} "$INSTDIR\livecaptions.runtime.json"''',
        r'''${IfNot} ${FileExists} "$INSTDIR\backend\python\python.exe"
  ${OrIfNot} ${FileExists} "$INSTDIR\backend\python\Lib\site-packages\livecaptions_backend\__main__.py"''',
        "${If} $1 <> 0x10\n  ${OrIf} $2 <> 0x10",
    ]
    for guard in guards:
        assert guard + "\n    Goto InstallRustPayload\n  ${EndIf}" in preflight
    assert r'GetFileAttributesW(w "$INSTDIR\backend") i.r1' in preflight
    assert r'GetFileAttributesW(w "$INSTDIR\backend\python") i.r2' in preflight
    assert "IntOp $1 $1 & 0x410" in preflight and "IntOp $2 $2 & 0x410" in preflight
    for protected in ("data", "models"):
        assert (
            rf"""GetFileAttributesW(w "$INSTDIR\backend\python\{protected}") i.r1 ?e'
  Pop $2
  ${{If}} $1 <> -1
  ${{OrIf}} $2 <> 2
    Goto InstallRustPayload
  ${{EndIf}}"""
            in preflight
        )
    assert preflight.rstrip().endswith("StrCpy $R0 1")
    assert re.findall(r"(?mi)^\s*RMDir\s+/r\b[^\n]+", source) == [
        r'    RMDir /r "$INSTDIR\backend\python"'
    ]
    assert extraction.startswith(r"""  ClearErrors
  !insertmacro InstallPayload
  ${If} ${Errors}
    SetErrorLevel 3
    Abort
  ${EndIf}
  ${If} $R0 == 1
    RMDir /r "$INSTDIR\backend\python"
    Delete "$INSTDIR\THIRD-PARTY.json"
  ${EndIf}""")


def test_upstream_native_dll_test_key_is_allowed_but_not_elsewhere(installer, package):
    pem = b"-----BEGIN " + b"PRIVATE KEY-----\nMIGHAgEAMBMG\n"
    (package / "backend/native/crispasr.dll").write_bytes(b"MZ\x00" + pem)
    write_manifest(package)
    installer.verified_rust_payload(package)

    (package / "backend/yanchuan-backend.exe").write_bytes(b"MZ\x00" + pem)
    write_manifest(package)
    with pytest.raises(ValueError, match="yanchuan-backend.exe.*private_key"):
        installer.verified_rust_payload(package)

    (package / "backend/yanchuan-backend.exe").write_bytes(b"backend fixture")
    (package / "backend/native/crispasr.dll").write_bytes(b"MZ\x00sk-" + b"a" * 24)
    write_manifest(package)
    with pytest.raises(ValueError, match="crispasr.dll.*possible_api_token"):
        installer.verified_rust_payload(package)
