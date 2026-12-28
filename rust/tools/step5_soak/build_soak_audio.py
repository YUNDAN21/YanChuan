"""Build the fixed B1 public-sample master and its scoring manifest."""

import argparse
import json
import random
import wave
from pathlib import Path

import numpy as np
import soundfile as sf

REPO = Path(__file__).resolve().parents[3]
OUTPUT = REPO / "work/rust/step5/soak"
RATE = 16000
SEED = 20261210


def build(samples, corpus, output, *, zh_count=56, en_count=8):
    references = {row["path"]: row["reference"] for row in corpus["samples"]}
    zh = sorted((samples / "fleurs/zh").glob("*.wav"))[:zh_count]
    en = sorted((samples / "fleurs/en").glob("*.wav"))[:en_count]
    if len(zh) != zh_count or len(en) != en_count:
        raise ValueError("Missing required FLEURS samples")
    # Place the short Chinese sample near the middle; distribute English across the tape.
    zh.insert(len(zh) // 2, samples / "asr_zh.wav")
    ordered = list(zh)
    for i, path in reversed(list(enumerate(en, 1))):
        ordered.insert(round(i * len(zh) / (len(en) + 1)), path)
    output.mkdir(parents=True, exist_ok=True)
    rng = random.Random(SEED)
    frames = 0
    segments = []
    with wave.open(str(output / "master.wav"), "wb") as dest:
        dest.setparams((1, 2, RATE, 0, "NONE", "not compressed"))
        for path in ordered:
            relative = path.relative_to(samples).as_posix()
            source = f"data/samples/{relative}"
            language = "en" if path.parent.name == "en" else "zh"
            if path.name == "asr_zh.wav":
                annotation = path.with_suffix(".txt")
                reference = annotation.read_text("utf-8").strip() if annotation.is_file() else None
                if not reference and path.with_suffix(".json").is_file():
                    row = json.loads(path.with_suffix(".json").read_text("utf-8"))
                    reference = row.get("reference") or row.get("text")
            else:
                reference = references[source]
            start = frames
            with sf.SoundFile(path) as audio:
                if audio.samplerate != RATE or audio.channels != 1:
                    raise ValueError(f"Unexpected sample format: {relative}")
                for block in audio.blocks(blocksize=RATE, dtype="float32"):
                    if not np.isfinite(block).all():
                        raise ValueError(f"Nonfinite audio: {relative}")
                    # libsndfile does not scale FLOAT WAV when read directly as integers.
                    pcm = np.clip(np.rint(block * 32768), -32768, 32767).astype("<i2")
                    dest.writeframesraw(pcm.tobytes())
                    frames += len(block)
            segments.append(
                {
                    "source": source,
                    "language": language,
                    "start_frame": start,
                    "end_frame": frames,
                    "start_seconds": start / RATE,
                    "end_seconds": frames / RATE,
                    "reference": reference,
                }
            )
            # The final gap also separates successive loops of the master.
            silence = rng.randint(round(0.8 * RATE), round(2.5 * RATE))
            segments[-1]["silence_after_frames"] = silence
            dest.writeframesraw(bytes(silence * 2))
            frames += silence
    manifest = {
        "sample_rate": RATE,
        "seed": SEED,
        "corpus_revision": corpus.get("revision"),
        "frames": frames,
        "duration_seconds": frames / RATE,
        "segments": segments,
    }
    (output / "manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    return manifest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--samples", type=Path, default=REPO / "data/samples")
    parser.add_argument(
        "--corpus",
        type=Path,
        default=REPO.with_name("LiveCaptions") / "work/native-migration/corpus.json",
    )
    parser.add_argument("--output", type=Path, default=OUTPUT)
    parser.add_argument("--zh-count", type=int, default=56)
    parser.add_argument("--en-count", type=int, default=8)
    args = parser.parse_args()
    if min(args.zh_count, args.en_count) < 0:
        parser.error("counts must be nonnegative")
    manifest = build(
        args.samples,
        json.loads(args.corpus.read_text("utf-8")),
        args.output,
        zh_count=args.zh_count,
        en_count=args.en_count,
    )
    print(f"{len(manifest['segments'])} samples, {manifest['duration_seconds']:.3f}s")


if __name__ == "__main__":
    main()
