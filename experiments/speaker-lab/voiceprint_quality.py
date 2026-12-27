"""Simple signal checks for the offline speaker lab, not a calibrated noise estimator."""

import numpy as np


def speech_quality(pcm, sample_rate=16000):
    """Return approximate active seconds and a bounded quality estimate for mono float PCM."""
    x = np.asarray(pcm, dtype=np.float64)
    width = round(sample_rate * 0.02)
    if x.ndim != 1 or width < 1 or len(x) < width or not np.isfinite(x).all():
        raise ValueError("expected finite mono audio with at least one 20 ms frame")
    frames = x[: len(x) // width * width].reshape(-1, width)
    frames = frames - frames.mean(axis=1, keepdims=True)
    db = 10 * np.log10(np.mean(frames * frames, axis=1) + 1e-12)
    high = np.percentile(db, 90)
    active = db[db >= max(-55, high - 27)]
    if not len(active):
        return 0.0, 0.0
    level = np.clip((high + 55) / 22, 0, 1)
    # Penalize flat, noise-like energy, clipping and large level changes.
    contrast = np.clip((high - np.percentile(db, 10) - 2) / 14, 0, 1)
    variation = np.clip((13 - np.std(active)) / 7, 0, 1)
    clipping = np.clip(1 - np.mean(np.abs(x) >= 0.995) * 80, 0, 1)
    quality = level * (0.60 * contrast + 0.40 * variation) * clipping
    return len(active) * width / sample_rate, float(quality)
