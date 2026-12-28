"""Model-independent, immutable speaker enrollment and meeting-level updates.

Embeddings are private. The caller owns storage and supplies stable meeting IDs,
model revision, voice activity duration, overlap and signal quality estimates.
"""

from __future__ import annotations

from collections.abc import Iterable
from dataclasses import dataclass, field, replace
from math import hypot, isfinite, sumprod
from typing import Literal

Vector = tuple[float, ...]
Tier = Literal["core", "stable", "candidate"]


def _key(value: str) -> str:
    if not isinstance(value, str) or not value.strip():
        raise ValueError("expected a nonempty ID")
    return value


def _unit(vector: Iterable[float]) -> Vector:
    values = tuple(float(v) for v in vector)
    norm = hypot(*values)
    if len(values) < 2 or not isfinite(norm) or norm <= 1e-10:
        raise ValueError("expected a finite, nonzero speaker vector")
    return tuple(x / norm for x in values)


def _cos(x: Vector, y: Vector) -> float:
    return min(1.0, max(-1.0, sumprod(x, y)))


@dataclass(frozen=True)
class VoiceSample:
    """One speaker turn. Quality ranges from 0 to 1. Duration excludes silence."""

    id: str
    vector: Vector = field(repr=False)
    seconds: float
    quality: float
    overlap: bool = False

    def __post_init__(self):
        _key(self.id)
        object.__setattr__(self, "vector", _unit(self.vector))
        if not isfinite(self.seconds) or self.seconds <= 0 or not 0 <= self.quality <= 1:
            raise ValueError("invalid speech duration or signal quality")
        if type(self.overlap) is not bool:
            raise ValueError("expected a boolean overlap flag")


@dataclass(frozen=True)
class VoiceScore:
    identity: float
    separation: float
    quality: float
    duration: float
    history: float = 0.0

    @property
    def total(self) -> float:
        return round(
            self.identity + self.separation + self.quality + self.duration + self.history, 3
        )


@dataclass(frozen=True)
class VoiceMatch:
    sample_id: str
    speaker: str | None
    similarity: float
    margin: float
    score: VoiceScore
    reason: str


@dataclass(frozen=True)
class VoiceTurn:
    """One cropped turn from an anonymous diarization group, in recording seconds."""

    group: str
    start: float
    end: float
    sample: VoiceSample

    def __post_init__(self):
        _key(self.group)
        if not 0 <= self.start < self.end or not isfinite(self.end):
            raise ValueError("invalid enrollment interval")
        if self.sample.seconds > self.end - self.start + 0.001:
            raise ValueError("speech exceeds interval")


@dataclass(frozen=True)
class CoreSuggestion:
    turn: VoiceTurn
    agreement: float
    margin: float
    score: float


def suggest_cores(turns: Iterable[VoiceTurn]) -> dict[str, tuple[CoreSuggestion, ...]]:
    """Suggest 2–3 consistent exemplars per group without assuming an identity.

    Review only. The embedding extractor should preselect a bounded set of
    well-spaced windows per group. Empty groups need more independent speech.
    """
    groups: dict[str, list[VoiceTurn]] = {}
    ids = set()
    size = None
    for t in turns:
        if t.sample.id in ids or (size is not None and len(t.sample.vector) != size):
            raise ValueError("duplicate ID or inconsistent features")
        size = len(t.sample.vector)
        ids.add(t.sample.id)
        pool = groups.setdefault(t.group, [])
        if not t.sample.overlap and t.sample.quality >= 0.65 and t.sample.seconds >= 2:
            pool.append(t)

    def independent(x, y):
        return x.end + 30 <= y.start or y.end + 30 <= x.start

    ranked = {}
    representatives = {}
    for key, pool in groups.items():
        choices = []
        for t in pool:
            sims = [
                value
                for u in pool
                if independent(t, u) and (value := _cos(t.sample.vector, u.sample.vector)) < 0.995
            ]
            if not sims:
                continue
            agreement = sorted(sims)[(len(sims) - 1) // 2]
            if agreement >= 0.50:
                choices.append((agreement, t))
        if choices:
            representatives[key] = max(choices, key=lambda x: (x[0], -x[1].start, x[1].sample.id))[
                1
            ]
        elif pool:
            representatives[key] = max(pool, key=lambda t: (t.sample.quality, t.sample.id))
        ranked[key] = choices

    result = {}
    for key, choices in ranked.items():
        candidates = []
        for agreement, t in choices:
            other = max(
                (
                    _cos(t.sample.vector, u.sample.vector)
                    for g, u in representatives.items()
                    if g != key
                ),
                default=0.0,
            )
            margin = agreement - max(0.0, other)
            if margin < 0.08:
                continue
            score = (
                45 * agreement
                + 20 * min(1, margin / 0.32)
                + 25 * t.sample.quality
                + 10 * min(1, t.sample.seconds / 4)
            )
            candidates.append(CoreSuggestion(t, agreement, margin, round(score, 3)))
        candidates.sort(key=lambda c: (-c.score, c.turn.start, c.turn.sample.id))
        chosen = []
        for c in candidates:
            if all(
                independent(c.turn, x.turn)
                and 0.5 <= _cos(c.turn.sample.vector, x.turn.sample.vector) < 0.995
                for x in chosen
            ):
                chosen.append(c)
            if len(chosen) == 3:
                break
        result[key] = tuple(chosen) if len(chosen) >= 2 else ()
    return result


@dataclass(frozen=True)
class VoiceEntry:
    speaker: str
    meeting: str
    sample: VoiceSample
    tier: Tier
    score: VoiceScore
    support: tuple[str, ...] = ()


@dataclass(frozen=True)
class VoiceChange:
    action: str
    speaker: str
    sample_id: str
    score: float
    removed_id: str | None = None


@dataclass(frozen=True)
class VoiceUpdate:
    bank: VoiceprintBank
    matches: tuple[VoiceMatch, ...]
    changes: tuple[VoiceChange, ...]


def _score(sample: VoiceSample, similarity: float, margin: float) -> VoiceScore:
    return VoiceScore(
        35 * max(0.0, min(1.0, (similarity - 0.25) / 0.55)),
        25 * max(0.0, min(1.0, margin / 0.32)),
        20 * sample.quality,
        10 * min(1.0, sample.seconds / 4),
    )


def _redundancy(entry: VoiceEntry, pool: list[VoiceEntry]) -> float:
    nearest = max(
        (_cos(entry.sample.vector, e.sample.vector) for e in pool if e != entry), default=0.0
    )
    # Similar exemplars lose up to ten retention points.
    return max(0.0, nearest - 0.75) * 40


def _retain(
    entry: VoiceEntry, pool: list[VoiceEntry], limit: int
) -> tuple[bool, VoiceEntry | None]:
    """Never spend quality to gain novelty. Rank weaker alternatives by redundancy."""
    if len(pool) < limit:
        return True, None
    options = [x for x in pool if x.tier != "core" and x.score.total + 2 <= entry.score.total]
    if not options:
        return False, None
    old = min(options, key=lambda x: x.score.total - _redundancy(x, pool))
    before = old.score.total - _redundancy(old, pool)
    after = entry.score.total - _redundancy(entry, [x for x in pool if x != old])
    return (True, old) if after >= before + 2 else (False, None)


@dataclass(frozen=True)
class VoiceprintBank:
    """A snapshot for one embedding model. Keep the preceding snapshot to undo a batch.

    Only explicitly confirmed samples can be core. Candidates never vote for
    identity. Two distinct subsequent meetings must support a promotion.
    """

    model_id: str
    capacity: int = 10
    pending_limit: int = 4
    entries: tuple[VoiceEntry, ...] = ()
    meetings: tuple[str, ...] = ()
    finished: tuple[str, ...] = ()

    def __post_init__(self):
        _key(self.model_id)
        if any(type(n) is not int or n < 1 for n in (self.capacity, self.pending_limit)):
            raise ValueError("expected positive capacity")
        if not isinstance(self.entries, tuple) or not isinstance(self.meetings, tuple):
            raise TypeError("expected immutable state")
        if len(set(self.meetings)) != len(self.meetings):
            raise ValueError("repeated meeting")
        if len({len(e.sample.vector) for e in self.entries}) > 1:
            raise ValueError("mixed embedding dimensions")
        if len({e.sample.id for e in self.entries}) != len(self.entries):
            raise ValueError("sample IDs must be unique")
        seen = {_key(m) for m in self.meetings}
        if not isinstance(self.finished, tuple) or not set(self.finished) <= seen:
            raise ValueError("invalid completion history")
        for e in self.entries:
            _key(e.speaker)
            if e.tier not in ("core", "stable", "candidate") or e.meeting not in seen:
                raise ValueError("invalid enrollment source")
            if (
                not isinstance(e.support, tuple)
                or len(set(e.support)) != len(e.support)
                or e.score.history != 5.0 * len(e.support)
                or len(e.support) > 2
                or any(
                    m not in seen or self.meetings.index(m) <= self.meetings.index(e.meeting)
                    for m in e.support
                )
            ):
                raise ValueError("invalid supporting meetings")
            if e.tier != "core" and (e.tier == "stable") != (len(e.support) == 2):
                raise ValueError("invalid validation count")
            parts = (
                e.score.identity,
                e.score.separation,
                e.score.quality,
                e.score.duration,
                e.score.history,
            )
            if not all(0 <= x <= limit for x, limit in zip(parts, (35, 25, 20, 10, 10))):
                raise ValueError("invalid sample score")
        for speaker in self.speakers:
            group = self._group(speaker)
            count = sum(e.tier == "candidate" for e in group)
            if not any(e.tier == "core" for e in group):
                raise ValueError("a speaker needs a confirmed core")
            if count > self.pending_limit or len(group) - count > self.capacity:
                raise ValueError("profile capacity exceeded")

    @property
    def speakers(self) -> tuple[str, ...]:
        return tuple(sorted({e.speaker for e in self.entries}))

    def _group(self, speaker: str) -> list[VoiceEntry]:
        return [e for e in self.entries if e.speaker == speaker]

    def _check(self, sample: VoiceSample):
        if self.entries and len(sample.vector) != len(self.entries[0].sample.vector):
            raise ValueError("embedding dimension mismatch")

    def confirm(self, speaker: str, meeting: str, sample: VoiceSample) -> VoiceprintBank:
        """Explicit enrollment. A meeting used for enrollment cannot also train the bank."""
        _key(speaker)
        _key(meeting)
        self._check(sample)
        if meeting in self.finished:
            raise ValueError("meeting already processed")
        if sample.overlap or sample.seconds < 1.5 or sample.quality < 0.55:
            raise ValueError("insufficient enrollment quality")
        if any(e.sample.id == sample.id for e in self.entries):
            raise ValueError("sample already enrolled")
        match = self.match(sample)
        if match.speaker != speaker and match.reason in {"eligible", "duplicate"}:
            raise ValueError(f"voice conflict with existing speaker {match.speaker}")
        for e in self.entries:
            if e.speaker != speaker and _cos(sample.vector, e.sample.vector) >= 0.995:
                raise ValueError(f"voice conflict with existing speaker {e.speaker}")
        entry = VoiceEntry(speaker, meeting, sample, "core", _score(sample, 1, 1))
        meetings = self.meetings if meeting in self.meetings else (*self.meetings, meeting)
        trusted = [e for e in self._group(speaker) if e.tier != "candidate"]
        entries = self.entries
        if len(trusted) >= self.capacity:
            stable = [e for e in trusted if e.tier == "stable"]
            if not stable:
                raise ValueError("core capacity exceeded")
            victim = min(stable, key=lambda e: e.score.total - _redundancy(e, trusted))
            entries = tuple(e for e in entries if e != victim)
        return replace(self, entries=(*entries, entry), meetings=meetings)

    def confirm_group(
        self, speaker: str, meeting: str, selections: Iterable[CoreSuggestion]
    ) -> VoiceprintBank:
        """Bind an explicitly reviewed shortlist in one operation, or leave the bank untouched."""
        selected = tuple(selections)
        if len(selected) not in (2, 3) or len({s.turn.group for s in selected}) != 1:
            raise ValueError("review two or three clips from the same anonymous group")
        for item in selected:
            self._check(item.turn.sample)
        for name in self.speakers:
            if name == speaker:
                continue
            cores = [e.sample for e in self._group(name) if e.tier == "core"]
            hits = sum(
                any(_cos(item.turn.sample.vector, core.vector) >= 0.50 for core in cores)
                for item in selected
            )
            if hits >= 2:
                raise ValueError(f"voice conflict with existing speaker {name}")
        result = self
        for i, item in enumerate(selected):
            t = item.turn
            if t.sample.quality < 0.65 or t.sample.seconds < 2:
                raise ValueError("insufficient speech for core enrollment")
            for other in selected[:i]:
                u = other.turn
                if not (t.end + 30 <= u.start or u.end + 30 <= t.start):
                    raise ValueError("samples are too close")
                if not 0.5 <= _cos(t.sample.vector, u.sample.vector) < 0.995:
                    raise ValueError("inconsistent or duplicate enrollment")
            result = result.confirm(speaker, meeting, t.sample)
        return result

    def forget(self, speaker: str) -> VoiceprintBank:
        """Drop all templates for a speaker. The caller must also discard older snapshots."""
        return replace(self, entries=tuple(e for e in self.entries if e.speaker != speaker))

    def match(self, sample: VoiceSample) -> VoiceMatch:
        self._check(sample)
        ranked = []
        for name in self.speakers:
            trusted = [e for e in self._group(name) if e.tier != "candidate"]
            core = max(_cos(sample.vector, e.sample.vector) for e in trusted if e.tier == "core")
            best = max(_cos(sample.vector, e.sample.vector) for e in trusted)
            ranked.append((0.6 * core + 0.4 * best, name, core))
        ranked.sort(reverse=True)
        top, speaker, anchor = ranked[0] if ranked else (0.0, None, 0.0)
        margin = top - max(0.0, ranked[1][0] if len(ranked) > 1 else 0.0)
        score = _score(sample, top, margin)
        if not ranked or top < 0.31 or anchor < 0.31 or margin < 0.05:
            reason, speaker = "unknown", None
        elif sample.overlap:
            reason = "overlap"
        elif sample.seconds < 1.5:
            reason = "short"
        elif sample.quality < 0.55:
            reason = "poor_audio"
        elif anchor < 0.50 or margin < 0.10 or score.total < 65:
            reason = "weak"
        elif any(
            e.tier != "candidate" and _cos(sample.vector, e.sample.vector) >= 0.995
            for e in self._group(speaker)
        ):
            reason = "duplicate"
        else:
            reason = "eligible"
        return VoiceMatch(sample.id, speaker, top, margin, score, reason)

    def finish(self, meeting: str, samples: Iterable[VoiceSample]) -> VoiceUpdate:
        """Score the entire meeting against the frozen input snapshot, then update it once."""
        _key(meeting)
        if meeting in self.meetings:
            raise ValueError("meeting already processed")
        turns = tuple(samples)
        ids = {s.id for s in turns}
        if len(ids) != len(turns) or any(e.sample.id in ids for e in self.entries):
            raise ValueError("duplicate sample ID")
        matches = tuple(self.match(s) for s in turns)
        changes = []
        updated = []
        for speaker in self.speakers:
            group = self._group(speaker)
            trusted = [e for e in group if e.tier != "candidate"]
            pending = []
            evidence = [
                (m, s)
                for m, s in zip(matches, turns)
                if m.speaker == speaker
                and m.reason == "eligible"
                and all(_cos(s.vector, e.sample.vector) < 0.995 for e in self.entries)
            ]
            for e in group:
                if e.tier != "candidate":
                    continue
                if not any(_cos(e.sample.vector, s.vector) >= 0.60 for _, s in evidence):
                    pending.append(e)
                    continue
                support = (*e.support, meeting)
                e = replace(e, support=support, score=replace(e.score, history=5.0 * len(support)))
                action, removed = "supported", None
                if len(support) < 2:
                    pending.append(e)
                else:
                    e = replace(e, tier="stable")
                    accepted, removed = _retain(e, trusted, self.capacity)
                    action = "promoted" if accepted else "discarded"
                    if removed:
                        trusted.remove(removed)
                        action = "replaced"
                    if accepted:
                        trusted.append(e)
                changes.append(
                    VoiceChange(
                        action,
                        speaker,
                        e.sample.id,
                        e.score.total,
                        removed.sample.id if removed else None,
                    )
                )
            if evidence:
                match, sample = max(evidence, key=lambda pair: (pair[0].score.total, pair[1].id))
                new = VoiceEntry(speaker, meeting, sample, "candidate", match.score)
                accepted, removed = _retain(new, pending, self.pending_limit)
                if removed:
                    pending.remove(removed)
                if accepted:
                    pending.append(new)
                changes.append(
                    VoiceChange(
                        "queued" if accepted else "skipped",
                        speaker,
                        sample.id,
                        match.score.total,
                        removed.sample.id if removed else None,
                    )
                )
            updated.extend(trusted + pending)
        result = replace(
            self,
            entries=tuple(updated),
            meetings=(*self.meetings, meeting),
            finished=(*self.finished, meeting),
        )
        return VoiceUpdate(result, matches, tuple(changes))
