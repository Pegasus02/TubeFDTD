"""Ordinary Slurm cancellation with an inert controller and no external commands."""
from contextlib import ExitStack
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import MagicMock, patch

with patch.object(sys, "path", sys.path + [str(Path(__file__).parent / "windows")]):
    import scheduler
    import service


class Journal:
    def __init__(self, path, live):
        self.path = path
        self.events = []
        self.task = dict(live, revision=5, control="none", attempt=1, step=0, evidence="confirmed")

    def add(self, name, updates=None, bump=False, **other):
        self.task = dict(self.task, **(updates or {}))
        if bump:
            self.task["revision"] += 1
        self.events.append(name)


class CancelTests(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        base = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        self.live = dict(job_id="42", slurm="RUNNING", live=True, terminal=False,
                         submit_time="2026-01-01T00:00:00", start_time="2026-01-01T00:00:05")
        self.j = Journal(base, self.live)
        stack.enter_context(patch.object(service, "load", return_value={"name": "synthetic"}))
        stack.enter_context(patch.object(service.bundle, "worker_log", return_value=([], b"")))
        stack.enter_context(patch.object(scheduler, "_identity", return_value=("test", "1")))
        self.inspect = stack.enter_context(patch.object(scheduler, "inspect_job", return_value=self.live))
        stack.enter_context(patch.object(subprocess, "run", side_effect=AssertionError("unexpected RPC")))
        self.launch = stack.enter_context(patch.object(subprocess, "Popen"))
        self.child = MagicMock()
        self.child.wait.return_value = 0
        self.launch.return_value = self.child

    def test_not_started_requires_fresh_revision_and_explicit_retry(self):
        old = self.j.task
        self.launch.side_effect = [FileNotFoundError("scancel"), self.child]
        with self.assertRaisesRegex(scheduler.Stop, "CANCEL_NOT_SENT"):
            service.control(self.j, old)
        self.assertIn("cancel_not_sent", self.j.events)
        after = service.refresh(self.j)
        self.assertEqual((after["control"], after["slurm"]), ("none", "RUNNING"))
        self.assertGreater(after["revision"], old["revision"])
        for stale in (old, dict(after, job_id="43"), dict(after, submit_time="other"),
                      dict(after, start_time="")):
            with self.assertRaisesRegex(service.Refused, "STALE"):
                service.control(self.j, stale)
        self.launch.assert_called_once()
        retry = service.control(self.j, after)["task"]
        self.assertEqual(retry["control"], "cancel_requested")
        self.assertEqual(self.launch.call_count, 2)
        self.assertEqual(self.launch.call_args.args[0], [
            "scancel", "--ctld", "--user=test", "--name=synthetic",
            "--partition=" + scheduler.PART, "--state=RUNNING", "42"])
        with self.assertRaisesRegex(service.Refused, "STALE"):
            service.control(self.j, retry)
        self.assertEqual(self.launch.call_count, 2)

    def test_pending_click_invalidated_by_dispatch_before_scancel(self):
        self.j.task.update(slurm="PENDING", start_time="")
        self.inspect.side_effect = [dict(self.live, slurm="PENDING", start_time=""), self.live]
        with self.assertRaisesRegex(scheduler.Stop, "STALE"):
            service.control(self.j, self.j.task)
        self.launch.assert_not_called()
        self.inspect.side_effect = None
        current = service.refresh(self.j)
        self.assertEqual((current["control"], current["slurm"]), ("none", "RUNNING"))
        service.control(self.j, current)
        self.launch.assert_called_once()

    def test_lost_reply_never_reissues_scancel(self):
        for fault in [subprocess.TimeoutExpired("scancel", 12), PermissionError(), 1]:
            with self.subTest(fault=fault):
                self.j = Journal(self.j.path, self.live)
                self.child.wait.side_effect = [fault]
                self.launch.reset_mock()
                with self.assertRaisesRegex(scheduler.Stop, "UNKNOWN"):
                    service.control(self.j, self.j.task)
                self.assertIn("cancel_uncertain", self.j.events)
                after = service.refresh(self.j)
                self.assertEqual((after["control"], after["slurm"]), ("cancel_pending", "RUNNING"))
                with self.assertRaisesRegex(service.Refused, "STALE"):
                    service.control(self.j, after)
                self.launch.assert_called_once()


if __name__ == "__main__":
    unittest.main()
