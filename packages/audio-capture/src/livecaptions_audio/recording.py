"""Tee the transient backlog to an injected persistent PCM writer without retaining audio."""

import numpy as np


class RecordingBacklog:
    def __init__(self, backlog, recording):
        self.backlog = backlog
        self.recording = recording

    @property
    def duration(self):
        return self.backlog.duration

    def append(self, samples):
        self.backlog.append(samples)
        self.recording.append_pcm((np.clip(samples, -1, 1) * 32767).astype("<i2").tobytes())

    def samples(self, start, end):
        return self.backlog.samples(start, end)

    def finish(self):
        try:
            self.backlog.finish()
        finally:
            self.recording.finish()

    def close(self):
        try:
            self.backlog.close()
        finally:
            self.recording.finish()
