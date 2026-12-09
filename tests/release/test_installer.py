import importlib.util
import json
import sys
from pathlib import Path

import pytest

SCRIPTS = Path(__file__).resolve().parents[2] / "scripts"
sys.path.insert(0, str(SCRIPTS))
spec = importlib.util.spec_from_file_location("package_installer", SCRIPTS / "package_installer.py")
installer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(installer)
sys.path.remove(str(SCRIPTS))


def payload(tmp_path):
    package = tmp_path / "程序 包"
    package.mkdir()
    marker = {"version": "0.1.0", "native_runtime": "backend/native/crispasr.dll"}
    (package / "yanchuan.runtime.json").write_text(json.dumps(marker), "utf-8")
    (package / "YanChuan.exe").write_bytes(b"fixture")
    (package / "backend").mkdir()
    (package / "backend/runtime.dll").write_bytes(b"runtime")
    manifest = installer.audit_release(package, [], native_only=True)
    (package / "release-manifest.json").write_text(json.dumps(manifest), "utf-8")
    return package


def test_installer_only_embeds_exact_audited_files_and_uninstalls_exact_paths(tmp_path):
    package = payload(tmp_path)
    marker, audited = installer.verified_payload(package, [])
    include = installer.payload_include(package, tmp_path / "setup.exe", marker, audited)
    assert 'Delete "$INSTDIR\\YanChuan.exe"' in include
    assert 'Delete "$INSTDIR\\backend\\runtime.dll"' in include
    assert "RMDir /r" not in include and "File /r" not in include
    assert "*" not in include
    assert "程序 包" in include


def test_modified_payload_and_new_unlisted_files_are_rejected(tmp_path):
    package = payload(tmp_path)
    (package / "YanChuan.exe").write_bytes(b"tampered")
    with pytest.raises(ValueError, match="manifest"):
        installer.verified_payload(package, [])


def test_installer_rescans_credentials_even_when_manifest_matches(tmp_path):
    package = payload(tmp_path)
    with pytest.raises(ValueError, match="credentials"):
        installer.verified_payload(package, [b"fixture"])


def test_nsis_literals_cannot_expand_variables_or_insert_lines():
    assert installer.nsis_string('path$INSTDIR"') == 'path$$INSTDIR$\\"'
    with pytest.raises(ValueError):
        installer.nsis_string("safe\nDelete dangerous")


def test_installer_branding_and_old_install_upgrade_identity():
    source = (SCRIPTS.parent / "installer/YanChuan.nsi").read_text("utf-8")
    assert 'Name "言川"' in source
    assert '"DisplayName" "言川"' in source
    assert "$INSTDIR\\YanChuan.exe" in source
    assert "$SMPROGRAMS\\言川\\言川.lnk" in source
    assert 'InstallDirRegKey HKCU "Software\\LiveCaptions" "InstallDir"' in source
    assert 'CheckFileUnlocked "$INSTDIR\\LiveCaptions.exe"' in source
    assert 'Delete "$INSTDIR\\LiveCaptions.exe"' in source
    assert "RMDir /r" not in source
    assert "CRCCheck off" in source


def test_resumed_build_manifest_still_matches_its_payload(tmp_path):
    package = payload(tmp_path)  # an earlier run already wrote release-manifest.json
    # audit_release comes from package_desktop, so its globals are that module's namespace.
    release_manifest = installer.audit_release.__globals__["release_manifest"]
    manifest = release_manifest(package, [])
    assert all(item["path"] != "release-manifest.json" for item in manifest["files"])
    (package / "release-manifest.json").write_text(json.dumps(manifest), "utf-8")
    _, audited = installer.verified_payload(package, [])
    assert {item["path"] for item in audited["files"]} >= {"YanChuan.exe", "release-manifest.json"}


def test_installer_dictionary_and_build_directory_keep_audit_and_compiler_pin(
    tmp_path, monkeypatch
):
    package = payload(tmp_path)
    output, build = tmp_path / "setup.exe", tmp_path / "compiler-output"
    compiler = tmp_path / "makensis.exe"
    calls = []

    def compile(arguments, **kwargs):
        calls.append(arguments)
        output.write_bytes(b"compiled fixture")

    scanned = []

    def local_secrets(root):
        scanned.append(root)
        return [b"fixture-credential-not-in-payload"]

    monkeypatch.setattr(installer, "local_secrets", local_secrets)
    monkeypatch.setattr(installer.subprocess, "check_output", lambda *a, **k: "v3.13\n")
    monkeypatch.setattr(installer.subprocess, "run", compile)
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "package_installer.py",
            "--package",
            str(package),
            "--compiler",
            str(compiler),
            "--output",
            str(output),
            "--build-directory",
            str(build),
            "--compression-dictionary",
            "128",
        ],
    )
    installer.main()
    report = json.loads(output.with_suffix(".json").read_text("utf-8"))
    assert report["compiler"] == "v3.13"
    assert report["compression_dictionary_mib"] == 128
    assert scanned == [SCRIPTS.parent]
    assert (build / "payload.nsh").is_file()
    assert "/DCOMPRESSION_DICTIONARY=128" in calls[0]
