"""Compile the Tauri NSIS installer from the audited portable payload."""

import argparse
import json
import os
import shutil
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

from package_desktop import MANIFEST
from package_desktop_tauri import PACKAGE, ROOT, T4, audit_package
from package_installer import payload_include


def find_compiler(explicit):
    if explicit is not None:
        if not explicit.is_file():
            raise FileNotFoundError(f"makensis not found at {explicit}")
        return explicit.resolve()
    if found := shutil.which("makensis.exe"):
        return Path(found).resolve()
    candidates = [ROOT / "work/installer-tools/nsis/nsis-3.13/Bin/makensis.exe"]
    for variable in ("ProgramFiles(x86)", "ProgramFiles"):
        if base := os.environ.get(variable):
            candidates.append(Path(base) / "NSIS/makensis.exe")
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    raise FileNotFoundError(
        "makensis not found. Use --compiler with an existing NSIS 3.13 executable."
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", type=Path, default=PACKAGE)
    parser.add_argument("--compiler", type=Path)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--build-directory", type=Path, default=T4 / "installer-build")
    parser.add_argument("--compression-dictionary", type=int, choices=(32, 64, 128), default=128)
    args = parser.parse_args()
    try:
        compiler = find_compiler(args.compiler)
        version = subprocess.check_output([str(compiler), "/VERSION"], text=True).strip()
        if version != "v3.13":
            raise ValueError(f"Expected NSIS 3.13, found {version}")
        marker, listing = audit_package(args.package.absolute())
        package = args.package.resolve()
        output = (
            args.output or T4 / "dist" / f"YanChuan-{marker['version']}-tauri-Setup-x64.exe"
        ).resolve()
        build = args.build_directory.resolve()
        if output.suffix.lower() != ".exe":
            raise ValueError("Installer output must have an .exe extension")
        if output.is_relative_to(package) or build.is_relative_to(package):
            raise ValueError("Installer output and compiler inputs must be outside the payload")
        if output.exists():
            raise FileExistsError("Choose a new installer output path")
        output.parent.mkdir(parents=True, exist_ok=True)
        build.mkdir(parents=True, exist_ok=True)
        manifest_size = (package / MANIFEST).stat().st_size
        audited = {
            "bytes": listing["bytes"] + manifest_size,
            "files": [*listing["files"], {"path": MANIFEST, "bytes": manifest_size}],
        }
        include = build / "payload.nsh"
        log_path = build / "compile.log"
        with TemporaryDirectory(prefix=".setup-", dir=output.parent) as scratch:
            temporary = Path(scratch) / output.name
            include.write_text(
                payload_include(package, temporary, marker, audited, checked_uninstall=True),
                "utf-8-sig",
            )
            with log_path.open("wb") as log:
                result = subprocess.run(
                    [
                        str(compiler),
                        "/INPUTCHARSET",
                        "UTF8",
                        "/V3",
                        f"/DCOMPRESSION_DICTIONARY={args.compression_dictionary}",
                        f"/DPAYLOAD_INCLUDE={include}",
                        str(ROOT / "installer/YanChuan-tauri.nsi"),
                    ],
                    stdout=log,
                    stderr=subprocess.STDOUT,
                    cwd=ROOT,
                    check=False,
                )
            if result.returncode != 0 or not temporary.is_file():
                raise RuntimeError(
                    f"NSIS compilation failed (exit {result.returncode}). See {log_path}"
                )
            temporary.rename(output)
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
        parser.exit(1, f"Tauri installer build failed: {exc}\n")

    print(
        json.dumps(
            {
                "installer": str(output),
                "bytes": output.stat().st_size,
                "compiler": version,
                "payload_files": len(audited["files"]),
                "payload_bytes": audited["bytes"],
                "audit": "passed",
            },
            ensure_ascii=False,
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
