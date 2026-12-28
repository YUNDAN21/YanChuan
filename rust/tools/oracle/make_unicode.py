"""导出 Python 3.12 的 Unicode 字符谓词位图。"""

import sys
import unicodedata

from oracle_common import TESTDATA

CODEPOINT_COUNT = 0x110000
PREDICATES = {
    "isdigit": str.isdigit,
    "combining": unicodedata.combining,
    "isspace": str.isspace,
    "isalnum": str.isalnum,
}


def bitmap(predicate):
    result = bytearray(CODEPOINT_COUNT // 8)
    for codepoint in range(CODEPOINT_COUNT):
        if not 0xD800 <= codepoint <= 0xDFFF and predicate(chr(codepoint)):
            result[codepoint // 8] |= 1 << (codepoint % 8)
    return result


def main():
    if sys.version_info[:2] != (3, 12):
        raise SystemExit("Unicode fixtures require Python 3.12")
    destination = TESTDATA / "unicode"
    destination.mkdir(parents=True, exist_ok=True)
    for name, predicate in PREDICATES.items():
        (destination / f"{name}.bin").write_bytes(bitmap(predicate))
    print(
        f"{len(PREDICATES)} bitmaps; Python {sys.version.split()[0]}; "
        f"UCD {unicodedata.unidata_version}"
    )


if __name__ == "__main__":
    main()
