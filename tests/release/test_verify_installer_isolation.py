"""Installer verification must leave user data alone, including after a partial install."""

import json
import sys
from pathlib import Path

import pytest


@pytest.mark.skipif(sys.platform != "win32", reason="Windows installer")
@pytest.mark.parametrize("ours", [True, False])
def test_failed_verification_only_cleans_up_its_own_install(tmp_path, monkeypatch, ours):
    from scripts import verify_installer as verify

    output = tmp_path / "data/verification/run"
    installation = output / "安装 测试"
    installer = tmp_path / "setup.exe"
    uninstaller = installation / "Uninstall.exe"
    user = tmp_path / "user"
    marker = user / "LiveCaptions/data/installer-test.json"
    marker.parent.mkdir(parents=True)
    marker.write_text("existing", "utf-8")
    calls = []

    def registry(key, name):
        if not calls:
            return None
        return str(installation if ours else tmp_path / "another-installation")

    def simulate(executable, *args, env):
        assert Path(env["LOCALAPPDATA"]) == output / "isolated-localappdata"
        calls.append(executable)
        if executable == installer:
            installation.mkdir()
            uninstaller.write_bytes(b"fixture")
            raise RuntimeError("partially installed")
        assert executable == uninstaller

    monkeypatch.setattr(verify, "__file__", str(tmp_path / "scripts/verify_installer.py"))
    monkeypatch.setenv("LOCALAPPDATA", str(user))
    monkeypatch.setattr(verify, "registry_value", registry)
    monkeypatch.setattr(verify, "shell_folder", lambda name: tmp_path / "shell" / name)
    monkeypatch.setattr(verify, "run", simulate)
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "verify",
            "--installer",
            str(installer),
            "--package",
            str(tmp_path),
            "--output",
            str(output),
        ],
    )
    with pytest.raises(RuntimeError, match="partially installed"):
        verify.main()
    assert calls == ([installer, uninstaller] if ours else [installer])
    assert marker.read_text("utf-8") == "existing"
    assert not json.loads((output / "report.json").read_text("utf-8"))["success"]
