"""生成 NumPy、重采样、Smart Turn 和文本的可提交对照夹具。"""

import itertools
import json
import math

from oracle_common import RATE, ROOT, TESTDATA, error_record, write_array, write_json

# isort: split
import numpy as np

from livecaptions_asr import ASRError
from livecaptions_asr.endpoints.features import WhisperEndpointFeatures
from livecaptions_asr.resample import resample_poly
from livecaptions_asr.results import Segment
from livecaptions_asr.semantic import SemanticGrouper
from livecaptions_asr.subtitles import SubtitleSplitter

CORE = ROOT / "tests/core/fixtures"
FIXTURES = TESTDATA / "fixtures"
TEXT = TESTDATA / "text"


def resampling():
    fixture = json.loads((CORE / "resample_scipy.json").read_text(encoding="utf-8"))
    destination = FIXTURES / "resample"
    manifest = {"reference": fixture["generator"], "cases": []}
    for name, case in sorted(fixture["cases"].items()):
        rate, length, seed = case["rate"], case["length"], case["seed"]
        pcm = np.random.default_rng(seed).uniform(-1, 1, length).astype(np.float32)
        gcd = math.gcd(rate, RATE)
        up, down = RATE // gcd, rate // gcd
        output = resample_poly(pcm.astype(np.float64), up, down)
        expected = case["samples"]
        assert len(output) == case["output_length"]
        np.testing.assert_allclose(output[::13], expected, atol=1e-9)
        write_array(destination / f"{name}.input.f32", pcm, "f32")
        write_array(destination / f"{name}.output.f64", output, "f64")
        write_json(destination / f"{name}.scipy.json", {"stride": 13, "samples": expected})
        manifest["cases"].append(
            {
                "name": name,
                "rate": rate,
                "up": up,
                "down": down,
                "length": length,
                "seed": seed,
                "output_length": len(output),
            }
        )
    write_json(destination / "index.json", manifest)
    return len(manifest["cases"])


def smart_turn():
    destination = FIXTURES / "smart_turn"
    extractor = WhisperEndpointFeatures()
    cases = []
    with np.load(CORE / "smart_turn_official_features.npz") as reference:
        for length in (5000, 128000, 160000):
            pcm = np.random.default_rng(51).normal(0, 0.1, length).astype(np.float32)
            official, actual = reference[str(length)], extractor(pcm)
            assert official.shape == actual.shape == (1, 80, 800)
            assert official.dtype == actual.dtype == np.float32
            np.testing.assert_allclose(actual, official, atol=1e-5, rtol=1e-5)
            write_array(destination / f"{length}.input.f32", pcm, "f32")
            write_array(destination / f"{length}.official.f32", official, "f32")
            write_array(destination / f"{length}.python.f32", actual, "f32")
            cases.append(
                {
                    "length": length,
                    "seed": 51,
                    "max_abs_diff": float(np.max(np.abs(actual.astype(np.float64) - official))),
                }
            )
    write_json(destination / "index.json", {"cases": cases})
    return len(cases)


def reductions():
    destination = FIXTURES / "numpy_reductions"
    lengths = (*range(1, 18), 127, 128, 129, 255, 256, 257, 512, 1600, 8191, 8192, 8193, 128000)
    cases = []
    for length in lengths:
        pcm = np.random.default_rng(28091 + length).uniform(-1, 1, length).astype(np.float32)
        pcm[1::16] = 2**24
        pcm[3::16] = -(2**24)
        pcm[6::16] *= 2**-16
        pcm[9::16] = -(2**18)
        pcm[14::16] = 2**18
        normalized = length <= 257
        if normalized:
            output = (pcm - pcm.mean()) / np.sqrt(pcm.var() + 1e-7)
            assert output.dtype == np.float32
            write_array(destination / f"{length}.normalized.f32", output, "f32")
        write_array(destination / f"{length}.input.f32", pcm, "f32")
        cases.append(
            {
                "length": length,
                "sum_f32": float(np.sum(pcm)),
                "mean_f32": float(pcm.mean()),
                "var_f32": float(pcm.var()),
                "sum_f64": float(pcm.astype(np.float64).sum()),
                "max_abs_f32": float(np.max(np.abs(pcm))),
                "normalized": normalized,
            }
        )
    write_json(destination / "index.json", {"numpy": np.__version__, "cases": cases})
    return len(cases)


def windows():
    destination = FIXTURES / "windows"
    rates = (8000, 11025, 12000, 22050, 24000, 32000, 44100, 48000, 88200, 96000, 176400, 192000)
    lengths = sorted({20 * (max(RATE, rate) // math.gcd(RATE, rate)) + 1 for rate in rates})
    write_array(destination / "hann-401.f64", np.hanning(401), "f64")
    for length in lengths:
        write_array(destination / f"kaiser-{length}.f64", np.kaiser(length, 5.0), "f64")
    unit_points = np.array([-10, -2, -1, -0.5, -1e-16, -0.0, 0, 1e-16, 0.5, 1, 2, 10])
    points = np.unique(
        np.concatenate(
            [
                np.nextafter(unit_points, -np.inf),
                unit_points,
                np.nextafter(unit_points, np.inf),
                np.arange(-10, 11) / 3,
                np.arange(-10, 11) / 441,
            ]
        )
    )
    # Keep both zero encodings.
    points = np.append(points, [-0.0, 0.0])
    write_array(destination / "sinc.input.f64", points, "f64")
    write_array(destination / "sinc.output.f64", np.sinc(points), "f64")
    write_json(destination / "index.json", {"hann": 401, "kaiser_beta": 5.0, "kaiser": lengths})
    return 2 + len(lengths)


def complete_cases():
    sentences = [
        "Hello",
        "第一句",
        "日本語",
        "中日English",
        "Dr",
        "mR",
        "mRſ",
        "e.G",
        "and",
        "BUT",
        "BeCaUse",
        "İf",
        "ıF",
        "Kif",
        "Kf",
        "ALTHouGH",
        "HoweveR",
        "因为",
        "但是",
        "如果",
        "以及",
        "然后",
        "所以",
        "そして",
        "けれど",
        "ので",
        "and_",
        "éif",
        "中if",
        "x-if",
        "(open",
        "（未閉",
        "「未閉",
        "“open",
        "((once",
        "［別の括弧",
        "完成（例）",
        "",
    ]
    endings = ("。", "！", "？", "!", "?", ".", "?!", "……", "、", "")
    closers = ("", "”", "’", "」", "』", '")', "）」")
    data = {
        sentence + ending + closer
        for sentence, ending, closer in itertools.product(sentences, endings, closers)
    }
    whitespace = [
        " ",
        "\t",
        "\r\n",
        "\v",
        "\x1c",
        "\x1d",
        "\x1e",
        "\x1f",
        "\x85",
        "\xa0",
        "\u1680",
        "\u2000",
        "\u2003",
        "\u2007",
        "\u2028",
        "\u2029",
        "\u202f",
        "\u205f",
        "\u3000",
        "\u200b",
        "\ufeff",
    ]
    for padding in whitespace:
        data.update(
            {
                padding,
                padding + "完成。",
                "完成。" + padding,
                padding + "但是！" + padding,
                padding + "（次です。）」" + padding,
            }
        )
    rows = [{"text": text, "complete": SemanticGrouper.complete(text)} for text in sorted(data)]
    write_json(TEXT / "semantic_complete.json", rows)
    return len(rows)


def sequences():
    examples = [
        ("empty", 60, []),
        (
            "long_pause_exact_and_blank",
            60,
            [
                (0, 1, " a ", "pause"),
                (1.2, 2.4, "\u3000", "semantic_endpoint"),
                (2.5, 3.2, " b ", "pause"),
            ],
        ),
        ("pause_under_threshold", 60, [(0, 1, "first", "pause"), (2.4999, 3, "next", "pause")]),
        (
            "max_duration_exact",
            60,
            [
                (0, 15, "first", "max_duration"),
                (15, 59, "second！", "max_duration"),
                (59.9, 60, "end?", "semantic_endpoint"),
            ],
        ),
        (
            "custom_duration",
            3.0,
            [(1, 3, "Hello", "pause"), (3, 4, "はい", "pause"), (4, 4.5, "再見。", "pause")],
        ),
        (
            "semantic_endpoint",
            60,
            [(0, 0.4, "and", "pause"), (0.4, 1, "但是", "semantic_endpoint")],
        ),
        (
            "sentence_after_pause",
            60,
            [
                (0, 1, "and!", "pause"),
                (1, 2, "Go! ”", "pause"),
                (2, 3, "完了。", "pause"),
                (3, 4, "another!", "pause"),
            ],
        ),
        (
            "ascii_join",
            60,
            [
                (0, 1, "  left\t", "pause"),
                (1, 2, "right,", "pause"),
                (2, 3, "中文", "pause"),
                (3, 4, " next ", "pause"),
                (4, 5, "(括弧)", "pause"),
                (5, 6, "!", "max_duration"),
            ],
        ),
        (
            "two_emissions_in_one_add",
            60,
            [(0, 0.5, "pending", "pause"), (2, 2.5, "done！", "semantic_endpoint")],
        ),
    ]
    data = []
    for name, maximum, sequence in examples:
        grouper = SemanticGrouper(maximum)
        segments = [
            Segment(index, float(start), float(end), text, boundary=boundary, revision=index + 1)
            for index, (start, end, text, boundary) in enumerate(sequence)
        ]
        adds = [[sentence.to_dict() for sentence in grouper.add(segment)] for segment in segments]
        data.append(
            {
                "name": name,
                "max_seconds": maximum,
                "segments": [segment.to_dict() for segment in segments],
                "after_add": adds,
                "after_flush": [sentence.to_dict() for sentence in grouper.flush()],
            }
        )
    write_json(TEXT / "semantic_sequences.json", data)
    return len(data)


def subtitles():
    cases = [
        ("empty", "", 48, None),
        ("space_only", "\t \u3000\n", 48, None),
        ("english", "Dr. Grey paid 3.5 dollars, but then left. Good night!", 24, None),
        (
            "english_connectors",
            "A short walk before lunch because the sun finally came out",
            29,
            None,
        ),
        ("chinese", "先把手上的工作完成，然后去车站。到了请发消息！", 18, None),
        ("japanese", "朝から雨が降っています。しかし、午後は晴れるでしょう。", 17, None),
        ("mixed", "“Hello，こんにちは！” 张开手臂，and say hello to everyone.", 20, None),
        ("closers", "「次です！」\t（終わりましたか？） はい。", 16, None),
        ("linebreaks", "line one\nline two；第三行\n終わり。", 12, None),
        ("unbroken", "Supercalifragilisticexpialidocious" * 3, 13, None),
        ("long_cjk", "这样一段相当长的字幕文本需要逐字分割" * 6, 16, None),
        ("emoji", "👩🏽‍💻 works with 👨‍👩‍👧‍👦, 🇯🇵 ❤️ and 👍🏾.", 16, None),
        ("combining", "Cafe\u0301 is open. cafe\u0301 cafe\u0301", 7, None),
        ("measured_width", "wide words 这里和日本語、then more words 👩🏽‍💻.", 48, 9.0),
        ("tiny_width", "漢字", 8, 0.5),
        ("invalid_width", "Hello", 48, 0.0),
        ("invalid_units", "Hello", 3, None),
    ]
    data = []
    for name, text, maximum, width in cases:
        record = {"name": name, "text": text, "max_units": maximum}
        kwargs = {}
        if width is not None:
            kwargs = {"max_width": width, "measure": len}
            record.update(max_width=width, measure="unicode_codepoint_count")
        try:
            cues = SubtitleSplitter(maximum).split(text, **kwargs)
        except ASRError as error:
            record.update(error_record(error))
        else:
            if text.strip():
                assert text == "".join(cue.text for cue in cues)
                assert all(text[cue.start : cue.end] == cue.text for cue in cues)
            record.update(ok=True, cues=[cue.to_dict() for cue in cues])
        data.append(record)
    write_json(TEXT / "subtitle_splitter.json", data)
    return len(data)


def generated_bytes():
    return sum(path.stat().st_size for root in (FIXTURES, TEXT)
               for path in root.rglob("*") if path.is_file())


def main():
    if np.__version__.split(".", 1)[0] != "2":
        raise RuntimeError("These reduction fixtures require NumPy 2.x")
    for generate in (
        resampling,
        smart_turn,
        reductions,
        windows,
        complete_cases,
        sequences,
        subtitles,
    ):
        print(f"{generate.__name__}: {generate()}")
    size = generated_bytes()
    print(f"rust/testdata/fixtures + text: {size} bytes")
    return int(size > 5_000_000)


if __name__ == "__main__":
    raise SystemExit(main())
