"""用独立子进程批量运行 Python 对照矩阵。"""

import argparse
import json
import os
import subprocess
from pathlib import Path
from time import perf_counter

from oracle_common import (
    CASES,
    MODES,
    ORACLE,
    PACKET,
    RATE,
    ROOT,
    SYNTHETIC,
    SYNTHETIC_NAMES,
    THREADS,
    TOOLS,
    input_name,
    run_name,
    samples_dir,
    validate_device,
    write_json,
)

DEFAULT_CASES = (*CASES, "C6")


def scenarios(cases, modes, languages):
    for case in cases:
        if case in CASES:
            filename, own_language = CASES[case]
            sources = [samples_dir() / filename]
            hints = ("zh",) if case == "C4" else ("auto", own_language)
        elif case == "C5":
            sources = sorted((samples_dir() / "fleurs").rglob("*.wav"))
            if not sources:
                raise ValueError("C5 has no FLEURS input")
            hints = ("auto",)
        else:
            sources = [SYNTHETIC / name for name in SYNTHETIC_NAMES]
            hints = ("auto",)
        # Protect the long M3 run from the budget before the other C4 modes.
        ordered_modes = ("M3", "M1", "M4", "M5") if case == "C4" else MODES
        for mode in ordered_modes:
            if mode not in modes or (case == "C6" and mode not in ("M3", "M5")):
                continue
            for language in hints:
                if language in languages:
                    for source in sources:
                        yield case, mode, language, source


def run_result(path, expects_short, expected=None):
    if path.with_suffix(".jsonl.tmp").exists():
        return "incomplete_record", None
    if not path.is_file():
        return "missing_record", None
    try:
        with path.open(encoding="utf-8") as stream:
            meta = json.loads(next(stream))
            if not isinstance(meta, dict) or meta.get("kind") != "meta":
                return "invalid_record", None
            if expected and any(meta.get(key) != value for key, value in expected.items()):
                return "wrong_scenario", None
            kinds, end, probes, frames = set(), None, 0, 0
            for line in stream:
                row = json.loads(line)
                if not isinstance(row, dict) or end is not None:
                    return "invalid_record", None
                kind = row.get("kind")
                if kind in {"vad", "endpoint"} and (
                    type(row["p"]) not in (int, float) or not 0 <= row["p"] <= 1
                ):
                    return "invalid_record", None
                if kind == "vad":
                    if type(row["frame"]) is not int or row["frame"] != frames:
                        return "invalid_record", None
                    frames += 1
                    kinds.add(kind)
                elif kind == "end":
                    end = row
                elif kind == "endpoint":
                    if type(row["probe"]) is not int or row["probe"] != probes:
                        return "invalid_record", None
                    if probes < 3:
                        base = path.parent / "features" / f"{path.stem}__probe{probes}.f32"
                        info = json.loads(base.with_suffix(".json").read_text("utf-8"))
                        if (info != {"dtype": "f32", "shape": [1, 80, 800]}
                                or base.stat().st_size != 80 * 800 * 4):
                            return "invalid_record", None
                    probes += 1
                elif kind in {"feed", "window", "asr", "event", "chunk", "state", "warning"}:
                    kinds.add(kind)
                else:
                    return "invalid_record", None
        if end is None:
            return "missing_end", None
        error = end.get("error_code")
        if expects_short:
            ok = end.get("ok") is False and error == "audio_too_short"
            return ("expected_error" if ok else "failed"), error
        if end.get("ok") is not True or error is not None:
            return "failed", error
        required = {"chunk", "asr", "event"} if meta["mode"] == "M5" else {"vad"}
        if (not required <= kinds or meta.get("pcm_source") != "recorded"
                or type(meta["input_samples"]) is not int
                or type(meta["appended_silence_samples"]) is not int
                or meta["input_samples"] <= 0 or meta["appended_silence_samples"] < 0
                or path.with_suffix(".f32").stat().st_size !=
                4 * (meta["input_samples"] + meta["appended_silence_samples"])):
            return "incomplete_record", None
        return "passed", None
    except (OSError, ValueError, TypeError, KeyError, StopIteration):
        return "invalid_record", None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--device", default="cpu")
    parser.add_argument("--cases", nargs="+", choices=(*CASES, "C5", "C6"), default=DEFAULT_CASES)
    parser.add_argument("--modes", nargs="+", choices=MODES, default=MODES)
    parser.add_argument(
        "--languages",
        nargs="+",
        choices=("auto", "zh", "ja", "en"),
        default=("auto", "zh", "ja", "en"),
    )
    parser.add_argument("--output-dir", type=Path)
    parser.add_argument("--budget-seconds", type=float, help="优先完成 C1–C3 与 C4 M3")
    parser.add_argument("--skip-existing", action="store_true")
    args = parser.parse_args()
    try:
        args.device = validate_device(args.device)
        selected = list(scenarios(args.cases, args.modes, args.languages))
    except ValueError as error:
        parser.error(str(error))
    if not selected:
        parser.error("no scenarios match the filters")

    destination = (args.output_dir or ORACLE / "runs" / args.device).resolve()
    logs = destination / "logs"
    logs.mkdir(parents=True, exist_ok=True)
    started = perf_counter()
    summary = destination / "matrix.json"
    results = []
    for case, mode, language, source in selected:
        name = run_name(case, mode, language, source)
        path = destination / (name + ".jsonl")
        is_short = source.name == "short-50ms.wav.fixture"
        required = case in ("C1", "C2", "C3") or (case, mode) == ("C4", "M3")
        result = {
            "case": case,
            "mode": mode,
            "language": language,
            "input": input_name(source),
            "record": path.name,
        }
        results.append(result)
        expected = {key: result[key] for key in ("case", "mode", "language", "input")}
        expected.update(device=args.device, threads=THREADS,
                        packet_samples={"M1": PACKET, "M3": PACKET, "M4": RATE, "M5": None}[mode])
        if args.budget_seconds and perf_counter() - started >= args.budget_seconds and not required:
            result["status"] = "deferred_budget"
            continue
        if args.skip_existing:
            status, error = run_result(path, is_short, expected)
            if status in ("passed", "expected_error"):
                result.update(status=status, error_code=error, reused=True)
                continue
        command = [
            "uv",
            "run",
            "--project",
            "apps/desktop-backend",
            "--no-sync",
            "python",
            str((TOOLS / "run_case.py").relative_to(ROOT)),
            "--case",
            case,
            "--mode",
            mode,
            "--language",
            language,
            "--device",
            args.device,
            "--output-dir",
            str(destination),
        ]
        if case in ("C5", "C6"):
            command.extend(("--input", str(source)))
        before = path.stat().st_mtime_ns if path.is_file() else None
        begin = perf_counter()
        with (logs / (name + ".log")).open("wb") as log:
            process = subprocess.run(
                command,
                check=False,
                cwd=ROOT,
                stdout=log,
                stderr=subprocess.STDOUT,
                env={**os.environ, "PYTHONUTF8": "1"},
            )
        if not path.is_file() or path.stat().st_mtime_ns == before:
            status, error = "missing_new_record", None
        else:
            status, error = run_result(path, is_short, expected)
        expected_exit = {"passed": 0, "expected_error": 1}.get(status)
        if expected_exit is not None and process.returncode != expected_exit:
            status = "failed_exit"
        result.update(
            status=status,
            error_code=error,
            exit_code=process.returncode,
            elapsed_seconds=perf_counter() - begin,
        )
        print(f"{name} {status} {result['elapsed_seconds']:.2f}s", flush=True)
        write_json(
            summary,
            {
                "device": args.device,
                "elapsed_seconds": perf_counter() - started,
                "runs": results,
            },
        )
    write_json(
        summary,
        {
            "device": args.device,
            "elapsed_seconds": perf_counter() - started,
            "runs": results,
        },
    )
    return int(any(item["status"] not in ("passed", "expected_error") for item in results))


if __name__ == "__main__":
    raise SystemExit(main())
