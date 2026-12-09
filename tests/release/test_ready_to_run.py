import importlib.util
import struct
from pathlib import Path
from xml.etree import ElementTree

import pytest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("package_r2r", ROOT / "scripts/package_desktop.py")
packaging = importlib.util.module_from_spec(spec)
spec.loader.exec_module(packaging)


def pe_image(path, *, ready_to_run, pe32=False):
    data = bytearray(1024)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 0x3C, 0x80)
    data[0x80:0x84] = b"PE\0\0"
    struct.pack_into("<H", data, 0x86, 1)
    optional_size = 224 if pe32 else 240
    struct.pack_into("<H", data, 0x94, optional_size)
    struct.pack_into("<H", data, 0x98, 0x10B if pe32 else 0x20B)
    directories = 0x98 + (96 if pe32 else 112)
    struct.pack_into("<II", data, directories + 14 * 8, 0x2000, 72)
    struct.pack_into("<IIII", data, 0x98 + optional_size + 8, 512, 0x2000, 512, 512)
    if ready_to_run:
        struct.pack_into("<II", data, 512 + 64, 0x2080, 148)
        data[640:644] = b"RTR\0"
    path.write_bytes(data)


@pytest.mark.parametrize("pe32", [False, True])
def test_pe_headers_distinguish_il_from_ready_to_run(tmp_path, pe32):
    path = tmp_path / "assembly.dll"
    pe_image(path, ready_to_run=False, pe32=pe32)
    assert not packaging.is_ready_to_run(path)
    pe_image(path, ready_to_run=True, pe32=pe32)
    assert packaging.is_ready_to_run(path)
    data = bytearray(path.read_bytes())
    data[640:644] = b"NGen"
    path.write_bytes(data)
    assert not packaging.is_ready_to_run(path)


def test_release_checks_compiled_and_excluded_payload_assemblies(tmp_path):
    project = ROOT / "apps/desktop-winui/LiveCaptions.csproj"
    configuration = ElementTree.parse(project)
    compiled = configuration.findall("./ItemGroup/YanChuanReadyToRun")
    excluded = configuration.findall("./ItemGroup/PublishReadyToRunExclude")
    assert len(compiled) == 25
    assert {item.attrib["Include"] for item in excluded} == {
        "Microsoft.Windows.SDK.NET.dll",
        "Markdig.dll",
        "SkiaSharp.dll",
        "CSharpMath.dll",
        "CSharpMath.Editor.dll",
        "CSharpMath.Rendering.dll",
        "CSharpMath.SkiaSharp.dll",
    }
    for item in compiled + excluded:
        pe_image(tmp_path / item.attrib["Include"], ready_to_run=item in compiled)
    report = packaging.verify_ready_to_run(tmp_path, project)
    assert "YanChuan.dll" in report["compiled"]
    assert "WinRT.Runtime.dll" in report["compiled"]
    assert "Microsoft.WinUI.dll" in report["compiled"]
    pe_image(tmp_path / "YanChuan.dll", ready_to_run=False)
    with pytest.raises(ValueError, match="missing ReadyToRun: YanChuan.dll"):
        packaging.verify_ready_to_run(tmp_path, project)
    pe_image(tmp_path / "YanChuan.dll", ready_to_run=True)
    pe_image(tmp_path / "Microsoft.Windows.SDK.NET.dll", ready_to_run=True)
    with pytest.raises(ValueError, match="Excluded assembly contains ReadyToRun"):
        packaging.verify_ready_to_run(tmp_path, project)


def test_ready_to_run_properties_and_rules_only_apply_to_publishing():
    project = ElementTree.parse(ROOT / "apps/desktop-winui/LiveCaptions.csproj")
    groups = [
        group
        for group in project.getroot()
        if group.find("PublishReadyToRun") is not None
        or group.find("YanChuanReadyToRun") is not None
    ]
    assert len(groups) == 2
    for group in groups:
        assert (
            group.attrib["Condition"]
            == "'$(_IsPublishing)' == 'true' or '$(YanChuanPublish)' == 'true'"
        )
    assert groups[0].findtext("PublishReadyToRun") == "true"
    client = ElementTree.parse(ROOT / "apps/desktop-winui/tests/ClientTests.csproj")
    assert client.find(".//PublishReadyToRun") is None
