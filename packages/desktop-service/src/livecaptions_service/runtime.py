"""Application-owned shared models and per-session capture/segmentation."""

import logging
import os
import sys
import threading
from dataclasses import dataclass, replace
from pathlib import Path

from livecaptions_audio.session import SessionRunner

from livecaptions_asr.startup import StartupEvent, StartupObserver, StartupTimer

from ._recordings import SessionRecording
from .models import ModelSettings, asset_by_id, local_asset

logger = logging.getLogger(__name__)
GPU_THREADS = 4


def cpu_threads(count: int | None = None) -> int:
    """Inference threads for CPU recognition: half the logical processors, 4 to 8."""
    return max(4, min(8, (count or os.cpu_count() or 4) // 2))


@dataclass(frozen=True)
class InputSelection:
    source: str = "system"
    microphone_id: str | None = None
    system_id: str | None = None
    language: str = "auto"

    def __post_init__(self):
        if self.source not in {"system", "microphone", "both"}:
            raise ValueError("不支持的音源")
        if self.language not in {"auto", "zh", "ja", "en"}:
            raise ValueError("不支持的语言")


class DesktopRuntime:
    def __init__(
        self,
        root: Path,
        *,
        library_path=None,
        device=None,
        on_progress: StartupObserver | None = None,
    ):
        self.root = root
        project_root = Path(__file__).resolve().parents[4]
        bundled = Path(sys.executable).resolve().parent.parent / "native/crispasr.dll"
        self.library_path = (
            Path(library_path)
            if library_path
            else (
                bundled
                if bundled.is_file()
                else project_root / "runtime/native/win-x64/crispasr.dll"
            )
        )
        self._model_lock = threading.RLock()
        self._recognizer = self._vad = self._endpoint = None
        self.on_progress = on_progress
        self.model_settings = ModelSettings.load(root / "data/model-settings.json")
        if device is not None:
            self.model_settings = replace(self.model_settings, device=device)
        self.device = self.model_settings.device
        self.cpu_threads = cpu_threads()

    def configure_models(self, settings):
        with self._model_lock:
            if settings != self.model_settings:
                self.close()
                self.model_settings = settings
                self.device = settings.device

    def close(self):
        with self._model_lock:
            if self._recognizer is not None:
                self._recognizer.close()
                self._recognizer = None
            self._vad = self._endpoint = None

    def _report(self, event: StartupEvent):
        if self.on_progress is not None:
            self.on_progress(event)

    def _segmenter(self):
        timer = StartupTimer(self._report)
        with timer.phase("endpoint_import"):
            from livecaptions_asr import ModelSegmenter, SileroVADModel, SmartTurnEndpoint

        for stage, attribute, create in [
            (
                "vad_prepare",
                "_vad",
                lambda: SileroVADModel.from_path(
                    self.model_settings.storage(self.root) / "endpoint/silero_vad.onnx"
                ),
            ),
            (
                "endpoint_prepare",
                "_endpoint",
                lambda: SmartTurnEndpoint.from_path(
                    self.model_settings.storage(self.root) / "endpoint/smart-turn-v3.2-cpu.onnx"
                ),
            ),
        ]:
            if getattr(self, attribute) is None:
                with timer.phase(stage):
                    model = create()
                    model.prepare()
                    setattr(self, attribute, model)
            else:
                timer.emit(stage, "reused")
        return ModelSegmenter(self._vad.create_detector(), self._endpoint)

    def recognizer(self):
        timer = StartupTimer(self._report)
        with timer.phase("recognizer_import"):
            from livecaptions_asr import Recognizer
            from livecaptions_asr.engines.native_options import NativeQwenOptions
            from livecaptions_asr.engines.native_qwen import NativeQwenEngine

        with self._model_lock:
            if self._recognizer is None:
                asset = asset_by_id(self.model_settings.selected_model)
                path = local_asset(
                    asset, self.model_settings.model_file or self.model_settings.storage(self.root)
                )
                if path is None:
                    raise RuntimeError(
                        "识别模型尚未下载，请在“模型管理”中下载或选择兼容 GGUF；旧 safetensors 缓存继续保留"
                    )
                threads = self.cpu_threads if self.device == "cpu" else GPU_THREADS
                logger.info(
                    "recognizer model=%s device=%s threads=%d logical_processors=%s",
                    asset.id,
                    self.device,
                    threads,
                    os.cpu_count(),
                )
                self._recognizer = Recognizer(
                    NativeQwenEngine(
                        NativeQwenOptions(
                            model_id="Qwen/Qwen3-ASR-"
                            + ("1.7B" if asset.id == "qwen-1.7b" else "0.6B"),
                            model_path=path,
                            library_path=self.library_path,
                            device=self.device,
                            precision=asset.precision,
                            threads=threads,
                        ),
                        on_progress=self._report,
                    )
                )
            return self._recognizer

    def runner(self, selection: InputSelection, *, recording=None) -> SessionRunner:
        with StartupTimer(self._report).phase("capture_import"):
            from livecaptions_audio import PcmSpool, WasapiRecording
            from livecaptions_audio.recording import RecordingBacklog

        def capture():
            backlog = PcmSpool()
            if recording is not None:
                backlog = RecordingBacklog(backlog, recording)
            device = WasapiRecording(
                selection.source,
                selection.microphone_id,
                selection.system_id,
                None,
                buffer_seconds=90,
                backlog=backlog,
            )
            if isinstance(recording, SessionRecording):
                recording.capture_thread = device.thread
                recording.capture_done = device.done_event
            return device

        return SessionRunner(
            self.recognizer(),
            self._segmenter,
            capture,
        )
