# Python 3.12 Unicode 字符谓词

四份位图由 CPython 3.12.14（Unicode Character Database 15.0.0）生成。

| 文件 | 值为 1 的条件 |
| --- | --- |
| `isdigit.bin` | `chr(cp).isdigit()` |
| `combining.bin` | `unicodedata.combining(chr(cp)) != 0` |
| `isspace.bin` | `chr(cp).isspace()` |
| `isalnum.bin` | `chr(cp).isalnum()` |

每份文件 139,264 字节。码点范围为 U+0000 至 U+10FFFF。对码点 `cp`，取第 `cp // 8` 个字节并检查掩码 `1 << (cp % 8)`。代理区 U+D800 至 U+DFFF 保留原位置，所有位为 0。文件无头部。

从仓库根目录加载 `work/rust/env.ps1` 后，使用 `uv run --project apps/desktop-backend --no-sync python rust/tools/oracle/make_unicode.py` 重新生成。
