"""Stable cross-process sidecars shared with lc-meetings. Closing releases the lock."""

import errno
import os
from pathlib import Path

from .deletion import _reject_link


def acquire(path, *, wait=False):
    path = Path(path)
    _reject_link(path)
    stream = path.open("a+b", buffering=0)
    try:
        if os.name == "nt":
            import msvcrt

            stream.seek(0)
            msvcrt.locking(stream.fileno(), msvcrt.LK_LOCK if wait else msvcrt.LK_NBLCK, 1)
        else:
            import fcntl

            fcntl.flock(stream, fcntl.LOCK_EX | (0 if wait else fcntl.LOCK_NB))
    except OSError as exc:
        stream.close()
        if not wait and exc.errno in (errno.EACCES, errno.EAGAIN, errno.EDEADLK):
            return None
        raise
    return stream
