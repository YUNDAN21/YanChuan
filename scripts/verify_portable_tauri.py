"""Verify Tauri startup and silent PCM via the portable EXE on Windows."""

import argparse
import json
import os
import subprocess
from datetime import UTC, datetime
from pathlib import Path

from package_desktop_tauri import FRONTEND, PACKAGE, T4, audit_package
from verify_portable_rust import (
    PUBLIC_SAMPLES,
    ProcessJob,
    clean_environment,
    disjoint,
    guarded_child,
)


def case_command(package, run, audio):
    env = clean_environment(os.environ, run)
    env["YANCHUAN_STARTUP_TRACE"] = str(run / "startup.jsonl")
    command = [str(package / FRONTEND), "--data-root", str(run / "data-root")]
    command.extend(["--verify-pcm", str(audio)] if audio else ["--verify-startup"])
    command.extend(["--report", str(run / "report.json")])
    return command, env


def run_case(mode, package, run, command, env, model_store):
    run.mkdir(exist_ok=False)
    for directory in ("APPDATA", "LOCALAPPDATA", "TEMP"):
        Path(env[directory]).mkdir(parents=True)
    if mode == "pcm":
        data = run / "data-root/data"
        data.mkdir(parents=True)
        (data / "model-settings.json").write_text(
            json.dumps(
                {
                    "selected_model": "qwen-0.6b",
                    "source": "huggingface",
                    "directory": str(model_store),
                    "device": "vulkan",
                },
                ensure_ascii=False,
            ),
            "utf-8",
        )

    timeout = 180 if mode == "startup" else 1200
    with (
        ProcessJob() as job,
        (run / "stdout.log").open("xb") as stdout,
        (run / "stderr.log").open("xb") as stderr,
        subprocess.Popen(command, cwd=package, env=env, stdout=stdout, stderr=stderr) as process,
    ):
        try:
            job.attach(process.pid)
            code = process.wait(timeout=timeout)
        finally:
            # A Popen context waits on exit. Kill the owned process first on attach or wait failure.
            if process.poll() is None:
                process.kill()
        if code != 0:
            raise RuntimeError(f"{mode} exited with code {code}")

    report = json.loads((run / "report.json").read_text("utf-8-sig"))
    rows = [
        json.loads(line)
        for line in (run / "startup.jsonl").read_text("utf-8-sig").splitlines()
        if line.strip()
    ]
    stages = [row["stage"] for row in rows if row["pid"] == process.pid]
    expected = ["backend_ready", "meetings_ready", "backend_closed"]
    if [stage for stage in stages if stage in expected] != expected:
        raise RuntimeError(f"{mode} trace did not confirm backend startup, display and shutdown")
    if (
        report.get("mode") != mode
        or report.get("success") is not True
        or report.get("silent") is not True
    ):
        raise RuntimeError(f"{mode} report did not confirm a successful silent run")
    if mode == "startup" and (
        report.get("connected") is not True or report.get("device_opened") is not False
    ):
        raise RuntimeError("Startup report did not confirm a backend connection without capture")
    if mode == "pcm" and (
        report.get("backend_session_mode") != "file"
        or not report.get("session_id")
        or not report.get("text")
        or report.get("history_reopened") is not True
        or not report.get("caption_presentation", {}).get("ready")
        or report["caption_presentation"].get("session_id") != report["session_id"]
    ):
        raise RuntimeError("PCM report did not confirm file transcription, history and captions")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", type=Path, default=PACKAGE)
    parser.add_argument(
        "--model-store", type=Path, help="Existing offline Qwen, VAD and endpoint models"
    )
    parser.add_argument("--audio", type=Path, default=PUBLIC_SAMPLES / "asr_zh.wav")
    parser.add_argument(
        "--dry-run", action="store_true", help="Print both commands without starting either"
    )
    args = parser.parse_args()
    package, audio = args.package.absolute(), args.audio.absolute()
    run_id = datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ") + f"-{os.getpid()}"
    if args.dry_run:
        run_id = "dry-run"
    elif args.model_store is None:
        parser.error("--model-store is required for PCM verification")
    try:
        model_store = args.model_store
        if not args.dry_run:
            package = guarded_child(package, T4)
            audio = guarded_child(audio, PUBLIC_SAMPLES)
            if audio.suffix.lower() != ".wav" or not audio.is_file():
                raise ValueError("--audio must select an existing public WAV sample")
            model_store = model_store.resolve(strict=True)
            if not model_store.is_dir():
                raise ValueError("--model-store must point to an existing model directory")
            audit_package(package)

        failed = False
        for mode, sample in (("startup", None), ("pcm", audio)):
            run = T4 / f"verify-{mode}-{run_id}"
            command, env = case_command(package, run, sample)
            if args.dry_run:
                print(f"[{mode}] {subprocess.list2cmdline(command)}")
                print(f"cwd={package}")
                print(f"PATH={env['PATH']}")
                print(f"LOCALAPPDATA={env['LOCALAPPDATA']}")
                print(f"YANCHUAN_STARTUP_TRACE={env['YANCHUAN_STARTUP_TRACE']}")
                if sample:
                    print(f"model_store={model_store or '<existing offline model directory>'}")
                continue
            run = guarded_child(run, T4)
            for source in (package, model_store, PUBLIC_SAMPLES):
                disjoint(run, source)
            try:
                run_case(mode, package, run, command, env, model_store)
            except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
                print(f"FAIL {mode}. {exc}. See {run}", flush=True)
                failed = True
            else:
                print(f"PASS {mode}. {run / 'report.json'}", flush=True)
        return int(failed)
    except (OSError, ValueError, RuntimeError) as exc:
        parser.exit(1, f"Tauri portable verification failed: {exc}\n")


if __name__ == "__main__":
    raise SystemExit(main())
