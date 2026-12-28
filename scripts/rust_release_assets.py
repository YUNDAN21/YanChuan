"""Collect offline license and runtime assets for the Windows x64 Rust release."""

import ctypes
import json
import os
import re
import shutil
import subprocess
from email.parser import BytesHeaderParser
from pathlib import Path

WINDOWS_TARGET = "x86_64-pc-windows-msvc"
ORT_DLLS = ("onnxruntime.dll", "onnxruntime_providers_shared.dll")
VC_CRT_DIR = "Microsoft.VC143.CRT"
VC_CRT_DLLS = ("msvcp140.dll", "msvcp140_1.dll", "vcruntime140.dll", "vcruntime140_1.dll")
LICENSE_PREFIXES = ("LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT", "UNLICENSE")
NON_RELEASE_TEXT = re.compile(
    r"""(?i)\b(?:[a-z]:[\\/]|file://|[0-9a-f]{32,}\b)|(?:^|[\s"'(=])(?:\\{2,}|/{1,2})[\w.-]"""
)
ORT_COMMIT_LINE = re.compile(rb"^Commit:[ \t]+[0-9a-fA-F]{40}[ \t]*\r?\n", re.MULTILINE)


def _cargo_metadata(root: Path, cargo_home: Path | None, workspace="rust") -> dict:
    rust = (root / workspace).resolve()
    env = os.environ.copy()
    if cargo_home is not None:
        env["CARGO_HOME"] = str(cargo_home.resolve())
    try:
        result = subprocess.run(
            [
                "cargo",
                "metadata",
                "--format-version",
                "1",
                "--offline",
                "--locked",
                "--filter-platform",
                WINDOWS_TARGET,
                "--manifest-path",
                str(rust / "Cargo.toml"),
            ],
            cwd=rust,
            env=env,
            check=True,
            capture_output=True,
            encoding="utf-8",
        )
    except FileNotFoundError:
        raise RuntimeError("Cargo and the Rust workspace are required") from None
    except subprocess.CalledProcessError as exc:
        raise RuntimeError(
            f"Offline cargo metadata failed (exit {exc.returncode}). Check CARGO_HOME and Cargo.lock."
        ) from None
    return json.loads(result.stdout)


def _backend_dependency_packages(metadata: dict, member="lc-backend") -> list[dict]:
    packages = {package["id"]: package for package in metadata["packages"]}
    members = set(metadata["workspace_members"])
    backend = next((key for key in members if packages[key]["name"] == member), None)
    if backend is None or metadata["resolve"] is None:
        raise ValueError(f"Cargo metadata must resolve the {member} workspace member")
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    visited = set()
    pending = [backend]
    while pending:
        key = pending.pop()
        if key in visited:
            continue
        visited.add(key)
        pending.extend(
            edge["pkg"]
            for edge in nodes[key]["deps"]
            if any(kind["kind"] in (None, "build") for kind in edge["dep_kinds"])
        )
    return sorted(
        (packages[key] for key in sorted(visited - members)),
        key=lambda package: (package["name"], package["version"]),
    )


def _crate_license_files(package: dict, label: str) -> tuple[Path, Path | None, list[Path]]:
    crate = Path(package["manifest_path"]).parent.resolve()
    declared = package.get("license_file")
    license_file = (crate / declared).resolve() if declared else None
    files = {
        path
        for path in crate.iterdir()
        if path.name.upper().startswith(LICENSE_PREFIXES) and path.is_file()
    }
    if license_file is not None:
        if not license_file.is_relative_to(crate) or not license_file.is_file():
            raise ValueError(f"Missing or out-of-crate license_file for {label}")
        files.add(license_file)
    if not files:
        raise ValueError(f"Missing bundled license text for {label}")
    if any(not path.resolve().is_relative_to(crate) for path in files):
        raise ValueError(f"Out-of-crate license text for {label}")
    return crate, license_file, sorted(files)


def _check_release_text(text: str, label: str) -> None:
    if NON_RELEASE_TEXT.search(text):
        raise ValueError(f"Absolute path or digest in release text for {label}")


def write_rust_licenses(
    root: Path,
    output: Path,
    *,
    cargo_home: Path | None = None,
    tauri=False,
    backend_metadata=None,
    shell_metadata=None,
) -> list[dict]:
    """Write the dependency inventory and full license notices to the payload root."""
    records = []
    notices = []
    backend = backend_metadata or _cargo_metadata(root, cargo_home)
    packages = _backend_dependency_packages(backend)
    if tauri:
        shell = shell_metadata or _cargo_metadata(root, cargo_home, "apps/desktop-tauri/src-tauri")
        packages.extend(_backend_dependency_packages(shell, "desktop-tauri"))
        packages.extend(_backend_dependency_packages(backend, "lc-voice"))
    unique = {(p["name"], p["version"], p.get("source") or p["manifest_path"]): p for p in packages}
    for key in sorted(unique):
        package = unique[key]
        label = f"{package['name']} {package['version']}"
        license_id = (package.get("license") or "").strip()
        if not license_id:
            raise ValueError(f"Missing Cargo license field for {label}")
        crate, license_file, files = _crate_license_files(package, label)
        records.append(
            {
                "name": package["name"],
                "version": package["version"],
                "license": license_id,
                "license_file": license_file.relative_to(crate).as_posix()
                if license_file
                else None,
                "repository": package.get("repository"),
                "authors": package.get("authors", []),
            }
        )
        notices.append(f"=== {label} ({license_id}) ===")
        for path in files:
            relative = path.relative_to(crate).as_posix()
            notices.append(f"--- {relative} ---\n{path.read_text('utf-8-sig')}")

    inventory = json.dumps(records, ensure_ascii=False, indent=2) + "\n"
    notice_text = "\n\n".join(notices) + "\n"
    _check_release_text(inventory, "Rust dependency inventory")
    _check_release_text(notice_text, "Rust dependency notices")
    output.mkdir(parents=True, exist_ok=True)
    (output / "THIRD-PARTY-RUST.json").write_text(inventory, "utf-8", newline="\n")
    (output / "THIRD-PARTY-RUST-NOTICES.txt").write_text(notice_text, "utf-8", newline="\n")
    return records


def _pe_file_version(path: Path) -> tuple[int, int, int, int]:
    from ctypes import wintypes

    version = ctypes.WinDLL("version.dll")
    version.GetFileVersionInfoSizeW.argtypes = (wintypes.LPCWSTR, ctypes.POINTER(wintypes.DWORD))
    version.GetFileVersionInfoSizeW.restype = wintypes.DWORD
    version.GetFileVersionInfoW.argtypes = (
        wintypes.LPCWSTR,
        wintypes.DWORD,
        wintypes.DWORD,
        wintypes.LPVOID,
    )
    version.GetFileVersionInfoW.restype = wintypes.BOOL
    version.VerQueryValueW.argtypes = (
        wintypes.LPCVOID,
        wintypes.LPCWSTR,
        ctypes.POINTER(wintypes.LPVOID),
        ctypes.POINTER(wintypes.UINT),
    )
    version.VerQueryValueW.restype = wintypes.BOOL

    filename = str(path.resolve())
    size = version.GetFileVersionInfoSizeW(filename, None)
    if not size:
        raise ValueError(f"Missing PE version information in {path.name}")
    buffer = ctypes.create_string_buffer(size)
    if not version.GetFileVersionInfoW(filename, 0, size, buffer):
        raise ValueError(f"Cannot read PE version information in {path.name}")
    value = wintypes.LPVOID()
    length = wintypes.UINT()
    # The first four DWORDs of VS_FIXEDFILEINFO contain the signature and file version.
    if not version.VerQueryValueW(buffer, "\\", ctypes.byref(value), ctypes.byref(length)) or (
        not value.value or length.value < 13 * ctypes.sizeof(wintypes.DWORD)
    ):
        raise ValueError(f"Missing fixed PE version in {path.name}")
    signature, _, high, low = ctypes.cast(value, ctypes.POINTER(wintypes.DWORD * 4)).contents
    if signature != 0xFEEF04BD:
        raise ValueError(f"Invalid fixed PE version in {path.name}")
    return high >> 16, high & 0xFFFF, low >> 16, low & 0xFFFF


def copy_ort_runtime(
    root: Path, backend: Path, *, ort_dir: Path | None = None
) -> tuple[int, int, int, int]:
    """Copy the two ORT DLLs and notices, returning the checked PE file version."""
    source = (
        ort_dir
        if ort_dir is not None
        else root / "apps/desktop-backend/.venv/Lib/site-packages/onnxruntime"
    )
    dlls = source / "capi" if (source / "capi").is_dir() else source
    license_path = source / "LICENSE"
    notice_path = source / "ThirdPartyNotices.txt"
    for path in (*(dlls / name for name in ORT_DLLS), license_path, notice_path):
        if not path.is_file():
            raise ValueError(f"Missing ORT asset: {path.name}")

    version = _pe_file_version(dlls / ORT_DLLS[0])
    if version[:2] != (1, 31):
        actual = ".".join(map(str, version))
        raise ValueError(f"onnxruntime.dll must have PE file version 1.31.x (found {actual})")
    for metadata in sorted(source.parent.glob("onnxruntime-*.dist-info/METADATA")):
        package = BytesHeaderParser().parsebytes(metadata.read_bytes())
        if not re.fullmatch(r"1\.31\.\d+[^\s]*", package.get("Version", "")):
            raise ValueError("ONNX Runtime wheel METADATA must declare Version 1.31.x")

    license_text = license_path.read_text("utf-8-sig")
    # Upstream lists a commit ID separately from the copyright and license terms.
    notices = ORT_COMMIT_LINE.sub(b"", notice_path.read_bytes())
    _check_release_text(license_text, "ORT license")
    _check_release_text(notices.decode("utf-8-sig"), "ORT third-party notices")
    backend.mkdir(parents=True, exist_ok=True)
    for name in ORT_DLLS:
        shutil.copy2(dlls / name, backend / name)
    shutil.copy2(license_path, backend / "ONNXRUNTIME-LICENSE")
    (backend / "ONNXRUNTIME-ThirdPartyNotices.txt").write_bytes(notices)
    return version


def _complete_crt_dir(source: Path) -> Path | None:
    if source.name.casefold() == VC_CRT_DIR.casefold():
        candidates = [source] if source.parent.name.casefold() == "x64" else []
    else:
        candidates = [source / "x64" / VC_CRT_DIR]
        if source.is_dir():
            versions = [
                path
                for path in source.iterdir()
                if path.is_dir() and re.fullmatch(r"\d+(?:\.\d+)+", path.name)
            ]
            versions.sort(key=lambda path: tuple(map(int, path.name.split("."))), reverse=True)
            candidates.extend(path / "x64" / VC_CRT_DIR for path in versions)
    return next(
        (path for path in candidates if all((path / name).is_file() for name in VC_CRT_DLLS)),
        None,
    )


def find_vc_redist(vc_redist: Path | None = None) -> Path:
    """Find a complete x64 VC143 CRT directory using the release precedence."""
    if vc_redist is not None:
        if directory := _complete_crt_dir(vc_redist):
            return directory
        raise ValueError("--vc-redist must select a complete x64 Microsoft.VC143.CRT directory")
    configured = os.environ.get("VCToolsRedistDir")
    if configured and (directory := _complete_crt_dir(Path(configured))):
        return directory

    vswhere = shutil.which("vswhere.exe")
    if vswhere is None and (program_files := os.environ.get("ProgramFiles(x86)")):
        candidate = Path(program_files) / "Microsoft Visual Studio/Installer/vswhere.exe"
        if candidate.is_file():
            vswhere = str(candidate)
    if vswhere is not None:
        result = subprocess.run(
            [
                vswhere,
                "-products",
                "*",
                "-version",
                "[17.0,18.0)",
                "-property",
                "installationPath",
                "-utf8",
            ],
            check=True,
            capture_output=True,
            encoding="utf-8-sig",
        )
        for installation in result.stdout.splitlines():
            if installation.strip():
                redist = Path(installation.strip()) / "VC/Redist/MSVC"
                if directory := _complete_crt_dir(redist):
                    return directory
    raise ValueError("Could not find the VS2022 x64 VC143 CRT. Specify --vc-redist.")


def copy_vc_runtime(root: Path, backend: Path, *, vc_redist: Path | None = None) -> Path:
    """Copy the four CRT DLLs and the repo's redistribution notice into backend."""
    source = find_vc_redist(vc_redist)
    notice = root / "runtime/native/win-x64/VC-REDIST.txt"
    _check_release_text(notice.read_text("utf-8-sig"), "VC redistribution notice")
    backend.mkdir(parents=True, exist_ok=True)
    for name in VC_CRT_DLLS:
        shutil.copy2(source / name, backend / name)
    shutil.copy2(notice, backend / notice.name)
    return source
