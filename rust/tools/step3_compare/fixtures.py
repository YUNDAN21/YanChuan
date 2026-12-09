"""Disposable meeting, audio and CPU-only native ABI fixtures."""

import shutil
import sqlite3
import struct
import subprocess
import wave
from contextlib import closing

from processes import KEY, CheckError

STAMP = "2026-01-01T00:00:00+00:00"
SOURCE = "记录显示周五交付。"
FAKE_TRANSCRIPT = "模拟转写。"
NATIVE_FIXTURE = r"""
#define EXPORT __declspec(dllexport)
static int session;
EXPORT int lc_qwen_abi_version(void) { return 1; }
EXPORT int lc_qwen_open_params_size(void) { return 48; }
EXPORT const char *whisper_version(void) { return "0.8.45"; }
EXPORT void crispasr_set_gpu_backend(const char *name) {}
EXPORT void *crispasr_session_open_with_params(const char *model, const char *kind, const void *options) {
    return &session;
}
EXPORT void crispasr_session_close(void *handle) {}
EXPORT int lc_qwen_set_greedy(void *handle, int budget) { return 0; }
EXPORT int crispasr_session_set_max_new_tokens(void *handle, int value) { return 0; }
EXPORT int crispasr_session_set_temperature(void *handle, float value, unsigned __int64 seed) { return 0; }
EXPORT int crispasr_session_set_beam_size(void *handle, int value) { return 0; }
EXPORT int crispasr_session_set_best_of(void *handle, int value) { return 0; }
EXPORT int lc_qwen_set_context(void *handle, const char *context) { return 0; }
EXPORT const char *lc_qwen_device(void *handle) { return "CPU"; }
EXPORT const char *lc_qwen_language(void *handle) { return "zh"; }
EXPORT void *crispasr_session_transcribe_lang(void *handle, const float *pcm, int count, const char *language) {
    return &session;
}
EXPORT int crispasr_session_result_n_segments(void *result) { return 1; }
EXPORT const char *crispasr_session_result_segment_text(void *result, int index) {
    return "\xe6\xa8\xa1\xe6\x8b\x9f\xe8\xbd\xac\xe5\x86\x99\xe3\x80\x82";
}
EXPORT void crispasr_session_result_free(void *result) {}
EXPORT void ggml_backend_register(void *backend) {}
EXPORT unsigned __int64 ggml_backend_dev_count(void) { return 0; }
EXPORT void *ggml_backend_dev_get(unsigned __int64 index) { return 0; }
EXPORT const char *ggml_backend_dev_name(void *device) { return ""; }
EXPORT const char *ggml_backend_dev_description(void *device) { return ""; }
EXPORT int ggml_backend_dev_type(void *device) { return 0; }
"""


def native_fixture(directory):
    compiler = shutil.which("cl.exe")
    if compiler is None:
        raise CheckError("需要 VS x64 开发环境中的 cl.exe 来构建 CPU 测试桩")
    directory.mkdir()
    source = directory / "fixture.c"
    source.write_text(NATIVE_FIXTURE, encoding="ascii")
    dll = directory / "crispasr.dll"
    result = subprocess.run(
        [compiler, "/nologo", "/LD", "/MT", "fixture.c", "/link", "/OUT:crispasr.dll"],
        cwd=directory,
        capture_output=True,
        timeout=30,
        check=False,
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    if result.returncode != 0 or not dll.is_file():
        raise CheckError(f"CPU 测试桩编译失败（退出码 {result.returncode}）")
    for name in ("ggml-base.dll", "ggml.dll"):
        shutil.copyfile(dll, directory / name)
    return dll


def media(root):
    # Mirror the minimal Q8_0 layout exercised by lc-asr-native. No model weights are used.
    def gguf_string(text):
        encoded = text.encode("ascii")
        return struct.pack("<Q", len(encoded)) + encoded

    gguf = bytearray(struct.pack("<4sIQQ", b"GGUF", 3, 3, 3))
    gguf += gguf_string("general.architecture") + struct.pack("<I", 8) + gguf_string("qwen3asr")
    for name, value in (("general.file_type", 7), ("qwen3asr.llm.d_model", 1024)):
        gguf += gguf_string(name) + struct.pack("<II", 4, value)
    for index, name in enumerate(("audio.mel_filters", "audio.mel_window", "token_embd.weight")):
        gguf += gguf_string(name) + struct.pack("<IQIQ", 1, 32, 8, index * 64)
    gguf.extend(bytes(-len(gguf) % 32 + 162))
    model = root / "fixture.gguf"
    model.write_bytes(gguf)
    audio = root / "fixture.wav"
    with wave.open(str(audio), "wb") as wav:
        wav.setparams((1, 2, 16000, 0, "NONE", "not compressed"))
        wav.writeframes(struct.pack("<hh", -12000, 12000) * 8000)
    return audio, model


def seed_meeting(root, name="main", *, content=SOURCE, entries=1, saved=False):
    from livecaptions_meetings import MeetingStore

    index = {"main": 1, "other": 2}[name]
    with closing(MeetingStore.create(root / "data/meetings", f"对照会议 {name}")) as store:
        records = [
            store.append(f"seed:{i}", i * 2.0, i * 2.0 + 1.25, content) for i in range(entries)
        ]
        if saved:
            store.save_summary(records[:1], "已有总结", "fixture-model")
        store.set_status("ended", ended=True)
        directory = store.directory
    # Use stable seed metadata so embedded prompts are byte comparable.
    with closing(sqlite3.connect(directory / "meeting.sqlite3")) as db, db:
        db.execute("UPDATE meeting SET started_at = ?, ended_at = ?", (STAMP, STAMP))
        db.execute("UPDATE summary SET created_at = ?", (STAMP,))
    with closing(MeetingStore(directory)) as store:
        store.export()
    target = directory.with_name(f"20260101T00000{index}Z-{directory.name[-8:]}")
    directory.rename(target)
    return target


def seed_chat(directory):
    from livecaptions_meetings.chat import ChatHistory

    with closing(ChatHistory(directory)) as history:
        for i in range(3):
            request = f"seed-question-{i}"
            history.begin(request, f"过去的问题 {i}，请核对详细信息。" * 3, "fixture-model", 1)
            history.finish(request, "completed", text=f"过去的回答 {i}，包含详细会议事实。" * 3)
    with closing(sqlite3.connect(directory / "meeting.sqlite3")) as db, db:
        db.execute("UPDATE chat_message SET created_at = ?", (STAMP,))


def profile(protocol, origin, *, connection="http"):
    if connection != "http":
        return {"id": "fixture", "name": "本地测试 Agent", "connection": connection, "model": ""}
    return {
        "id": "fixture",
        "name": "回环测试",
        "base_url": origin + "/v1",
        "model": "fixture-model",
        "api_key": KEY,
        "protocol": protocol,
    }


def configure(wire, protocol, origin, *, connection="http", automatic=False):
    wire.ask(
        "profiles.save",
        profiles=[profile(protocol, origin, connection=connection)],
        selected_id="fixture",
    )
    wire.ask("schedule.set", minutes=1, automatic=automatic)
