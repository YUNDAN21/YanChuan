"""Polyphase resampling to 16 kHz without SciPy.

Equivalent to ``scipy.signal.resample_poly(x, up, down)`` with its defaults: the same
Kaiser-windowed (beta 5.0) low-pass FIR of ``20 * max(up, down) + 1`` taps, the same
padding and the same output alignment and length. Only the summation order differs, so
results match to floating-point rounding while the 100+ MB dependency is avoided.
"""

import math
from functools import lru_cache

import numpy as np
from numpy.lib.stride_tricks import sliding_window_view


@lru_cache(maxsize=32)
def _design(up: int, down: int):
    max_rate = max(up, down)
    half_len = 10 * max_rate
    taps = 2 * half_len + 1
    cutoff = 1.0 / max_rate
    m = np.arange(taps) - half_len
    h = cutoff * np.sinc(cutoff * m) * np.kaiser(taps, 5.0)
    h = h / h.sum() * up
    pre_pad = down - half_len % down
    h = np.concatenate((np.zeros(pre_pad), h))
    skip = (half_len + pre_pad) // down
    width = math.ceil(len(h) / up)
    padded = np.zeros(width * up)
    padded[: len(h)] = h
    # bank[phase, t] = h[phase + t * up] holds the taps that meet real input samples.
    # It is stored reversed so a window of consecutive inputs is a plain dot product.
    return h, padded.reshape(width, up).T[:, ::-1].copy(), skip


def resample_poly(x, up: int, down: int) -> np.ndarray:
    source = np.asarray(x)
    dtype = np.float32 if source.dtype == np.float32 else np.float64
    x = source.astype(np.float64)
    factor = math.gcd(up, down)
    up, down = up // factor, down // factor
    if up == down == 1:
        return x.astype(dtype)
    n = len(x)
    total = n * up
    count = total // down + bool(total % down)
    h, bank, skip = _design(up, down)
    if up == 1:
        # Pure decimation: one C-speed convolution, then every down-th sample.
        y = np.convolve(x, h)[skip * down :: down][:count]
        return np.pad(y, (0, count - len(y))).astype(dtype)
    width = bank.shape[1]
    last = ((skip + count - 1) * down) // up
    # windows[s] holds inputs s-width+1 .. s; positions outside the signal read zeros.
    padded = np.zeros(max(width - 1 + n, last + width))
    padded[width - 1 : width - 1 + n] = x
    windows = sliding_window_view(padded, width)
    y = np.empty(count)
    # Outputs j, j+up, j+2up, ... share one filter phase and step through the input by down.
    for j in range(min(up, count)):
        position = (skip + j) * down
        base, phase = position // up, position % up
        rows = len(range(j, count, up))
        y[j::up] = windows[base : base + (rows - 1) * down + 1 : down] @ bank[phase]
    return y.astype(dtype)


def to_16k(samples, rate: int) -> np.ndarray:
    """Resample mono PCM at ``rate`` Hz to 16 kHz."""
    if rate == 16000:
        return np.asarray(samples)
    factor = math.gcd(rate, 16000)
    return resample_poly(samples, 16000 // factor, rate // factor)
