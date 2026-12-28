"""Score an lc fleurs run against the pinned FLEURS manifest."""

import argparse
import json
import math
import statistics
import unicodedata
from pathlib import Path

import numpy as np

try:
    from rapidfuzz.distance.Levenshtein import distance as edit_distance
except ImportError:

    def edit_distance(reference, hypothesis):
        previous = list(range(len(hypothesis) + 1))
        for reference_index, reference_unit in enumerate(reference, 1):
            current = [reference_index]
            for index, hypothesis_unit in enumerate(hypothesis, 1):
                current.append(
                    min(
                        previous[index] + 1,
                        current[index - 1] + 1,
                        previous[index - 1] + (reference_unit != hypothesis_unit),
                    )
                )
            previous = current
        return previous[-1]


REPOSITORY = Path(__file__).resolve().parents[3]
DEFAULT_CORPUS = REPOSITORY.with_name("LiveCaptions") / "work/native-migration/corpus.json"
BASELINE_RATES = {"zh": 0.076963, "en": 0.044012, "ja": 0.095926}


def normalize(text, language):
    text = unicodedata.normalize("NFKC", text).lower()
    text = "".join(c if c.isalnum() or c.isspace() else " " for c in text)
    return text.split() if language == "en" else list("".join(text.split()))


def sample_key(row):
    return row["language"], row["id"], row["path"]


def score(corpus, predictions, summary):
    samples = corpus["samples"]
    if not samples or any(row["language"] not in BASELINE_RATES for row in samples):
        raise ValueError("FLEURS corpus must contain samples in zh, en or ja")
    if summary["corpus_revision"] != corpus["revision"] or summary["sample_count"] != len(samples):
        raise ValueError("FLEURS summary does not match the corpus revision and sample count")
    references = {sample_key(row): row["reference"] for row in samples}
    if len(references) != len(samples):
        raise ValueError("duplicate sample in FLEURS corpus")

    rows = []
    for row in predictions:
        key = sample_key(row)
        if key not in references:
            raise ValueError(f"unexpected or duplicate prediction for {key}")
        reference = references.pop(key)
        ref, hyp = normalize(reference, row["language"]), normalize(row["text"], row["language"])
        if not (
            math.isfinite(row["seconds"])
            and row["seconds"] > 0
            and math.isfinite(row["seconds_inference"])
            and row["seconds_inference"] >= 0
        ):
            raise ValueError(f"invalid audio or inference seconds for {key}")
        edits = edit_distance(ref, hyp)
        rows.append(
            {
                **row,
                "reference": reference,
                "edits": edits,
                "reference_units": len(ref),
                "empty": not bool(hyp),
                "error_rate": edits / max(1, len(ref)),
            }
        )
    if references:
        raise ValueError(f"missing predictions for {len(references)} samples")

    languages = {}
    for language, baseline in BASELINE_RATES.items():
        group = [row for row in rows if row["language"] == language]
        if not group:
            continue
        reference_units = sum(row["reference_units"] for row in group)
        if not reference_units:
            raise ValueError(f"no reference units for {language}")
        edits = sum(row["edits"] for row in group)
        times = [row["seconds_inference"] for row in group]
        audio_seconds = sum(row["seconds"] for row in group)
        inference_seconds = sum(times)
        error_rate = edits / reference_units
        languages[language] = {
            "clips": len(group),
            "audio_seconds": audio_seconds,
            "inference_seconds": inference_seconds,
            "metric": "WER" if language == "en" else "CER",
            "edits": edits,
            "reference_units": reference_units,
            "error_rate": error_rate,
            "python_q8_error_rate": baseline,
            "delta_percentage_points": 100 * (error_rate - baseline),
            "median_seconds": statistics.median(times),
            "p95_seconds": float(np.percentile(times, 95)),
            "empty_outputs": sum(row["empty"] for row in group),
            "rtf": inference_seconds / audio_seconds,
        }

    audio_seconds = sum(row["seconds"] for row in rows)
    inference_seconds = sum(row["seconds_inference"] for row in rows)
    return {
        **summary,
        "python_baseline": {
            "model": "Qwen3-ASR-0.6B Q8_0",
            "device_option": "vulkan",
            "device": "Vulkan1",
            "adapter": "RTX 5060 Laptop GPU",
            "source": "docs/native-vulkan-migration.md",
        },
        "audio_seconds": audio_seconds,
        "inference_seconds": inference_seconds,
        "rtf": inference_seconds / audio_seconds,
        "languages": languages,
        "samples": rows,
    }


def markdown(report):
    lines = [
        "# FLEURS 识别评分",
        "",
        (
            f"Rust 使用 {report['device']}，{report['threads']} 个线程。"
            f"准备耗时 {report['prepare_seconds']:.3f} 秒，"
            f"首次推理耗时 {report['first_real_inference_seconds']:.3f} 秒。"
            "表内计时仅使用逐条识别记录。"
        ),
        "",
        (
            "Python 0.6B Q8_0 基线使用默认设备选项 vulkan，"
            "迁移报告记录实际设备为 Vulkan1（RTX 5060 Laptop GPU）。"
        ),
        "",
        (
            "| 语言 | 样本数 | 音频秒数 | 指标 | Rust | Python Vulkan | 差值（百分点） |"
            " 中位数（秒） | P95（秒） | 空输出 | RTF |"
        ),
        "| --- | ---: | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for language, row in report["languages"].items():
        lines.append(
            f"| {language} | {row['clips']} | {row['audio_seconds']:.2f} | {row['metric']} |"
            f" {row['error_rate']:.4%} | {row['python_q8_error_rate']:.4%} |"
            f" {row['delta_percentage_points']:+.4f} | {row['median_seconds']:.3f} |"
            f" {row['p95_seconds']:.3f} | {row['empty_outputs']} | {row['rtf']:.4f} |"
        )
    lines.append("")
    lines.append(
        f"全部 {report['sample_count']} 条音频共 {report['audio_seconds']:.2f} 秒，"
        f"逐条推理合计 {report['inference_seconds']:.2f} 秒，RTF 为 {report['rtf']:.4f}。"
    )
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", type=Path, default=DEFAULT_CORPUS)
    parser.add_argument("--run-dir", type=Path, required=True)
    args = parser.parse_args()
    try:
        corpus = json.loads(args.corpus.read_text("utf-8"))
        summary = json.loads((args.run_dir / "summary.json").read_text("utf-8"))
        with (args.run_dir / "samples.jsonl").open(encoding="utf-8") as stream:
            report = score(corpus, (json.loads(line) for line in stream), summary)
    except (OSError, KeyError, TypeError, ValueError) as error:
        parser.error(str(error))

    (args.run_dir / "report.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    (args.run_dir / "report.md").write_text(markdown(report), encoding="utf-8")


if __name__ == "__main__":
    main()
