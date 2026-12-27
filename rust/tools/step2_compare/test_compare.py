"""Check that the comparison driver detects sequence changes and stderr leaks."""

import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from compare import decode_json, first_difference, normalize
from run_script import Backend, CheckError


class ComparisonChecks(unittest.TestCase):
    def test_only_declared_hello_capabilities_are_removed(self):
        from run_script import common_hello
        base = {"protocol": 1, "snapshot": {}, "configuration": {}}
        left = common_hello({"result": base}, "Python")
        right = common_hello({"result": {**base, "speakers": True}}, "Rust")
        self.assertIsNone(first_difference(left, right))
        for bad in (base, {**base, "speakers": 1}, {**base, "speakers": False}):
            with self.assertRaises(CheckError):
                common_hello({"result": bad}, "Rust")
        with self.assertRaises(CheckError):
            common_hello({"result": {**base, "speakers": True}}, "Python")
        extra = common_hello({"result": {**base, "speakers": True, "future": True}}, "Rust")
        self.assertTrue(first_difference(left, extra))
        self.assertTrue(first_difference([left, {"seq":1}], [right, {"seq":2}]))

    def test_initial_event_snapshot_and_duration_values_are_compared(self):
        snapshot = decode_json(
            """{"type":"response","id":"hello","result":{"snapshot":{
                "sequence":0,"session_id":null,"active":false,"audio_source":{}
            }}}"""
        )
        event = decode_json('{"type":"event","seq":1,"payload":{"seconds":0.01}}')
        root = Path.cwd()
        baseline = normalize([snapshot, event], root)
        snapshot["result"]["snapshot"]["sequence"] = 7
        event["seq"] = 8
        self.assertIn("sequence", first_difference(baseline, normalize([snapshot, event], root)))
        self.assertIn("seq", first_difference(baseline[1:], normalize([event], root)))
        event["seq"] = 1
        event["payload"]["seconds"] *= 1000
        self.assertIn("seconds", first_difference(baseline[1:], normalize([event], root)))

    def test_stderr_rejects_a_leaked_draft_key_without_printing_it(self):
        child = """
import json
import sys

for line in sys.stdin:
    request = json.loads(line)
    if request["method"] == "shutdown":
        result = {"closed": True}
    else:
        print(request["params"]["api_key"], file=sys.stderr)
        result = []
    print(json.dumps({"type": "response", "id": request["id"], "result": result}), flush=True)
"""
        backend = Backend("test fixture", (sys.executable, "-u", "-c", child), 5)
        draft_key = "fixture-stderr-leak"
        with TemporaryDirectory(prefix="step2-stderr-") as temporary:
            with (
                self.assertRaisesRegex(CheckError, "stderr") as failure,
                backend.open(Path(temporary)) as process,
            ):
                process.call("profiles.models", {"api_key": draft_key})
            self.assertNotIn(draft_key, str(failure.exception))
            self.assertIsNotNone(process.proc.poll())
            self.assertFalse(process.reader.is_alive())


if __name__ == "__main__":
    unittest.main()
