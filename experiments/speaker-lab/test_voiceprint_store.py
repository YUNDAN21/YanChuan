from math import cos, sin
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase

import numpy as np
from voiceprint_quality import speech_quality
from voiceprint_store import VoiceprintStore

from livecaptions_asr.voiceprints import VoiceSample


class LabTests(TestCase):
    def test_store(self):
        with TemporaryDirectory() as work:
            path = Path(work) / "synthetic.db"
            store = VoiceprintStore(path, "test")
            rev, b = store.load()
            sample = VoiceSample("s", (1.0, 0.0), 3, 0.9)
            rev = store.save(rev, b.confirm("a", "init", sample))
            other = VoiceprintStore(path, "test")
            _, b = other.load()
            rev = store.save(
                rev, b.finish("next", [VoiceSample("t", (cos(0.3), sin(0.3)), 3, 0.9)]).bank
            )
            self.assertEqual(len(other.load()[1].entries), 2)
            with self.assertRaisesRegex(ValueError, "already processed"):
                other.load()[1].confirm("b", "next", VoiceSample("u", (0.0, 1.0), 3, 0.9))
            with self.assertRaises(ValueError):
                other.save(rev - 1, b)
            with self.assertRaises(ValueError):
                VoiceprintStore(path, "other")
            rev, restored = other.undo(rev)
            self.assertEqual(restored, b)
            with self.assertRaises(ValueError):
                other.undo(rev)
            rev = other.save(rev, b.forget("a"))
            self.assertEqual(store.load()[1].entries, ())
            with self.assertRaises(ValueError):
                store.undo(rev)

    def test_silence_and_clipping(self):
        self.assertEqual(speech_quality(np.zeros(16000)), (0.0, 0.0))
        self.assertEqual(speech_quality(np.ones(16000)), (0.0, 0.0))
        self.assertEqual(speech_quality(np.tile([1.0, -1.0], 8000))[1], 0.0)
