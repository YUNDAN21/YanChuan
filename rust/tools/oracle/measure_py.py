"""在单独的进程中测量 Python oracle 的 C1/C4 M1 识别链路。"""

import argparse
import ctypes
import os
import threading
from ctypes import wintypes
from pathlib import Path
from time import perf_counter

from oracle_common import (
    CASES,
    PACKET,
    RATE,
    SILENCE,
    THREADS,
    as_json,
    source_for,
    validate_device,
)

# isort: split
import numpy as np

from livecaptions_asr import ModelSegmenter, Recognizer, SileroVADModel, SmartTurnEndpoint
from livecaptions_asr.audio import AudioDecoder
from livecaptions_asr.engines.native_options import NativeQwenOptions
from livecaptions_asr.engines.native_qwen import NativeQwenEngine


class ProcessMemoryCountersEx(ctypes.Structure):
    _fields_ = [
        ("cb", wintypes.DWORD),
        ("page_fault_count", wintypes.DWORD),
        ("peak_working_set_size", ctypes.c_size_t),
        ("working_set_size", ctypes.c_size_t),
        ("quota_peak_paged_pool_usage", ctypes.c_size_t),
        ("quota_paged_pool_usage", ctypes.c_size_t),
        ("quota_peak_non_paged_pool_usage", ctypes.c_size_t),
        ("quota_non_paged_pool_usage", ctypes.c_size_t),
        ("pagefile_usage", ctypes.c_size_t),
        ("peak_pagefile_usage", ctypes.c_size_t),
        ("private_usage", ctypes.c_size_t),
    ]


def memory_reader():
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    current_process = kernel32.GetCurrentProcess
    current_process.argtypes = ()
    current_process.restype = wintypes.HANDLE
    handle = current_process()
    get_memory = kernel32.K32GetProcessMemoryInfo
    get_memory.argtypes = (
        wintypes.HANDLE,
        ctypes.POINTER(ProcessMemoryCountersEx),
        wintypes.DWORD,
    )
    get_memory.restype = wintypes.BOOL

    def sample():
        counters = ProcessMemoryCountersEx()
        counters.cb = ctypes.sizeof(counters)
        if not get_memory(handle, ctypes.byref(counters), counters.cb):
            raise ctypes.WinError(ctypes.get_last_error())
        return (
            {
                "private_usage": counters.private_usage,
                "working_set_size": counters.working_set_size,
            },
            counters.peak_working_set_size,
        )

    return sample


class CountingSegmenter(ModelSegmenter):
    windows = 0

    def feed(self, samples, offset):
        windows = super().feed(samples, offset)
        self.windows += len(windows)
        return windows

    def partial(self, end):
        window = super().partial(end)
        self.windows += window is not None
        return window

    def flush(self, end):
        window = super().flush(end)
        self.windows += window is not None
        return window


class CountingEngine(NativeQwenEngine):
    calls = 0

    def recognize(self, audio, language, context):
        result = super().recognize(audio, language, context)
        self.calls += 1
        return result


def measure(case, device):
    source = source_for(case)
    language = CASES[case][1]
    models = Path(os.environ["LC_MODELS"])
    native = Path(os.environ["LC_NATIVE_DIR"])
    ort_path = Path(os.environ["LC_ORT_DLL"]).resolve(strict=True)
    sample_memory = memory_reader()
    peak, _ = sample_memory()
    stopping = threading.Event()
    sampler_failure = []

    def capture_peaks():
        try:
            while not stopping.wait(0.01):
                current, _ = sample_memory()
                peak["private_usage"] = max(peak["private_usage"], current["private_usage"])
        except OSError as error:
            sampler_failure.append(error)

    phases = {}

    def observe(event):
        if event.state == "completed" and event.stage in {
            "native_library",
            "native_model_validate",
            "native_weights",
            "engine_load",
            "warmup",
        }:
            phases[event.stage] = event.seconds

    sampler = threading.Thread(target=capture_peaks)
    sampler.start()
    try:
        started = perf_counter()
        _ort_dll = ctypes.WinDLL(str(ort_path))
        __import__("onnxruntime")
        phases["ort_initialize"] = perf_counter() - started
        started = perf_counter()
        vad = SileroVADModel.from_path(models / "endpoint/silero_vad.onnx")
        vad.prepare()
        phases["vad_prepare"] = perf_counter() - started

        started = perf_counter()
        endpoint = SmartTurnEndpoint.from_path(models / "endpoint/smart-turn-v3.2-cpu.onnx")
        endpoint.prepare()
        phases["endpoint_prepare"] = perf_counter() - started
        segmenter = CountingSegmenter(vad.create_detector(), endpoint)

        engine = CountingEngine(
            NativeQwenOptions(
                model_id="Qwen/Qwen3-ASR-0.6B",
                model_path=models / "native/qwen3-asr-0.6b-q8_0.gguf",
                library_path=native / "crispasr.dll",
                device=device,
                precision="q8_0",
                threads=THREADS,
            ),
            on_progress=observe,
        )
        recognizer = Recognizer(engine)
        try:
            recognizer.prepare(on_progress=observe)
            warm, _ = sample_memory()
            started = perf_counter()
            pcm = np.concatenate(
                [chunk.audio.samples for chunk in AudioDecoder().chunks(source)]
                + [np.zeros(SILENCE, dtype=np.float32)]
            )
            phases["decode"] = perf_counter() - started
            stream = recognizer.create_stream(language, segmenter=segmenter)
            try:
                started = perf_counter()
                for offset in range(0, len(pcm), PACKET):
                    for _ in stream.feed(pcm[offset : offset + PACKET], emit_partial=True):
                        pass
                for _ in stream.finish():
                    pass
                seconds = perf_counter() - started
                processed, peak_working_set = sample_memory()
            finally:
                if not stream.closed:
                    stream.cancel()
        finally:
            recognizer.close()
    finally:
        stopping.set()
        sampler.join()
    if sampler_failure:
        raise sampler_failure[0]
    peak["private_usage"] = max(
        peak["private_usage"], warm["private_usage"], processed["private_usage"]
    )
    peak["working_set_size"] = peak_working_set
    phases["engine_load"] = round(phases["engine_load"] - phases["native_library"], 4)
    audio_seconds = len(pcm) / RATE
    return {
        "case": case,
        "device": device,
        "threads": THREADS,
        "mode": "M1",
        "language": language,
        "phases_seconds": phases,
        "audio_seconds": audio_seconds,
        "processing_seconds": seconds,
        "rtf": seconds / audio_seconds,
        "windows": segmenter.windows,
        "asr_calls": engine.calls,
        "memory_bytes": {
            "after_warmup": warm,
            "after_processing": processed,
            "peak": peak,
            "private_usage_sample_interval_ms": 10,
        },
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", required=True, choices=("C1", "C4"))
    parser.add_argument("--device", default="cpu")
    args = parser.parse_args()
    try:
        device = validate_device(args.device)
    except ValueError as error:
        parser.error(str(error))
    print(as_json(measure(args.case, device)))


if __name__ == "__main__":
    main()
