import unicodedata

import make_decode
import pytest
from make_decode import EXTRA_SYNTHETIC_NAMES, decode, generate_synthetic
from make_unicode import CODEPOINT_COUNT, PREDICATES
from oracle_common import SYNTHETIC, SYNTHETIC_NAMES, TESTDATA

# isort: split
import numpy as np
import soundfile as sf


@pytest.mark.parametrize(
    ("name", "format_", "subtype"),
    tuple(
        zip(
            EXTRA_SYNTHETIC_NAMES,
            ("WAV", "WAV", "RF64"),
            ("PCM_32", "DOUBLE", "PCM_16"),
            strict=True,
        )
    ),
)
def test_added_decode_fixtures_preserve_container_subtype_and_pcm(
    tmp_path, monkeypatch, name, format_, subtype
):
    # The destination used by input_name remains the actual fixture directory.
    monkeypatch.setattr(make_decode, "ORACLE", tmp_path)
    source = SYNTHETIC / name
    info = sf.info(source)
    assert (info.format, info.subtype, info.frames, info.samplerate) == (
        format_,
        subtype,
        16000,
        16000,
    )
    expected, _ = sf.read(source, dtype="float32")
    record = decode(source)
    assert record["ok"]
    assert record["chunks"] == [
        {"index": 0, "start": 0.0, "end": 1.0, "boundary": "end", "samples": 16000}
    ]
    pcm = np.fromfile(tmp_path / "decode" / record["pcm"], dtype="<f4")
    assert np.array_equal(pcm.view("<u4"), expected.view("<u4"))
    assert np.any(pcm != 0)


def test_regeneration_preserves_all_published_audio_bytes(tmp_path, monkeypatch):
    monkeypatch.setattr(make_decode, "SYNTHETIC", tmp_path)
    generate_synthetic()
    assert {path.name for path in tmp_path.iterdir()} == {*SYNTHETIC_NAMES, *EXTRA_SYNTHETIC_NAMES}
    for name in (*SYNTHETIC_NAMES, *EXTRA_SYNTHETIC_NAMES):
        assert (tmp_path / name).read_bytes() == (SYNTHETIC / name).read_bytes()


def test_decode_rejects_unusable_fixture(tmp_path, monkeypatch):
    source = tmp_path / "invalid.wav.fixture"
    source.write_bytes(b"RF64")
    monkeypatch.setattr(make_decode, "input_name", lambda path: "synthetic/" + path.name)
    monkeypatch.setattr(make_decode, "ORACLE", tmp_path)
    record = decode(source)
    assert record["ok"] is False
    assert record["error_code"] == "invalid_audio"
    assert record["chunks"] == []


@pytest.mark.parametrize("name", PREDICATES)
def test_unicode_bitmap_matches_python_312_throughout(name):
    assert unicodedata.unidata_version == "15.0.0"
    actual = np.unpackbits(
        np.fromfile(TESTDATA / "unicode" / f"{name}.bin", dtype=np.uint8),
        bitorder="little",
    )
    expected = np.fromiter(
        (
            not 0xD800 <= cp <= 0xDFFF and bool(PREDICATES[name](chr(cp)))
            for cp in range(CODEPOINT_COUNT)
        ),
        dtype=np.bool_,
        count=CODEPOINT_COUNT,
    )
    assert np.array_equal(actual, expected)


@pytest.mark.parametrize(
    ("name", "positive", "negative"),
    [
        ("isdigit", "²", "四"),
        ("combining", "\u0301", "\ufe0f"),
        ("isspace", "\u001c", "\u200b"),
        ("isalnum", "四", "_"),
    ],
)
def test_unicode_bitmap_distinguishes_boundary_examples(name, positive, negative):
    data = (TESTDATA / "unicode" / f"{name}.bin").read_bytes()
    for char, expected in (
        (positive, True),
        (negative, False),
        ("\ud800", False),
        ("\U0010ffff", False),
    ):
        cp = ord(char)
        assert bool(data[cp // 8] & (1 << (cp % 8))) is expected
