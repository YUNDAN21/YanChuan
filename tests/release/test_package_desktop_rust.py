import hashlib
import importlib
import json
from pathlib import Path
from types import SimpleNamespace
from zipfile import ZipFile

import pytest
from test_ready_to_run import pe_image

ROOT = Path(__file__).resolve().parents[2]


@pytest.fixture
def release(tmp_path, monkeypatch):
    monkeypatch.syspath_prepend(str(ROOT / "scripts"))
    packager = importlib.import_module("package_desktop_rust")
    assets = importlib.import_module("rust_release_assets")
    existing = importlib.import_module("package_desktop")
    publication = importlib.import_module("check_publication")
    monkeypatch.setenv("ProgramFiles(x86)", str(tmp_path / "programs"))

    def unexpected(*_args, **_kwargs):
        pytest.fail("Unexpected access to local secrets or file hashing")

    monkeypatch.setattr(existing, "local_secrets", unexpected)
    monkeypatch.setattr(publication, "local_secrets", unexpected)

    root, output, build = (tmp_path / name for name in ("repository", "payload", "build"))
    project = root / packager.PROJECT
    project.parent.mkdir(parents=True)
    project.write_text(
        "<Project><PropertyGroup><Version>1.2.3</Version></PropertyGroup>"
        '<ItemGroup><YanChuanReadyToRun Include="YanChuan.dll" />'
        '<PublishReadyToRunExclude Include="Markdig.dll" /></ItemGroup></Project>',
        "utf-8",
    )
    (root / "LICENSE").write_text("project license fixture", encoding="utf-8")
    (root / "rust").mkdir()
    native = root / "runtime/native/win-x64"
    native.mkdir(parents=True)
    for name in existing.NATIVE_FILES:
        (native / name).write_bytes(b"native fixture")
    (native / "not-for-release.dll").write_bytes(b"unused")
    (native / "runtime-manifest.json").write_text(
        json.dumps({"files": [{"name": name} for name in sorted(existing.NATIVE_FILES)]}),
        "utf-8",
    )
    ort = tmp_path / "ort"
    ort.mkdir()
    for name in (*assets.ORT_DLLS, "LICENSE", "ThirdPartyNotices.txt"):
        (ort / name).write_bytes(b"ORT fixture")
    crt = tmp_path / "x64" / assets.VC_CRT_DIR
    crt.mkdir(parents=True)
    for name in assets.VC_CRT_DLLS:
        (crt / name).write_bytes(b"CRT fixture")
    monkeypatch.setattr(assets, "_pe_file_version", lambda _: (1, 31, 1, 0))

    calls = []
    publish_files = {
        "YanChuan.exe": b"MZ frontend fixture",
        "Assets/AppIcon.ico": b"icon fixture",
        "YanChuan.pdb": b"debug symbols",
        "createdump.exe": b"crash dump tool",
    }

    def check_output(command, **kwargs):
        assert Path(command[0]).name == "vswhere.exe"
        assert command[-2:] == ["-find", "MSBuild/**/Bin/MSBuild.exe"]
        assert kwargs == {"text": True}
        return "MSBuild.exe\n"

    def run(command, **kwargs):
        calls.append((command, kwargs))
        assert kwargs["check"]
        if command[0] == "MSBuild.exe":
            publish = Path(
                next(arg.split("=", 1)[1] for arg in command if arg.startswith("/p:PublishDir="))
            )
            for relative, content in publish_files.items():
                file = publish / relative
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_bytes(content)
            pe_image(publish / "YanChuan.dll", ready_to_run=True)
            pe_image(publish / "Markdig.dll", ready_to_run=False)
        elif command[:2] == ["cargo", "build"]:
            target = Path(command[command.index("--target-dir") + 1])
            exe = target / assets.WINDOWS_TARGET / "release/yanchuan-backend.exe"
            exe.parent.mkdir(parents=True)
            exe.write_bytes(b"MZ backend fixture")
        else:
            assert command[:2] == ["cargo", "metadata"]
            metadata = {
                "packages": [{"id": "backend", "name": "lc-backend"}],
                "workspace_members": ["backend"],
                "resolve": {"nodes": [{"id": "backend", "deps": []}]},
            }
            return SimpleNamespace(stdout=json.dumps(metadata))

    monkeypatch.setattr(packager.subprocess, "check_output", check_output)
    monkeypatch.setattr(packager.subprocess, "run", run)
    args = [
        "--root",
        str(root),
        "--output",
        str(output),
        "--build-directory",
        str(build),
        "--ort-dir",
        str(ort),
        "--vc-redist",
        str(crt),
        "--cargo-home",
        str(tmp_path / "cargo-home"),
    ]
    return SimpleNamespace(
        packager=packager,
        root=root,
        output=output,
        build=build,
        args=args,
        calls=calls,
        publish_files=publish_files,
        unexpected=unexpected,
    )


def test_builds_installable_rust_payload_with_path_and_size_only(release, monkeypatch):
    for name in {"file_digest", "new", *hashlib.algorithms_guaranteed}:
        monkeypatch.setattr(hashlib, name, release.unexpected)
    release.packager.main([*release.args, "--no-archive"])

    output = release.output
    assert (output / "LICENSE.txt").read_text("utf-8") == "project license fixture"
    assert json.loads((output / release.packager.MARKER).read_text("utf-8")) == {
        "format": 1,
        "version": "1.2.3",
        "backend": "backend/yanchuan-backend.exe",
        "architecture": "win-x64",
        "native_runtime": "backend/native/crispasr.dll",
    }
    installer = importlib.import_module("package_installer_rust")
    marker, _ = installer.verified_rust_payload(output)
    assert marker["version"] == "1.2.3"
    report = json.loads((output / release.packager.MANIFEST).read_text("utf-8"))
    assert report["credential_scan_passed"]
    files = {item["path"]: item["bytes"] for item in report["files"]}
    assert report["bytes"] == sum(files.values())
    assert all(item.keys() == {"path", "bytes"} for item in report["files"])
    assert files == {
        path.relative_to(output).as_posix(): path.stat().st_size
        for path in output.rglob("*")
        if path.is_file() and path.name != release.packager.MANIFEST
    }
    assert {
        "backend/yanchuan-backend.exe",
        "backend/onnxruntime.dll",
        "backend/onnxruntime_providers_shared.dll",
        "backend/msvcp140_1.dll",
        "backend/native/crispasr.dll",
        "backend/native/runtime-manifest.json",
        "THIRD-PARTY-RUST.json",
        "THIRD-PARTY-RUST-NOTICES.txt",
        "LICENSE.txt",
        "使用说明.txt",
        "YanChuan.dll",
    } <= files.keys()
    assert not {"YanChuan.pdb", "createdump.exe", "THIRD-PARTY.json"} & files.keys()
    assert not (output / "backend/native/not-for-release.dll").exists()
    assert not output.with_suffix(".zip").exists()

    (msbuild, publish_kwargs), (cargo, build_kwargs), (metadata, metadata_kwargs) = release.calls
    assert {
        "/restore",
        "/t:Publish",
        "/p:Configuration=Release",
        "/p:Platform=x64",
        "/p:SelfContained=true",
        "/p:YanChuanPublish=true",
    } <= set(msbuild)
    assert publish_kwargs["cwd"] == release.root
    assert cargo[:9] == [
        "cargo",
        "build",
        "--release",
        "--offline",
        "--locked",
        "-p",
        "lc-backend",
        "--bin",
        "yanchuan-backend",
    ]
    assert cargo[9:] == [
        "--target",
        "x86_64-pc-windows-msvc",
        "--target-dir",
        str(release.build / "target"),
    ]
    assert build_kwargs["cwd"] == metadata_kwargs["cwd"] == release.root / "rust"
    assert build_kwargs["env"]["CARGO_HOME"] == metadata_kwargs["env"]["CARGO_HOME"]
    assert {"--offline", "--locked"} <= set(metadata)


def test_resume_reuses_audited_payload_and_can_complete_archive(release):
    packager, args, output = release.packager, release.args, release.output
    packager.main([*args, "--no-archive"])
    manifest = output / packager.MANIFEST
    before = manifest.read_bytes(), manifest.stat().st_mtime_ns

    for _ in range(2):
        packager.main([*args, "--resume", "--no-archive"])
        assert (manifest.read_bytes(), manifest.stat().st_mtime_ns) == before
        assert len(release.calls) == 3

    packager.main([*args, "--resume"])
    with ZipFile(output.with_suffix(".zip")) as archive:
        assert set(archive.namelist()) == {
            f"{output.name}/{path.relative_to(output).as_posix()}"
            for path in output.rglob("*")
            if path.is_file()
        }
    assert len(release.calls) == 3


def test_uses_prebuilt_backend_and_restored_frontend(release, tmp_path):
    exe = tmp_path / "prebuilt.exe"
    exe.write_bytes(b"MZ prebuilt release")
    release.packager.main([*release.args, "--no-archive", "--no-restore", "--rust-exe", str(exe)])
    assert (release.output / release.packager.RUST_BACKEND).read_bytes() == exe.read_bytes()
    (msbuild, _), (metadata, _) = release.calls
    assert "/restore" not in msbuild
    assert metadata[:2] == ["cargo", "metadata"]


@pytest.mark.parametrize(
    "relative",
    [
        "Python312.DLL",
        "nested/foo.pyd",
        "backend/python/",
        "nested/module.py",
        "YanChuan.pdb",
        "model.gguf",
        "backend/unknown.onnx",
        "models/",
        "backend/meeting-settings.json",
        "credentials.toml",
        "THIRD-PARTY.json",
        "Third-Party.JSON",
    ],
)
def test_resume_rejects_forbidden_payload_before_reading_it(release, relative, monkeypatch):
    packager, args = release.packager, release.args
    packager.main([*args, "--no-archive"])
    blocked = release.output / relative
    if relative.endswith("/"):
        blocked.mkdir()
    else:
        blocked.parent.mkdir(parents=True, exist_ok=True)
        blocked.write_bytes(b"excluded fixture")
    monkeypatch.setattr(packager, "release_manifest", release.unexpected)
    with pytest.raises(ValueError, match=blocked.name):
        packager.main([*args, "--resume", "--no-archive"])


def test_rejects_legacy_dependency_list_from_publish_before_copying(release, monkeypatch):
    release.publish_files["THIRD-PARTY.json"] = b"legacy fixture"
    monkeypatch.setattr(release.packager, "copy_tree", release.unexpected)
    with pytest.raises(ValueError, match="legacy Python dependency list"):
        release.packager.main([*release.args, "--no-archive"])
    assert not release.output.exists()


def test_credential_across_four_mib_is_redacted_and_blocks_publish(release, capsys):
    secret = b"sk-" + b"fixture" * 5
    release.publish_files["Assets/fixture.txt"] = b" " * (4 * 1024**2 - 5) + secret + b"\n"
    with pytest.raises(ValueError, match=r"Assets/fixture.txt \(possible_api_token\)") as caught:
        release.packager.main([*release.args, "--no-archive"])
    assert secret.decode() not in str(caught.value) + capsys.readouterr().out
    assert not release.output.exists()


def test_changed_payload_size_cannot_be_reblessed_by_resume(release):
    packager, args, output = release.packager, release.args, release.output
    packager.main([*args, "--no-archive"])
    manifest = (output / packager.MANIFEST).read_bytes()
    (output / "Assets/AppIcon.ico").write_bytes(b"different length")
    with pytest.raises(ValueError, match="Payload differs from its release manifest"):
        packager.main([*args, "--resume", "--no-archive"])
    assert (output / packager.MANIFEST).read_bytes() == manifest
