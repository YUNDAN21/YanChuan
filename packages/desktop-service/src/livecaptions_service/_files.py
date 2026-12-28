"""File ownership conventions shared with lc-service."""

import os
from pathlib import Path
from uuid import uuid4

from livecaptions_meetings.ownership import acquire


class ModelConflict(ValueError):
    def __init__(self):
        super().__init__("该目录中存在不兼容的同名文件，请另选目录。")


def destination_lock(path):
    path.parent.mkdir(parents=True, exist_ok=True)
    lock = acquire(Path(str(path) + ".lc-download.lock"))
    if lock is None:
        raise RuntimeError("其他实例正在下载该模型")
    return lock


def require_empty(path):
    if os.path.lexists(path):
        raise ModelConflict()


def write_settings(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    with acquire(path.with_suffix(".lc-settings.lock"), wait=True):
        temporary = path.with_suffix(f".{uuid4().hex}.tmp")
        output = temporary.open("x", encoding="utf-8")
        try:
            with output:
                output.write(text)
            temporary.replace(path)
        finally:
            temporary.unlink(missing_ok=True)
