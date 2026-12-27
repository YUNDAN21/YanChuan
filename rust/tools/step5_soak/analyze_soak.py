"""Evaluate step 5 soak measurements and transcription agreement."""

import argparse
import itertools
import json
import math
import re
import statistics as stats
import sys
from collections import defaultdict
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "oracle"))
from fleurs_score import normalize

MIB = 1024 * 1024
LAG = re.compile(r"recognition lag=([\d.]+)s speed=([\d.]+)x")
END = re.compile(
    r"capture ended audio=([\d.]+)s recognized=([\d.]+)s lag=([\d.]+)s skipped=([\d.]+)s"
)


def load(path):
    return json.loads(path.read_text("utf-8"))


def lines(path):
    return [json.loads(line) for line in path.read_text("utf-8").splitlines() if line]


def check(value, limit, *, absolute=False):
    if value is None or not math.isfinite(value):
        return {"value": None, "limit": limit, "passed": None}
    measured = abs(value) if absolute else value
    return {
        "value": value,
        "limit": limit,
        "passed": measured <= limit or math.isclose(measured, limit, rel_tol=0, abs_tol=1e-12),
    }


def slope(times, values):
    t_mean, v_mean = stats.mean(times), stats.mean(values)
    variance = sum((t - t_mean) ** 2 for t in times)
    return sum((t - t_mean) * (v - v_mean) for t, v in zip(times, values, strict=True)) / variance


RESOURCE_LIMITS = {
    "private_working_set_bytes": {"slope": 0.5, "ratio": 1.05, "difference": 32, "peak": 128},
    "commit_bytes": {"slope": 0.5, "ratio": 1.05, "difference": 32, "peak": 128},
    "working_set_bytes": {"peak": 128},
    "dedicated_gpu_bytes": {"difference": 32, "peak": 128},
    "handles": {"increase": 10},
    "threads": {"increase": 0},
}


def steady_samples(samples, start, end):
    return sorted(
        (row for row in samples if start + 60 <= row["seconds"] <= end - 30),
        key=lambda row: row["seconds"],
    )


def resource_checks(samples, start, end):
    steady = steady_samples(samples, start, end)
    times = [(row["seconds"] - start) / 60 for row in steady]
    # Windows are the first and last 20% of elapsed steady-state time.
    width = (end - start - 90) / 60 * 0.2
    results = {}
    for field, limits in RESOURCE_LIMITS.items():
        values = [row.get(field) for row in steady]
        measured = {}
        usable = (
            len(values) >= 2
            and len(set(times)) >= 2
            and all(value is not None and math.isfinite(value) for value in values)
        )
        if usable and field in ("handles", "threads"):
            measured["increase"] = values[-1] - values[0]
        elif usable:
            values = [value / MIB for value in values]
            earlier = [v for t, v in zip(times, values, strict=True) if t <= 1 + width]
            later = [
                v
                for t, v in zip(times, values, strict=True)
                if t >= (end - start - 30) / 60 - width
            ]
            early = stats.mean(earlier) if earlier else None
            late = stats.mean(later) if later else None
            peak = max(values)
            if field == "working_set_bytes":
                # OS peak is process-lifetime high water, not reset by each meeting. Only an
                # increase observed within steady state can attribute a new high water to it.
                high_water = [row.get("peak_working_set_bytes") for row in steady]
                if (
                    all(value is not None for value in high_water)
                    and max(high_water) > high_water[0]
                ):
                    peak = max(peak, max(high_water) / MIB)
            measured["peak"] = peak - stats.median(values)
            if "slope" in limits:
                measured["slope"] = slope(times, values)
            if "ratio" in limits and early is not None and late is not None:
                measured["ratio"] = late / early if early else (1.0 if late == 0 else None)
            if "difference" in limits and early is not None and late is not None:
                measured["difference"] = late - early
        for metric, limit in limits.items():
            results[f"{field}.{metric}"] = check(
                measured.get(metric), limit, absolute=field == "threads"
            )
    return results, len(steady)


def resource_statistics(samples, start, end):
    steady = steady_samples(samples, start, end)
    result = {}
    for field in RESOURCE_LIMITS:
        values = [row[field] for row in steady if row.get(field) is not None]
        result[field] = {
            "samples": len(values),
            "median": stats.median(values) if values else None,
            "maximum": max(values) if values else None,
        }
    stamps = [start + 60, *(row["seconds"] for row in steady), end - 30] if steady else []
    gaps = [b - a for a, b in itertools.pairwise(stamps)]
    return {"fields": result, "max_sample_gap_seconds": max(gaps, default=None)}


def interpolate(points, target):
    for (left_t, left_x), (right_t, right_x) in itertools.pairwise(points):
        if left_x <= target <= right_x and right_x > left_x:
            return left_t + (right_t - left_t) * (target - left_x) / (right_x - left_x)
    return None


def performance_checks(stderr, start, end, duration, loops, speed, *, capture_end=None):
    lag_rows = []
    end_rows = []
    for row in stderr:
        stamp = row["seconds"]
        if not start <= stamp <= end:
            continue
        if match := LAG.search(row["line"]):
            lag_rows.append((stamp, *map(float, match.groups())))
        if match := END.search(row["line"]):
            end_rows.append((stamp, *map(float, match.groups())))
    if capture_end is not None:
        match = END.search(capture_end["line"])
        end_rows = [(capture_end["seconds"], *map(float, match.groups()))]
    steady_lags = [lag for stamp, lag, _ in lag_rows if start + 60 <= stamp <= end - 30]
    skipped = end_rows[0][-1] if len(end_rows) == 1 else None
    checks = {
        "lag_median_seconds": check(stats.median(steady_lags) if steady_lags else None, 2),
        "skipped_seconds": check(skipped, 0, absolute=True),
    }
    # Reconstruct recognized audio positions from the paced clock and sampled lag. Interpolate
    # the wall-clock times at each loop boundary. This is effective (paced) RTF including waits.
    # The existing production diagnostics do not report pure per-loop inference time.
    points = [(start, 0.0)]
    points.extend(
        (stamp, max(0, min(duration, (stamp - start) * speed) - lag)) for stamp, lag, _ in lag_rows
    )
    if len(end_rows) == 1:
        stamp, audio, recognized, _, _ = end_rows[0]
        checks["audio_completion_seconds"] = check(audio - duration, 0.11, absolute=True)
        checks["recognition_completion_seconds"] = check(recognized - duration, 0.11, absolute=True)
        if checks["recognition_completion_seconds"]["passed"]:
            points.append((stamp, duration))
    else:
        checks["audio_completion_seconds"] = check(None, 0.11)
        checks["recognition_completion_seconds"] = check(None, 0.11)
    loop_seconds = duration / loops
    boundaries = [start] + [interpolate(points, i * loop_seconds) for i in range(1, loops)]
    boundaries.append(points[-1][0] if points[-1][1] == duration else None)
    rtf = [
        (b - a) / loop_seconds if a is not None and b is not None else None
        for a, b in itertools.pairwise(boundaries)
    ]
    increase = (
        rtf[-1] / rtf[0] - 1 if lag_rows and loops >= 2 and rtf[0] and rtf[-1] is not None else None
    )
    checks["rtf_increase"] = check(increase, 0.05)
    return checks, {"rtf_by_loop": rtf, "lag_samples": lag_rows, "capture_end": end_rows}


def edit_distance(reference, hypothesis):
    """Exact bit-parallel Levenshtein distance; avoids a quadratic Python DP table."""
    if not reference:
        return len(hypothesis)
    masks = defaultdict(int)
    for i, unit in enumerate(reference):
        masks[unit] |= 1 << i
    high = 1 << (len(reference) - 1)
    positive, negative = -1, 0
    distance = len(reference)
    for unit in hypothesis:
        equal = masks[unit]
        vertical = equal | negative
        horizontal = (((equal & positive) + positive) ^ positive) | equal
        plus = negative | ~(horizontal | positive)
        minus = positive & horizontal
        distance += bool(plus & high) - bool(minus & high)
        plus = (plus << 1) | 1
        minus <<= 1
        positive = minus | ~(vertical | plus)
        negative = plus & vertical
    return distance


def score_transcript(manifest, entries, loops):
    duration = manifest["duration_seconds"]
    segments = manifest["segments"]
    excluded = [
        (row["start_seconds"], row["end_seconds"]) for row in segments if not row["reference"]
    ]
    # Mixed Chinese/English meetings use character units throughout. An English-only master
    # uses word units, matching the FLEURS normalizer.
    language = "en" if all(row["language"] == "en" for row in segments) else "zh"
    reference = normalize(
        " ".join(row["reference"] for row in segments if row["reference"]), language
    )
    if not reference:
        raise ValueError("Scoring manifest contains no reference text")
    hypotheses = [[] for _ in range(loops)]
    empty_entries = 0
    duplicate_neighbors = 0
    previous = (None, None)
    nonempty_ranges = []
    boundary_entries = 0
    for entry in entries:
        start, end = entry["start_seconds"], entry["end_seconds"]
        midpoint = (start + end) / 2
        loop = min(loops - 1, max(0, int(midpoint / duration)))
        offset = midpoint - loop * duration
        units = normalize(entry["text"], language)
        if units:
            nonempty_ranges.append((start, end))
            duplicate_neighbors += previous == (loop, units)
        previous = (loop, units)
        offset_start, offset_end = start - loop * duration, end - loop * duration
        if any(offset_start < edge < offset_end for pair in excluded for edge in pair):
            boundary_entries += 1
        if any(start <= offset < end for start, end in excluded):
            continue
        empty_entries += not units
        hypotheses[loop].extend(units)
    uncovered = 0
    for loop in range(loops):
        for segment in segments:
            if not segment["reference"]:
                continue
            start = loop * duration + segment["start_seconds"]
            end = loop * duration + segment["end_seconds"]
            uncovered += not any(left < end and right > start for left, right in nonempty_ranges)
    all_units = [unit for group in hypotheses for unit in group]
    scores = [edit_distance(reference, hyp) / len(reference) for hyp in hypotheses]
    return {
        "metric": "WER" if language == "en" else "CER",
        "error_rate": edit_distance(reference * loops, all_units) / (len(reference) * loops),
        "loop_rates": scores,
        "reference_units": len(reference) * loops,
        "hypothesis_units": len(all_units),
        "empty_loops": sum(not hyp for hyp in hypotheses),
        "empty_entries": empty_entries,
        "uncovered_reference_segments": uncovered,
        "adjacent_identical_entries": duplicate_neighbors,
        "excluded_segments_per_loop": len(excluded),
        "entries_crossing_excluded_segments": boundary_entries,
        "entries": len(entries),
        "first_timestamp": min((entry["start_seconds"] for entry in entries), default=None),
        "last_timestamp": max((entry["end_seconds"] for entry in entries), default=None),
    }


def alignment_diagnostics(reference, hypothesis, language):
    """Pair sentences by greatest temporal overlap, breaking ties by center distance."""
    candidates = []
    for i, left in enumerate(reference):
        for j, right in enumerate(hypothesis):
            overlap = min(left["end_seconds"], right["end_seconds"]) - max(
                left["start_seconds"], right["start_seconds"]
            )
            distance = abs(
                (
                    left["start_seconds"]
                    + left["end_seconds"]
                    - right["start_seconds"]
                    - right["end_seconds"]
                )
                / 2
            )
            if overlap > 0 or distance <= 1:
                candidates.append((-max(overlap, 0), distance, i, j))
    matched_reference, matched_hypothesis, rates = set(), set(), []
    for _, _, i, j in sorted(candidates):
        if i in matched_reference or j in matched_hypothesis:
            continue
        matched_reference.add(i)
        matched_hypothesis.add(j)
        ref = normalize(reference[i]["text"], language)
        hyp = normalize(hypothesis[j]["text"], language)
        rates.append(edit_distance(ref, hyp) / max(1, len(ref)))
    p95 = None
    if rates:
        ordered = sorted(rates)
        index = 0.95 * (len(ordered) - 1)
        fraction = index - int(index)
        p95 = ordered[int(index)] * (1 - fraction) + ordered[math.ceil(index)] * fraction
    ref_units = normalize(" ".join(entry["text"] for entry in reference), language)
    hyp_units = normalize(" ".join(entry["text"] for entry in hypothesis), language)
    return {
        "full_text_edit_rate": edit_distance(ref_units, hyp_units) / len(ref_units)
        if ref_units
        else None,
        "pairs": len(rates),
        "unmatched_reference": len(reference) - len(matched_reference),
        "unmatched_hypothesis": len(hypothesis) - len(matched_hypothesis),
        "median_edit_rate": stats.median(rates) if rates else None,
        "p95_edit_rate": p95,
    }


def quality_checks(rust, python_runs):
    if len(python_runs) < 2:
        return {"python_baseline": None, "checks": {"cer_difference": check(None, 0.002)}}
    rates = [row["error_rate"] for row in python_runs]
    delta = max(rates) - min(rates)
    threshold = max(delta, 0.002)
    checks = {}
    for index, python in enumerate(python_runs, 1):
        checks[f"cer_difference_python_{index}"] = check(
            rust["error_rate"] - python["error_rate"], threshold, absolute=True
        )
        ratio = (
            rust["hypothesis_units"] / python["hypothesis_units"]
            if python["hypothesis_units"]
            else None
        )
        checks[f"character_ratio_difference_python_{index}"] = check(
            ratio - 1 if ratio is not None else None, 0.01, absolute=True
        )
        for boundary in ("first_timestamp", "last_timestamp"):
            left, right = rust[boundary], python[boundary]
            checks[f"{boundary}_difference_python_{index}"] = check(
                left - right if left is not None and right is not None else None, 1.0, absolute=True
            )
    loop_rates = rust["loop_rates"]
    checks["cer_last_first"] = check(
        loop_rates[-1] - loop_rates[0] if len(loop_rates) > 1 else None, threshold, absolute=True
    )
    return {"python_baseline": delta, "checks": checks}


def variant_medians(runs):
    summaries = {}
    for variant in ("rust", "python"):
        group = [row for row in runs if row["variant"] == variant]
        fields = {}
        for field in RESOURCE_LIMITS:
            values = [
                row["resources"]["fields"][field]["median"]
                for row in group
                if row["resources"]["fields"][field]["median"] is not None
            ]
            fields[field] = {
                "runs": len(values),
                "median_of_run_medians": stats.median(values) if values else None,
            }
        rates = [row["transcript"]["error_rate"] for row in group]
        summaries[variant] = {
            "runs": len(group),
            "error_rate_median": stats.median(rates) if rates else None,
            "resources": fields,
        }
    return summaries


def analyze(root, manifest):
    runs = []
    expected = []
    incomplete_groups = []
    entries_by_run = {}
    plan_path = root / "plan.json"
    if plan_path.is_file():
        plan = load(plan_path)
        groups = plan["groups"]
    else:
        groups = [
            {"name": path.parent.name, **load(path)} for path in sorted(root.glob("*/group.json"))
        ]
    for planned in groups:
        directory = root / planned["name"]
        meeting_paths = [
            directory / f"meeting-{index:02d}" for index in range(1, planned["repeat"] + 1)
        ]
        expected.extend(str(meeting.relative_to(root)) for meeting in meeting_paths)
        required = [
            directory / name
            for name in ("group.json", "samples.jsonl", "stderr-timed.jsonl", "cleanup.json")
        ]
        if not all(path.is_file() for path in required):
            incomplete_groups.append(planned["name"])
            continue
        group = load(required[0])
        if plan_path.is_file():
            command = group.get("command", [])
            for key, flag in (("loops", "--verify-loops"), ("speed", "--verify-speed"), ("device", "--device")):
                if key not in plan:
                    continue  # Older reports may predate a planned device.
                actual = group.get(key)
                if flag in command:
                    raw = command[command.index(flag) + 1]
                    argument = raw if key == "device" else float(raw)
                    if argument != plan[key]:
                        raise ValueError(f"Command {key} does not match plan: {planned['name']}")
                    if actual is None and key == "device":
                        actual = raw
                if actual != plan[key]:
                    raise ValueError(f"Group {key} does not match plan: {planned['name']}")
        if group["variant"] != planned["variant"] or group["repeat"] != planned["repeat"]:
            raise ValueError(f"Run group does not match plan: {planned['name']}")
        samples = lines(required[1])
        stderr = lines(required[2])
        cleanup = load(required[3])
        if not cleanup.get("completed_normally", True):
            incomplete_groups.append(planned["name"])
        end_logs = [row for row in stderr if END.search(row["line"])]
        for index, meeting in enumerate(meeting_paths):
            if not (meeting / "run.json").is_file():
                continue
            name = str(meeting.relative_to(root))
            metadata = load(meeting / "run.json")
            start, end = metadata["recording_seconds"], metadata["end_seconds"]
            duration = manifest["duration_seconds"] * group["loops"]
            resources, count = resource_checks(samples, start, end)
            perf, diagnostics = performance_checks(
                stderr,
                metadata.get("capture_start_seconds", start),
                end,
                duration,
                group["loops"],
                group["speed"],
                capture_end=end_logs[index] if index < len(end_logs) else None,
            )
            entries = load(meeting / "transcript.json")
            entries_by_run[name] = entries
            transcript = score_transcript(manifest, entries, group["loops"])
            fields = resource_statistics(samples, start, end)
            # Inadequate collection is incomplete rather than a successful stability measurement.
            max_gap = fields["max_sample_gap_seconds"]
            checks = {
                **resources,
                **perf,
                "sampling_coverage": {
                    "value": max_gap,
                    "limit": 10,
                    "passed": True if max_gap is not None and max_gap <= 10 else None,
                },
                "recording_frame_difference": check(
                    metadata.get("recording_frames", 0) - manifest["frames"] * group["loops"],
                    0,
                    absolute=True,
                ),
                "backend_errors": check(len(metadata["errors"]), 0),
                "backlog_files": check(len(cleanup["backlog_files"]), 0),
                "empty_loops": check(transcript["empty_loops"], 0),
                "empty_entries": check(transcript["empty_entries"], 0),
                "uncovered_reference_segments": check(
                    transcript["uncovered_reference_segments"], 0
                ),
            }
            runs.append(
                {
                    "run": name,
                    "variant": group["variant"],
                    "checks": checks,
                    "steady_samples": count,
                    "resources": fields,
                    "transcript": transcript,
                    "diagnostics": diagnostics,
                    "peak_working_set_bytes": max(
                        (
                            r.get("peak_working_set_bytes", 0)
                            for r in samples
                            if metadata["start_seconds"] <= r["seconds"] <= end
                        ),
                        default=0,
                    ),
                    "errors": metadata["errors"],
                    "startup_progress": metadata.get("startup_progress", []),
                }
            )
    python = [row for row in runs if row["variant"] == "python"]
    rust = [row for row in runs if row["variant"] == "rust"]
    alignments = []
    for first, second in itertools.combinations(python, 2):
        alignments.append(
            {
                "reference": first["run"],
                "hypothesis": second["run"],
                **alignment_diagnostics(
                    entries_by_run[first["run"]],
                    entries_by_run[second["run"]],
                    "zh" if first["transcript"]["metric"] == "CER" else "en",
                ),
            }
        )
    for row in rust:
        quality = quality_checks(row["transcript"], [py["transcript"] for py in python])
        row["checks"].update(quality["checks"])
        row["python_baseline"] = quality["python_baseline"]
        for py in python:
            alignments.append(
                {
                    "reference": py["run"],
                    "hypothesis": row["run"],
                    **alignment_diagnostics(
                        entries_by_run[py["run"]],
                        entries_by_run[row["run"]],
                        "zh" if row["transcript"]["metric"] == "CER" else "en",
                    ),
                }
            )
    complete = (
        bool(rust) and len(python) >= 2 and len(runs) == len(expected) and not incomplete_groups
    )
    checks = [criterion for row in runs for criterion in row["checks"].values()]
    status = (
        "failed"
        if any(c["passed"] is False for c in checks)
        else ("passed" if complete and all(c["passed"] is True for c in checks) else "incomplete")
    )
    return {
        "status": status,
        "rtf_kind": "effective_paced_wall_time_per_recognized_audio_time",
        "expected_runs": expected,
        "incomplete_groups": incomplete_groups,
        "variant_medians": variant_medians(runs),
        "sentence_alignments": alignments,
        "runs": runs,
    }


def markdown(report):
    result = [
        "# Soak summary",
        "",
        f"Status: {report['status']}",
        f"Completed meetings: {len(report['runs'])}/{len(report['expected_runs'])}",
        "",
        (
            "RTF uses paced wall-clock time per recognized audio second, reconstructed from lag diagnostics. "
            "Resource slope is MiB/minute; resource differences and peaks are MiB. CER and ratio differences "
            "are fractions, not percentages. Missing observations are NO DATA."
        ),
        "",
        "## Median of run medians",
        "",
        "| Metric | Rust | Python |",
        "| --- | ---: | ---: |",
    ]
    variants = report["variant_medians"]

    def fmt(value, divisor=1):
        return f"{value / divisor:.6g}" if value is not None else "—"

    for field in RESOURCE_LIMITS:
        row = [
            fmt(
                variants[variant]["resources"][field]["median_of_run_medians"],
                MIB if field.endswith("_bytes") else 1,
            )
            for variant in ("rust", "python")
        ]
        unit = " (MiB)" if field.endswith("_bytes") else ""
        result.append(f"| {field}{unit} | {row[0]} | {row[1]} |")
    result.append(
        f"| Error rate (%) | {fmt(variants['rust']['error_rate_median'], 0.01)} | {fmt(variants['python']['error_rate_median'], 0.01)} |"
    )
    if report["incomplete_groups"]:
        result.extend(["", "Incomplete process groups: " + ", ".join(report["incomplete_groups"])])
    result.append("")
    for row in report["runs"]:
        transcript = row["transcript"]
        result.extend(
            [
                f"## {row['run']}",
                "",
                f"Steady samples: {row['steady_samples']}",
                f"{transcript['metric']}: {transcript['error_rate']:.4%}",
                f"Adjacent identical entries within a loop (manual review): {transcript['adjacent_identical_entries']}",
                f"Entries crossing an excluded reference interval: {transcript['entries_crossing_excluded_segments']}",
                "",
                "| Criterion | Value | Limit | Result |",
                "| --- | ---: | ---: | --- |",
            ]
        )
        for name, check_row in row["checks"].items():
            value = check_row["value"]
            status = {True: "PASS", False: "FAIL", None: "NO DATA"}[check_row["passed"]]
            result.append(f"| {name} | {fmt(value)} | {check_row['limit']} | {status} |")
        result.append("")
    result.extend(
        [
            "## Sentence alignment diagnostics",
            "",
            "| Reference | Hypothesis | Pairs | Unmatched reference / hypothesis | Median | P95 | Full text edit rate |",
            "| --- | --- | ---: | ---: | ---: | ---: | ---: |",
        ]
    )
    for row in report["sentence_alignments"]:
        result.append(
            f"| {row['reference']} | {row['hypothesis']} | {row['pairs']} | {row['unmatched_reference']} / {row['unmatched_hypothesis']} | {fmt(row['median_edit_rate'])} | {fmt(row['p95_edit_rate'])} | {fmt(row['full_text_edit_rate'])} |"
        )
    return "\n".join(result) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run-dir", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    args = parser.parse_args()
    report = analyze(args.run_dir, load(args.manifest))
    (args.run_dir / "summary.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2, allow_nan=False) + "\n", encoding="utf-8"
    )
    (args.run_dir / "summary.md").write_text(markdown(report), encoding="utf-8")
    print(report["status"])
    return 0 if report["status"] == "passed" else 1


if __name__ == "__main__":
    raise SystemExit(main())
