"""Assemble an audited Windows x64 Tauri portable release and ZIP."""

import argparse
import json
import re
import shutil
import struct
import zipfile
from datetime import UTC, datetime
from pathlib import Path
from tempfile import TemporaryDirectory

from package_desktop import MANIFEST, NATIVE_FILES, copy_file, release_manifest
from package_desktop_rust import MARKER, validate_release_paths, write_manifest
from package_installer_rust import BYTE_PATTERNS, RUST_BACKEND, scan_payload_credentials
from rust_release_assets import (
    ORT_DLLS,
    VC_CRT_DLLS,
    copy_ort_runtime,
    copy_vc_runtime,
    write_rust_licenses,
)

ROOT = Path(__file__).resolve().parents[1]
T4 = ROOT / "work/tauri/t4"
PACKAGE = T4 / "dist/YanChuan-tauri"
FRONTEND = "YanChuan.exe"
STAMP = "YanChuan.build.json"
TAURI = ROOT / "apps/desktop-tauri"
NATIVE = "backend/native"
NATIVE_MANIFEST = f"{NATIVE}/runtime-manifest.json"
VOICE_DLLS = ("sherpa-onnx-c-api.dll", "onnxruntime.dll", "onnxruntime_providers_shared.dll")
VOICE_FILES = (*VOICE_DLLS, "voice-worker.exe", "sherpa.LICENSE", "ort.LICENSE")
DLLS = {
    *(f"backend/voice/{name}" for name in VOICE_DLLS),
    *(f"backend/{name}" for name in (*ORT_DLLS, *VC_CRT_DLLS)),
    *(f"{NATIVE}/{name}" for name in NATIVE_FILES if name.endswith(".dll")),
}
PAYLOAD_FILES = {
    *(f"backend/voice/{name}" for name in VOICE_FILES),
    FRONTEND,
    STAMP,
    MARKER,
    RUST_BACKEND,
    "Assets/AppIcon.ico",
    "THIRD-PARTY-RUST.json",
    "THIRD-PARTY-RUST-NOTICES.txt",
    "THIRD-PARTY-UI-NOTICES.txt",
    "LICENSE.txt",
    "使用说明.txt",
    "backend/ONNXRUNTIME-LICENSE",
    "backend/ONNXRUNTIME-ThirdPartyNotices.txt",
    "backend/VC-REDIST.txt",
    *(f"{NATIVE}/{name}" for name in NATIVE_FILES),
    NATIVE_MANIFEST,
    *DLLS,
}
ASSET = re.compile(r"/assets/[\w.-]+\.(?:js|css)", re.ASCII)
VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+")


def read_json(path):
    return json.loads(path.read_text("utf-8-sig"))


def runtime_marker(version):
    return {
        "format": 1,
        "version": version,
        "backend": "rust",
        "architecture": "win-x64",
        "native_runtime": f"{NATIVE}/crispasr.dll",
    }


def verify_build_stamp(directory):
    exe = directory / FRONTEND
    stamp = read_json(directory / STAMP)
    stat = exe.stat()
    seconds, nanos = divmod(stat.st_mtime_ns, 1_000_000_000)
    utc = datetime.fromtimestamp(seconds, UTC).strftime("%Y-%m-%dT%H:%M:%S")
    timestamp = f"{utc}.{nanos // 100:07d}Z"
    assets = stamp.get("entry_assets")
    if (
        stamp.get("exe_size") != stat.st_size
        or stamp.get("exe_last_write_utc") != timestamp
        or not isinstance(assets, list)
        or any(not isinstance(asset, str) or not ASSET.fullmatch(asset) for asset in assets)
        or not any(asset.endswith(".js") for asset in assets)
    ):
        raise ValueError("YanChuan.build.json does not match YanChuan.exe")
    image = exe.read_bytes()
    if not image.startswith(b"MZ") or any(asset.encode("ascii") not in image for asset in assets):
        raise ValueError("YanChuan.exe is missing embedded Tauri entry assets")


def validate_program(path, *, dll=False):
    """Check x64 PE headers and a file-backed executable section without loading code."""
    size = path.stat().st_size
    error = ValueError(f"Invalid Windows x64 image: {path.name}")
    with path.open("rb") as stream:
        dos = stream.read(64)
        if len(dos) != 64 or dos[:2] != b"MZ":
            raise error
        pe = struct.unpack_from("<I", dos, 60)[0]
        if pe < 64 or pe + 264 > size:
            raise error
        stream.seek(pe)
        header = stream.read(264)
        count = struct.unpack_from("<H", header, 6)[0]
        flags = struct.unpack_from("<H", header, 22)[0]
        if (
            header[:6] != b"PE\0\0\x64\x86"
            or not 1 <= count <= 96
            or struct.unpack_from("<H", header, 20)[0] != 240
            or header[24:26] != b"\x0b\x02"
            or not flags & 2
            or bool(flags & 0x2000) != dll
            or pe + 264 + count * 40 > size
        ):
            raise error
        for _ in range(count):
            section = stream.read(40)
            length, start = struct.unpack_from("<II", section, 16)
            if (
                length
                and start + length <= size
                and start >= pe + 264 + count * 40
                and struct.unpack_from("<I", section, 36)[0] & 0x20000000
            ):
                return
        raise error


def validate_backend_files(backend, sources):
    validate_program(backend)
    for name in VOICE_FILES:
        path = sources[name]
        if not path.is_file() or not path.stat().st_size:
            raise FileNotFoundError(name)
        if name.endswith((".dll", ".exe")):
            validate_program(path, dll=name.endswith(".dll"))


def native_entries(manifest):
    entries = manifest.get("files", [])
    if (
        not isinstance(entries, list)
        or len(entries) != len(NATIVE_FILES)
        or any(
            not isinstance(entry, dict)
            or not isinstance(entry.get("name"), str)
            or type(entry.get("bytes")) is not int
            for entry in entries
        )
        or {entry["name"] for entry in entries} != NATIVE_FILES
    ):
        raise ValueError("Native runtime manifest does not match the DLL and license allowlist")
    return entries


def copy_native_asset(source, destination):
    """Omit the public C2PA demo identity from the pinned ASR-only distribution."""
    if source.name != "crispasr.dll":
        copy_file(source, destination)
        return
    image = source.read_bytes()
    if not BYTE_PATTERNS["private_key"].search(image):
        copy_file(source, destination)
        return
    # Only the known, unsigned 0.8.45 ABI 1 x64 build is supported here.
    # Fail closed on other layouts. Never touch instructions or signature data.
    error = "Unexpected CrispASR build with embedded credentials"
    if len(image) != 17_411_072 or not image.startswith(b"MZ"):
        raise ValueError(error)
    pe = struct.unpack_from("<I", image, 60)[0]
    if pe > len(image) - 264 or image[pe : pe + 6] != b"PE\0\0\x64\x86":
        raise ValueError(error)
    sections = struct.unpack_from("<H", image, pe + 6)[0]
    if (
        struct.unpack_from("<H", image, pe + 20)[0] != 240
        or struct.unpack_from("<H", image, pe + 24)[0] != 0x20B
        or struct.unpack_from("<II", image, pe + 24 + 112 + 4 * 8) != (0, 0)
        or pe + 264 + sections * 40 > len(image)
    ):
        raise ValueError(error)
    constants = []
    for offset in range(pe + 264, pe + 264 + sections * 40, 40):
        if image[offset : offset + 8] == b".rdata\0\0":
            length, start = struct.unpack_from("<II", image, offset + 16)
            if struct.unpack_from("<I", image, offset + 36)[0] == 0x40000040:
                constants.append((start, start + length))
    if constants != [(10_620_928, 16_795_648)]:
        raise ValueError(error)
    # The desktop app only consumes the speech recognition ABI. Neither the
    # default TTS certificate nor its example key is part of that interface.
    pem = re.compile(
        rb"-----BEGIN (CERTIFICATE|(?:EC |RSA )?PRIVATE KEY)-----"
        rb"[A-Za-z0-9+/=\r\n]+-----END \1-----[\r\n]*(?=\x00)"
    )
    blocks = list(pem.finditer(image))
    if (
        len(blocks) != 2
        or blocks[0].group(1) != b"CERTIFICATE"
        or not blocks[1].group(1).endswith(b"PRIVATE KEY")
        or blocks[0].start() != 10_665_936
        or blocks[1].end() > 10_668_000
    ):
        raise ValueError(error)
    clean = pem.sub(lambda match: bytes(len(match[0])), image)
    if BYTE_PATTERNS["private_key"].search(clean):
        raise ValueError(error)
    destination.parent.mkdir(parents=True, exist_ok=True)
    destination.write_bytes(clean)


def audit_package(package, *, require_manifest=True):
    if package.is_symlink() or package.is_junction() or not package.is_dir():
        raise ValueError("Portable package must be a regular directory")
    validate_release_paths(package)
    expected = PAYLOAD_FILES | ({MANIFEST} if require_manifest else set())
    folders = {parent for name in expected for parent in Path(name).parents if parent != Path(".")}
    files = set()
    for path in package.rglob("*"):
        relative = path.relative_to(package)
        name = path.name.casefold()
        if path.is_dir() and relative in folders:
            continue
        if name.startswith("microsoft.windowsappruntime") or path.suffix.lower() in {
            ".pri",
            ".winmd",
        }:
            raise ValueError(f"Windows App SDK or WinUI asset is forbidden: {relative.as_posix()}")
        if path.suffix.lower() == ".dll" and relative.as_posix() not in DLLS:
            raise ValueError(f"DLL outside the Tauri allowlist: {relative.as_posix()}")
        if not path.is_file() or relative.as_posix() not in expected:
            raise ValueError(f"Unexpected Tauri payload entry: {relative.as_posix()}")
        files.add(relative.as_posix())
    if missing := expected - files:
        raise ValueError(f"Tauri payload is missing: {min(missing)}")

    validate_backend_files(
        package / RUST_BACKEND, {n: package / "backend/voice" / n for n in VOICE_FILES}
    )
    marker = read_json(package / MARKER)
    version = marker.get("version", "")
    if (
        not isinstance(version, str)
        or not VERSION.fullmatch(version)
        or marker != runtime_marker(version)
    ):
        raise ValueError("Invalid Tauri runtime marker")
    for entry in native_entries(read_json(package / NATIVE_MANIFEST)):
        if (package / NATIVE / entry["name"]).stat().st_size != entry["bytes"]:
            raise ValueError(f"Native runtime file size differs: {entry['name']}")
        if entry["name"].endswith(".dll") and BYTE_PATTERNS["private_key"].search(
            (package / NATIVE / entry["name"]).read_bytes()
        ):
            raise ValueError(f"Private key in native runtime: {entry['name']}")
    verify_build_stamp(package)
    listing = release_manifest(package, ())
    scan_files = listing["files"].copy()
    if require_manifest:
        if read_json(package / MANIFEST) != listing:
            raise ValueError("Portable payload differs from release-manifest.json")
        scan_files.append({"path": MANIFEST, "bytes": (package / MANIFEST).stat().st_size})
    scan_payload_credentials(package, scan_files)
    return marker, listing


def write_ui_notices(package):
    # The installed Vite project keeps a flat runtime npm dependency tree.
    pending = set(read_json(TAURI / "package.json")["dependencies"])
    notices = {}
    while pending:
        name = min(pending)
        pending.remove(name)
        source = TAURI / "node_modules" / name
        metadata = read_json(source / "package.json")
        licenses = sorted(
            path
            for path in source.iterdir()
            if path.is_file() and path.name.upper().startswith(("LICENSE", "NOTICE", "COPYING"))
        )
        if not licenses:
            raise ValueError(f"Missing UI license files for {name}")
        title = f"=== {name} {metadata['version']} ({metadata['license']}) ==="
        notices[name] = "\n".join(
            [title, *(f"--- {path.name} ---\n{path.read_text('utf-8-sig')}" for path in licenses)]
        )
        pending.update(set(metadata.get("dependencies", {})) - notices.keys())
    (package / "THIRD-PARTY-UI-NOTICES.txt").write_text(
        "\n\n".join(notices[name] for name in sorted(notices)) + "\n", "utf-8"
    )


def assemble(package, frontend, backend, ort_dir, vc_redist, voice_dir=None):
    verify_build_stamp(frontend.parent)
    voice_dir = voice_dir or backend.parent / "voice"
    validate_backend_files(backend, {n: voice_dir / n for n in VOICE_FILES})
    copy_file(frontend, package / FRONTEND)
    copy_file(frontend.with_name(STAMP), package / STAMP)
    copy_file(backend, package / RUST_BACKEND)
    for name in VOICE_FILES:
        copy_file(voice_dir / name, package / "backend/voice" / name)
    copy_file(TAURI / "src-tauri/icons/icon.ico", package / "Assets/AppIcon.ico")
    copy_ort_runtime(ROOT, package / "backend", ort_dir=ort_dir)
    copy_vc_runtime(ROOT, package / "backend", vc_redist=vc_redist)

    source = ROOT / "runtime/native/win-x64"
    manifest = read_json(source / "runtime-manifest.json")
    entries = native_entries(manifest)
    for entry in entries:
        copy_native_asset(source / entry["name"], package / NATIVE / entry["name"])
    (package / NATIVE_MANIFEST).write_text(
        json.dumps(
            {
                "runtime": manifest["runtime"],
                "files": [{"name": entry["name"], "bytes": entry["bytes"]} for entry in entries],
            },
            indent=2,
        )
        + "\n",
        "utf-8",
    )
    write_rust_licenses(ROOT, package, tauri=True)
    write_ui_notices(package)
    copy_file(ROOT / "LICENSE", package / "LICENSE.txt")

    version = read_json(TAURI / "src-tauri/tauri.conf.json")["version"]
    (package / MARKER).write_text(json.dumps(runtime_marker(version), indent=2) + "\n", "utf-8")
    (package / "使用说明.txt").write_text(usage_notes(version), "utf-8")


def usage_notes(version):
    return rf"""言川 {version} · Windows x64

言川项目代码采用 GPL-3.0-only，许可全文见 LICENSE.txt。第三方组件和模型遵循各自的许可条款。
源码与发布记录见 https://github.com/YUNDAN21/YanChuan 。

启动言川需要 Microsoft Edge WebView2 Evergreen 运行时。
首次使用时，在「模型管理」中下载语音识别模型，或选择已有的兼容模型。GPU 识别需要支持 Vulkan 的显卡驱动。

在「设置 → 发言人识别」中开启「自动区分发言人」，未填写参会人名单也能分组。自动匹配姓名需启用本机声纹识别并配置声纹模型。会后可在「识别发言人」中查看分组或保存声纹。

在「设置 → 音频设备」中选择录音保留方式和音质。原音保存为 WAV，也可选择每路 64、32、24 或 16 kbps 的 Opus 录音。压缩在会议结束后进行，需要本机可用的 FFmpeg。录音设置从下一场生效。
同时录制系统声音和麦克风时，两路分别保存，可混合回听或单独听其中一路。

有录音的会议可在转写下方播放录音。点击转写正文可跳到本句开头，播放或暂停状态保持不变。
点击转写中的发言人标签，选择已有发言人或新建发言人，仅更改本句归属。点击「修改姓名」，本场属于该发言人的所有句子和导出内容会同步更新，声纹库不变。
在「设置 → 发言人识别 → 声纹库与模型」中点击「添加声纹」，可从历史会议中选段、导入录音或使用麦克风录制。
会后点击「修改 → 拆分本句」，在两句之间点击，试听并分别选择发言人。相邻发言也可合并。若需撤销最近一次分段，请在再次更正文字或重新识别之前操作。
「可能是」表示候选提示，发言仍归原分组。旧记录中与系统编号相似的自定义姓名会在选择列表中标明。
保存声纹时，系统会自动排除已标为其他姓名的片段，并显示冲突的时间和姓名。

配置和会议保存在 %LOCALAPPDATA%\YanChuan。若已有 %LOCALAPPDATA%\LiveCaptions，继续使用原目录。
"""


def archive_package(package, archive, files):
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=5) as zipped:
        for name in sorted(files):
            source = package / name
            member = f"{package.name}/{name}"
            if name != FRONTEND:
                zipped.write(source, member)
                continue
            # ZIP's DOS time rounds to two seconds. Preserve the EXE's Windows FILETIME as well.
            entry = zipfile.ZipInfo.from_file(source, member)
            stat = source.stat()
            epoch_offset = 116_444_736_000_000_000
            modified = stat.st_mtime_ns // 100 + epoch_offset
            accessed = stat.st_atime_ns // 100 + epoch_offset
            created = stat.st_birthtime_ns // 100 + epoch_offset
            entry.extra = struct.pack(
                "<HHIHHQQQ", 0x000A, 32, 0, 1, 24, modified, accessed, created
            )
            entry.compress_type = zipfile.ZIP_DEFLATED
            with source.open("rb") as input_file, zipped.open(entry, "w") as output_file:
                shutil.copyfileobj(input_file, output_file)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, default=ROOT / "work/tauri/target/slot2")
    parser.add_argument("--rust-exe", type=Path, required=True)
    parser.add_argument("--ort-dir", type=Path)
    parser.add_argument("--vc-redist", type=Path)
    parser.add_argument("--voice-dir", type=Path, help="Isolated voice worker, DLLs and licenses")
    parser.add_argument("--output", type=Path, default=PACKAGE)
    args = parser.parse_args()
    try:
        output = args.output.absolute()
        archive = output.with_name(output.name + ".zip")
        if any(path.exists() or path.is_symlink() for path in (output, archive)):
            raise FileExistsError("Choose a new output path for the portable directory and ZIP")
        output.parent.mkdir(parents=True, exist_ok=True)
        with TemporaryDirectory(prefix=".tauri-", dir=output.parent) as scratch:
            package = Path(scratch) / output.name
            temporary_zip = Path(scratch) / archive.name
            assemble(
                package,
                args.target_dir / "release" / FRONTEND,
                args.rust_exe,
                args.ort_dir,
                args.vc_redist,
                args.voice_dir,
            )
            _, listing = audit_package(package, require_manifest=False)
            write_manifest(package, listing)
            archive_package(package, temporary_zip, PAYLOAD_FILES | {MANIFEST})
            package.rename(output)
            try:
                temporary_zip.rename(archive)
            except OSError:
                output.rename(package)
                raise
    except (OSError, ValueError, RuntimeError) as exc:
        parser.exit(1, f"Tauri packaging failed: {exc}\n")

    sizes = {item["path"]: item["bytes"] for item in listing["files"]}
    total = listing["bytes"] + (output / MANIFEST).stat().st_size
    frontend = sizes[FRONTEND]
    backend = sizes[RUST_BACKEND]
    native = sum(sizes[name] for name in DLLS)
    print(
        json.dumps(
            {
                "directory": str(output),
                "zip": str(archive),
                "total_bytes": total,
                "frontend_bytes": frontend,
                "backend_bytes": backend,
                "native_library_bytes": native,
                "other_bytes": total - frontend - backend - native,
                "zip_bytes": archive.stat().st_size,
                "audit": "passed",
            },
            ensure_ascii=False,
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
