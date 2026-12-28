"""Run the same scripted JSONL scenarios against Python and a second backend."""

import sqlite3
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

from fake_http import FakeAI
from fixtures import native_fixture
from normalize_wire import Aliases, compare_runs
from processes import CheckError, open_wire, parser_and_backends, stage_agents
from scenarios import CASES, equal


def run_case(backend, case, ai, executable, native):
    with TemporaryDirectory(prefix="step3-jsonl-") as temporary:
        root = Path(temporary).resolve()
        agents = stage_agents(root, executable)
        with (
            ai.capture() as bodies,
            open_wire(
                backend,
                root,
                agents,
                native=native if case.fixture == "native" else None,
                mode=case.fixture if case.fixture.startswith("--") else None,
            ) as wire,
        ):
            hello = wire.ask("hello")
            equal(1, hello["protocol"], "$hello.protocol")
            equal(0, hello["snapshot"]["sequence"], "$hello.sequence")
            case.run(wire, ai)
        return {"frames": Aliases(root).frames(wire.frames), "http": list(bodies)}


def main():
    args, (left, right) = parser_and_backends(
        __doc__,
        lambda parser: parser.add_argument(
            "--case",
            action="append",
            choices=[case.name for case in CASES],
            help="只跑指定场景，可重复使用",
        ),
    )
    selected = [case for case in CASES if args.case is None or case.name in args.case]
    issues = (CheckError, OSError, sqlite3.Error, subprocess.TimeoutExpired)
    passed = 0
    with TemporaryDirectory(prefix="step3-model-") as temporary:
        try:
            native = (
                native_fixture(Path(temporary) / "native")
                if any(case.fixture == "native" for case in selected)
                else None
            )
        except issues as exc:
            print(f"失败 {exc}", flush=True)
            return 1
        for case in selected:
            try:
                with FakeAI(args.timeout) as ai:
                    expected = run_case(left, case, ai, args.fake_agent, native)
                    actual = run_case(right, case, ai, args.fake_agent, native)
                if difference := compare_runs(expected, actual):
                    raise CheckError(f"首处差异 {difference}")
            except issues as exc:
                print(f"失败 {case.name} · {exc}", flush=True)
            else:
                passed += 1
                print(
                    f"通过 {case.name} · {len(expected['frames'])} 帧 / "
                    f"{len(expected['http'])} 个 POST",
                    flush=True,
                )
    print(f"{passed}/{len(selected)} 个场景一致。")
    return int(passed != len(selected))


if __name__ == "__main__":
    raise SystemExit(main())
