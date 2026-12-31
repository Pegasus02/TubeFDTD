"""Offline tests for the shared v1 listing. Never read a live instance."""
from pathlib import Path
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import uuid

with patch.object(sys, "path", sys.path + [str(Path(__file__).parent / "windows")]):
    import service
    import tubectl


def task_path(index):
    return Path(str(uuid.UUID(int=index)))


class ListTests(unittest.TestCase):
    def setUp(self):
        self.paths = []
        self.payload = "x" * 950
        self.instance = dict(backend_id=str(uuid.uuid4()))
        folder = SimpleNamespace(iterdir=lambda: reversed(self.paths))
        fake = patch.multiple(service, private=lambda _: folder, Journal=self.journal)
        fake.start()
        self.addCleanup(fake.stop)

    def journal(self, directory, instance, actor):
        row = dict(task_id=directory.name, terminal=True, accepted=uuid.UUID(directory.name).int,
                   payload=self.payload)
        return SimpleNamespace(task=row)

    def page(self, **params):
        data = service.dispatch(dict(op="list", **params), self.instance, "cli")
        frame = dict(ok=True, v=1, owner="a" * 64, **self.instance, **data)
        self.assertLessEqual(len(service.encode(frame)), service.MIB)
        return data

    def test_large_catalog_and_legacy_requests(self):
        self.paths = [task_path(i) for i in range(6000)]
        self.assertGreater(len(self.payload) * len(self.paths), 4 * service.MIB)
        with self.assertRaisesRegex(service.Refused, "LIST_LIMIT"):
            self.page()
        received = []
        params = dict(page_size=512)
        for _ in range(12):
            page = self.page(**params)
            received.extend(t["task_id"] for t in page["tasks"])
            if page["next"] is None:
                break
            self.assertGreater(page["next"], params.get("after", ""))
            params["after"] = page["next"]
        self.assertIsNone(page["next"])
        self.assertCountEqual(received, [p.name for p in self.paths])
        self.paths = self.paths[:2]
        legacy = self.page()
        self.assertNotIn("next", legacy)
        self.assertEqual([t["accepted"] for t in legacy["tasks"]], [1, 0])

    def test_byte_limit_damaged_entry_and_concurrent_insert(self):
        self.payload = "测" * 100_000  # 600000 bytes after JSON ASCII escaping
        self.paths = [task_path(2), task_path(4), Path("broken record")]
        first = self.page(page_size=512)
        self.assertEqual(first["next"], self.paths[0].name)
        self.paths.extend([task_path(1), task_path(3)])
        second = self.page(page_size=512, after=first["next"])
        self.assertEqual([t["accepted"] for t in second["tasks"]], [3])
        third = self.page(page_size=1, after=second["next"])
        self.assertEqual([t["accepted"] for t in third["tasks"]], [4])
        last = self.page(page_size=1, after=third["next"])
        self.assertEqual(last, dict(tasks=[], damaged=["broken%20record"], next=None))
        self.assertEqual(self.page(page_size=1)["tasks"][0]["accepted"], 1)

    def test_arguments_and_oversized_record(self):
        for args in [dict(page_size=k) for k in (0, True, 513, None, "3")] + [
                dict(after="a"), dict(page_size=2, after="../x"), dict(page_size=1, after=0)]:
            with self.assertRaisesRegex(service.Refused, "PROTOCOL"):
                self.page(**args)
        with patch.object(sys, "argv", ["ctl", "list", "--after", "abc", "--page-size", "3"]):
            self.assertEqual(tubectl.parse(), dict(op="list", after="abc", page_size=3))
        self.payload = "x" * service.MIB
        self.paths = [task_path(1)]
        with self.assertRaisesRegex(service.Refused, "LIST_LIMIT"):
            self.page(page_size=1)

    def test_corrupt_journal_is_local_to_one_row(self):
        self.paths = [task_path(1), task_path(2), task_path(3)]

        def journal(directory, *args):
            if directory == self.paths[1]:
                import storage
                storage.decode(b"[" * 2000 + b"]" * 2000)
                raise AssertionError("unexpected decoder depth")
            return self.journal(directory, *args)

        with patch.object(service, "Journal", side_effect=journal):
            first = self.page(page_size=2)
            self.assertEqual(first["damaged"], [self.paths[1].name])
            self.assertEqual(first["tasks"][0]["task_id"], self.paths[0].name)
            self.assertEqual(first["next"], self.paths[1].name)
            second = self.page(page_size=2, after=first["next"])
            self.assertEqual(second["tasks"][0]["task_id"], self.paths[2].name)

    def test_bad_result_does_not_break_status_or_yield_inventory(self):
        task = dict(terminal=True, slurm="COMPLETED", step=0, integrity="verified",
                    job_id="a", submit_time="b", start_time="c")
        record = SimpleNamespace(task=task, path=Path("unused"))
        record.add = lambda kind, row, bump: task.update(row)
        with patch.object(service.bundle, "worker_log", return_value=([], b"")), \
             patch.object(service.bundle, "verify", side_effect=AttributeError("damaged node")), \
             patch.object(Path, "exists", return_value=False):
            observed, inventory = service._observe(record)
        self.assertIsNone(inventory)
        self.assertEqual(observed["integrity"], "failed")
        self.assertEqual(observed["error"], "INCOMPLETE")


if __name__ == "__main__":
    unittest.main()
