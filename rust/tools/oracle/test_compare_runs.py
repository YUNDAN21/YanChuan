import json
import subprocess
import sys

import pytest
from compare_runs import compare
from oracle_common import TOOLS, write_array

# isort: split
import numpy as np

META = {
    "kind": "meta",
    "case": "C1",
    "mode": "M1",
    "language": "zh",
    "device": "cpu",
    "threads": 4,
    "sample_rate": 16000,
    "input": "test.wav",
    "input_samples": 4,
    "appended_silence_samples": 2,
    "packet_samples": 1600,
    "python": "3.12.14",
    "pcm_source": "recorded",
    "numpy": "2.5.4",
    "onnxruntime": "1.31.1",
    "crispasr_version": "0.8.45",
}
END = {"kind": "end", "ok": True}
WINDOW = {
    "kind": "window",
    "segment_id": 0,
    "start": 0.0,
    "end": 0.3,
    "final": False,
    "boundary": "partial",
    "emit_partial": True,
}
ASR = {"kind": "asr", "start_sample": 0, "end_sample": 4800, "text": "你好", "language": "zh"}
EVENT = {
    "kind": "event",
    "event": "sentence",
    "start_seconds": 0.0,
    "end_seconds": 0.3,
    "text": "你好",
}


@pytest.fixture
def runs(tmp_path):
    def write(left=(), right=(), *, metas=(META, META), ends=(END, END)):
        paths = []
        for side, meta, rows, end in zip(
            ("left", "right"), metas, (left, right), ends, strict=True
        ):
            path = tmp_path / f"{side}.jsonl"
            records = (meta, *rows, end) if end is not None else (meta, *rows)
            path.write_text(
                "".join(
                    (row if isinstance(row, str) else json.dumps(row, ensure_ascii=False)) + "\n"
                    for row in records
                ),
                encoding="utf-8",
            )
            paths.append(path)
        return paths

    return write


def features(path, *probes, value=0):
    for probe in probes:
        write_array(
            path.parent / "features" / f"{path.stem}__probe{probe}.f32",
            np.full((1, 80, 800), value),
            "f32",
        )


def endpoint(probe, frame, probability):
    return {
        "kind": "endpoint",
        "probe": probe,
        "frame": frame,
        "context_start": 0,
        "context_samples": (frame + 1) * 512,
        "p": probability,
    }


def rejected(paths, kind, **options):
    result = compare(*paths, **options)
    assert not result["match"]
    diff = result["first_difference"]
    assert diff["kind"] == kind
    assert diff["classification"] == "unexplained"
    return diff


def test_end_matches_success_and_identical_error(runs):
    assert compare(*runs())["exact_match"]
    failure = {"kind": "end", "ok": False, "error_code": "invalid_audio", "error_message": "原文"}
    assert compare(*runs(ends=(failure, failure)))["exact_match"]


@pytest.mark.parametrize(
    "changed",
    [
        {"ok": False},
        {"ok": None},
        {"error_code": None},
        {"error_message": None},
        {"error_message": "错误"},
    ],
)
def test_end_compares_each_field_and_missing_is_distinct(runs, changed):
    field = next(iter(changed))
    left = (
        END if field == "ok" else {**END, "ok": False, "error_code": "bad", "error_message": "原文"}
    )
    right = {**left, **changed}
    if field != "ok" and changed[field] is None:
        left.pop(field)
    diff = rejected(runs(ends=(left, right)), "end")
    assert field in diff["reason"]
    assert diff["line"] == 2
    assert json.loads(diff["right_raw"]) == right


def test_missing_ok_is_distinct_from_false_and_from_another_missing_ok(runs):
    missing = {"kind": "end"}
    for right in ({"kind": "end", "ok": False}, missing):
        assert "ok" in rejected(runs(ends=(missing, right)), "end")["reason"]


@pytest.mark.parametrize(
    ("a", "b"),
    [
        ("1", "1.0"),
        ("0.30000000000000004", "0.3"),
        ("1e-2", "0.01"),
        ("-0", "0"),
        ("1e-2", "1E-2"),
        ("0.30000000000000000", "0.3"),
    ],
)
def test_exact_json_numbers_preserve_token_and_raw_lines(runs, a, b):
    left = '{"kind":"event","event":"sentence","start_seconds":' + a + ',"nested":[{"end":-0}]}'
    right = left.replace('"start_seconds":' + a, '"start_seconds":' + b)
    assert compare(*runs([left], [left]))["exact_match"]
    diff = rejected(runs([left], [right]), "event")
    assert (diff["line"], diff["left_raw"], diff["right_raw"]) == (2, left, right)


def test_meta_whitelist_accepts_version_values_and_reports_ignored_fields(runs):
    other = {**META, "timing": 1, "private_tag": 2, "rust_version": "1", "numpy_version": None}
    other.pop("python")
    other.pop("numpy")
    older = {**META, "duration_seconds": 12}
    older.pop("sample_rate")
    result = compare(*runs(metas=(older, other)))
    assert result["exact_match"]
    assert result["ignored_meta_fields"] == {
        "left": ["duration_seconds"],
        "right": ["private_tag", "timing"],
    }


@pytest.mark.parametrize(
    "field",
    [
        "case",
        "mode",
        "language",
        "input",
        "device",
        "threads",
        "sample_rate",
        "input_samples",
        "appended_silence_samples",
        "packet_samples",
    ],
)
def test_meta_behavior_fields_must_match(runs, field):
    assert field in rejected(runs(metas=(META, {**META, field: "changed"})), "meta")["reason"]


def test_ignore_meta_only_skips_named_behavior_fields(runs):
    other = {**META, "mode": "M2", "packet_samples": 511}
    paths = runs([WINDOW], [WINDOW], metas=(META, other))
    assert "mode" in rejected(paths, "meta", ignore_meta=("packet_samples",))["reason"]
    ignored = ("mode", "packet_samples")
    result = compare(*paths, ignore_meta=ignored, require_nonempty=True)
    assert result["exact_match"]
    assert result["ignored_meta_fields"]["right"] == sorted(ignored)
    paths = runs([WINDOW], [WINDOW], metas=(META, {**other, "threads": 8}))
    assert "threads" in rejected(paths, "meta", ignore_meta=ignored)["reason"]
    with pytest.raises(ValueError, match="unknown --ignore-meta fields"):
        compare(*paths, ignore_meta=("rust_version",))


@pytest.mark.parametrize(
    "field", ["python", "numpy", "onnxruntime", "crispasr_version", "ort_version"]
)
def test_meta_version_presence_is_required(runs, field):
    left = {**META, "ort_version": "1"}
    right = {**left, "crispasr_version": "different"}
    assert compare(*runs(metas=(left, right)))["exact_match"]
    right.pop(field)
    assert "version" in rejected(runs(metas=(left, right)), "meta")["reason"]


def test_pcm_sidecar_and_explicit_precedence(runs, tmp_path):
    left = {"kind": "vad", "frame": 0, "p": 0.1}
    right = {**left, "p": 0.100001}
    paths = runs([left], [right])
    for path in paths:
        np.zeros(6, dtype="<f4").tofile(path.with_suffix(".f32"))
    assert compare(*paths)["pcm_identity"] == "bitwise_equal"
    rejected(paths, "vad")
    explicit = tmp_path / "override.f32"
    np.array([-0.0, 0.0, 0.0, 0.0], dtype="<f4").tofile(explicit)
    result = compare(*paths, right_pcm=explicit)
    assert result["match"] and not result["exact_match"] and result["pcm_identity"] == "different"
    np.zeros(5, dtype="<f4").tofile(explicit)
    with pytest.raises(ValueError, match="PCM length"):
        compare(*paths, right_pcm=explicit)


def test_unknown_pcm_requires_exact_vad_probability(runs):
    vad = {"kind": "vad", "frame": 0, "p": 0.12}
    assert compare(*runs([vad], [vad]))["pcm_identity"] == "unknown"
    rejected(runs([vad], [{**vad, "p": 0.12000001}]), "vad")


def test_empty_guard_and_missing_terminal_on_either_side(runs):
    assert compare(*runs())["exact_match"]
    rejected(runs(), "end", require_nonempty=True)
    assert compare(*runs([WINDOW], [WINDOW]), require_nonempty=True)["exact_match"]
    for ends in ((None, END), (END, None), (None, None)):
        assert "terminal" in rejected(runs(ends=ends), "end")["reason"]


@pytest.mark.parametrize("record", [WINDOW, ASR, EVENT])
def test_output_kinds_must_exist_on_both_sides(runs, record):
    assert compare(*runs([record], [record]))["exact_match"]
    for pair in (([record], []), ([], [record])):
        assert "only one side" in rejected(runs(*pair), record["kind"])["reason"]


def test_all_feature_probes_compared_and_record_counts_agree(runs):
    entries = [endpoint(probe, probe, 0.2) for probe in range(5)]
    paths = runs(entries, entries)
    for path in paths:
        features(path, *range(5))
    result = compare(*paths)
    assert result["exact_match"]
    assert [item["probe"] for item in result["features"]] == list(range(5))
    features(paths[1], 4, value=1e-6)
    result = compare(*paths)
    assert result["match"] and not result["exact_match"]
    features(paths[1], 4, value=2e-5)
    diff = rejected(paths, "features")
    assert (diff["probe"], diff["line"], diff["first_index"]) == (4, 6, [0, 0, 0])
    assert json.loads(diff["left_raw"])["probe"] == 4
    (paths[1].parent / "features/right__probe4.f32").unlink()
    assert "missing" in rejected(paths, "features")["reason"]


def test_equal_feature_counts_with_unpaired_probes_fail(runs):
    entries = [endpoint(probe, probe, 0.2) for probe in range(5)]
    paths = runs(entries, entries)
    features(paths[0], 0, 1, 2, 3)
    features(paths[1], 0, 1, 2, 4)
    assert rejected(paths, "features")["probe"] == 3


def test_endpoint_tolerance_and_threshold_without_window(runs):
    paths = runs([endpoint(0, 0, 0.4)], [endpoint(0, 0, 0.4001)])
    for path in paths:
        features(path, 0)
    result = compare(*paths)
    assert result["match"] and not result["exact_match"]
    rejected(runs([endpoint(0, 0, 0.4)], [endpoint(0, 0, 0.4002)]), "endpoint")
    rejected(runs([endpoint(0, 0, 0.4998)], [endpoint(0, 0, 0.5002)]), "endpoint")


def semantic_window():
    # 19 silent frames after voiced frame 10, followed by two other frames in the feed.
    return {
        **WINDOW,
        "final": True,
        "boundary": "semantic_endpoint",
        "end": (11 * 512 + 3200) / 16000,
    }


def test_legacy_endpoint_flip_at_the_trigger_frame_after_feed_buffering(runs):
    window = semantic_window()
    right_window = {**window, "final": False, "boundary": "partial", "end": 1.1}
    tail = [{"kind": "vad", "frame": frame, "p": 0.1} for frame in (30, 31)]
    paths = runs(
        [endpoint(0, 29, 0.5004), *tail, window],
        [endpoint(0, 29, 0.4996), *tail, right_window],
    )
    for path in paths:
        features(path, 0)
    diff = compare(*paths)["first_difference"]
    assert (diff["line"], diff["kind"], diff["classification"]) == (5, "window", "explainable_flip")
    assert diff["threshold_evidence"] == [
        {
            "kind": "endpoint",
            "frame": 29,
            "probe": 0,
            "left": "0.5004",
            "right": "0.4996",
            "threshold": 0.5,
        }
    ]
    assert diff["preceding_probability_difference"]["line"] == 2


@pytest.mark.parametrize(
    ("frame", "p", "q"),
    [
        (28, 0.5004, 0.4996),
        (29, 0.5004, 0.5002),
        (29, 0.501, 0.4996),
    ],
)
def test_near_endpoint_without_exact_frame_and_two_sided_crossing_fails(runs, frame, p, q):
    window = semantic_window()
    paths = runs(
        [endpoint(0, frame, p), window],
        [endpoint(0, frame, q), {**window, "end": 1.1}],
    )
    for path in paths:
        features(path, 0)
    rejected(paths, "endpoint")


def test_vad_flip_only_for_causal_start_frame_and_correct_threshold_side(runs):
    p = {"kind": "vad", "frame": 10, "p": 0.5}
    q = {**p, "p": 0.49995}
    a = {**WINDOW, "start": 0.12, "start_vad_frame": 10}
    b = {**WINDOW, "start": 0.152, "start_vad_frame": 11}
    diff = compare(*runs([p, a], [q, b]))["first_difference"]
    assert diff["classification"] == "explainable_flip"
    assert diff["threshold_evidence"][0]["boundary_field"] == "start"
    rejected(runs([p, {**a, "start_vad_frame": 9}], [q, b]), "vad")
    rejected(runs([p, a], [{**q, "p": 0.4999}, b]), "vad")
    rejected(runs([q, a], [p, b]), "vad")


@pytest.mark.parametrize(
    ("record", "change"),
    [
        (ASR, {"text": "你好。"}),
        (ASR, {"language": "en"}),
        (EVENT, {"text": "你好。"}),
        (EVENT, {"end_seconds": 0.30000000000000004}),
    ],
)
def test_asr_and_event_differences_are_never_flips(runs, record, change):
    # A matching, near-threshold frame in the same window may not explain content.
    vad = {"kind": "vad", "frame": 0, "p": 0.50001}
    rejected(runs([vad, WINDOW, record], [vad, WINDOW, {**record, **change}]), record["kind"])


def test_m5_rms_requires_crossing_on_the_selected_frame(runs):
    m5 = {**META, "mode": "M5"}
    a = {
        "kind": "chunk",
        "index": 0,
        "start": 0.0,
        "end": 18.0,
        "boundary": "pause",
        "rms_frames": {"286400": 0.0029995},
    }
    b = {**a, "end": 20.0, "boundary": "max_duration", "rms_frames": {"286400": 0.003}}
    both = (m5, m5)
    diff = compare(*runs([a], [b], metas=both))["first_difference"]
    assert diff["classification"] == "explainable_flip"
    assert diff["threshold_evidence"][0]["sample"] == 286400
    for invalid in ({"286400": 0.0029996}, {"284800": 0.003}, {"286400": 0.003001}):
        rejected(runs([a], [{**b, "rms_frames": invalid}], metas=both), "chunk")
    rejected(runs([a], [b]), "chunk")


def test_m5_rms_can_use_actual_sidecars_at_common_boundary(runs):
    m5 = {**META, "mode": "M5", "input_samples": 320000, "appended_silence_samples": 0}
    a = {"kind": "chunk", "index": 0, "start": 0.0, "end": 20.0, "boundary": "pause"}
    b = {**a, "boundary": "max_duration"}
    paths = runs([a], [b], metas=(m5, m5))
    for path, value in zip(paths, (0.0029995, 0.0030005), strict=True):
        np.full(320000, value, dtype="<f4").tofile(path.with_suffix(".f32"))
    assert compare(*paths)["first_difference"]["classification"] == "explainable_flip"
    rejected(runs([a], [{**a, "end": 19.9}], metas=(m5, m5)), "chunk")


def test_first_unexplained_record_wins_and_cli_prints_the_original_lines(runs):
    a = '{"kind":"event","event":"sentence","end_seconds":1}'
    b = '{"kind":"event","event":"sentence","end_seconds":1.0}'
    paths = runs([a], [b], ends=(END, {**END, "error_message": "later"}))
    process = subprocess.run(
        [sys.executable, str(TOOLS / "compare_runs.py"), *map(str, paths)],
        check=False,
        capture_output=True,
        text=True,
        encoding="utf-8",
    )
    assert process.returncode == 1
    assert "第 2 行（event，不可解释）" in process.stdout
    assert f"左侧原文 {a}" in process.stdout
    assert f"右侧原文 {b}" in process.stdout
    assert "end_seconds" in process.stdout


def test_malformed_feature_reports_probe_and_does_not_overtake_earlier_record(runs):
    row = endpoint(0, 0, 0.2)
    paths = runs([ASR, row], [ASR, row])
    for path in paths:
        features(path, 0)
    (paths[1].parent / "features/right__probe0.f32").write_bytes(b"x")
    assert "invalid feature byte length" in rejected(paths, "features")["reason"]
    paths = runs([ASR, row], [{**ASR, "language": "en"}, row])
    diff = rejected(paths, "asr")
    assert diff["line"] == 2


def test_legacy_rate_default_does_not_hide_missing_rust_meta(runs):
    other = {**META, "rust_version": "1"}
    other.pop("python")
    assert compare(*runs(metas=(META, other)))["exact_match"]
    other.pop("sample_rate")
    assert "sample_rate" in rejected(runs(metas=(META, other)), "meta")["reason"]


def test_same_path_and_unattributed_pcm(runs):
    from compare_runs import load_pcm
    paths = runs()
    with pytest.raises(ValueError, match="itself"):
        compare(paths[0], paths[0])
    np.ones(6, dtype="<f4").tofile(paths[0].with_suffix(".f32"))
    historical = {k:v for k,v in META.items() if k != "pcm_source"}
    assert load_pcm(paths[0], historical, None) is None


def test_matrix_reuse_checks_identity_body_and_actual_pcm(tmp_path):
    from compare_runs import load_pcm
    from run_case import Trace
    from run_matrix import run_result
    path = tmp_path / "sample.v2.jsonl"
    path.write_text(json.dumps(END))
    assert run_result(path, False)[0] != "passed"
    trace = Trace.__new__(Trace)
    trace.destination = path
    trace.meta = dict(META)
    trace.records = [{"kind":"vad", "frame":0, "p":0.5}, END]
    for sample in (0.1, 0.2):
        trace.pcm = [np.full(6, sample, dtype="<f4")]
        trace.save()
        assert run_result(path, False, {"device":"cpu"})[0] == "passed"
        assert run_result(path, False, {"device":"vulkan"})[0] == "wrong_scenario"
        np.testing.assert_array_equal(load_pcm(path, trace.meta, None), trace.pcm[0])
    trace.records = [{"kind": "vad"}, END]
    trace.save()
    assert run_result(path, False)[0] == "invalid_record"
    trace.records = [
        {"kind": "vad", "frame": 0, "p": 0.5},
        {"kind": "endpoint", "probe": 0, "frame": 0, "p": 0.6}, END,
    ]
    trace.save()
    assert run_result(path, False)[0] != "passed"
    trace.feature(0, np.zeros((1, 80, 800), dtype=np.float32))
    assert run_result(path, False)[0] == "passed"
    trace.records = [{"kind":"end","ok":False,"error_code":"audio_too_short"}]
    trace.save()
    assert run_result(path, True)[0] == "expected_error"
    path.with_suffix(".jsonl.tmp").write_text("pending", "utf-8")
    assert run_result(path, True)[0] == "incomplete_record"
    with pytest.raises(ValueError, match="incomplete"):
        compare(path, path)


def test_generation_budget_excludes_independently_generated_inputs(tmp_path, monkeypatch):
    import make_fixtures
    for name in ("fixtures", "text", "synthetic"):
        folder = tmp_path / name
        folder.mkdir()
        (folder / "fixture").write_bytes(b"123")
        monkeypatch.setattr(make_fixtures, name.upper(), folder, raising=False)
    assert make_fixtures.generated_bytes() == 6
