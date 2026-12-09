import numpy as np
from livecaptions_audio import PcmSpool
from livecaptions_audio.recording import RecordingBacklog


def test_tee_preserves_spool_read_after_stop_and_release(tmp_path):
    class Recording:
        pcm = b""
        finished = False

        def append_pcm(self, pcm):
            self.pcm += pcm

        def finish(self):
            self.finished = True

    writer = Recording()
    spool = PcmSpool(tmp_path)
    tee = RecordingBacklog(spool, writer)
    source = np.linspace(-0.8, 0.8, 16000, dtype=np.float32)
    tee.append(source)
    tee.finish()
    assert tee.duration == 1 and writer.finished
    np.testing.assert_array_equal(
        tee.samples(0, 1), np.frombuffer(writer.pcm, "<i2").astype(np.float32) / 32768
    )
    tee.close()
    tee.close()
    assert not list(tmp_path.iterdir())
