"""比较 Python 与 Rust 使用同一 schema 的 JSONL 记录。"""

import argparse
import json
from dataclasses import dataclass
from decimal import Decimal
from itertools import zip_longest
from pathlib import Path

from oracle_common import PACKET, RATE, as_json, write_json

# isort: split
import numpy as np

VAD_FRAME = 512
VAD_TOLERANCE = Decimal("1e-5")
ENDPOINT_TOLERANCE = Decimal("1e-4")
FEATURE_TOLERANCE = 1e-5
PROBABILITY_THRESHOLD = Decimal("0.5")
FLIP_TOLERANCES = {"vad": Decimal("1e-4"), "endpoint": Decimal("1e-3")}
RMS_THRESHOLD = Decimal("0.003")
RMS_TOLERANCE = Decimal("1e-6")
BEHAVIOR_FIELDS = (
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
)
VERSION_ALIASES = {
    "runtime_version": ("python", "python_version", "rust_version"),
    "numpy_version": ("numpy", "numpy_version"),
    "onnxruntime_version": ("onnxruntime", "onnxruntime_version"),
    "crispasr_version": ("crispasr_version",),
}
OUTPUT_KINDS = ("window", "asr", "event")
BOUNDARY_FIELDS = {"window": ("start", "end", "final", "boundary"), "chunk": ("end", "boundary")}
TRACE_FIELDS = {
    "window": {"start_vad_frame", "end_vad_frame", "trigger_vad_frame", "trigger_endpoint_probe"},
    "chunk": {"rms_cut_frame", "rms_frames"},
}
END_FIELDS = ("ok", "error_code", "error_message")
MISSING = object()


class Number(Decimal):
    def __new__(cls, token):
        value = super().__new__(cls, token)
        value.token = token
        return value


@dataclass
class Record:
    line: int
    raw: str
    fields: dict

    @property
    def kind(self):
        return self.fields["kind"]


def read_run(path):
    def invalid_constant(token):
        raise ValueError(f"{path}: invalid JSON number {token}")

    records = []
    with path.open(encoding="utf-8") as stream:
        for line, raw in enumerate(stream, 1):
            fields = json.loads(
                raw, parse_float=Number, parse_int=Number, parse_constant=invalid_constant
            )
            if not isinstance(fields, dict) or not isinstance(fields.get("kind"), str):
                raise TypeError(f"{path}:{line}: missing record kind")
            record = Record(line, raw.rstrip("\r\n"), fields)
            if record.kind in FLIP_TOLERANCES and (
                not isinstance(fields.get("p"), Number) or not 0 <= fields["p"] <= 1
            ):
                raise ValueError(f"{path}:{line}: invalid probability")
            records.append(record)
    if not records or records[0].kind != "meta":
        raise ValueError(f"{path}: expected a leading meta record")
    return records


def load_pcm(run_path, meta, explicit):
    path = explicit if explicit is not None else run_path.with_suffix(".f32")
    # Historical Python runs did not capture PCM. An unrelated sidecar or
    # decode cache is not evidence for relaxing this run's VAD tolerance.
    if (
        explicit is None
        and ("python" in meta or "python_version" in meta)
        and meta.get("pcm_source") != "recorded"
    ):
        return None
    if explicit is None and not path.is_file():
        return None
    if path.stat().st_size % 4 != 0:
        raise ValueError(f"{path}: partial float32 sample")
    pcm = np.fromfile(path, dtype="<f4")
    count = int(meta["input_samples"])
    silence = int(meta["appended_silence_samples"])
    if len(pcm) == count and silence:
        pcm = np.concatenate((pcm, np.zeros(silence, dtype="<f4")))
    if len(pcm) != count + silence:
        raise ValueError(f"{path}: PCM length does not match meta")
    if not np.isfinite(pcm).all():
        raise ValueError(f"{path}: nonfinite PCM")
    return pcm


def value_key(value):
    if isinstance(value, Number):
        return Number, value.token
    if isinstance(value, dict):
        return {key: value_key(item) for key, item in value.items()}
    if isinstance(value, list):
        return [value_key(item) for item in value]
    return type(value), value


def differing_fields(left, right, keys):
    return [
        key
        for key in keys
        if value_key(left.get(key, MISSING)) != value_key(right.get(key, MISSING))
    ]


def meta_comparison(left, right, ignore_meta):
    # Historical Python runs use the fixed oracle rate without writing the field.
    a, b = (dict(row.fields) for row in (left, right))
    for meta in (a, b):
        if "python" in meta or "python_version" in meta:
            meta.setdefault("sample_rate", Number(str(RATE)))
    compared = [key for key in BEHAVIOR_FIELDS if key not in ignore_meta]
    differences = set(differing_fields(a, b, compared))
    differences.update(key for key in compared if key not in a or key not in b)
    keys = a.keys() | b.keys()
    aliases = {alias for names in VERSION_ALIASES.values() for alias in names}
    extra_versions = {key for key in keys - aliases if key.endswith("_version")}
    for version, names in VERSION_ALIASES.items():
        if not a.keys() & set(names) or not b.keys() & set(names):
            differences.add(version)
    differences.update(key for key in extra_versions if key not in a or key not in b)
    known = {*compared, "kind", "pcm_source", *aliases, *extra_versions}
    ignored = {side: sorted(meta.keys() - known) for side, meta in (("left", a), ("right", b))}
    reason = "meta fields differ or are missing: " + ", ".join(sorted(differences))
    return (reason if differences else None), ignored


def record_difference(left, right, vad_tolerance):
    if left is None or right is None or left.kind != right.kind:
        return "record missing or different kind"
    kind = left.kind
    a, b = left.fields, right.fields
    if kind == "end":
        fields = differing_fields(a, b, END_FIELDS)
        required = {"ok"}
        if a.get("ok") is False or b.get("ok") is False:
            required.update(("error_code", "error_message"))
        fields = sorted({*fields, *(key for key in required if key not in a or key not in b)})
        return "end fields differ or are missing: " + ", ".join(fields) if fields else None
    keys = (a.keys() | b.keys()) - TRACE_FIELDS.get(kind, set())
    fields = differing_fields(a, b, sorted(keys - ({"p"} if kind in FLIP_TOLERANCES else set())))
    if fields:
        return "record fields differ: " + ", ".join(fields)
    if kind in FLIP_TOLERANCES and a["p"].token != b["p"].token:
        tolerance = vad_tolerance if kind == "vad" else ENDPOINT_TOLERANCE
        delta = abs(a["p"] - b["p"])
        if delta == 0 or delta > tolerance:
            return f"probability tokens differ (absolute difference {delta}, tolerance {tolerance})"
    return None


def indexed(records, kind, key):
    result = {}
    for record in records:
        if record.kind == kind:
            number = record.fields[key]
            if not isinstance(number, Number) or not number.token.isdigit() or number in result:
                raise ValueError(f"line {record.line}: invalid or duplicate {kind} {key}")
            result[int(number)] = record
    return result


def probability_deltas(left, right):
    paired = left.keys() & right.keys()
    return {
        "paired": len(paired),
        "left_only": len(left) - len(paired),
        "right_only": len(right) - len(paired),
        "max_abs_diff": max(
            (float(abs(left[key].fields["p"] - right[key].fields["p"])) for key in paired),
            default=None,
        ),
        "bitwise_equal": left.keys() == right.keys()
        and all(left[key].fields["p"].token == right[key].fields["p"].token for key in paired),
    }


def feature_probes(path, endpoints):
    directory = path.parent / "features"
    prefix = f"{path.stem}__probe"
    # O exported the first three probes. Also check every additional feature on disk.
    probes = set(sorted(endpoints)[:3])
    for source in directory.iterdir() if directory.is_dir() else ():
        if source.name.startswith(prefix) and source.suffix in (".f32", ".json"):
            number = source.stem.removeprefix(prefix)
            if not number.isascii() or not number.isdigit() or str(int(number)) != number:
                raise ValueError(f"{source}: invalid feature probe number")
            probes.add(int(number))
    return probes


def feature(path, probe):
    source = path.parent / "features" / f"{path.stem}__probe{probe}.f32"
    shape = source.with_suffix(".json")
    if not source.is_file() or not shape.is_file():
        return None
    if json.loads(shape.read_text(encoding="utf-8")) != {"dtype": "f32", "shape": [1, 80, 800]}:
        raise ValueError(f"{shape}: invalid feature sidecar")
    if source.stat().st_size != 4 * 80 * 800:
        raise ValueError(f"{source}: invalid feature byte length")
    flat = np.fromfile(source, dtype="<f4")
    if not np.isfinite(flat).all():
        raise ValueError(f"{source}: nonfinite features")
    return flat


def problem(left, right, reason, *, kind=None, line=None):
    present = [row for row in (left, right) if row is not None]
    return {
        "line": line if line is not None else min(row.line for row in present),
        "kind": kind or "/".join(dict.fromkeys(row.kind for row in present)),
        "left": json.loads(left.raw) if left is not None else None,
        "right": json.loads(right.raw) if right is not None else None,
        "left_raw": left.raw if left is not None else None,
        "right_raw": right.raw if right is not None else None,
        "left_line": left.line if left is not None else None,
        "right_line": right.line if right is not None else None,
        "reason": reason,
        "classification": "unexplained",
        "threshold_evidence": [],
    }


def compare_features(paths, endpoints, terminal_line):
    probes = [feature_probes(path, rows) for path, rows in zip(paths, endpoints, strict=True)]
    results, first = [], None
    for probe in sorted(probes[0] | probes[1]):
        left, right = (rows.get(probe) for rows in endpoints)
        arrays, errors = [], []
        for path in paths:
            try:
                arrays.append(feature(path, probe))
            except (OSError, ValueError) as error:
                arrays.append(None)
                errors.append(str(error))
        a, b = arrays
        result = {
            "probe": probe,
            "left_present": a is not None,
            "right_present": b is not None,
            "max_abs_diff": None,
            "bitwise_equal": False,
            "match": False,
        }
        if errors:
            reason = "; ".join(errors)
        elif a is None or b is None or left is None or right is None:
            reason = "feature sidecar or corresponding endpoint record missing"
        else:
            delta = np.abs(a.astype(np.float64) - b)
            result["max_abs_diff"] = float(delta.max())
            result["bitwise_equal"] = bool(np.array_equal(a.view("<u4"), b.view("<u4")))
            bad = np.flatnonzero(delta > FEATURE_TOLERANCE)
            result["match"] = not bool(bad.size)
            reason = "feature difference exceeds 1e-5"
            if bad.size:
                index = int(bad[0])
                result.update(
                    first_index=[0, index // 800, index % 800],
                    left_value=float(a[index]),
                    right_value=float(b[index]),
                )
        results.append(result)
        if not result["match"]:
            line = min(
                (row.line for row in (left, right) if row is not None), default=terminal_line
            )
            if first is None or line < first["line"]:
                first = problem(left, right, reason, kind="features", line=line)
                first.update(result)
    return results, first


def threshold_crosses(a, b, threshold, tolerance, *, below=False):
    return (
        abs(a - threshold) < tolerance
        and abs(b - threshold) < tolerance
        and ((a < threshold) if below else (a >= threshold))
        != ((b < threshold) if below else (b >= threshold))
    )


def probability_evidence(kind, frame, a, b, **extra):
    if threshold_crosses(a, b, PROBABILITY_THRESHOLD, FLIP_TOLERANCES[kind]):
        return {
            "kind": kind,
            "frame": int(frame),
            "left": a.token,
            "right": b.token,
            "threshold": 0.5,
            **extra,
        }
    return None


def sample_time(seconds):
    # Float conversion follows the producer's seconds-to-samples calculation.
    return round(float(seconds) * RATE)


def voiced_frame(window, field, records):
    explicit_key = "start_vad_frame" if field == "start" else "end_vad_frame"
    if explicit_key in window:
        return window[explicit_key]
    if field == "start":
        previous_ends = (
            row.fields["end"]
            for row in records
            if row.kind == "window"
            and row.fields["final"]
            and row.fields["segment_id"] == window["segment_id"] - 1
        )
        # A clamped start loses the position where speech first crossed the threshold.
        if window["start"] <= max(previous_ends, default=0):
            return None
        sample = sample_time(window["start"]) + 3200
    elif window["final"] and window["boundary"] in ("semantic_endpoint", "silence_timeout"):
        sample = sample_time(window["end"]) - 3200
    else:
        return None
    if sample >= 0 and sample % VAD_FRAME == 0:
        return sample // VAD_FRAME - int(field == "end")
    return None


def endpoint_frame(window, records, endpoints):
    probe = window.get("trigger_endpoint_probe")
    if probe is not None:
        row = endpoints.get(probe)
        return row.fields["frame"] if row is not None else None
    # Legacy semantic_endpoint ends 200 ms after the last voiced frame. The
    # accepting probe runs on the first 512-sample frame with 600 ms of silence.
    last_voice = voiced_frame(window, "end", records)
    return last_voice + 19 if last_voice is not None else None


def changed_boundary_fields(a, b, kind):
    fields = BOUNDARY_FIELDS[kind]
    other_keys = (a.keys() | b.keys()) - set(fields) - TRACE_FIELDS[kind]
    if differing_fields(a, b, other_keys):
        return []
    # A spelling difference between numerically equal boundary values is a wire difference.
    changes = differing_fields(a, b, fields)
    if any(isinstance(a.get(key), Number) and a[key] == b.get(key) for key in changes):
        return []
    return changes


def window_evidence(left, right, records, vad, endpoints):
    if any(
        row is not None and row.kind not in ("window", "vad", "endpoint", "end")
        for row in (left, right)
    ):
        return []
    windows = [
        row.fields if row is not None and row.kind == "window" else None for row in (left, right)
    ]
    a, b = windows
    if a is None and b is None:
        return []
    changes = (
        BOUNDARY_FIELDS["window"]
        if a is None or b is None
        else changed_boundary_fields(a, b, "window")
    )
    if not changes:
        return []
    evidence = []
    for side, window in enumerate(windows):
        if window is None:
            continue
        if (
            window["final"]
            and window["boundary"] == "semantic_endpoint"
            and ("end" in changes or "boundary" in changes or "final" in changes)
        ):
            frame = endpoint_frame(window, records[side], endpoints[side])
            for index, own in endpoints[side].items():
                other = endpoints[1 - side].get(index)
                if other is None or own.line >= (left, right)[side].line:
                    continue
                p, q = own.fields, other.fields
                if (
                    frame is not None
                    and p["frame"] == frame
                    and q["frame"] == frame
                    and not differing_fields(p, q, ("context_start", "context_samples"))
                    and p["p"] >= PROBABILITY_THRESHOLD
                    and (
                        candidate := probability_evidence(
                            "endpoint",
                            frame,
                            *(item[index].fields["p"] for item in endpoints),
                            probe=index,
                        )
                    )
                ):
                    evidence.append(candidate)
        frames = [
            (field, voiced_frame(window, field, records[side]), True)
            for field in ("start", "end")
            if field in changes
        ]
        if window["final"] and window["boundary"] in ("semantic_endpoint", "silence_timeout"):
            trigger = window.get("trigger_vad_frame")
            if trigger is None and window["boundary"] == "semantic_endpoint":
                trigger = endpoint_frame(window, records[side], endpoints[side])
            if {"end", "final", "boundary"}.intersection(changes):
                frames.append(("trigger", trigger, False))
        for field, frame, voiced in frames:
            if frame in vad[0] and frame in vad[1]:
                p, q = (item[frame].fields["p"] for item in vad)
                if (
                    vad[side][frame].line < (left, right)[side].line
                    and ((p, q)[side] >= PROBABILITY_THRESHOLD) == voiced
                    and (
                        candidate := probability_evidence("vad", frame, p, q, boundary_field=field)
                    )
                ):
                    evidence.append(candidate)
    return evidence


def rms_value(chunk, pcm, frame):
    if "rms_frames" in chunk:
        value = chunk["rms_frames"].get(str(frame))
        return value if isinstance(value, Number) else None
    # Legacy concatenated PCM can only supply samples within this decoded chunk.
    if pcm is not None and frame + PACKET <= min(len(pcm), sample_time(chunk["end"])):
        values = pcm[frame : frame + PACKET]
        return Decimal(repr(float(np.sqrt(np.mean(values**2)))))
    return None


def chunk_evidence(left, right, pcm):
    a, b = left.fields, right.fields
    if (
        not changed_boundary_fields(a, b, "chunk")
        or a["boundary"] not in ("pause", "max_duration")
        or b["boundary"] not in ("pause", "max_duration")
    ):
        return []
    cuts = [side for side, row in enumerate((a, b)) if row["boundary"] == "pause"]
    if not cuts:
        return []
    side = max(cuts, key=lambda side: (a, b)[side]["end"])
    origin = sample_time(a["start"])
    pause = (a, b)[side]
    end = sample_time(pause["end"])
    frame = pause.get("rms_cut_frame", end - PACKET)
    if (
        abs(frame + PACKET - end) > 1
        or not 16 * RATE <= frame - origin < 20 * RATE
        or (frame - origin) % PACKET
    ):
        return []
    p, q = (rms_value(row, samples, frame) for row, samples in zip((a, b), pcm, strict=True))
    if p is None or q is None or (p, q)[side] >= RMS_THRESHOLD:
        return []
    if threshold_crosses(p, q, RMS_THRESHOLD, RMS_TOLERANCE, below=True):
        return [
            {"kind": "rms", "sample": frame, "left": str(p), "right": str(q), "threshold": 0.003}
        ]
    return []


def crossing_record(left, right):
    if left is None or right is None or left.kind != right.kind or left.kind not in FLIP_TOLERANCES:
        return None
    kind = left.kind
    a, b = left.fields, right.fields
    if differing_fields(a, b, (a.keys() | b.keys()) - {"p"}):
        return None
    if probability_evidence(kind, a["frame"], a["p"], b["p"]):
        return kind, int(a["frame"])
    return None


def compare_records(records, pcm, vad, endpoints, vad_tolerance, feature_difference):
    pending = None
    for left, right in zip_longest(*(side[1:] for side in records)):
        reason = record_difference(left, right, vad_tolerance)
        line = min(row.line for row in (left, right) if row is not None)
        if feature_difference is not None and feature_difference["line"] <= line:
            return pending[0] if pending else feature_difference
        if reason is None:
            continue
        difference = problem(left, right, reason)
        if crossing := crossing_record(left, right):
            if pending is None:
                pending = difference, crossing
            elif pending[1] != crossing:
                return pending[0]
            continue
        evidence = window_evidence(left, right, records, vad, endpoints)
        if (
            left is not None
            and right is not None
            and left.kind == right.kind == "chunk"
            and all(side[0].fields["mode"] == "M5" for side in records)
        ):
            evidence = chunk_evidence(left, right, pcm)
        if pending is not None and not any(
            (item["kind"], item.get("frame")) == pending[1] for item in evidence
        ):
            return pending[0]
        if evidence:
            difference.update(
                classification="explainable_flip",
                threshold_evidence=evidence,
                reason="the boundary's decision frame crosses its threshold",
            )
            if pending is not None:
                difference["preceding_probability_difference"] = pending[0]
        return difference
    return pending[0] if pending else feature_difference


def incomplete_run(records, require_nonempty):
    left, right = records
    end_lines = []
    for side in records:
        premature = next((row.line for row in side[:-1] if row.kind == "end"), None)
        if premature is not None:
            end_lines.append(premature)
        elif side[-1].kind != "end":
            end_lines.append(len(side) + 1)
    if end_lines:
        line = min(end_lines)
        a, b = (side[line - 1] if line <= len(side) else None for side in records)
        return problem(a, b, "each run must have one terminal end record", kind="end", line=line)
    first = [
        {row.kind: row for row in reversed(side) if row.kind in OUTPUT_KINDS} for side in records
    ]
    for kind in OUTPUT_KINDS:
        a, b = (side.get(kind) for side in first)
        if (a is None) != (b is None):
            return problem(a, b, f"{kind} is present on only one side")
    if require_nonempty and not first[0]:
        return problem(left[-1], right[-1], "no window, asr or event records", kind="end")
    return None


def compare(
    left_path, right_path, left_pcm=None, right_pcm=None, *, require_nonempty=False, ignore_meta=()
):
    if any(path.with_suffix(".jsonl.tmp").exists() for path in (left_path, right_path)):
        raise ValueError("cannot compare an incomplete record")
    if left_path.samefile(right_path):
        raise ValueError("cannot compare a record with itself")
    ignore_meta = set(ignore_meta)
    if invalid := ignore_meta.difference(BEHAVIOR_FIELDS):
        raise ValueError("unknown --ignore-meta fields: " + ", ".join(sorted(invalid)))
    records = (read_run(left_path), read_run(right_path))
    left, right = records
    reason, ignored = meta_comparison(left[0], right[0], ignore_meta)
    meta_difference = problem(left[0], right[0], reason) if reason else None
    pcm = (
        (None, None)
        if meta_difference
        else (
            load_pcm(left_path, left[0].fields, left_pcm),
            load_pcm(right_path, right[0].fields, right_pcm),
        )
    )
    identity = "unknown"
    if all(item is not None for item in pcm):
        identity = (
            "bitwise_equal"
            if np.array_equal(pcm[0].view("<u4"), pcm[1].view("<u4"))
            else "different"
        )
    vad_tolerance = VAD_TOLERANCE if identity == "different" else Decimal(0)
    vad = [indexed(side, "vad", "frame") for side in records]
    endpoints = [indexed(side, "endpoint", "probe") for side in records]
    features, feature_difference = compare_features(
        (left_path, right_path), endpoints, min(len(left), len(right))
    )
    guard = incomplete_run(records, require_nonempty)
    first = meta_difference
    if first is None:
        first = compare_records(records, pcm, vad, endpoints, vad_tolerance, feature_difference)
        if guard is not None:
            if first is None or guard["line"] <= first["line"]:
                first = guard
            elif first["classification"] == "explainable_flip":
                first.update(
                    classification="unexplained",
                    threshold_evidence=[],
                    reason=guard["reason"],
                )
    vad_stats = probability_deltas(*vad)
    endpoint_stats = probability_deltas(*endpoints)
    return {
        "match": first is None,
        "exact_match": first is None
        and vad_stats["bitwise_equal"]
        and endpoint_stats["bitwise_equal"]
        and all(item["bitwise_equal"] for item in features),
        "pcm_identity": identity,
        "left_records": len(left),
        "right_records": len(right),
        "ignored_meta_fields": ignored,
        "vad_tolerance": float(vad_tolerance),
        "vad": vad_stats,
        "endpoint": endpoint_stats,
        "features": features,
        "feature_max_abs_diff": max(
            (item["max_abs_diff"] for item in features if item["max_abs_diff"] is not None),
            default=None,
        ),
        "first_difference": first,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("left", type=Path)
    parser.add_argument("right", type=Path)
    parser.add_argument("--left-pcm", type=Path, help="左侧实际使用的 16 kHz 小端 .f32")
    parser.add_argument("--right-pcm", type=Path, help="右侧实际使用的 16 kHz 小端 .f32")
    parser.add_argument(
        "--require-nonempty", action="store_true", help="要求转写窗口、识别调用或事件"
    )
    parser.add_argument("--json", type=Path, help="另存机器可读结果")
    parser.add_argument("--ignore-meta", default="", help="忽略指定的行为元数据键，以逗号分隔")
    args = parser.parse_args()
    try:
        result = compare(
            args.left,
            args.right,
            args.left_pcm,
            args.right_pcm,
            require_nonempty=args.require_nonempty,
            ignore_meta=args.ignore_meta.split(",") if args.ignore_meta else (),
        )
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.error(str(error))
    if result["match"]:
        print("完全一致" if result["exact_match"] else "在容差内一致")
    else:
        difference = result["first_difference"]
        category = (
            "可解释的翻转" if difference["classification"] == "explainable_flip" else "不可解释"
        )
        print(f"首处差异在第 {difference['line']} 行（{difference['kind']}，{category}）")
        print(f"左侧原文 {difference['left_raw']}")
        print(f"右侧原文 {difference['right_raw']}")
        print(f"依据 {difference['reason']}")
    if any(result["ignored_meta_fields"].values()):
        print(f"忽略的元数据字段 {as_json(result['ignored_meta_fields'])}")
    if result["pcm_identity"] == "unknown":
        print("缺少实际输入 PCM，VAD 按原始数值记号比较。")
    print(
        f"VAD 最大差值 {result['vad']['max_abs_diff']}，"
        f"端点最大差值 {result['endpoint']['max_abs_diff']}，"
        f"特征最大差值 {result['feature_max_abs_diff']}"
    )
    print(as_json(result))
    if args.json is not None:
        write_json(args.json, result)
    return int(not result["match"])


if __name__ == "__main__":
    raise SystemExit(main())
