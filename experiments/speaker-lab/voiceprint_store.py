"""Explicit, local-only storage for the speaker lab. No default path or implicit writes.

Use a private application data directory. SQLite stores biometric data in plaintext.
The rollback slot is cleared on speaker removal. Never use this for identity proof.
"""

import json
import sqlite3
from contextlib import closing
from dataclasses import asdict
from pathlib import Path

from livecaptions_asr.voiceprints import VoiceEntry, VoiceprintBank, VoiceSample, VoiceScore


def _decode(payload: str) -> VoiceprintBank:
    state = json.loads(payload)
    entries = tuple(
        VoiceEntry(
            speaker=e["speaker"],
            meeting=e["meeting"],
            sample=VoiceSample(**e["sample"]),
            tier=e["tier"],
            score=VoiceScore(**e["score"]),
            support=tuple(e["support"]),
        )
        for e in state.pop("entries")
    )
    state["finished"] = tuple(state.get("finished", state["meetings"]))
    return VoiceprintBank(entries=entries, meetings=tuple(state.pop("meetings")), **state)


class VoiceprintStore:
    """One model revision per file. Save and undo require a matching revision."""

    def __init__(self, path: Path, model_id: str):
        self.path = path
        self.model_id = model_id
        with closing(sqlite3.connect(path)) as db, db:
            db.execute(
                "CREATE TABLE IF NOT EXISTS voiceprints (id INTEGER PRIMARY KEY CHECK(id=1), "
                "revision INTEGER NOT NULL, current TEXT NOT NULL, previous TEXT)"
            )
            db.execute(
                "INSERT OR IGNORE INTO voiceprints VALUES(1,0,?,NULL)",
                (json.dumps(asdict(VoiceprintBank(model_id))),),
            )
            self._read(db)

    def _read(self, db):
        rev, payload = db.execute("SELECT revision,current FROM voiceprints WHERE id=1").fetchone()
        bank = _decode(payload)
        if self.model_id != bank.model_id:
            raise ValueError("voiceprint model mismatch")
        return rev, bank

    def load(self) -> tuple[int, VoiceprintBank]:
        with closing(sqlite3.connect(self.path)) as db:
            return self._read(db)

    def save(self, revision: int, bank: VoiceprintBank) -> int:
        if bank.model_id != self.model_id:
            raise ValueError("voiceprint model mismatch")
        with closing(sqlite3.connect(self.path)) as db, db:
            db.execute("BEGIN IMMEDIATE")
            rev, old = self._read(db)
            if rev != revision:
                raise ValueError("stale revision")
            # Explicit removal must not leave a recoverable copy in the undo slot.
            clear = bool(set(old.speakers) - set(bank.speakers))
            db.execute(
                "UPDATE voiceprints SET revision=revision+1,"
                "previous=CASE WHEN ? THEN NULL ELSE current END,current=? WHERE id=1",
                (clear, json.dumps(asdict(bank), allow_nan=False)),
            )
            return rev + 1

    def undo(self, revision: int) -> tuple[int, VoiceprintBank]:
        with closing(sqlite3.connect(self.path)) as db, db:
            db.execute("BEGIN IMMEDIATE")
            if self._read(db)[0] != revision:
                raise ValueError("stale revision")
            changed = db.execute(
                "UPDATE voiceprints SET revision=revision+1,current=previous,"
                "previous=NULL WHERE id=1 AND previous IS NOT NULL"
            )
            if changed.rowcount != 1:
                raise ValueError("no previous revision")
            return self._read(db)
