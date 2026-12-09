"""Transient backlog spool: lossless reads, deletion on close, disk failures degrade quietly."""

import numpy as np
import pytest
from livecaptions_audio import PcmSpool
from livecaptions_audio import spool as module

from livecaptions_asr.domain import ASRError


def test_spool_reads_back_audio_after_writing_ends_and_deletes_it_on_close(tmp_path):
    spool = PcmSpool(tmp_path)
    assert not list(tmp_path.iterdir())  # nothing on disk until audio arrives
    for value in (0.1, -0.2, 0.3):
        spool.append(np.full(16000, value, np.float32))
    spool.finish()
    assert spool.duration == 3
    np.testing.assert_allclose(spool.samples(1, 2), -0.2, atol=1e-4)
    np.testing.assert_allclose(spool.samples(2.5, 3), 0.3, atol=1e-4)
    with pytest.raises(ASRError) as error:
        spool.samples(2.5, 3.5)
    assert error.value.code == "capture_backlog"
    assert len(list(tmp_path.iterdir())) == 1
    spool.close()
    assert not list(tmp_path.iterdir())
    spool.append(np.zeros(16000, np.float32))  # a late capture write never recreates it
    assert spool.duration == 0 and not list(tmp_path.iterdir())


def test_disk_failure_disables_the_spool_instead_of_failing_capture(tmp_path, monkeypatch):
    def unavailable(**_):
        raise OSError("disk full")

    monkeypatch.setattr(module.tempfile, "TemporaryFile", unavailable)
    spool = PcmSpool(tmp_path)
    spool.append(np.zeros(16000, np.float32))
    spool.append(np.zeros(16000, np.float32))
    assert spool.duration == 0
    with pytest.raises(ASRError) as error:
        spool.samples(0, 1)
    assert error.value.code == "capture_backlog"
    spool.finish()
    spool.close()
