"""Build and audit the Rust-backed Windows x64 portable release."""

import argparse
import json
import os
import subprocess
import zipfile
from datetime import UTC, datetime
from pathlib import Path
from tempfile import TemporaryDirectory

from check_publication import BLOCKED_SUFFIXES
from package_desktop import (
    BLOCKED_NAMES,
    MANIFEST,
    NATIVE_FILES,
    application_version,
    copy_file,
    copy_native_runtime,
    copy_tree,
    frontend_runtime_file,
    release_manifest,
    verify_ready_to_run,
)
from package_installer_rust import RUST_BACKEND, scan_payload_credentials
from rust_release_assets import (
    ORT_DLLS,
    VC_CRT_DLLS,
    WINDOWS_TARGET,
    copy_ort_runtime,
    copy_vc_runtime,
    write_rust_licenses,
)

PROJECT = "apps/desktop-winui/LiveCaptions.csproj"
MARKER = "yanchuan.runtime.json"
EXCLUDED_SUFFIXES = (BLOCKED_SUFFIXES - {".exe", ".dll"}) | {".ort", ".tflite"}


def publish_frontend(root, publish, build, *, no_restore):
    # The original packager keeps the MSBuild invocation in main; share its copy and R2R helpers.
    vswhere = (
        Path(os.environ["ProgramFiles(x86)"]) / "Microsoft Visual Studio/Installer/vswhere.exe"
    )
    msbuild = subprocess.check_output(
        [
            str(vswhere),
            "-latest",
            "-products",
            "*",
            "-requires",
            "Microsoft.Component.MSBuild",
            "-find",
            "MSBuild/**/Bin/MSBuild.exe",
        ],
        text=True,
    ).splitlines()
    if not msbuild:
        raise ValueError("Could not locate MSBuild for WinUI publishing")
    subprocess.run(
        [
            msbuild[0],
            str(root / PROJECT),
            *([] if no_restore else ["/restore"]),
            "/t:Publish",
            "/p:Configuration=Release",
            "/p:Platform=x64",
            "/p:SelfContained=true",
            "/p:YanChuanPublish=true",
            *(
                [
                    "/p:BaseIntermediateOutputPath=" + str(build / "obj") + os.sep,
                    "/p:BaseOutputPath=" + str(build / "bin") + os.sep,
                    "/p:DefaultItemExcludesInProjectFolder=obj/**%3Bbin/**",
                ]
                if build
                else []
            ),
            "/p:PublishDir=" + str(publish) + os.sep,
            "/verbosity:minimal",
            "/nologo",
        ],
        check=True,
        cwd=root,
    )


def build_backend(root, target, *, cargo_home):
    env = os.environ.copy()
    if cargo_home is not None:
        env["CARGO_HOME"] = str(cargo_home)
    subprocess.run(
        [
            "cargo",
            "build",
            "--release",
            "--offline",
            "--locked",
            "-p",
            "lc-backend",
            "--bin",
            "yanchuan-backend",
            "--target",
            WINDOWS_TARGET,
            "--target-dir",
            str(target),
        ],
        check=True,
        cwd=root / "rust",
        env=env,
    )
    return target / WINDOWS_TARGET / "release/yanchuan-backend.exe"


def validate_release_paths(output, *, frontend=False):
    """Check path names and links before opening or copying any payload file."""

    def inaccessible(error):
        raise error

    for directory, subdirectories, files in output.walk(on_error=inaccessible):
        for entry in (*subdirectories, *files):
            path = directory / entry
            relative = path.relative_to(output)
            parts = tuple(part.lower() for part in relative.parts)
            name, suffix = parts[-1], path.suffix.lower()
            label = relative.as_posix()
            if path.is_symlink() or path.is_junction():
                raise ValueError(f"Release contains a linked entry: {label}")
            if parts == ("third-party.json",):
                raise ValueError(f"Release contains the legacy Python dependency list: {label}")
            if (
                parts[:2] == ("backend", "python")
                or name == "__pycache__"
                or suffix in {".py", ".pyc", ".pyd", ".pyi", ".pyo", ".pyw"}
                or (name.startswith("python") and suffix in {".dll", ".exe", ".zip"})
            ):
                raise ValueError(f"Release contains a Python runtime file: {label}")
            if frontend:
                if parts[0] in {
                    "backend",
                    MARKER,
                    MANIFEST,
                    "third-party-rust.json",
                    "third-party-rust-notices.txt",
                    "license.txt",
                    "使用说明.txt",
                }:
                    raise ValueError(f"WinUI publish contains a reserved release path: {label}")
                if not frontend_runtime_file(relative) and path.is_file():
                    continue
            if (
                {"data", "models", ".git", ".venv", "work", "archive", "tests"} & set(parts)
                or name in BLOCKED_NAMES
                or name in {"config.json", "settings.json", "id_rsa", "id_ed25519"}
                or name.startswith((".env.", "secrets.", "credentials.", "appsettings."))
                or name.endswith(
                    ("-settings.json", ".local.json", ".local.toml", ".local.yaml", ".local.yml")
                )
                or suffix in EXCLUDED_SUFFIXES
            ):
                raise ValueError(f"Release contains an excluded asset: {label}")


def audited_release(output, project):
    validate_release_paths(output)
    report = release_manifest(output, ())
    files = {entry["path"] for entry in report["files"]}
    native = {f"backend/native/{name}" for name in (*NATIVE_FILES, "runtime-manifest.json")}
    if {name for name in files if name.lower().startswith("backend/native/")} - native:
        raise ValueError("Release contains files outside the native runtime allowlist")
    required = {
        *native,
        *(f"backend/{name}" for name in (*ORT_DLLS, *VC_CRT_DLLS)),
        "backend/ONNXRUNTIME-LICENSE",
        "backend/ONNXRUNTIME-ThirdPartyNotices.txt",
        "backend/VC-REDIST.txt",
        RUST_BACKEND,
        MARKER,
        "YanChuan.exe",
        "Assets/AppIcon.ico",
        "THIRD-PARTY-RUST.json",
        "THIRD-PARTY-RUST-NOTICES.txt",
        "LICENSE.txt",
        "使用说明.txt",
    }
    if missing := required - files:
        raise ValueError(f"Release is missing a required file: {min(missing)}")
    # Match against a memory map so unbounded patterns can span any 4 MiB read boundary.
    scan_files = list(report["files"])
    manifest = output / MANIFEST
    if manifest.is_file():
        scan_files.append({"path": MANIFEST, "bytes": manifest.stat().st_size})
    scan_payload_credentials(output, scan_files)
    verify_ready_to_run(output, project)
    if report["bytes"] > 1024**3:
        raise ValueError("Unpacked release exceeds 1 GiB")
    return report


def assemble_release(args, root, output, marker, build, scratch):
    publish = scratch / "publish"
    publish_frontend(root, publish, build, no_restore=args.no_restore)
    validate_release_paths(publish, frontend=True)
    copy_tree(publish, output, include=frontend_runtime_file)
    cargo_home = args.cargo_home.resolve() if args.cargo_home is not None else None
    exe = args.rust_exe or build_backend(
        root, (build or root / "rust") / "target", cargo_home=cargo_home
    )
    backend = output / "backend"
    copy_file(exe, output / RUST_BACKEND)
    copy_ort_runtime(root, backend, ort_dir=args.ort_dir)
    copy_vc_runtime(root, backend, vc_redist=args.vc_redist)
    copy_native_runtime(root, output)
    write_rust_licenses(root, output, cargo_home=cargo_home)
    copy_file(root / "LICENSE", output / "LICENSE.txt")
    (output / "使用说明.txt").write_text(
        f"言川（YanChuan）{marker['version']} Windows x64 便携版\n\n"
        "解压全部文件后，双击 YanChuan.exe。\n"
        "首次使用时，在「模型管理」中下载 Qwen3-ASR Q8 GGUF，或选择已有的兼容模型。\n"
        "便携包提供程序和运行库，模型单独准备，API 密钥和配置保存在本机。\n"
        "GPU 识别需要支持 Vulkan 的显卡驱动，可在「模型管理」中切换 CPU/GPU。\n"
        "总结、问答和翻译所需的服务可在「API 配置」中添加。\n"
        "配置和会议保存到 %LOCALAPPDATA%\\YanChuan\\data，已有安装沿用原 LiveCaptions 数据目录。\n",
        "utf-8",
    )
    (output / MARKER).write_text(json.dumps(marker, indent=2), "utf-8")


def write_manifest(output, report):
    (output / MANIFEST).write_text(json.dumps(report, ensure_ascii=False, indent=2), "utf-8")


def write_archive(output, archive_path, report):
    with TemporaryDirectory(prefix=".archive-", dir=output.parent) as scratch:
        temporary = Path(scratch) / archive_path.name
        with zipfile.ZipFile(
            temporary, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=5
        ) as zip_file:
            for relative in [*(entry["path"] for entry in report["files"]), MANIFEST]:
                zip_file.write(output / relative, Path(output.name) / relative)
        if temporary.stat().st_size > 512 * 1024**2:
            raise ValueError("Release ZIP exceeds 512 MiB")
        temporary.rename(archive_path)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--output", type=Path)
    parser.add_argument(
        "--build-directory", type=Path, help="Directory for MSBuild and Cargo outputs"
    )
    parser.add_argument("--no-restore", action="store_true", help="Use restored .NET dependencies")
    parser.add_argument(
        "--resume", action="store_true", help="Reaudit an existing unarchived Rust payload"
    )
    parser.add_argument(
        "--no-archive", action="store_true", help="Produce only the audited payload"
    )
    parser.add_argument("--rust-exe", type=Path, help="Use an existing release backend executable")
    parser.add_argument("--ort-dir", type=Path)
    parser.add_argument("--vc-redist", type=Path)
    parser.add_argument("--cargo-home", type=Path)
    args = parser.parse_args(argv)

    root = args.root.resolve()
    version = application_version(root)
    stamp = datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ")
    output = args.output or root / "dist" / f"YanChuan-{version}-rust-win-x64-{stamp}"
    if output.is_symlink() or output.is_junction():
        raise ValueError("Release output must not be a link")
    output = output.resolve()
    archive = output.with_name(output.name + ".zip")
    build = args.build_directory.resolve() if args.build_directory else None
    if build is not None and build.is_relative_to(output):
        raise ValueError("Build directory must be outside the payload")
    if archive.exists() or (output.exists() and not args.resume):
        raise FileExistsError("Release output already exists; choose a new output path")

    marker = {
        "format": 1,
        "version": version,
        "backend": RUST_BACKEND,
        "architecture": "win-x64",
        "native_runtime": "backend/native/crispasr.dll",
    }
    if output.exists():
        report = audited_release(output, root / PROJECT)
        if json.loads((output / MARKER).read_text("utf-8")) != marker:
            raise ValueError("Runtime marker does not match this Rust release")
        manifest = output / MANIFEST
        if manifest.exists():
            if json.loads(manifest.read_text("utf-8")) != report:
                raise ValueError("Payload differs from its release manifest")
        else:
            write_manifest(output, report)
    else:
        output.parent.mkdir(parents=True, exist_ok=True)
        with TemporaryDirectory(prefix=".release-", dir=output.parent) as scratch:
            scratch = Path(scratch)
            payload = scratch / "payload"
            assemble_release(args, root, payload, marker, build, scratch)
            report = audited_release(payload, root / PROJECT)
            write_manifest(payload, report)
            payload.rename(output)

    summary = {
        "directory": str(output),
        "payload_bytes": report["bytes"],
        "credential_scan_passed": True,
    }
    if not args.no_archive:
        write_archive(output, archive, report)
        summary.update(archive=str(archive), archive_bytes=archive.stat().st_size)
    print(json.dumps(summary, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
