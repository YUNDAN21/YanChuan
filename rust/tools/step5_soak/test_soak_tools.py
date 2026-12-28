"""Silent, synthetic acceptance checks for the step 5 tools."""

import itertools
import json
import math
import subprocess
import sys
import wave
from pathlib import Path
from types import SimpleNamespace

import numpy as np
import pytest
import soundfile as sf
from analyze_soak import (
    MIB,
    check,
    edit_distance,
    performance_checks,
    quality_checks,
    resource_checks,
    score_transcript,
    slope,
)
from build_soak_audio import build
from py_paced_backend import PacedFileCapture, RepeatService

HERE = Path(__file__).resolve().parent


def write_wav(path, seconds=10, offset=0):
    path.parent.mkdir(parents=True, exist_ok=True)
    values = (np.arange(seconds * 16000) % 32760 + offset).astype("<i2")
    with wave.open(str(path), "wb") as stream:
        stream.setparams((1, 2, 16000, 0, "NONE", "not compressed"))
        stream.writeframes(values.tobytes())
    return values


def test_master_deterministic(tmp_path):
    samples = tmp_path / "samples"
    for relative in (
        "asr_zh.wav",
        "fleurs/zh/0000.wav",
        "fleurs/zh/0001.wav",
        "fleurs/en/0000.wav",
    ):
        write_wav(samples / relative, 10)
    float_path = samples / "fleurs/en/0000.wav"
    sf.write(
        float_path,
        np.tile(np.array([-1.0, -0.5, 0.5, 1.0], dtype=np.float32), 40000),
        16000,
        subtype="FLOAT",
    )
    corpus = {
        "samples": [
            {"path": "data/samples/" + path, "reference": path}
            for path in ("fleurs/zh/0000.wav", "fleurs/zh/0001.wav", "fleurs/en/0000.wav")
        ]
    }
    first = build(samples, corpus, tmp_path / "one", zh_count=2, en_count=1)
    second = build(samples, corpus, tmp_path / "two", zh_count=2, en_count=1)
    assert first == second
    for name in ("master.wav", "manifest.json"):
        assert (tmp_path / "one" / name).read_bytes() == (tmp_path / "two" / name).read_bytes()
    assert len(first["segments"]) == 4
    segment = next(row for row in first["segments"] if row["source"].endswith("en/0000.wav"))
    with wave.open(str(tmp_path / "one/master.wav"), "rb") as stream:
        stream.setpos(segment["start_frame"])
        np.testing.assert_array_equal(
            np.frombuffer(stream.readframes(4), dtype="<i2"), [-32768, -16384, 16384, 32767]
        )
    assert sum(row["reference"] is None for row in first["segments"]) == 1
    for left, right in itertools.pairwise(first["segments"]):
        assert 0.8 <= right["start_seconds"] - left["end_seconds"] <= 2.5


class Recording:
    def __init__(self):
        self.bytes = bytearray()
        self.finished = False

    def append_pcm(self, data):
        self.bytes.extend(data)

    def finish(self):
        self.finished = True


def test_pacing_loop_recording_and_frozen_stop(tmp_path):
    path = tmp_path / "input.wav"
    values = write_wav(path)
    clock = [0.0]
    recording = Recording()
    capture = PacedFileCapture(path, speed=2, loops=2, recording=recording, clock=lambda: clock[0])
    capture.start()
    clock[0] = 5.25
    assert capture.status()["duration_seconds"] == 10.5
    assert capture.status()["state"] == "recording"
    expected = np.concatenate((values[-8000:], values[:8000])).astype(np.float32) / 32768
    np.testing.assert_array_equal(capture.window(9.5, 10.5).samples, expected)
    capture.heartbeat()
    assert len(recording.bytes) == 105 * 1600 * 2
    capture.request_stop()
    clock[0] = 20
    assert capture.status()["duration_seconds"] == 10.5
    assert capture.status()["state"] == "stopped"
    capture.close()
    assert recording.finished
    assert recording.bytes == values.tobytes() + values[:8000].tobytes()


def test_natural_end_and_immediate(tmp_path):
    path = tmp_path / "input.wav"
    values = write_wav(path)
    for speed in (None, 3):
        clock = [0.0]
        recording = Recording()
        capture = PacedFileCapture(
            path, speed=speed, loops=2, clock=lambda clock=clock: clock[0], recording=recording
        )
        capture.start()
        clock[0] = 10
        assert capture.status()["state"] == "stopped"
        assert capture.status()["duration_seconds"] == 20
        capture.close()
        assert recording.bytes == values.tobytes() * 2


def test_wire_hello_shutdown(tmp_path):
    path = tmp_path / "input.wav"
    write_wav(path)
    root = tmp_path / "isolated"
    (root / "data").mkdir(parents=True)
    (root / "data/meeting-settings.json").write_text(
        '{"automatic_summary": false}', encoding="utf-8"
    )
    proc = subprocess.run(
        [
            sys.executable,
            str(HERE / "py_paced_backend.py"),
            "--root",
            str(root),
            "--verify-pcm",
            str(path),
            "--verify-speed",
            "12",
            "--verify-loops",
            "2",
            "--verify-repeat",
            "2",
        ],
        input='{"id":1,"method":"hello"}\n{"id":2,"method":"shutdown"}\n',
        encoding="utf-8",
        capture_output=True,
        timeout=30,
        check=True,
    )
    rows = [json.loads(line) for line in proc.stdout.splitlines()]
    responses = {row["id"]: row for row in rows if row["type"] == "response"}
    assert responses[1]["result"]["protocol"] == 1
    assert responses[2]["result"]["closed"] is True


def samples_for(function):
    return [
        {
            "seconds": t,
            "private_working_set_bytes": function(t) * MIB,
            "commit_bytes": function(t) * MIB,
            "working_set_bytes": 1000 * MIB,
            "dedicated_gpu_bytes": 2000 * MIB,
            "handles": 100,
            "threads": 20,
        }
        for t in range(0, 631, 5)
    ]


def test_resource_boundaries():
    sample = samples_for(lambda t: 1000 + t / 120)
    checks, count = resource_checks(sample, 0, 630)
    assert count == 109
    assert checks["private_working_set_bytes.slope"]["passed"] is True
    assert math.isclose(checks["private_working_set_bytes.slope"]["value"], 0.5)
    sample = samples_for(lambda t: 1000 + t / 119)
    checks, _ = resource_checks(sample, 0, 630)
    assert checks["commit_bytes.slope"]["passed"] is False
    assert slope([0, 1, 2], [7, 7.5, 8]) == 0.5
    for field, threshold in (("handles", 10), ("threads", 0), ("working_set_bytes", 128 * MIB)):
        sample = samples_for(lambda t: 1000)
        index = 120 if field != "working_set_bytes" else 60
        sample[index][field] += threshold
        checks, _ = resource_checks(sample, 0, 630)
        metric = "peak" if field == "working_set_bytes" else "increase"
        assert checks[f"{field}.{metric}"]["passed"] is True
        sample[index][field] += 1
        checks, _ = resource_checks(sample, 0, 630)
        assert checks[f"{field}.{metric}"]["passed"] is False
    sample = samples_for(lambda t: 640 if t < 490 else 672)
    checks, _ = resource_checks(sample, 0, 630)
    assert checks["commit_bytes.ratio"]["passed"] is True
    assert checks["commit_bytes.difference"]["passed"] is True
    sample = samples_for(lambda t: 640 if t < 490 else 673)
    checks, _ = resource_checks(sample, 0, 630)
    assert checks["commit_bytes.ratio"]["passed"] is False
    assert checks["commit_bytes.difference"]["passed"] is False
    for row in sample:
        row["dedicated_gpu_bytes"] = None
    checks, _ = resource_checks(sample, 0, 630)
    assert checks["dedicated_gpu_bytes.difference"]["passed"] is None


def test_rtf_lag_and_skipped_boundaries():
    def rows(last):
        return [
            {"seconds": 100, "line": "recognition lag=2.0s speed=12.00x"},
            {
                "seconds": last,
                "line": "capture ended audio=2400.0s recognized=2400.0s lag=0.0s skipped=0.0s",
            },
        ]

    # First loop crossing is 100 + 2/12 wall seconds with the sampled lag.
    # Use a boundary log exactly at 1200 recognized seconds to test the 5% limit.
    def exact(last):
        result = rows(last)
        result[0] = {"seconds": 100, "line": "recognition lag=0.0s speed=12.00x"}
        return result

    checks, _ = performance_checks(exact(205), 0, 205, 2400, 2, 12)
    assert checks["rtf_increase"]["passed"] is True
    checks, _ = performance_checks(exact(205.1), 0, 205.1, 2400, 2, 12)
    assert checks["rtf_increase"]["passed"] is False
    checks, _ = performance_checks(rows(205), 0, 205, 2400, 2, 12)
    assert checks["lag_median_seconds"]["passed"] is True
    data = rows(205)
    data[0]["line"] = "recognition lag=2.1s speed=12.00x"
    data[1]["line"] = data[1]["line"].replace("skipped=0.0", "skipped=0.1")
    checks, _ = performance_checks(data, 0, 205, 2400, 2, 12)
    assert checks["lag_median_seconds"]["passed"] is False
    assert checks["skipped_seconds"]["passed"] is False


def test_cer_thresholds_and_exclusion():
    manifest = {
        "duration_seconds": 10,
        "segments": [
            {"start_seconds": 0, "end_seconds": 4, "reference": "ABC，中文", "language": "zh"},
            {"start_seconds": 5, "end_seconds": 8, "reference": None, "language": "zh"},
        ],
    }
    entries = [
        {"start_seconds": start, "end_seconds": start + 1, "text": value}
        for start, value in ((0, "abc中文"), (5, "excluded"), (10, "ＡＢＣ中文"))
    ]
    score = score_transcript(manifest, entries, 2)
    assert score["error_rate"] == 0
    assert score["loop_rates"] == [0, 0]
    assert score["excluded_segments_per_loop"] == 1
    assert score["uncovered_reference_segments"] == 0
    common = {"hypothesis_units": 100, "first_timestamp": 0, "last_timestamp": 20}
    python = [{**common, "error_rate": 0.1}, {**common, "error_rate": 0.101}]
    rust = {**common, "error_rate": 0.102, "loop_rates": [0.1, 0.102], "empty_loops": 0}
    assert all(row["passed"] for row in quality_checks(rust, python)["checks"].values())
    rust["error_rate"] = 0.1021
    assert quality_checks(rust, python)["checks"]["cer_difference_python_1"]["passed"] is False
    python[1]["error_rate"] = 0.11
    assert quality_checks(rust, python)["checks"]["cer_difference_python_1"]["passed"] is True
    rust["loop_rates"] = [0.1, 0.1101]
    assert quality_checks(rust, python)["checks"]["cer_last_first"]["passed"] is False
    assert check(0.002, 0.002)["passed"] is True
    assert check(None, 0.002)["passed"] is None


@pytest.mark.parametrize(
    "reference,hypothesis,distance",
    [("kitten", "sitting", 3), ("", "a", 1), ("abc", "", 3), ("汉字", "汉语", 1)],
)
def test_edit_distance(reference, hypothesis, distance):
    assert edit_distance(reference, hypothesis) == distance


def test_bit_parallel_distance_matches_oracle():
    from fleurs_score import edit_distance as oracle_distance

    texts = [
        "".join(units) for length in range(5) for units in itertools.product("ab", repeat=length)
    ]
    for reference, hypothesis in itertools.product(texts, repeat=2):
        assert edit_distance(reference, hypothesis) == oracle_distance(reference, hypothesis)


def test_gpu_and_os_peak_boundaries():
    sample = samples_for(lambda t: 1000)
    for row in sample:
        if row["seconds"] >= 490:
            row["dedicated_gpu_bytes"] += 32 * MIB
        row["peak_working_set_bytes"] = 1000 * MIB
        if row["seconds"] >= 300:
            row["peak_working_set_bytes"] += 128 * MIB
    checks, _ = resource_checks(sample, 0, 630)
    assert checks["dedicated_gpu_bytes.difference"]["passed"] is True
    assert checks["working_set_bytes.peak"]["passed"] is True
    for row in sample:
        if row["seconds"] >= 490:
            row["dedicated_gpu_bytes"] += 1
        if row["seconds"] >= 300:
            row["peak_working_set_bytes"] += 1
    checks, _ = resource_checks(sample, 0, 630)
    assert checks["dedicated_gpu_bytes.difference"]["passed"] is False
    assert checks["working_set_bytes.peak"]["passed"] is False
    # A peak from startup must not be attributed to steady state.
    for row in sample:
        row["peak_working_set_bytes"] = 1500 * MIB
    checks, _ = resource_checks(sample, 0, 630)
    assert checks["working_set_bytes.peak"]["value"] == 0


def test_analyzer_summary_and_incomplete_plan(tmp_path):
    from analyze_soak import analyze, markdown
    from run_group import write_json, write_line

    manifest = {
        "duration_seconds": 1200,
        "frames": 1200 * 16000,
        "segments": [
            {"start_seconds": 0, "end_seconds": 10, "reference": "公开测试", "language": "zh"}
        ],
    }
    groups = [
        {"name": "rust-01", "variant": "rust", "repeat": 1},
        {"name": "python-01", "variant": "python", "repeat": 2},
    ]
    write_json(tmp_path / "plan.json", {"groups": groups, "loops": 2, "speed": 12})
    for group in groups:
        directory = tmp_path / group["name"]
        directory.mkdir()
        write_json(directory / "group.json", {**group, "loops": 2, "speed": 12})
        write_json(directory / "cleanup.json", {"backlog_files": [], "completed_normally": True})
        with (
            (directory / "samples.jsonl").open("w", encoding="utf-8") as samples,
            (directory / "stderr-timed.jsonl").open("w", encoding="utf-8") as stderr,
        ):
            for index in range(group["repeat"]):
                start = index * 300
                meeting = directory / f"meeting-{index + 1:02d}"
                meeting.mkdir()
                write_json(
                    meeting / "run.json",
                    {
                        "start_seconds": start,
                        "recording_seconds": start,
                        "end_seconds": start + 200,
                        "recording_frames": 2400 * 16000,
                        "errors": [],
                    },
                )
                write_json(
                    meeting / "transcript.json",
                    [
                        {"start_seconds": t, "end_seconds": t + 10, "text": "公开测试"}
                        for t in (0, 1200)
                    ],
                )
                for row in samples_for(lambda t: 1000)[:41]:
                    write_line(
                        samples,
                        {
                            **row,
                            "seconds": row["seconds"] + start,
                            "peak_working_set_bytes": 1000 * MIB,
                        },
                    )
                write_line(
                    stderr, {"seconds": start + 100, "line": "recognition lag=0.0s speed=12.00x"}
                )
                write_line(
                    stderr,
                    {
                        "seconds": start + 200,
                        "line": "capture ended audio=2400.0s recognized=2400.0s lag=0.0s skipped=0.0s",
                    },
                )
    report = analyze(tmp_path, manifest)
    assert report["status"] == "passed"
    assert len(report["runs"]) == 3
    assert len(report["sentence_alignments"]) == 3
    assert report["variant_medians"]["python"]["runs"] == 2
    assert "PASS" in markdown(report)
    path = tmp_path / "rust-01/meeting-01/run.json"
    row = json.loads(path.read_text("utf-8"))
    write_json(path, {**row, "errors": ["fixture error"]})
    assert analyze(tmp_path, manifest)["status"] == "failed"
    write_json(path, row)
    for mismatch in ({"loops":10}, {"speed":2}, {"device":"cpu"}):
        write_json(tmp_path / "plan.json", {"groups":groups, **mismatch})
        with pytest.raises(ValueError, match="does not match plan"):
            analyze(tmp_path, manifest)
    write_json(tmp_path / "plan.json", {"groups": groups, "loops": 2, "speed": 12})
    write_json(tmp_path / "manifest.json", manifest)
    subprocess.run(
        [
            sys.executable,
            "-B", "-X", "utf8", str(HERE / "analyze_soak.py"),
            "--run-dir",
            str(tmp_path),
            "--manifest",
            str(tmp_path / "manifest.json"),
        ],
        check=True,
        timeout=20,
    )
    assert json.loads((tmp_path / "summary.json").read_text("utf-8"))["status"] == "passed"
    assert "Completed meetings: 3/3" in (tmp_path / "summary.md").read_text("utf-8")
    groups.append({"name": "rust-02", "variant": "rust", "repeat": 1})
    write_json(tmp_path / "plan.json", {"groups": groups})
    report = analyze(tmp_path, manifest)
    assert report["status"] == "incomplete"
    assert report["incomplete_groups"] == ["rust-02"]


def fake_backend(root, audio):
    """Child test entry: the real service, transport and SessionRunner, with a fake recognizer."""
    from livecaptions_backend.__main__ import serve
    from livecaptions_service import DesktopRuntime
    from py_paced_backend import service_from_pcm

    from livecaptions_asr.results import Sentence, StreamEvent

    class FakeStream:
        def __init__(self):
            self.frames = 0
            self.closed = False

        def feed(self, samples, *, emit_partial):
            self.frames += len(samples)
            return []

        def finish(self):
            self.closed = True
            return [
                StreamEvent(
                    "sentence",
                    sentence=Sentence(0, 0, self.frames / 16000, "测试完成", (0,), "end"),
                )
            ]

        def cancel(self):
            self.closed = True

    class FakeRecognizer:
        def prepare(self, **_):
            pass

        def create_stream(self, **_):
            return FakeStream()

    def factory(root, *, observer):
        runtime = DesktopRuntime(root)
        runtime.recognizer = FakeRecognizer
        runtime._segmenter = object

        def create(observe):
            return service_from_pcm(
                root, audio, observer=observe, runtime=runtime, speed=1000, loops=2
            )

        return RepeatService(create, observer, 3)

    # The wire protocol is UTF-8 regardless of the console code page (e.g. cp936).
    sys.stdin.reconfigure(encoding="utf-8")
    sys.stdout.reconfigure(encoding="utf-8")
    serve(sys.stdin, sys.stdout, root, service_factory=factory)


def test_repeat_gate_waits_for_matching_finished_and_keeps_failed_starts_available():
    class Service:
        def __init__(self, publish):
            self.publish = publish
            self.started = 0

        def start(self, mode, **params):
            if params.get("fail"):
                raise ValueError("start failed")
            self.started += 1
            return {"session_id": str(self.started)}

    repeat = RepeatService(Service, lambda _: None, 2)
    with pytest.raises(ValueError, match="start failed"):
        repeat.start(fail=True)
    assert repeat.start()["session_id"] == "1"
    repeat.publish(SimpleNamespace(name="finished", session_id="unrelated"))
    with pytest.raises(RuntimeError, match="请等待当前回放会议结束"):
        repeat.start()
    repeat.publish(SimpleNamespace(name="finished", session_id="1"))
    assert repeat.started == 1
    assert repeat.start()["session_id"] == "2"
    with pytest.raises(RuntimeError, match="请等待当前回放会议结束"):
        repeat.start()
    repeat.publish(SimpleNamespace(name="finished", session_id="2"))
    with pytest.raises(RuntimeError, match="已达到验证会议场数"):
        repeat.start()


def test_repeat_group_with_fake_recognizer(tmp_path):
    from run_group import Backend, run_meetings, write_json

    class NullSampler:
        def phase(self, recording=None):
            pass

    root = tmp_path / "isolated"
    (root / "data").mkdir(parents=True)
    write_json(
        root / "data/meeting-settings.json",
        {"automatic_summary": False, "recording_retention": "all"},
    )
    write_json(root / "data/caption-settings.json", {"enabled": False})
    source = tmp_path / "input.wav"
    pcm = write_wav(source, offset=-16000).tobytes()
    output = tmp_path / "output"
    output.mkdir()
    backend = Backend(
        [
            sys.executable,
            str(HERE / "test_soak_tools.py"),
            "--fake-backend",
            str(root),
            str(source),
        ],
        output,
    )
    try:
        assert backend.request("hello")["protocol"] == 1
        meetings = run_meetings(backend, NullSampler(), 20, 1000, 3, root)
        with pytest.raises(RuntimeError, match="request_failed.*已达到验证会议场数"):
            backend.request("session.start")
        assert backend.request("shutdown")["closed"]
        assert backend.process.wait(timeout=15) == 0
    finally:
        backend.close()
    requests = [
        json.loads(line)["message"]["method"]
        for line in (output / "requests.jsonl").read_text("utf-8").splitlines()
    ]
    assert requests == [
        "hello",
        *(["session.start", "snapshot", "meetings.export"] * 3),
        "session.start",
        "shutdown",
    ]
    assert len({run["session_id"] for run in meetings}) == 3
    assert len({run["meeting_directory"] for run in meetings}) == 3
    for index in range(1, 4):
        directory = output / f"meeting-{index:02d}"
        metadata = json.loads((directory / "run.json").read_text("utf-8"))
        entries = json.loads((directory / "transcript.json").read_text("utf-8"))
        assert metadata["recording_frames"] == 20 * 16000
        with wave.open(metadata["recording_path"], "rb") as recording:
            assert recording.readframes(recording.getnframes()) == pcm * 2
        assert entries[0]["text"] == "测试完成"
        assert entries[0]["end_seconds"] == 20


if __name__ == "__main__" and sys.argv[1] == "--fake-backend":
    fake_backend(Path(sys.argv[2]), Path(sys.argv[3]))
