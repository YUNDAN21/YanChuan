"""Dependency-free tests for the offline speaker bank."""

from dataclasses import replace
from math import cos, radians, sin
from unittest import TestCase

from livecaptions_asr.voiceprints import VoiceprintBank, VoiceSample, VoiceTurn, suggest_cores


def clip(key, angle, seconds=4, quality=1.0, overlap=False):
    a = radians(angle)
    return VoiceSample(key, (cos(a), sin(a)), seconds, quality, overlap)


def turn(key, angle, t, group="a", **kwargs):
    return VoiceTurn(group, t, t + 4, clip(key, angle, **kwargs))


def start(capacity=10, pending_limit=4):
    return VoiceprintBank("test", capacity, pending_limit).confirm("a", "m0", clip("root", 0))


class EnrollmentTests(TestCase):
    def test_first_meeting(self):
        pool = [
            turn("a", 0, 0),
            turn("b", 12, 45),
            turn("c", 23, 100),
            turn("d", 165, 150),
            turn("e", 17, 215, overlap=True),
            turn("f", 10, 250, quality=0.15),
        ]
        self.assertEqual({t.turn.sample.id for t in suggest_cores(pool)["a"]}, {"a", "b", "c"})
        self.assertEqual(suggest_cores(pool), suggest_cores(reversed(pool)))
        self.assertEqual(VoiceprintBank("test").match(pool[0].sample).speaker, None)

    def test_confirm_entire_group_once(self):
        samples = [turn("a", 0, 0), turn("b", 15, 45), turn("c", 28, 90)]
        picks = suggest_cores(samples)["a"]
        bank = VoiceprintBank("test")
        added = bank.confirm_group("owner", "meeting1", picks)
        self.assertEqual([e.tier for e in added.entries], ["core"] * 3)
        self.assertEqual(added.speakers, ("owner",))
        self.assertEqual(bank.entries, ())
        with self.assertRaises(ValueError):
            bank.confirm_group("owner", "meeting1", (picks[0], picks[0]))
        with self.assertRaises(ValueError):
            bank.confirm_group("owner", "meeting1", picks[:1])

    def test_no_singleton_or_repeated_slice(self):
        for second in (
            turn("b", 9, 5),
            turn("b", 0, 60),
            turn("b", 90, 60),
            turn("b", 10, 40, seconds=0.5),
        ):
            self.assertEqual(suggest_cores([turn("a", 0, 0), second])["a"], ())

    def test_lookalike_competitor(self):
        pool = [turn("a", 0, 0), turn("b", 15, 40), turn("c", 2, 10, "b"), turn("d", 18, 60, "b")]
        self.assertEqual(suggest_cores(pool), {"a": (), "b": ()})
        self.assertEqual(suggest_cores(pool[:3]), {"a": (), "b": ()})

    def test_duplicate_turns_cannot_boost_their_own_agreement(self):
        pool = [turn("a", 0, 0), turn("b", 15, 40), turn("c", 0, 80), turn("d", 0, 120)]
        picks = suggest_cores(pool)["a"]
        self.assertEqual(len(picks), 2)
        for pick in picks:
            self.assertAlmostEqual(pick.agreement, cos(radians(15)))

    def test_input_is_normalized_and_finite(self):
        v = [3, 4]
        sample = VoiceSample("x", v, 2, 1)
        v.clear()
        self.assertEqual(sample.vector, (0.6, 0.8))
        self.assertNotIn("0.6", repr(sample))
        for bad in ((0, 0), (float("nan"), 1), (1, float("inf"))):
            with self.assertRaises(ValueError):
                VoiceSample("bad", bad, 2, 1)
        with self.assertRaises(ValueError):
            clip("x", 0, quality=float("nan"))
        with self.assertRaises(ValueError):
            start().match(VoiceSample("x", (1, 1, 1), 2, 0.9))
        with self.assertRaises(ValueError):
            start().confirm("a", "m", clip("x", 10, seconds=0.5))

    def test_score_and_gates(self):
        b = start().confirm("b", "m0", clip("root2", 100))
        cases = [
            clip("x", 20, overlap=True),
            clip("s", 20, 0.5),
            clip("p", 15, quality=0.2),
            clip("u", 50),
            clip("z", 180),
            clip("copy", 0),
        ]
        updated = b.finish("m1", cases)
        self.assertEqual(
            [x.reason for x in updated.matches],
            ["overlap", "short", "poor_audio", "unknown", "unknown", "duplicate"],
        )
        self.assertEqual(b.entries, updated.bank.entries)
        self.assertEqual(b.match(clip("x", 15)).score.total, 90)
        self.assertIsNone(b.match(clip("x", 50)).speaker)

    def test_candidates_cannot_change_predictions(self):
        b = start()
        after = b.finish("m1", [clip("c", 25)]).bank
        x = clip("probe", 75)
        self.assertEqual(b.match(x), after.match(x))
        self.assertIsNone(after.match(x).speaker)
        self.assertEqual(len(b.entries), 1)
        self.assertEqual(len(after.entries), 2)

    def test_meeting_is_atomic_and_cannot_vote_twice(self):
        b = start().finish("m1", [clip("c", 22)]).bank
        with self.assertRaises(ValueError):
            b.finish("m1", [clip("e", 28)])
        with self.assertRaises(ValueError):
            b.finish("m2", [clip("x", 16), clip("x", 14)])
        with self.assertRaises(ValueError):
            b.finish("m2", [clip("x", 16), VoiceSample("y", (1, 1, 1), 3, 1)])
        r = b.finish("m2", [clip("a", 11), clip("b", 32)])
        self.assertEqual(len([c for c in r.changes if c.action == "queued"]), 1)
        entry = next(x for x in r.bank.entries if x.sample.id == "c")
        self.assertEqual(entry.support, ("m2",))
        self.assertEqual(entry.score.history, 5)
        self.assertFalse(any(x.tier == "stable" for x in r.bank.entries))
        self.assertEqual(b.meetings, ("m0", "m1"))

    def test_repeated_evidence_cannot_vote_or_queue_copies(self):
        original = start(2)
        b = original.finish("m1", [clip("c", 20)]).bank
        near = clip("near", 20.5)
        self.assertEqual(b.match(near), original.match(near))
        b = b.finish("m2", [near]).bank
        self.assertEqual(len(b.entries), 2)
        self.assertEqual(b.entries[1].support, ())
        result = b.finish("m3", [clip("similar-to-core", 1)])
        self.assertEqual(result.matches[0].reason, "duplicate")
        self.assertFalse(result.changes)
        confirmed = result.bank.confirm("a", "m4", clip("manual", 35))
        self.assertEqual(
            [e.sample.id for e in confirmed.entries if e.tier == "core"], ["root", "manual"]
        )
        with self.assertRaisesRegex(ValueError, "core capacity"):
            confirmed.confirm("a", "m5", clip("extra", 42))

    def test_finished_meeting_cannot_be_reused_even_without_samples(self):
        b = start().finish("empty", []).bank
        with self.assertRaisesRegex(ValueError, "already processed"):
            b.confirm("a", "empty", clip("later", 25))
        self.assertEqual(b.confirm("b", "m0", clip("other", 150)).speakers, ("a", "b"))

    def test_promote_and_replace_then_restore(self):
        b = start(2)
        for i, s in enumerate([clip("low", 22, 2, 0.66), clip("high", 12), clip("witness", 32)], 1):
            b = b.finish("m" + str(i), [s]).bank
        self.assertEqual([x.sample.id for x in b.entries if x.tier == "stable"], ["low"])
        update = b.finish("m4", [clip("next", 44)])
        c = next(c for c in update.changes if c.action == "replaced")
        self.assertEqual((c.removed_id, c.sample_id, c.score), ("low", "high", 100))
        self.assertEqual(
            [x.sample.id for x in update.bank.entries if x.tier != "candidate"], ["root", "high"]
        )
        self.assertEqual([x.sample.id for x in b.entries if x.tier != "candidate"], ["root", "low"])

    def test_full_core_and_bounded_queue(self):
        b = start(1, 1)
        for j, a in enumerate([22, 12, 33, 44, 9, 36]):
            b = b.finish(str(j), [clip("s" + str(j), a)]).bank
            self.assertEqual(b.entries[0].tier, "core")
            self.assertEqual(len([x for x in b.entries if x.tier == "stable"]), 0)
            self.assertLessEqual(len(b.entries), 2)
        self.assertEqual(b.forget("a").entries, ())

    def test_invalid_state(self):
        b = start()
        with self.assertRaises(ValueError):
            replace(b, capacity=0)
        with self.assertRaises(ValueError):
            replace(b, entries=(replace(b.entries[0], tier="stable"),))

    def test_replay_with_a_new_id_is_not_independent_evidence(self):
        b = start().confirm("a", "m0", clip("other", 10))
        for i, angle in enumerate([35, 35, 35, 43, 43, 51], 1):
            b = b.finish(str(i), [clip(str(i), angle)]).bank
            e = next(e for e in b.entries if e.sample.id == "1")
            self.assertEqual(len(e.support), [0, 0, 0, 1, 1, 2][i - 1])
        self.assertEqual(e.tier, "stable")
        for invalid in (
            replace(e, support=list(e.support)),
            replace(e, score=replace(e.score, history=5)),
        ):
            with self.assertRaisesRegex(ValueError, "supporting meetings"):
                replace(b, entries=tuple(invalid if x == e else x for x in b.entries))

    def test_other_identity_cannot_reuse_an_existing_core(self):
        bank = start()
        picks = suggest_cores([turn("p", 10, 0), turn("q", 25, 50)])["a"]
        with self.assertRaisesRegex(ValueError, "conflict"):
            bank.confirm_group("alias", "m1", picks)
        with self.assertRaisesRegex(ValueError, "conflict"):
            bank.confirm("alias", "m1", clip("repeat", 0))
        self.assertEqual(bank.match(clip("check", 16)).speaker, "a")
        other = bank.confirm("other", "m0", clip("different", 105))
        self.assertEqual(other.speakers, ("a", "other"))

    def test_two_consistent_weak_core_hits_also_block_an_alias(self):
        bank = start()
        picks = suggest_cores(
            [
                turn("p", 54, 0, quality=0.65, seconds=2),
                turn("q", 60, 50, quality=0.65, seconds=2),
            ]
        )["a"]
        self.assertEqual(len(picks), 2)
        self.assertEqual([bank.match(p.turn.sample).reason for p in picks], ["weak", "weak"])
        with self.assertRaisesRegex(ValueError, "conflict"):
            bank.confirm_group("alias", "m1", picks)
