"""生成合成音频，并为公开样本和合成音频保存 Python 解码基准。"""

import argparse
import io
import json
from time import perf_counter

from oracle_common import (
    ORACLE,
    SYNTHETIC,
    SYNTHETIC_NAMES,
    error_record,
    input_name,
    samples_dir,
    write_array,
    write_json,
)

# isort: split
import numpy as np
import soundfile as sf

from livecaptions_asr.audio import AudioDecoder
from livecaptions_asr.domain import ASRError

EXTRA_SYNTHETIC_NAMES = (
    "pcm-32.wav.fixture",
    "float-64.wav.fixture",
    "rf64.wav.fixture",
)


def generate_synthetic(*, extra_only=False):
    def tone(rate, frequency, seconds=1):
        time = np.arange(round(rate * seconds)) / rate
        return 0.25 * np.sin(2 * np.pi * frequency * time)

    original = (
        (np.zeros(48000), 16000, "WAV", "PCM_16"),
        (tone(16000, 440, 0.05), 16000, "WAV", "PCM_16"),
        (np.column_stack((tone(44100, 440), tone(44100, 660))), 44100, "WAV", "PCM_16"),
        (tone(16000, 350), 16000, "WAV", "PCM_U8"),
        (tone(16000, 550), 16000, "WAVEX", "PCM_16"),
        (tone(48000, 770), 48000, "WAV", "PCM_24"),
        (tone(22050, 900), 22050, "FLAC", "PCM_16"),
    )
    extra = (
        (tone(16000, 425), 16000, "WAV", "PCM_32"),
        (tone(16000, 625), 16000, "WAV", "DOUBLE"),
        (tone(16000, 825), 16000, "RF64", "PCM_16"),
    )
    SYNTHETIC.mkdir(parents=True, exist_ok=True)
    fixtures = list(zip(EXTRA_SYNTHETIC_NAMES, extra, strict=True))
    if not extra_only:
        fixtures = [*zip(SYNTHETIC_NAMES, original, strict=True), *fixtures]
    for name, (pcm, rate, format_, subtype) in fixtures:
        output = io.BytesIO()
        sf.write(output, pcm, rate, format=format_, subtype=subtype)
        payload = output.getvalue()
        # libsndfile puts a timestamp in the floating-point WAV PEAK chunk.
        if subtype == "DOUBLE":
            offset = payload.index(b"PEAK", 12)
            payload = payload[: offset + 12] + bytes(4) + payload[offset + 16 :]
        path = SYNTHETIC / name
        if not path.is_file() or path.read_bytes() != payload:
            path.write_bytes(payload)


def decode(source):
    name = input_name(source)
    destination = ORACLE / "decode" / (name + ".f32")
    chunks, parts = [], []
    record = {"input": name}
    try:
        for chunk in AudioDecoder().chunks(source, chunk_seconds=20):
            chunks.append(
                {
                    "index": len(chunks),
                    "start": chunk.start,
                    "end": chunk.end,
                    "boundary": chunk.boundary,
                    "samples": len(chunk.audio.samples),
                }
            )
            parts.append(chunk.audio.samples)
    except ASRError as error:
        record.update(error_record(error))
    else:
        record["ok"] = True
    pcm = np.concatenate(parts) if parts else np.empty(0, dtype=np.float32)
    write_array(destination, pcm, "f32")
    record.update(pcm=name + ".f32", samples=len(pcm), chunks=chunks)
    write_json(destination.with_suffix(".chunks.json"), record)
    return record


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    selection = parser.add_mutually_exclusive_group()
    selection.add_argument("--synthetic-only", action="store_true")
    selection.add_argument(
        "--extra-only", action="store_true", help="追加三份 O2 解码夹具到全量清单"
    )
    args = parser.parse_args()
    started = perf_counter()
    generate_synthetic(extra_only=args.extra_only)
    names = EXTRA_SYNTHETIC_NAMES if args.extra_only else (*SYNTHETIC_NAMES, *EXTRA_SYNTHETIC_NAMES)
    sources = [SYNTHETIC / name for name in names]
    if not args.synthetic_only and not args.extra_only:
        samples = samples_dir()
        sources.extend(sorted(samples.glob("asr_*.wav")))
        sources.append(samples / "long-public-zh.wav")
        sources.extend(sorted((samples / "fleurs").rglob("*.wav")))
    records = [decode(source) for source in sources]
    index = "synthetic-index.json" if args.synthetic_only else "index.json"
    destination = ORACLE / "decode" / index
    entries = [
        {key: value for key, value in record.items() if key != "chunks"} for record in records
    ]
    if args.extra_only:
        manifest = json.loads(destination.read_text(encoding="utf-8"))
        updated_inputs = {record["input"] for record in entries}
        manifest["files"] = [
            record for record in manifest["files"] if record["input"] not in updated_inputs
        ] + entries
    else:
        manifest = {"elapsed_seconds": perf_counter() - started, "files": entries}
    write_json(destination, manifest)
    failures = [
        record
        for record in records
        if not record["ok"]
        and (record["input"], record["error_code"])
        != ("synthetic/short-50ms.wav.fixture", "audio_too_short")
    ]
    print(
        f"{len(records)} files; {sum(record['ok'] for record in records)} decoded; "
        f"{len(failures)} unexpected errors; {perf_counter() - started:.2f}s"
    )
    return bool(failures)


if __name__ == "__main__":
    raise SystemExit(main())
