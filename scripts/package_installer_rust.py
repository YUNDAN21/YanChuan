"""Build the Rust-backed Windows installer from an audited portable payload."""

import argparse
import json
import mmap
import re
import subprocess
from pathlib import Path

from check_publication import BLOCKED_SUFFIXES, PATTERNS
from package_desktop import BLOCKED_NAMES, NATIVE_FILES
from package_installer import payload_include, verified_payload

RUST_BACKEND = "backend/yanchuan-backend.exe"
EXCLUDED_SUFFIXES = (BLOCKED_SUFFIXES - {".exe", ".dll"}) | {".ort", ".tflite"}
NATIVE_RUNTIME_PATHS = {
    f"backend/native/{name}" for name in (*NATIVE_FILES, "runtime-manifest.json")
}
BYTE_PATTERNS = {
    category: re.compile(pattern.pattern.encode("ascii"), pattern.flags & ~re.UNICODE)
    for category, pattern in PATTERNS.items()
}


def validate_payload_paths(package):
    """Reject Rust-incompatible files and local state before reading payload contents."""

    def inaccessible(error):
        raise error

    # Keep the path policy in sync with package_desktop_rust.validate_release_paths.
    for directory, subdirectories, files in package.walk(on_error=inaccessible):
        for entry in (*subdirectories, *files):
            path = directory / entry
            relative = path.relative_to(package)
            parts = tuple(part.lower() for part in relative.parts)
            name = parts[-1]
            suffix = path.suffix.lower()
            if path.is_symlink() or path.is_junction():
                raise ValueError(f"Payload must not contain linked entries: {relative.as_posix()}")
            if parts == ("third-party.json",):
                raise ValueError(
                    f"Rust payload contains the legacy Python dependency list: {relative.as_posix()}"
                )
            if (
                parts[:2] == ("backend", "python")
                or name == "__pycache__"
                or suffix in {".py", ".pyc", ".pyd", ".pyi", ".pyo", ".pyw"}
                or (name.startswith("python") and suffix in {".dll", ".exe", ".zip"})
            ):
                raise ValueError(
                    f"Rust payload contains Python runtime files: {relative.as_posix()}"
                )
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
                raise ValueError(f"Rust payload contains an excluded asset: {relative.as_posix()}")


def scan_payload_credentials(package, files):
    """Apply publication patterns to the payload, including strings in binaries."""
    for item in files:
        if item["bytes"] == 0:
            continue
        relative = item["path"]
        with (
            (package / relative).open("rb") as source,
            mmap.mmap(source.fileno(), 0, access=mmap.ACCESS_READ) as content,
        ):
            # Native binaries can carry compiler source paths in panic/debug metadata.
            is_pe = Path(relative).suffix.lower() in {".exe", ".dll"} and content[:2] == b"MZ"
            # The allowlisted upstream CrispASR/GGML DLLs (same files as the Python release)
            # embed a third-party test TLS certificate and key; that is upstream content.
            upstream_native = is_pe and Path(relative).as_posix() in NATIVE_RUNTIME_PATHS
            for category, pattern in BYTE_PATTERNS.items():
                if is_pe and category == "personal_absolute_path":
                    continue
                if upstream_native and category == "private_key":
                    continue
                if pattern.search(content):
                    raise ValueError(f"Payload credentials audit failed: {relative} ({category})")


def verified_rust_payload(package):
    package = package.resolve()
    validate_payload_paths(package)
    marker, audited = verified_payload(package, ())
    if marker.get("backend") != RUST_BACKEND:
        raise ValueError(f"Runtime marker must point to {RUST_BACKEND}")
    files = {item["path"] for item in audited["files"]}
    if RUST_BACKEND not in files:
        raise ValueError(f"Payload is missing {RUST_BACKEND}")
    if {
        name for name in files if name.lower().startswith("backend/native/")
    } - NATIVE_RUNTIME_PATHS:
        raise ValueError("Payload contains files outside the native runtime allowlist")
    scan_payload_credentials(package, audited["files"])
    return marker, audited


def main(argv=None):
    root = Path(__file__).resolve().parents[1]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", type=Path, required=True)
    parser.add_argument("--compiler", type=Path, required=True)
    parser.add_argument("--output", type=Path)
    parser.add_argument(
        "--build-directory", type=Path, help="Directory for compiler inputs and logs"
    )
    parser.add_argument("--compression-dictionary", type=int, choices=(32, 64, 128), default=128)
    args = parser.parse_args(argv)
    package, compiler = args.package.resolve(), args.compiler.resolve()
    marker, audited = verified_rust_payload(package)
    output = (
        args.output or root / "dist" / f"YanChuan-{marker['version']}-rust-Setup-x64.exe"
    ).resolve()
    report_path = output.with_suffix(".json")
    if output.suffix.lower() != ".exe":
        raise ValueError("Installer output must have an .exe extension")
    if output.exists() or report_path.exists():
        raise FileExistsError("Installer or report already exists; choose a new output")
    build = (args.build_directory or root / "work/installer-build" / output.stem).resolve()
    if output.is_relative_to(package) or build.is_relative_to(package):
        raise ValueError("Installer output and build directory must be outside the payload")
    compiler_version = subprocess.check_output([str(compiler), "/VERSION"], text=True).strip()
    if compiler_version != "v3.13":
        raise ValueError("This installer build is pinned to NSIS 3.13")

    include_text = payload_include(package, output, marker, audited)
    output.parent.mkdir(parents=True, exist_ok=True)
    build.mkdir(parents=True, exist_ok=True)
    include = build / "payload.nsh"
    include.write_text(include_text, "utf-8-sig")
    with (build / "compile.log").open("w", encoding="utf-8") as log:
        subprocess.run(
            [
                str(compiler),
                "/INPUTCHARSET",
                "UTF8",
                "/V3",
                f"/DCOMPRESSION_DICTIONARY={args.compression_dictionary}",
                f"/DPAYLOAD_INCLUDE={include}",
                str(root / "installer/YanChuan-rust.nsi"),
            ],
            check=True,
            stdout=log,
            stderr=subprocess.STDOUT,
            cwd=root,
        )
    report = {
        "installer": str(output),
        "bytes": output.stat().st_size,
        "payload_bytes": audited["bytes"],
        "payload_files": len(audited["files"]),
        "compiler": compiler_version,
        "compression_dictionary_mib": args.compression_dictionary,
        "signed": False,
        "credentials_scan_passed": True,
        "models_included": False,
        "configuration_included": False,
        "install_scope": "current-user",
        "user_data_retained_on_uninstall": True,
    }
    report_path.write_text(json.dumps(report, ensure_ascii=False, indent=2), "utf-8")
    print(json.dumps(report, ensure_ascii=False))


if __name__ == "__main__":
    main()
