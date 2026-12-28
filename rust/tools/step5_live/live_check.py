"""Run isolated Rust desktop AI checks against local Agents and HTTP profiles."""

import argparse
import os
import subprocess
import sys
from contextlib import nullcontext
from datetime import UTC, datetime
from pathlib import Path, PureWindowsPath
from tempfile import TemporaryDirectory
from time import perf_counter
from uuid import uuid4

from flows import (
    HTTP_DELAYS,
    agent_cancel,
    answer,
    cancel,
    models,
    require_selected,
    require_tls,
    resources,
    summary,
    transcribe,
    translate,
)
from reporting import CheckFailed, Report
from settings import CAPTION_SETTINGS, MEETING_SETTINGS, copy_settings
from wire import backend_env, open_wire

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
sys.path.insert(1, str(HERE.parent / "step3_compare"))

from fake_case import FAKE_ANSWER, LoopbackAI, fake_agents, fake_media, fake_reply
from processes import CheckError, Children, api, w

FAKE_TIMEOUT = 15


def parse_args(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rust", type=Path, required=True, help="yanchuan-backend.exe")
    parser.add_argument("--part", choices=("agent", "http", "all"), default="all")
    parser.add_argument("--user-root", type=Path)
    parser.add_argument("--device", type=str.lower, choices=("vulkan1", "cpu"), default="vulkan1")
    parser.add_argument("--out", type=Path)
    parser.add_argument("--fake", action="store_true")
    parser.add_argument(
        "--http-profile",
        help="HTTP profile ID or name used for summary, chat and translation "
        "(applied to the isolated copy only)",
    )
    args = parser.parse_args(argv)
    if args.fake and args.user_root is not None:
        parser.error("--fake 自行生成回环配置，不能传 --user-root")
    args.device = {"vulkan1": "Vulkan1", "cpu": "CPU"}[args.device]
    if args.out is None:
        stamp = datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ")
        args.out = REPO / "work/rust/step5/live" / f"run-{stamp}-{uuid4().hex[:8]}"
    return args


def env_path(name):
    value = os.environ.get(name)
    if not value:
        raise CheckFailed("missing_" + name)
    return Path(value).resolve()


def prepare_backend(args, root):
    if args.fake:
        audio, model, dll = fake_media(root)
        device = "cpu"
    else:
        audio = REPO / "data/samples/asr_zh.wav"
        model = env_path("LC_MODELS") / "native/qwen3-asr-0.6b-q8_0.gguf"
        dll = env_path("LC_NATIVE_DIR") / "crispasr.dll"
        device = "cpu" if args.device == "CPU" else args.device
    command = [args.rust.resolve(), "--native-library", str(dll), "--device", device]
    if not args.fake and os.environ.get("LC_ORT_DLL"):
        command += ["--ort-library", str(env_path("LC_ORT_DLL"))]
    for asset, name in (
        (command[0], "backend"),
        (audio, "audio"),
        (model, "gguf"),
        (dll, "native_library"),
    ):
        if not asset.is_file():
            raise CheckFailed(f"{name}_missing")
    return command, audio, model, device


def hello(wire):
    response = wire.ask("hello", timeout=15)
    if response["protocol"] != 1:
        raise CheckFailed("incompatible_protocol")
    return response["configuration"]


def setup_session(wire, model, device):
    wire.ask("schedule.set", minutes=5, automatic=False)
    wire.ask("models.configure", selected_model="qwen-0.6b", model_file=str(model), device=device)


def agent_metadata(wire, connection, executable, *, catalog):
    params = {"connection": connection, "executable": executable}
    if catalog:
        value = wire.ask("profiles.agent_catalog", **params)
        return {
            "executable": PureWindowsPath(value["executable"]).name,
            "default_model": value["default_model"],
            "model_count": len(value["models"]),
            "warning_empty": not value["warning"],
        }
    value = wire.ask("profiles.agent_version", **params)
    if not isinstance(value, str) or not value.strip():
        raise CheckFailed("empty_agent_version")
    return {"version": value}


def select_agent(wire, connection):
    wire.ask("chat.configure", api_profile_id=connection, model="", reasoning_effort="default")


def open_agent_wire(command, root, args, *, cancel_fixture=False):
    staged = root / "fake-agents" if args.fake else root
    children = Children(staged, "Rust")
    env = backend_env(root, fake=args.fake, agent_mode="--fixture-tree" if cancel_fixture else None)
    return children, open_wire(command, root, env, children=children)


def agent_checks(args, root, report):
    command, audio, model, device = prepare_backend(args, root)
    if args.fake:
        fake_executable = env_path("LC_FAKE_AGENT_EXE")
        if fake_executable.name.lower() != "lc-fake-agent.exe" or not fake_executable.is_file():
            raise CheckFailed("invalid_fake_agent_executable")
        agent_directory = fake_agents(root, fake_executable)
    profiles = [
        {
            "id": connection,
            "name": connection,
            "connection": connection,
            "executable": str(agent_directory / f"{connection}.exe") if args.fake else "",
            "model": "",
        }
        for connection in ("codex", "agy")
    ]
    children, instance = open_agent_wire(command, root, args)
    directory = None
    with children, instance as wire:
        hello(wire)
        wire.ask("profiles.save", profiles=profiles, selected_id="codex")
        for profile in profiles:
            for catalog, suffix in ((False, "version"), (True, "catalog")):
                report.run(
                    f"agent.{profile['id']}.{suffix}",
                    lambda profile=profile, catalog=catalog: agent_metadata(
                        wire, profile["id"], profile["executable"], catalog=catalog
                    ),
                )
        setup_session(wire, model, device)
        if report.run("agent.file", lambda: file_check(wire, audio)):
            for connection in ("codex", "agy"):

                def ask_agent(connection=connection):
                    select_agent(wire, connection)
                    return answer(wire, report.redactor.text)

                report.run(f"agent.{connection}.chat", ask_agent)
            if args.fake:
                fake_reply(agent_directory / "codex.exe", "模拟总结。")
            report.run("agent.codex.summary", lambda: summary(wire))
            select_agent(wire, "agy")
            if args.fake:
                directory = wire.ask("meetings.list")[0]["directory"]
            else:
                report.run("agent.agy.cancel", lambda: agent_cancel(wire, children))

    # The fixture selects its hanging process-tree probe through the backend environment.
    if directory is not None:
        children, instance = open_agent_wire(command, root, args, cancel_fixture=True)
        with children, instance as wire:
            hello(wire)
            wire.ask("meetings.open", directory=directory)
            report.run("agent.agy.cancel", lambda: agent_cancel(wire, children))


def file_check(wire, audio):
    transcribe(wire, audio)


def http_checks(args, root, report, ai):
    user_root = ai.make_user_root(root) if ai is not None else args.user_root
    selection = copy_settings(user_root, root, report.redactor, args.http_profile)
    command, audio, model, device = prepare_backend(args, root)

    def reply(kind, text, *, held=False):
        return ai.reply(kind, text, held=held) if ai is not None else nullcontext()

    with open_wire(command, root, backend_env(root, fake=args.fake)) as wire:
        configuration = hello(wire)
        report.redactor.collect(configuration)
        report.run("http.models", lambda: models(wire, configuration, selection))
        setup_session(wire, model, device)
        if not report.run("http.file", lambda: file_check(wire, audio)):
            return

        def summarize():
            require_selected(configuration, selection, "summary")
            with reply("summary", "模拟总结。"):
                return summary(wire)

        def ask():
            require_selected(configuration, selection, "chat")
            with reply("direct", FAKE_ANSWER):
                return answer(wire, report.redactor.text)

        def translation():
            with reply("translation", "Synthetic transcript."):
                return translate(wire, audio, configuration, selection, report.redactor.text)

        report.run("http.summary", summarize)
        report.run("http.chat", ask)
        report.run("http.translation", translation)
        report.run("http.resources_before", lambda: resources(wire))
        for delay in HTTP_DELAYS:

            def cancel_http(delay=delay):
                require_tls(configuration, selection, args.fake)
                with reply("direct", FAKE_ANSWER, held=True):
                    return cancel(wire, delay / 1000, 1, allow_completed=True)

            report.run(f"http.cancel_{delay}ms", cancel_http)
        report.run("http.resources_after", lambda: resources(wire))


def run_part(name, args, report):
    started = perf_counter()
    try:
        with TemporaryDirectory(prefix=f"step5-{name}-") as temporary:
            root = Path(temporary)
            if name == "agent":
                agent_checks(args, root, report)
            else:
                try:
                    with LoopbackAI(FAKE_TIMEOUT) if args.fake else nullcontext() as ai:
                        http_checks(args, root, report, ai)
                finally:
                    for filename in (MEETING_SETTINGS, CAPTION_SETTINGS):
                        try:
                            (root / "data" / filename).unlink(missing_ok=True)
                        except OSError:
                            report.record(
                                "http.settings_cleanup",
                                "warning",
                                code="isolated_settings_cleanup_failed",
                            )
    except CheckFailed as exc:
        report.record(
            f"{name}.run", "fail", code=exc.code, elapsed=perf_counter() - started, **exc.details
        )
    except (CheckError, OSError, TypeError, ValueError, KeyError, subprocess.TimeoutExpired) as exc:
        report.record(
            f"{name}.run", "fail", code=type(exc).__name__, elapsed=perf_counter() - started
        )


def main(argv=None):
    args = parse_args(argv)
    out = args.out.resolve()
    report = Report(args.fake)
    try:
        out.mkdir(parents=True, exist_ok=True)
        if any(out.iterdir()):
            raise OSError
    except OSError:
        print("需要可写的新输出目录或空目录。", file=sys.stderr)
        return 1
    if os.name != "nt":
        report.record("platform", "fail", code="windows_required")
    else:
        api("SetErrorMode", w.UINT, w.UINT)(0x8003)
        if args.part in {"agent", "all"}:
            run_part("agent", args, report)
        if args.part in {"http", "all"}:
            if args.fake or args.user_root is not None:
                run_part("http", args, report)
            else:
                report.record("http", "skipped", reason="user_root_required")
    status = report.write(out)
    print(report.redactor.text(str(out / "report.json")))
    return status


if __name__ == "__main__":
    raise SystemExit(main())
