"""Durable meeting notes. SQLite is canonical; Markdown is a readable export."""

import json
import math
import sqlite3
import threading
from contextlib import ExitStack, closing
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path
from uuid import uuid4

from .ownership import acquire

EXPORT_ERROR = "会议内容已保存，导出文件写入失败；请检查目录权限或磁盘空间后重试导出。"
READ_ONLY = "此会议包含新版文件进度或发言人信息，请使用 Rust 后台修改或导出。"
PUBLIC_FIELDS = ("id", "title", "started_at", "ended_at", "status", "summary_cursor")


def _public_metadata(row):
    meta = {key: row[key] for key in PUBLIC_FIELDS if key in row}
    progress = row.get("file_progress")
    if "file_processed_ms" in row:
        progress = {"processed_ms": row["file_processed_ms"], "total_ms": row.get("file_total_ms")}
        if row.get("file_chunks") is not None:
            progress["committed_chunks"] = row["file_chunks"]
        if row.get("file_eof"):
            progress["eof"] = True
    if isinstance(progress, dict):
        meta["file_progress"] = {
            k: progress[k]
            for k in ("processed_ms", "total_ms", "committed_chunks", "eof")
            if k in progress
        }
    return meta


def utc_now():
    return datetime.now(UTC).isoformat()


def timestamp(seconds: float) -> str:
    hours, remainder = divmod(max(0, int(seconds)), 3600)
    minutes, seconds = divmod(remainder, 60)
    return f"{hours:02d}:{minutes:02d}:{seconds:02d}"


@dataclass(frozen=True)
class TranscriptEntry:
    id: int
    source_key: str
    start_seconds: float
    end_seconds: float
    text: str

    def markdown(self):
        return f"[{timestamp(self.start_seconds)}–{timestamp(self.end_seconds)}] {self.text}"


@dataclass(frozen=True)
class MeetingSummary:
    id: int
    first_entry: int
    last_entry: int
    start_seconds: float
    end_seconds: float
    text: str
    model: str
    created_at: str


class MeetingStore:
    def __init__(self, directory: Path):
        self.directory = Path(directory)
        self._lock = threading.RLock()
        self.export_error = ""
        self._reference = None
        self._reference_key = None
        self._db = sqlite3.connect(self.directory / "meeting.sqlite3", check_same_thread=False)
        self._db.row_factory = sqlite3.Row
        self.read_only = bool(
            self._db.execute(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name GLOB 'speaker_*' "
                "UNION ALL SELECT 1 FROM pragma_table_info('meeting') WHERE name='file_processed_ms'"
            ).fetchone()
        )
        if self.read_only:
            self._db.execute("PRAGMA query_only=ON")
            self.export_error = READ_ONLY
        else:
            self._db.execute("PRAGMA journal_mode=WAL")
            self._db.execute("PRAGMA synchronous=FULL")

    def require_writable(self):
        if self.read_only:
            raise ValueError(READ_ONLY)

    @classmethod
    def create(cls, root: Path, title: str):
        directory = Path(root) / (datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ-") + uuid4().hex[:8])
        directory.mkdir(parents=True, exist_ok=False)
        store = cls(directory)
        store._db.executescript("""
            CREATE TABLE meeting(id TEXT PRIMARY KEY, title TEXT, started_at TEXT,
                                 ended_at TEXT, status TEXT, summary_cursor INTEGER DEFAULT 0);
            CREATE TABLE transcript(id INTEGER PRIMARY KEY, source_key TEXT UNIQUE,
                                    start_seconds REAL, end_seconds REAL, text TEXT);
            CREATE TABLE summary(id INTEGER PRIMARY KEY, first_entry INTEGER,
                last_entry INTEGER UNIQUE, start_seconds REAL, end_seconds REAL,
                text TEXT, model TEXT, created_at TEXT);
            CREATE TABLE summary_error(id INTEGER PRIMARY KEY, message TEXT, created_at TEXT);
        """)
        with store._db:
            store._db.execute(
                "INSERT INTO meeting(id,title,started_at,status) VALUES(?,?,?,?)",
                (uuid4().hex, title.strip() or "未命名会议", utc_now(), "preparing"),
            )
        store.export()
        return store

    @property
    def metadata(self):
        with self._lock:
            row = self._db.execute("SELECT * FROM meeting").fetchone()
            if row is None:
                raise ValueError("会议记录缺少元数据")
            return _public_metadata(dict(row))

    @property
    def last_entry(self):
        with self._lock:
            return self._db.execute("SELECT COALESCE(MAX(id),0) FROM transcript").fetchone()[0]

    def append(self, source_key: str, start_seconds: float, end_seconds: float, text: str):
        if (
            not all(math.isfinite(t) and t >= 0 for t in (start_seconds, end_seconds))
            or end_seconds < start_seconds
        ):
            raise ValueError("转写时间范围无效")
        text = text.strip()
        if not text:
            return None
        with self._lock, ExitStack() as locks:
            try:
                locks.enter_context(acquire(self.directory / ".lc-export.lock", wait=True))
            except OSError:
                self.export_error = EXPORT_ERROR
            with self._db:
                if self._db.execute(
                    "SELECT id FROM transcript WHERE source_key=?", (source_key,)
                ).fetchone():
                    return None
                result = self._db.execute(
                    "INSERT INTO transcript(source_key,start_seconds,end_seconds,text) VALUES(?,?,?,?)",
                    (source_key, start_seconds, end_seconds, text),
                )
                entry = TranscriptEntry(
                    result.lastrowid, source_key, start_seconds, end_seconds, text
                )
            # The committed row is the result; a locked or unwritable export must not stop
            # transcription. After a failed write the file may lack lines, so rewrite it whole.
            if self.export_error:
                locks.close()
                self.retry_export()
            else:
                try:
                    with (self.directory / "transcript.md").open("a", encoding="utf-8") as output:
                        output.write(entry.markdown() + "\n\n")
                except OSError:
                    self.export_error = EXPORT_ERROR
        return entry

    def entries(self, after=0, through=None):
        with self._lock:
            rows = self._db.execute(
                "SELECT * FROM transcript WHERE id>? AND id<=? ORDER BY id",
                (after, self.last_entry if through is None else through),
            ).fetchall()
            return [TranscriptEntry(**dict(row)) for row in rows]

    def pending_batch(self, through: int, max_chars=12000):
        selected, count = [], 0
        with self._lock:
            # Rows are read lazily, so a long backlog costs one batch per call, not the whole tail.
            rows = self._db.execute(
                "SELECT * FROM transcript WHERE id>? AND id<=? ORDER BY id",
                (self.metadata["summary_cursor"], through),
            )
            try:
                for row in rows:
                    entry = TranscriptEntry(**dict(row))
                    size = len(entry.markdown())
                    if selected and count + size > max_chars:
                        break
                    if size > max_chars:
                        raise ValueError("单条转写超过总结输入预算")
                    selected.append(entry)
                    count += size
            finally:
                rows.close()
        return selected

    def summaries(self):
        with self._lock:
            return [
                MeetingSummary(**dict(row))
                for row in self._db.execute("SELECT * FROM summary ORDER BY id").fetchall()
            ]

    def last_summary(self):
        with self._lock:
            row = self._db.execute("SELECT * FROM summary ORDER BY id DESC LIMIT 1").fetchone()
            return MeetingSummary(**dict(row)) if row else None

    def save_summary(self, entries: list[TranscriptEntry], text: str, model: str):
        if not text.strip() or not entries:
            raise ValueError("总结内容或范围为空")
        with self._lock, self._db:
            self._db.execute("BEGIN IMMEDIATE")
            cursor = self.metadata["summary_cursor"]
            expected = self.entries(cursor, entries[-1].id)
            if expected != list(entries):
                raise ValueError("总结范围与当前进度不一致")
            result = self._db.execute(
                "INSERT INTO summary(first_entry,last_entry,start_seconds,end_seconds,text,model,created_at)"
                " VALUES(?,?,?,?,?,?,?)",
                (
                    entries[0].id,
                    entries[-1].id,
                    entries[0].start_seconds,
                    entries[-1].end_seconds,
                    text.strip(),
                    model,
                    utc_now(),
                ),
            )
            self._db.execute("UPDATE meeting SET summary_cursor=?", (entries[-1].id,))
            summary_id = result.lastrowid
        # The transcript export is already current, so only the summary files change.
        self._export_summaries()
        with self._lock:
            row = self._db.execute("SELECT * FROM summary WHERE id=?", (summary_id,)).fetchone()
            return MeetingSummary(**dict(row))

    def record_summary_error(self, message: str):
        with self._lock, self._db:
            self._db.execute(
                "INSERT INTO summary_error(message,created_at) VALUES(?,?)", (message, utc_now())
            )

    def summary_errors(self):
        with self._lock:
            return [
                dict(row)
                for row in self._db.execute("SELECT * FROM summary_error ORDER BY id").fetchall()
            ]

    def set_status(self, status: str, *, ended=False):
        with self._lock, self._db:
            self._db.execute(
                "UPDATE meeting SET status=?, ended_at=COALESCE(?,ended_at)",
                (status, utc_now() if ended else None),
            )
        self.retry_export()

    def rename(self, title: str):
        self.require_writable()
        title = title.strip()
        if not title or "\n" in title or "\r" in title:
            raise ValueError("会议名称须为非空单行文字")
        with self._lock:
            with self._db:
                self._db.execute("UPDATE meeting SET title=?", (title,))
            self.retry_export()
            return self.metadata

    def content(self, kind="all"):
        """Canonical readable text for clipboard and disk, including every confirmed entry."""
        if kind not in {"all", "transcript", "summaries"}:
            raise ValueError("不支持的会议内容类型")
        with self._lock:
            meta = self.metadata
            parts = [f"# {meta['title']}\n\n开始时间：{meta['started_at']}"]
            if kind in {"all", "transcript"}:
                parts.append("## 会议转写\n\n" + "\n\n".join(e.markdown() for e in self.entries()))
            if kind in {"all", "summaries"}:
                parts.append(
                    "## 分时段总结\n\n"
                    + "\n\n".join(
                        f"### {timestamp(s.start_seconds)}–{timestamp(s.end_seconds)}\n\n{s.text}"
                        for s in self.summaries()
                    )
                )
            return "\n\n".join(parts) + "\n"

    def context_snapshot(self):
        with self._lock:
            return {
                "meeting_id": self.metadata["id"],
                "through_entry": self.last_entry,
                "content": self.content(),
            }

    def reference_snapshot(self):
        """Freeze confirmed transcript records for a read-only meeting agent."""
        from .meeting_reference import MeetingReference

        with self._lock, self._db:
            self._db.execute("BEGIN")
            version = self._db.execute("PRAGMA data_version").fetchone()[0]
            meta = self.metadata
            key = (meta["id"], meta["title"], self.last_entry, version)
            if key != self._reference_key:
                self._reference = MeetingReference(meta["id"], meta["title"], self.entries())
                self._reference_key = key
            return self._reference

    def export(self):
        self.require_writable()
        with self._lock:
            self._write_exports(("transcript.md", "summaries.md", "meeting.json"))
            self.export_error = ""
            return self.directory

    def _write_exports(self, names):
        with acquire(self.directory / ".lc-export.lock", wait=True), self._db:
            self._db.execute("BEGIN")
            self._render_exports(names)

    def _render_exports(self, names):
        meta = self.metadata
        render = {
            "transcript.md": lambda: self.content("transcript"),
            "summaries.md": lambda: self.content("summaries"),
            "meeting.json": lambda: json.dumps(meta, ensure_ascii=False, indent=2),
        }
        for name in names:
            temporary = self.directory / (name + ".tmp")
            temporary.write_text(render[name](), encoding="utf-8")
            temporary.replace(self.directory / name)

    def _export_summaries(self):
        with self._lock:
            if self.export_error:
                return self.retry_export()
            try:
                self._write_exports(("summaries.md", "meeting.json"))
            except OSError:
                self.export_error = EXPORT_ERROR
                return False
            return True

    def retry_export(self):
        """Retry readable files independently of SQLite commits and AI checkpoints."""
        if self.read_only:
            return False
        with self._lock:
            try:
                self.export()
            except OSError:
                self.export_error = EXPORT_ERROR
                return False
            self.export_error = ""
            return True

    def close(self):
        with self._lock:
            self._db.close()


def list_meetings(root: Path):
    meetings = []
    for path in sorted(Path(root).glob("*/meeting.sqlite3"), reverse=True):
        try:
            with closing(sqlite3.connect(path.resolve().as_uri() + "?mode=ro", uri=True)) as db:
                db.row_factory = sqlite3.Row
                row = db.execute("SELECT * FROM meeting").fetchone()
                if row and row["id"]:
                    meetings.append({**_public_metadata(dict(row)), "directory": str(path.parent)})
        except (OSError, sqlite3.Error, IndexError, ValueError):
            continue
    return meetings
