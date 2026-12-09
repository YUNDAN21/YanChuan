"""The numpy resampler reproduces the former scipy.signal.resample_poly behaviour."""

import json
import math
from pathlib import Path

import numpy as np
import pytest

from livecaptions_asr.resample import resample_poly, to_16k

FIXTURE = json.loads((Path(__file__).parent / "fixtures/resample_scipy.json").read_text("utf-8"))


@pytest.mark.parametrize("name", sorted(FIXTURE["cases"]))
def test_matches_recorded_scipy_output(name):
    case = FIXTURE["cases"][name]
    x = np.random.default_rng(case["seed"]).uniform(-1, 1, case["length"]).astype(np.float32)
    factor = math.gcd(case["rate"], 16000)
    y = resample_poly(x.astype(np.float64), 16000 // factor, case["rate"] // factor)
    assert len(y) == case["output_length"]
    np.testing.assert_allclose(y[::13], case["samples"], atol=1e-9)


def test_float32_input_stays_float32_and_16k_is_unchanged():
    x = np.linspace(-1, 1, 480, dtype=np.float32)
    assert to_16k(x, 48000).dtype == np.float32
    assert to_16k(x, 16000) is x or np.array_equal(to_16k(x, 16000), x)


@pytest.mark.parametrize("rate", [44100, 48000])
def test_tone_is_kept_and_alias_is_removed(rate):
    t = np.arange(rate) / rate
    kept = to_16k(np.sin(2 * np.pi * 1000 * t), rate)
    removed = to_16k(np.sin(2 * np.pi * 10000 * t), rate)  # above the 8 kHz output Nyquist
    middle = slice(1000, 15000)
    assert abs(np.sqrt(np.mean(kept[middle] ** 2)) - np.sqrt(0.5)) < 0.01
    assert np.sqrt(np.mean(removed[middle] ** 2)) < 0.01 * np.sqrt(0.5)
