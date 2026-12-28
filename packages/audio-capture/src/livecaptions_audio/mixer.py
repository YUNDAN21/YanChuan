from dataclasses import dataclass, field

import numpy as np

from livecaptions_asr.resample import to_16k


@dataclass(frozen=True)
class CapturedBlock:
    offset_seconds: float
    sample_rate: int
    samples: np.ndarray
    _pcm16k: list = field(default_factory=list, init=False, repr=False, compare=False)

    @property
    def end_seconds(self):
        return self.offset_seconds + len(self.samples) / self.sample_rate

    def pcm16k(self) -> np.ndarray:
        """Resampled once, then shared by every recognition window and the archive."""
        if not self._pcm16k:
            value = to_16k(self.samples, self.sample_rate)
            self._pcm16k.append(np.asarray(value, dtype=np.float32))
        return self._pcm16k[0]


def overlapping(track, start_seconds: float, end_seconds: float) -> list[CapturedBlock]:
    """Blocks in a track end in capture order, so scan back from the newest and stop early."""
    selected = []
    for block in reversed(track):
        if block.end_seconds <= start_seconds:
            break
        if block.offset_seconds < end_seconds:
            selected.append(block)
    selected.reverse()
    return selected


def mix_samples(
    tracks: list[list[CapturedBlock]],
    duration_seconds: float,
    start_seconds: float = 0,
    *,
    active_gain: bool = False,
) -> np.ndarray:
    """Place blocks on a shared monotonic timeline; silence retains its duration.

    Timing is callback-based, not sample-accurate hardware clock synchronization.
    By default each track has a constant gain. With active_gain, normalize only
    the sources covering each sample, including silent blocks, so a disabled
    input does not attenuate the remaining input after a source switch.
    """
    length = max(1, round(duration_seconds * 16000))
    mixed = np.zeros(length, dtype=np.float32)
    gain = 1 / max(1, len(tracks))
    coverage = np.zeros(length, dtype=np.uint8) if active_gain else None
    for track in tracks:
        present = np.zeros(length, dtype=bool) if active_gain else None
        for block in track:
            if (
                block.offset_seconds >= start_seconds + duration_seconds
                or block.end_seconds <= start_seconds
            ):
                continue
            samples = block.pcm16k()
            offset = round((block.offset_seconds - start_seconds) * 16000)
            if offset < 0:
                samples = samples[-offset:]
            start = max(0, offset)
            end = length
            if present is not None:
                end = min(end, round((block.end_seconds - start_seconds) * 16000))
            count = min(len(samples), end - start)
            if count > 0:
                region = slice(start, start + count)
                if present is None:
                    mixed[region] += samples[:count] * gain
                else:
                    # Callback jitter can overlap two blocks from the same source.
                    np.add(
                        mixed[region], samples[:count], out=mixed[region], where=~present[region]
                    )
                    present[region] = True
        if coverage is not None:
            coverage += present
    if coverage is not None:
        mixed /= np.maximum(coverage, 1)
    return np.clip(mixed, -1, 1)
