"""Compare the M6 JSONL runs with O2, then verify PCM and PCM16 sidecars."""

import json
import sys
from collections import Counter
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

from compare_runs import compare
from oracle_common import ORACLE, write_json

# isort: split
import numpy as np


def main():
    root = ORACLE / "live"
    cases = json.loads((HERE / "cases.json").read_text(encoding="utf-8"))
    summary = {}
    for case in [*cases["sessions"], cases["recording"]]:
        name = case["name"]
        is_session = "polls" in case
        left = root / "python" / f"{name}.jsonl"
        right = root / "rust" / f"{name}.jsonl"
        result = compare(left, right, require_nonempty=is_session)
        a, b = (np.fromfile(path.with_suffix(".f32"), dtype="<f4") for path in (left, right))
        if len(a) == len(b):
            differing = int(np.count_nonzero(a.view("<u4") != b.view("<u4")))
            max_diff = float(np.max(np.abs(a.astype("f8") - b), initial=0))
        else:
            differing = max_diff = None
        result.update(
            pcm_samples=[len(a), len(b)],
            pcm_differing_samples=differing,
            pcm_max_abs_diff=max_diff,
            record_counts=dict(
                Counter(
                    json.loads(line)["kind"]
                    for line in left.read_text(encoding="utf-8").splitlines()
                )
            ),
        )
        passed = result["exact_match"] and result["pcm_identity"] == "bitwise_equal" and len(a) > 0
        if not is_session:
            for suffix in ("spool", "recording"):
                file = f"{name}.{suffix}.i16"
                x, y = ((root / side / file).read_bytes() for side in ("python", "rust"))
                byte_match = bool(x) and x == y
                result[suffix] = {"bytes": [len(x), len(y)], "bitwise_equal": byte_match}
                passed &= byte_match
        result["passed"] = passed
        summary[name] = result
        print(
            f"{name}: {'match' if passed else 'difference'}, {len(a)} PCM samples, {differing} differ, max abs {max_diff}"
        )
        if result["first_difference"] is not None:
            print(result["first_difference"])
    write_json(root / "comparison.json", summary)
    return int(not all(result["passed"] for result in summary.values()))


if __name__ == "__main__":
    raise SystemExit(main())
