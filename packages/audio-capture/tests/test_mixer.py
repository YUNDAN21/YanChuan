import numpy as np
from livecaptions_audio import mixer
from livecaptions_audio.mixer import CapturedBlock, mix_samples, overlapping

from livecaptions_asr.resample import to_16k


def track(rate=48000, blocks=400, frames=1024, seed=0):
    generator = np.random.default_rng(seed)
    result, offset = [], 0.0
    for _ in range(blocks):
        samples = generator.uniform(-0.5, 0.5, frames).astype(np.float32)
        result.append(CapturedBlock(offset, rate, samples))
        # Callback timing jitters, but each block ends when its callback runs.
        offset += frames / rate + generator.uniform(-0.002, 0.002)
    return result


def test_backward_scan_selects_exactly_the_overlapping_blocks():
    blocks = track()
    end = blocks[-1].end_seconds
    for start, stop in [
        (0, 0.5),
        (3.1, 4.2),
        (end - 1.0, end),
        (end - 0.1, end + 1),
        (end, end + 1),
    ]:
        expected = [b for b in blocks if b.offset_seconds < stop and b.end_seconds > start]
        assert overlapping(blocks, start, stop) == expected


def test_cached_resampling_matches_per_block_resampling(monkeypatch):
    blocks = track(rate=44100, blocks=120)
    start, duration = 0.7, 1.3
    reference = np.zeros(round(duration * 16000), dtype=np.float32)
    for block in blocks:
        if block.offset_seconds >= start + duration or block.end_seconds <= start:
            continue
        samples = to_16k(block.samples, block.sample_rate)
        offset = round((block.offset_seconds - start) * 16000)
        if offset < 0:
            samples = samples[-offset:]
        begin = max(0, offset)
        count = min(len(samples), len(reference) - begin)
        if count > 0:
            reference[begin : begin + count] += samples[:count]
    calls = []
    original = mixer.to_16k
    monkeypatch.setattr(mixer, "to_16k", lambda *args: calls.append(1) or original(*args))
    first = mix_samples([blocks], duration, start)
    second = mix_samples([blocks], duration, start)
    np.testing.assert_allclose(first, np.clip(reference, -1, 1), atol=1e-6)
    np.testing.assert_array_equal(first, second)
    used = sum(1 for b in blocks if b.offset_seconds < start + duration and b.end_seconds > start)
    assert len(calls) == used, "a block was resampled more than once"


def test_active_gain_never_sums_adjacent_blocks_of_one_source():
    for jitter in (0, -0.00025):
        blocks = [
            CapturedBlock(
                i * 1024 / 48000 + (jitter if i else 0), 48000, np.full(1024, 0.25, np.float32)
            )
            for i in range(3)
        ]
        pcm = mix_samples([blocks], 0.064, active_gain=True)
        assert 0.15 < pcm[341] < 0.3 and pcm.max() < 0.3
