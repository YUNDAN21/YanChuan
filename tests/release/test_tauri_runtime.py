"""Exercise the Tauri packaging rules with synthetic PE sections only."""

import importlib
import struct
from pathlib import Path

import pytest


@pytest.fixture
def packager(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[2] / "scripts"))
    return importlib.import_module("package_desktop_tauri")


def fixture_image():
    data = bytearray(17_411_072)
    data[:2] = b"MZ"
    pe = 128
    struct.pack_into("<I", data, 60, pe)
    struct.pack_into("<4sHH", data, pe, b"PE", 0x8664, 1)
    struct.pack_into("<H", data, pe + 20, 240)
    struct.pack_into("<H", data, pe + 24, 0x20B)
    section = pe + 264
    struct.pack_into("<8s8xII12xI", data, section, b".rdata", 6_174_720, 10_620_928, 0x40000040)
    for location, label in ((10_665_936, b"CERTIFICATE"), (10_666_700, b"PRIVATE KEY")):
        placeholder = b"-----BEGIN " + label + b"-----\nAAAA\n-----END " + label + b"-----"
        data[location : location + len(placeholder)] = placeholder
    return data


def test_demo_identity_is_omitted_only_in_copy(tmp_path, packager):
    source = tmp_path / "crispasr.dll"
    destination = tmp_path / "output" / source.name
    image = fixture_image()
    source.write_bytes(image)
    packager.copy_native_asset(source, destination)
    assert source.read_bytes() == image
    image[10_665_936:10_668_000] = bytes(2064)
    assert destination.read_bytes() == image


@pytest.mark.parametrize("field", [128 + 24 + 112 + 32, 128 + 264 + 36, 10_665_936])
def test_never_rewrite_signed_or_unknown_layout(tmp_path, packager, field):
    source = tmp_path / "crispasr.dll"
    destination = tmp_path / "output" / source.name
    image = fixture_image()
    image[field] = 1
    source.write_bytes(image)
    with pytest.raises(ValueError, match="Unexpected CrispASR"):
        packager.copy_native_asset(source, destination)
    assert not destination.exists()


def test_clean_runtime_is_copied_as_is(tmp_path, packager):
    source = tmp_path / "crispasr.dll"
    destination = tmp_path / "output" / source.name
    source.write_bytes(b"runtime fixture")
    packager.copy_native_asset(source, destination)
    assert destination.read_bytes() == source.read_bytes()
