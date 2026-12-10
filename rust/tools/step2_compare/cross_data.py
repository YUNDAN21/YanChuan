"""Compare both directions of persisted-data handoff against a Python-only reference."""

import json
import shutil
import sqlite3
import subprocess
import wave
from contextlib import closing
from pathlib import Path
from tempfile import TemporaryDirectory

from compare import first_difference, normalize
from run_script import CheckError, backend_parser, backends, check_expected, prepare_meetings

SETTING_KEYS = {
    "meeting-settings.json": (
        "base_url",
        "model",
        "api_key",
        "interval_minutes",
        "automatic_summary",
        "summary_prompt",
        "prompt_templates",
        "selected_prompt_template",
        "protocol",
        "api_profiles",
        "selected_api_profile",
        "chat_api_profile",
        "chat_context_tokens",
        "chat_model",
        "chat_reasoning_effort",
        "recording_retention",
        "recording_retention_count",
    ),
    "meeting-appearance.json": ("mode", "close_to_tray"),
    "caption-settings.json": ("enabled", "display_mode", "target_language", "api_profile_id"),
    "model-settings.json": ("selected_model", "source", "directory", "model_file", "device"),
}
EXPORT_FILES = ("meeting.json", "transcript.md", "summaries.md")
STAGES = ("初始化", "接手修改", "重开复核")
PCM_FIXTURE = b"\x00\x00" * 160
NULL_AGENT_PROFILE = {
    "id": "codex",
    "name": "本地 Codex",
    "base_url": None,
    "model": "",
    "api_key": None,
    "protocol": None,
    "connection": "codex",
    "executable": "",
}
NULL_DRAFT_FIELDS = {"model": None, "api_key": None, "executable": None}


def result(process, method, params=None):
    response = process.call(method, params)
    if "error" in response:
        error = response["error"]
        raise CheckError(f"{method} 返回 {error['code']} / {error['message']}")
    return response["result"]


def read_sqlite(directory):
    uri = (directory / "meeting.sqlite3").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True)) as connection:
        integrity = connection.execute("PRAGMA integrity_check").fetchall()
        if integrity != [("ok",)]:
            raise CheckError(f"{directory.name} 的 PRAGMA integrity_check 未返回 ok")
        schema = connection.execute(
            "SELECT type,name,tbl_name,sql FROM sqlite_master ORDER BY type,name"
        ).fetchall()
        return {
            "integrity_check": integrity,
            "sqlite_master": schema,
            "meeting": connection.execute("SELECT * FROM meeting ORDER BY id").fetchall(),
            "transcript": connection.execute("SELECT * FROM transcript ORDER BY id").fetchall(),
            "summary": connection.execute("SELECT * FROM summary ORDER BY id").fetchall(),
            "summary_error": connection.execute(
                "SELECT * FROM summary_error ORDER BY id"
            ).fetchall(),
        }


def artifacts(root, directories, *, expect_older_recording):
    settings = {}
    for name, keys in SETTING_KEYS.items():
        raw = (root / "data" / name).read_bytes()
        if tuple(json.loads(raw)) != keys:
            raise CheckError(f"{name} 的键集合或键序与契约不符")
        settings[name] = raw

    meetings = {}
    for name, directory in directories.items():
        recording = directory / "recording.wav"
        expected = name == "latest" or expect_older_recording
        if recording.is_file() != expected:
            raise CheckError(f"{name}/recording.wav 的保留状态不符")
        if expected:
            with wave.open(str(recording), "rb") as wav:
                audio_format = (wav.getnchannels(), wav.getsampwidth(), wav.getframerate())
                if audio_format != (1, 2, 16000) or wav.readframes(161) != PCM_FIXTURE:
                    raise CheckError(f"{name}/recording.wav 的格式或 PCM 不符")
            wav_bytes = recording.read_bytes()
            lengths = (
                len(wav_bytes),
                int.from_bytes(wav_bytes[4:8], "little"),
                int.from_bytes(wav_bytes[40:44], "little"),
            )
            size = len(PCM_FIXTURE)
            if lengths != (44 + size, 36 + size, size):
                raise CheckError(f"{name}/recording.wav 未按实际帧数修复")
        else:
            wav_bytes = None
        meetings[name] = {
            "sqlite": read_sqlite(directory),
            **{file: (directory / file).read_bytes() for file in EXPORT_FILES},
            "recording.wav": wav_bytes,
        }
    return {"settings": settings, "meetings": meetings}


def prepare_legacy_settings(root):
    files = {
        "meeting-settings.json": {
            "base_url": "http://127.0.0.1:1/v1",
            "model": "legacy-model",
            "api_key": "fixture-legacy-key",
        },
        "meeting-appearance.json": {"mode": "dark"},
        "caption-settings.json": {"enabled": False, "target_language": "ja"},
        "model-settings.json": {"source": "modelscope", "selected_model": "qwen-1.7b"},
    }
    for name, fields in files.items():
        (root / "data" / name).write_text(json.dumps(fields, ensure_ascii=False), encoding="utf-8")


def _write_stage(process, title, stage, model_directory):
    profile = {
        "id": "http",
        "name": "本地 HTTP",
        "base_url": "http://127.0.0.1:1/v1",
        "model": f"fixture-model-{stage}",
        "api_key": f"fixture-matrix-key-{stage}",
        "protocol": ("responses", "chat_completions")[stage],
    }
    profiles = [
        profile,
        NULL_AGENT_PROFILE,
        {"id": "agy", "name": "本地 AGY", "connection": "agy", **NULL_DRAFT_FIELDS},
    ]
    result(process, "profiles.save", {"profiles": profiles, "selected_id": "codex"})
    result(
        process,
        "templates.save",
        {
            "templates": [{"id": "custom", "name": "中文模板", "prompt": f"中文提示词 {stage}"}],
            "selected_id": "custom",
        },
    )
    result(
        process,
        "chat.configure",
        {
            "api_profile_id": "http",
            "context_tokens": 8192 + stage,
            "model": f"问答模型 {stage}",
            "reasoning_effort": ("low", "high")[stage],
        },
    )
    result(process, "meetings.rename", {"title": title})
    check_expected(process.call("meetings.export"), {"result": {"success": True, "error": ""}})
    result(process, "schedule.set", {"minutes": 7 + stage, "automatic": False})
    result(process, "appearance.set", {"mode": "dark" if stage == 0 else "light"})
    result(process, "window.configure", {"close_to_tray": stage == 0})
    result(
        process,
        "captions.configure",
        {
            "enabled": True,
            "display_mode": "bilingual",
            "target_language": ("ja", "en")[stage],
            "api_profile_id": "http",
        },
    )
    result(
        process,
        "models.configure",
        {
            "selected_model": ("qwen-1.7b", "qwen-0.6b")[stage],
            "device": "cpu",
            "directory": str(model_directory),
        },
    )
    retention = {"mode": "all" if stage == 0 else "recent", "count": 2 if stage == 0 else 1}
    preview = result(process, "recordings.preview", retention)
    expected_count = stage
    expected_amount = (expected_count, expected_count * (44 + len(PCM_FIXTURE)))
    actual_amount = (preview["deletion_count"], preview["total_bytes"])
    if difference := first_difference(expected_amount, actual_amount, "$preview"):
        raise CheckError(difference)
    result(process, "recordings.configure", {**retention, "confirmation": preview["token"]})


def run_stage(backend, root, directories, stage, model_directory):
    healthy = directories["older" if stage < 2 else "latest"] / "recording.wav"
    mtime = healthy.stat().st_mtime_ns
    # Simulate an interrupted final WAV write before each writer opens the isolated root.
    # Keep the static PCM header and invalidate only the lengths and alignment.
    if stage < 2:
        path = directories["latest"] / "recording.wav"
        with path.open("r+b") as stream:
            stream.seek(4)
            stream.write((36).to_bytes(4, "little"))
            stream.seek(40)
            stream.write(bytes(4))
            stream.seek(0, 2)
            stream.write(b"\x01")

    titles = ("最近的会议", "首个后台写入", "第二个后台修改")
    with backend.open(root) as process:
        process.track_keys({"api_key": "fixture-legacy-key"})
        for previous in range(stage):
            process.track_keys({"api_key": f"fixture-matrix-key-{previous}"})
        hello = result(process, "hello")
        check_expected(hello["snapshot"], {"sequence": 0})
        configuration = hello["configuration"]
        model = result(process, "models.list")["settings"]
        if healthy.stat().st_mtime_ns != mtime:
            raise CheckError("启动修复改变了完好 WAV 的 mtime")
        if stage == 0:
            check_expected(
                configuration,
                {
                    "model": "legacy-model",
                    "close_to_tray": False,
                    "selected_prompt_template": "general",
                },
            )
            check_expected(model, {"source": "huggingface", "device": "vulkan"})
        else:
            previous = stage - 1
            check_expected(
                configuration,
                {
                    "base_url": None,
                    "model": "",
                    "api_key": None,
                    "protocol": None,
                    "selected_api_profile": "codex",
                    "summary_prompt": f"中文提示词 {previous}",
                    "selected_prompt_template": "custom",
                    "chat_api_profile": "http",
                    "chat_context_tokens": 8192 + previous,
                    "chat_model": f"问答模型 {previous}",
                    "chat_reasoning_effort": ("low", "high")[previous],
                },
            )
            _, agent, draft = configuration["api_profiles"]
            check_expected(agent, NULL_AGENT_PROFILE)
            check_expected(
                draft, {**NULL_DRAFT_FIELDS, "base_url": "", "protocol": "chat_completions"}
            )
            settings_path = root / "data" / "meeting-settings.json"
            before = settings_path.read_bytes()
            result(
                process,
                "schedule.set",
                {"minutes": configuration["interval_minutes"], "automatic": False},
            )
            if settings_path.read_bytes() != before:
                raise CheckError("原样重写改变了含 null 的会议设置文件字节")
            check_expected(configuration["captions"], {"enabled": True, "api_profile_id": "http"})
            check_expected(model, {"directory": str(model_directory), "source": "huggingface"})

            expected = (
                ("all", 2, 7, "dark", True, "ja", "qwen-1.7b", "cpu"),
                ("recent", 1, 8, "light", False, "en", "qwen-0.6b", "cpu"),
            )[stage - 1]
            actual = (
                configuration["recording_retention"],
                configuration["recording_retention_count"],
                configuration["interval_minutes"],
                configuration["appearance"],
                configuration["close_to_tray"],
                configuration["captions"]["target_language"],
                model["selected_model"],
                model["device"],
            )
            if difference := first_difference(expected, actual, "$loaded_settings"):
                raise CheckError(difference)
        result(process, "meetings.list")
        opened = result(process, "meetings.open", {"directory": str(directories["latest"])})
        if (
            opened["metadata"]["title"] != titles[stage]
            or opened["metadata"]["summary_cursor"] != 1
        ):
            raise CheckError("重新打开的会议标题或总结检查点不符")
        if len(opened["entries"]) != 1 or len(opened["summaries"]) != 1:
            raise CheckError("重新打开的会议缺少转写或总结")
        if stage < 2:
            _write_stage(process, titles[stage + 1], stage, model_directory)
        result(process, "meetings.content")
        result(process, "configuration.get")
        result(process, "models.list")
    return {
        "protocol": normalize(process.frames, root),
        "files": artifacts(root, directories, expect_older_recording=stage == 0),
    }


def run_lane(engines, root, seed, seed_directories, model_directory, reference=None):
    shutil.copytree(seed, root)
    directories = {name: root / path.relative_to(seed) for name, path in seed_directories.items()}
    snapshots = []
    passed = True
    label = " → ".join(engine.name for engine in engines)
    for index, backend in enumerate(engines):
        stage_label = f"{label} · {STAGES[index]}"
        try:
            snapshot = run_stage(backend, root, directories, index, model_directory)
        except (CheckError, OSError, sqlite3.Error, subprocess.TimeoutExpired, wave.Error) as exc:
            raise CheckError(f"{stage_label}：{exc}") from None

        differences = []
        if reference is not None:
            for key in ("files", "protocol"):
                difference = first_difference(reference[index][key], snapshot[key], f"$[{key!r}]")
                if difference:
                    differences.append(f"首处差异 {difference}")
        if index == 2 and (
            difference := first_difference(snapshots[1]["files"], snapshot["files"])
        ):
            differences.append(f"重开改变了落盘内容 {difference}")
        snapshots.append(snapshot)
        if differences:
            passed = False
            print(f"失败 {stage_label}")
            for difference in differences:
                print(f"  {difference}")
        else:
            print(f"通过 {stage_label}")
    return snapshots, passed


def verify_rust_created(python, rust, creator, root):
    from livecaptions_meetings import MeetingStore

    rust_root = root / "rust-created"
    created = subprocess.run(
        [str(creator), str(rust_root)],
        capture_output=True,
        timeout=rust.timeout,
        check=False,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )
    if created.returncode != 0:
        raise CheckError(f"Rust 建库夹具退出码为 {created.returncode}")
    (directory,) = (rust_root / "data" / "meetings").iterdir()
    initial = read_sqlite(directory)
    ((meeting_id, title, started_at, _, _, _),) = initial["meeting"]
    with closing(MeetingStore.create(root / "python-fixture", title)) as fixture:
        python_directory = fixture.directory
    database = python_directory / "meeting.sqlite3"
    with closing(sqlite3.connect(database)) as connection, connection:
        connection.execute("UPDATE meeting SET id = ?, started_at = ?", (meeting_id, started_at))
    with closing(MeetingStore(python_directory)) as fixture:
        fixture.retry_export()

    if difference := first_difference(read_sqlite(python_directory), initial, "$rust_created"):
        raise CheckError(difference)
    for filename in EXPORT_FILES:
        if difference := first_difference(
            (python_directory / filename).read_bytes(),
            (directory / filename).read_bytes(),
            filename,
        ):
            raise CheckError(difference)
    with python.open(rust_root) as process:
        opened = result(process, "meetings.open", {"directory": str(directory)})
        check_expected(opened["metadata"], {"id": meeting_id, "title": title})
        result(process, "meetings.rename", {"title": "Python 接手修改"})
    with rust.open(rust_root) as process:
        opened = result(process, "meetings.open", {"directory": str(directory)})
        check_expected(opened["metadata"], {"id": meeting_id, "title": "Python 接手修改"})
    print("通过 Rust 首次建库、Python 修改、Rust 重开")


def main():
    parser = backend_parser(__doc__)
    parser.add_argument("--rust-seed", type=Path, help="step2_seed.exe 夹具生成器的路径")
    args = parser.parse_args()
    if args.rust_seed and (args.self_test or not args.rust_seed.is_file()):
        parser.error("--rust-seed 需要 --rust 和已构建的夹具生成器")
    python, candidate = backends(parser, args)
    try:
        with TemporaryDirectory(prefix="step2-matrix-") as temporary:
            parent = Path(temporary).resolve()
            seed = parent / "fixtures"
            directories = prepare_meetings(seed)
            prepare_legacy_settings(seed)
            model_directory = parent / "fixture-models"
            reference, passed = run_lane(
                (python, python, python), parent / "reference", seed, directories, model_directory
            )
            lanes = {"forward": (python, candidate, python)}
            if not args.self_test:
                lanes["reverse"] = (candidate, python, candidate)
            for name, engines in lanes.items():
                try:
                    _, lane_passed = run_lane(
                        engines, parent / name, seed, directories, model_directory, reference
                    )
                except CheckError as exc:
                    print(f"失败 {exc}")
                    passed = False
                else:
                    passed &= lane_passed
            if args.rust_seed:
                verify_rust_created(python, candidate, args.rust_seed.resolve(), parent)
    except (CheckError, OSError, sqlite3.Error, subprocess.TimeoutExpired) as exc:
        print(f"失败 {exc}")
        return 1
    if passed:
        print("交叉数据矩阵一致，所有后台子进程已退出。")
    return int(not passed)


if __name__ == "__main__":
    raise SystemExit(main())
