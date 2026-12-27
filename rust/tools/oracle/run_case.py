"""用仓库 Python 识别链路运行一个对照用例。"""

import argparse
import ctypes
import importlib.metadata
import os
import platform
import threading
import traceback
from pathlib import Path

from oracle_common import (
    CASES,
    MODES,
    ORACLE,
    PACKET,
    RATE,
    SILENCE,
    THREADS,
    as_json,
    error_record,
    input_name,
    run_name,
    source_for,
    validate_device,
    write_array,
)

# isort: split
import numpy as np
from livecaptions_audio.session import SessionRunner

from livecaptions_asr import (
    ASRError,
    AudioData,
    ModelSegmenter,
    Recognizer,
    SileroVADModel,
    SmartTurnEndpoint,
)
from livecaptions_asr.audio import AudioDecoder
from livecaptions_asr.endpoints.runtime import cpu_session
from livecaptions_asr.engines.native_options import NativeQwenOptions
from livecaptions_asr.engines.native_qwen import NativeQwenEngine


class Trace:
    def __init__(self, destination, source, args):
        self.destination = destination
        self.records = []
        self.pcm = []
        self.span = None
        self.calls = 0
        self.meta = {
            "case": args.case,
            "mode": args.mode,
            "language": args.language,
            "device": args.device,
            "threads": THREADS,
            "python": platform.python_version(),
            "numpy": np.__version__,
            "onnxruntime": importlib.metadata.version("onnxruntime"),
            "crispasr_version": None,
            "input": input_name(source),
            "input_samples": 0,
            "appended_silence_samples": 0,
            "packet_samples": {"M1": PACKET, "M3": PACKET, "M4": RATE, "M5": None}[args.mode],
        }

    def add(self, kind, **fields):
        self.records.append({"kind": kind, **fields})

    def asr(self, text, language, *, skipped_silent=False):
        start, end = self.span
        extra = {"skipped_silent": True} if skipped_silent else {}
        self.add(
            "asr",
            call=self.calls,
            start_sample=round(start * RATE),
            end_sample=round(end * RATE),
            text=text,
            language=language,
            **extra,
        )
        self.calls += 1

    def event(self, kind, value):
        fields = value.to_dict()
        fields.pop("inference_seconds", None)
        self.add("event", event=kind, **fields)

    def events(self, events):
        for event in events:
            self.event(event.kind, event.sentence if event.kind == "sentence" else event.segment)

    def feature(self, probe, array):
        filename = f"{self.destination.stem}__probe{probe}.f32"
        write_array(self.destination.parent / "features" / filename, array, "f32")

    def save(self):
        self.destination.parent.mkdir(parents=True, exist_ok=True)
        # Publish JSONL last. A pending JSONL disqualifies the old record if
        # writing the corresponding PCM succeeds but the final rename fails.
        pending = self.destination.with_suffix(".jsonl.tmp")
        if self.pcm:
            self.meta["pcm_source"] = "recorded"
        else:
            self.meta.pop("pcm_source", None)
        with pending.open("w", encoding="utf-8", newline="\n") as output:
            output.write(as_json({"kind": "meta", **self.meta}) + "\n")
            for record in self.records:
                output.write(as_json(record) + "\n")
        if self.pcm:
            sidecar = self.destination.with_suffix(".f32")
            pending_pcm = sidecar.with_suffix(".f32.tmp")
            with pending_pcm.open("xb") as stream:
                for block in self.pcm:
                    np.asarray(block, dtype="<f4").tofile(stream)
            pending_pcm.replace(sidecar)
        pending.replace(self.destination)


class TracedSpeech:
    def __init__(self, detector, trace):
        self.detector, self.trace = detector, trace
        self.frame_samples = detector.frame_samples
        self.frames = 0

    def probability(self, pcm):
        probability = self.detector.probability(pcm)
        self.trace.add("vad", frame=self.frames, p=probability)
        self.frames += 1
        return probability

    def reset(self):
        self.detector.reset()


class FeatureSession:
    """Capture the exact feature tensor passed to ONNX, without recomputing it."""

    def __init__(self, session, trace):
        self.session, self.trace = session, trace
        self.probe = None

    def run(self, outputs, inputs):
        if self.probe is not None and self.probe < 3:
            self.trace.feature(self.probe, inputs["input_features"])
        return self.session.run(outputs, inputs)


class TracedEndpoint:
    def __init__(self, detector, features, speech, trace):
        self.detector, self.features, self.speech, self.trace = detector, features, speech, trace
        self.context_samples = detector.context_samples
        self.probes = 0

    def probability(self, pcm):
        self.features.probe = self.probes
        probability = self.detector.probability(pcm)
        context_start = self.speech.frames * self.speech.frame_samples - len(pcm)
        self.trace.add(
            "endpoint",
            probe=self.probes,
            frame=self.speech.frames - 1,
            context_start=context_start,
            context_samples=len(pcm),
            p=probability,
        )
        self.probes += 1
        return probability


class TracedSegmenter:
    def __init__(self, segmenter, trace):
        self.segmenter, self.trace = segmenter, trace
        self.emit_partial = False

    @property
    def start(self):
        return self.segmenter.start

    @property
    def lookback_seconds(self):
        return self.segmenter.lookback_seconds

    def capture(self, window):
        if window is not None:
            self.trace.add("window", **vars(window), emit_partial=self.emit_partial)
        return window

    def feed(self, samples, offset):
        return [self.capture(window) for window in self.segmenter.feed(samples, offset)]

    def partial(self, end):
        return self.capture(self.segmenter.partial(end))

    def flush(self, end):
        return self.capture(self.segmenter.flush(end))

    def close(self):
        self.segmenter.close()


class TracedEngine:
    def __init__(self, engine, trace):
        self.engine, self.trace = engine, trace

    def load(self):
        self.engine.load()

    def warmup(self):
        self.engine.warmup()

    def status(self):
        return self.engine.status()

    def close(self):
        self.engine.close()

    def recognize(self, audio, language, context):
        result = self.engine.recognize(audio, language, context)
        self.trace.asr(result.text, result.language)
        return result


class TracedRecognizer(Recognizer):
    """Observe silent streaming windows and adapt SessionRunner's stream injection."""

    def __init__(self, engine, trace, capture=None, decoder=None):
        super().__init__(engine, decoder=decoder)
        self.trace, self.capture = trace, capture

    def create_stream(
        self, language=None, context="", *, options=None, segmenter=None, grouper=None
    ):
        stream = super().create_stream(
            language, context, options=options, segmenter=segmenter, grouper=grouper
        )
        # The public recognize call receives only AudioData, without its source interval.
        stream._audio = WindowRecognition(stream._audio, self.trace)
        return TracedStream(stream, segmenter, self.trace, self.capture)

    def recognize(self, audio, language=None, context=""):
        result = super().recognize(audio, language, context)
        if audio.is_silent:
            self.trace.asr(result.text, result.language, skipped_silent=True)
        return result


class TracedStream:
    def __init__(self, stream, segmenter, trace, capture):
        self.stream, self.segmenter, self.trace, self.capture = stream, segmenter, trace, capture

    @property
    def closed(self):
        return self.stream.closed

    def feed(self, samples, *, emit_partial=True):
        self.segmenter.emit_partial = emit_partial
        if self.capture is not None:
            cursor, end = self.capture.span
            self.trace.add("feed", cursor=cursor, end=end, emit_partial=emit_partial)
        return self.stream.feed(samples, emit_partial=emit_partial)

    def finish(self):
        self.segmenter.emit_partial = False
        return self.stream.finish()

    def cancel(self):
        return self.stream.cancel()


class WindowRecognition:
    """Take the exact interval from PCMStream before invoking its recognizer."""

    def __init__(self, stream, trace):
        self.stream, self.trace = stream, trace

    def __call__(self, start, end):
        self.trace.span = start, end
        return self.stream(start, end)


class TracedFileDecoder:
    def __init__(self, trace):
        self.trace = trace

    def chunks(self, source, chunk_seconds=20):
        for index, chunk in enumerate(AudioDecoder().chunks(source, chunk_seconds)):
            self.trace.add(
                "chunk", index=index, start=chunk.start, end=chunk.end, boundary=chunk.boundary
            )
            self.trace.meta["input_samples"] += len(chunk.audio.samples)
            self.trace.pcm.append(chunk.audio.samples)
            self.trace.span = chunk.start, chunk.end
            if chunk.audio.is_silent:
                self.trace.asr("", "unknown", skipped_silent=True)
            yield chunk


class FileCapture:
    """Same stopped-status PCM capture as livecaptions_backend.verification."""

    def __init__(self, pcm):
        self.pcm = pcm
        self.span = None

    def start(self):
        pass

    def stop(self):
        pass

    def heartbeat(self):
        pass

    def status(self):
        return {"state": "stopped", "duration_seconds": len(self.pcm) / RATE}

    def window(self, start, end):
        self.span = start, end
        return AudioData.from_pcm16k(self.pcm[round(start * RATE) : round(end * RATE)])


def stream_segmenter(models, trace):
    # Load the packaged runtime by absolute path before importing onnxruntime.
    ort_path = Path(os.environ["LC_ORT_DLL"]).resolve(strict=True)
    ctypes.WinDLL(str(ort_path))
    vad = SileroVADModel.from_path(models / "endpoint/silero_vad.onnx")
    vad.prepare()
    speech = TracedSpeech(vad.create_detector(), trace)
    session = cpu_session(models / "endpoint/smart-turn-v3.2-cpu.onnx", threads=1)
    features = FeatureSession(session, trace)
    endpoint = SmartTurnEndpoint(features)
    endpoint.prepare()
    return TracedSegmenter(
        ModelSegmenter(speech, TracedEndpoint(endpoint, features, speech, trace)), trace
    )


def transcribe_file(recognizer, source, language, trace):
    sentences_emitted = 0

    def progress(item):
        nonlocal sentences_emitted
        trace.event("final", item.segment)
        for sentence in item.semantic_sections:
            trace.event("sentence", sentence)
        sentences_emitted += len(item.semantic_sections)

    result = recognizer.transcribe_file(source, language, on_segment=progress)
    for sentence in result.semantic_sections[sentences_emitted:]:
        trace.event("sentence", sentence)


def run(args, source, trace):
    models = Path(os.environ["LC_MODELS"])
    engine = TracedEngine(
        NativeQwenEngine(
            NativeQwenOptions(
                model_id="Qwen/Qwen3-ASR-0.6B",
                model_path=models / "native/qwen3-asr-0.6b-q8_0.gguf",
                library_path=Path(os.environ["LC_NATIVE_DIR"]) / "crispasr.dll",
                device=args.device,
                precision="q8_0",
                threads=THREADS,
            )
        ),
        trace,
    )
    recognizer = None
    try:
        if args.mode == "M5":
            recognizer = Recognizer(engine, decoder=TracedFileDecoder(trace))
            recognizer.prepare()
            transcribe_file(recognizer, source, args.language, trace)
            return
        chunks = list(AudioDecoder().chunks(source))
        pcm = np.concatenate(
            [chunk.audio.samples for chunk in chunks] + [np.zeros(SILENCE, dtype=np.float32)]
        )
        trace.pcm.append(pcm)
        trace.meta.update(input_samples=len(pcm) - SILENCE, appended_silence_samples=SILENCE)
        capture = FileCapture(pcm) if args.mode == "M4" else None
        recognizer = TracedRecognizer(engine, trace, capture=capture)
        if args.mode == "M4":
            SessionRunner(recognizer, lambda: stream_segmenter(models, trace), lambda: capture).run(
                args.language,
                threading.Event(),
                threading.Event(),
                trace.events,
                lambda state: trace.add("state", state=state),
                on_warning=lambda message: trace.add("warning", message=message),
            )
            return
        segmenter = stream_segmenter(models, trace)
        recognizer.prepare()
        stream = recognizer.create_stream(args.language, segmenter=segmenter)
        try:
            for start in range(0, len(pcm), PACKET):
                trace.events(
                    stream.feed(pcm[start : start + PACKET], emit_partial=args.mode == "M1")
                )
            trace.events(stream.finish())
        finally:
            if not stream.closed:
                stream.cancel()
    finally:
        trace.meta["crispasr_version"] = engine.status().runtime_version
        if recognizer is not None:
            recognizer.close()
        else:
            engine.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", required=True, choices=(*CASES, "C5", "C6"))
    parser.add_argument("--mode", required=True, choices=MODES)
    parser.add_argument("--language", required=True, choices=("auto", "zh", "ja", "en"))
    parser.add_argument("--device", default="cpu")
    parser.add_argument("--input", type=Path)
    parser.add_argument("--output-dir", type=Path, help="默认 work/rust/oracle/runs/<device>")
    args = parser.parse_args()
    try:
        args.device = validate_device(args.device)
        source = source_for(args.case, args.input)
    except ValueError as error:
        parser.error(str(error))
    directory = args.output_dir or ORACLE / "runs" / args.device
    tag = run_name(args.case, args.mode, args.language, source)
    for probe in range(3):
        for extension in ("f32", "json"):
            (directory / "features" / f"{tag}__probe{probe}.{extension}").unlink(missing_ok=True)
    trace = Trace(directory / (tag + ".jsonl"), source, args)
    try:
        run(args, source, trace)
    except Exception as error:  # noqa: BLE001 - CLI records unexpected failures too.
        trace.add("end", **error_record(error))
        if not isinstance(error, ASRError):
            traceback.print_exc()
        return 1
    else:
        trace.add("end", ok=True)
        return 0
    finally:
        trace.save()


if __name__ == "__main__":
    raise SystemExit(main())
