from livecaptions_asr.domain import ASRError
from livecaptions_asr.stream import StreamOptions


class CaptionCapture:
    """Expose the HTTP app's registered recording to SessionRunner."""

    def __init__(self, recordings, selection, save_audio, on_started, on_status):
        self.recordings = recordings
        self.selection = selection
        self.save_audio = save_audio
        self.on_started = on_started
        self.on_status = on_status
        self.id = None
        self.stopped = False
        self.read_seconds = 0.0

    def start(self):
        status = self.recordings.start(
            *self.selection, save_audio=self.save_audio, defer_sections=True
        )
        self.id = status["id"]
        self.on_started(self.id)

    def heartbeat(self):
        # Only HTTP client activity should renew the recording's idle timeout.
        pass

    def status(self):
        status = self.recordings.status(self.id)
        self.stopped = status["state"] == "stopped"
        self.on_status(status)
        if status["state"] == "error":
            raise ASRError("capture_failed", "录音设备发生错误。")
        return status

    def window(self, start, end):
        audio = self.recordings.window(self.id, start, end)
        self.read_seconds += end - start
        return audio

    def request_stop(self):
        if self.id is not None:
            self.recordings.request_stop(self.id)

    def stop(self):
        if self.id is not None:
            try:
                self.recordings.finish(self.id)
            except Exception as exc:
                raise ASRError("capture_failed", str(exc)) from exc
            self.status()


class CaptionRecognizer:
    def __init__(self, recognizer, config, capture, on_processed):
        self.recognizer = recognizer
        self.config = config
        self.capture = capture
        self.on_processed = on_processed

    def prepare(self):
        self.recognizer.prepare()

    def create_stream(self, *, language, segmenter):
        config = self.config
        stream = self.recognizer.create_stream(
            language,
            segmenter=segmenter,
            options=StreamOptions(
                threshold=config.live_energy_threshold,
                silence_seconds=config.live_silence_seconds,
                max_segment_seconds=config.live_segment_seconds,
                update_seconds=config.live_update_seconds,
                semantic_seconds=config.semantic_max_seconds,
            ),
        )
        return CaptionStream(stream, self.capture, self.on_processed)


class CaptionStream:
    def __init__(self, stream, capture, on_processed):
        self.stream = stream
        self.capture = capture
        self.on_processed = on_processed

    @property
    def closed(self):
        return self.stream.closed

    def feed(self, samples, *, emit_partial):
        yield from self.stream.feed(samples, emit_partial=emit_partial and not self.capture.stopped)
        self.on_processed(self.stream.duration_seconds)

    def finish(self):
        return self.stream.finish()

    def cancel(self):
        self.stream.cancel()
