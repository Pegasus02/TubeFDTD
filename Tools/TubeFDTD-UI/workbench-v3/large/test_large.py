"""Offline protocol tests only. Neither SSH nor the scheduler is invoked."""
import base64
from datetime import datetime, timedelta
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

if __package__:
    from . import control, manager, package
else:
    if sys.flags.isolated:
        sys.path.insert(0, str(Path(__file__).resolve().parent))
    import control
    import manager
    import package

STAMP = "a"*64
MIB = control.MIB


def sha(data):
    return hashlib.sha256(data).hexdigest()


class Preset(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name).resolve()
        self.site = dict(partition="test", gpu_type="p100-16g", doctor="demo/bin/tubectl",
                         preset_sha256=STAMP)
        self.cfg = dict(profile="test", manager="demo/manager.py", preset_sha256=STAMP)
        self.environment = patch.dict(os.environ, TUBEFDTD_PROFILES=str(self.folder),
                                      TUBE_PRESET_SHA256=STAMP)
        self.environment.start()
        self.addCleanup(self.environment.stop)
        for name in ("TUBE_LARGE_TARGET", "TUBE_LARGE_RUN", "TUBE_LARGE_ACCOUNT"):
            os.environ.pop(name, None)
        # Directory fsync is a Linux operation. Exercise real file fsync,
        # renames and on-disk reconciliation on all platforms.
        if os.name == "nt":
            directory = patch.object(manager, "sync_directory")
            directory.start()
            self.addCleanup(directory.stop)

    def test_isolated_cli_uses_only_the_optional_component(self):
        scripts = Path(__file__).resolve().parent
        for name in ("control.py", "preset_protocol.py"):
            (self.folder / name).write_bytes((scripts / name).read_bytes())
        result = subprocess.run([sys.executable, "-I", "-B", "control.py", "status"],
                                cwd=self.folder, capture_output=True, timeout=8)
        self.assertNotEqual(result.returncode, 0)
        answer = json.loads(result.stdout)
        self.assertFalse(answer["ok"])
        self.assertIn("large.json", answer["text"])
        subprocess.run([sys.executable, "-I", "-B", scripts / "package.py", "--help"],
                       cwd=self.folder, capture_output=True, timeout=8, check=True)

    def test_changed_destination_or_attempt_rejects_control(self):
        label = "ring_" + "a"*16
        status = manager.reply("ok", "RUNNING", "42", run_label=label,
                               can_cancel=True, preset_sha256=STAMP)
        previous = control.target_digest(self.cfg)
        with patch.object(control, "ssh", return_value=status) as ssh, \
             patch.dict(os.environ, TUBE_LARGE_TARGET=previous):
            for key in ("manager", "host", "user", "port", "profile", "ed25519_key"):
                with patch.object(control, "config", return_value=dict(self.cfg, **{key:"changed"})):
                    for args in (["submit"], ["cancel", "42"]):
                        with self.assertRaisesRegex(ValueError, "站点"):
                            control.run(args)
            ssh.assert_not_called()
            with patch.object(control, "config", return_value=self.cfg):
                with patch.dict(os.environ, TUBE_LARGE_RUN="ring_" + "b"*16):
                    with self.assertRaisesRegex(ValueError, "未取消"):
                        control.run(["cancel", "42"])
                self.assertEqual([call.args[1] for call in ssh.call_args_list], ["status"])
                ssh.return_value = dict(status, can_cancel=False)
                self.assertFalse(control.run(["status"])["can_cancel"])
                ssh.side_effect = [status, manager.reply("ok", "CANCEL_REQUESTED", "42")]
                result = control.run(["cancel", "42"])
                self.assertEqual(ssh.call_args.args[0]["expected_run"], label)
                self.assertEqual(result["target_sha256"], previous)

    def test_duplicate_fields_are_not_accepted(self):
        with self.assertRaises(ValueError):
            control.wire.object_from(b'{"profile":"a","profile":"b"}')
        self.assertIsNone(control.decode_reply(b'{"ok":false,"ok":true}', 0))

    def test_explicit_profile_matches_host_key(self):
        raw = b"\0\0\0\x0bssh-ed25519\0\0\0\x20" + bytes(32)
        fingerprint = "SHA256:" + base64.b64encode(hashlib.sha256(raw).digest()).decode().rstrip("=")
        site = dict(host="host.example.invalid", user="test", port=22, fingerprint=fingerprint)
        cfg = dict(self.cfg, ed25519_key=base64.b64encode(raw).decode())
        (self.folder / "test.json").write_text(json.dumps(site))
        p = self.folder / "large.json"
        p.write_text(json.dumps(cfg))
        self.assertEqual(control.config()["host"], site["host"])
        p.write_text(json.dumps(dict(cfg, preset_sha256="")))
        with patch.object(control, "ssh", return_value=manager.reply("idle", "IDLE", can_submit=True)) as ssh:
            self.assertFalse(control.run(["status"])["can_submit"])
            with self.assertRaises(ValueError):
                control.run(["submit"])
            with self.assertRaises(ValueError):
                control.run(["cancel", "42"])
            self.assertEqual(ssh.call_count, 1)
        for changed in (dict(manager="../manager.py"), dict(manager="x/manager.py;ls"),
                        dict(profile="../other"), dict(ed25519_key=base64.b64encode(raw[:-1]+b"1").decode())):
            p.write_text(json.dumps(dict(cfg, **changed)))
            with self.assertRaises(ValueError):
                control.config()

    def test_legacy_status_log_and_cancel(self):
        # Four fields, with no version or capability extension.
        with patch.object(control, "config", return_value=self.cfg), patch.object(control, "ssh") as ssh:
            ssh.return_value = manager.reply("ready", "IDLE")
            self.assertFalse(control.run(["status"])["can_submit"])
            self.assertFalse(control.run(["submit"])["ok"])
            self.assertEqual([c.args[1] for c in ssh.call_args_list], ["status", "status"])
            ssh.return_value = manager.reply("log", "RUNNING", "42")
            self.assertEqual(control.run(["logs"])["text"], "log")
            ssh.side_effect = [manager.reply("ok", "RUNNING", "42"),
                               manager.reply("ok", "CANCEL_REQUESTED", "42")]
            self.assertEqual(control.run(["cancel", "42"])["id"], "42")
            ssh.side_effect = None
            for args in [["cancel"], ["cancel", "0"], ["cancel", "42 7"], ["cancel", "４２"],
                         ["fetch", "42"], ["submit", "model.json"], ["cancel", "43"]]:
                with self.assertRaises(ValueError):
                    control.run(args)

    def test_nonzero_manager_rejection_is_not_ssh_failure(self):
        reply = manager.reply("rejected", "ERROR", ok=False)
        self.assertEqual(control.decode_reply(json.dumps(reply).encode(), 1), reply)
        for raw in (b"", b"no response", b'{"ok":true}'):
            with self.assertRaisesRegex(ValueError, "SSH"):
                control.decode_reply(raw, 1)

    def test_submit_requires_matching_version_and_idle(self):
        ready = manager.reply("ready", "IDLE", can_submit=True, preset_sha256=STAMP)
        with patch.object(control, "config", return_value=self.cfg), patch.object(control, "ssh") as ssh:
            with patch.dict(os.environ, TUBE_PRESET_SHA256="b"*64), self.assertRaises(ValueError):
                control.run(["submit"])
            ssh.assert_not_called()
            for account in (None, "", "wrong account", "-bad", 1):
                ssh.return_value = dict(ready, approved_account=account)
                self.assertFalse(control.run(["submit"])["ok"])
            ready["approved_account"] = "approved"
            ssh.return_value = ready
            with patch.dict(os.environ, TUBE_LARGE_ACCOUNT="different"), self.assertRaisesRegex(ValueError, "账户"):
                control.run(["submit"])
            for state in ("UNKNOWN", "SUBMITTING", "SUBMITTED", "CANCEL_REQUESTED", "FAILED", "RUNNING"):
                ssh.return_value = dict(ready, state=state)
                self.assertFalse(control.run(["submit"])["ok"])
            ssh.return_value = dict(ready, preset_sha256="b"*64)
            self.assertFalse(control.run(["submit"])["ok"])
            ssh.side_effect = [ready, manager.reply("ok", "SUBMITTED", "42")]
            self.assertEqual(control.run(["submit"])["id"], "42")
            self.assertEqual(ssh.call_args.args[0]["expected_account"], "approved")
            self.assertEqual(sum(c.args[1] == "submit" for c in ssh.call_args_list), 1)

    def test_summary_over_four_mib_and_legacy_tail(self):
        (self.folder / "job.log").write_bytes(b"x"*(MIB+1))
        (self.folder / "summary.json").write_bytes(os.urandom(4*MIB))
        (self.folder / "traces.npz").write_bytes(b"x"*(4*MIB))
        row = dict(id="42", state="COMPLETED")
        reply = manager.export(self.folder, row, "status")
        self.assertGreater(len(reply["payload"]), 4*MIB)
        with patch.object(control, "home", return_value=self.folder), \
             patch.object(control, "config", return_value=self.cfg), \
             patch.object(control, "ssh", return_value=reply):
            out = control.run(["fetch"])
            self.assertEqual(out["physical_acceptance"], "not_performed")
            self.assertEqual(out["truncated"], ["job.log"])
            self.assertEqual(out["skipped"], ["traces.npz"])
            self.assertIn("model.json", out["missing"])
            target = Path(out["archive_path"])
            self.assertEqual(sha(target.read_bytes()), reply["sha256"])
            self.assertEqual(control.receive(reply)["archive_path"], str(target))
            with self.assertRaises(ValueError):
                control.receive(dict(reply, missing=[]))
            # Old archives have no manifest and no per-file diagnostics.
            buf = io.BytesIO()
            with zipfile.ZipFile(buf, "w") as z:
                z.writestr("status.txt", "status")
                z.writestr("job.log.tail", "legacy")
            old = buf.getvalue()
            legacy = manager.reply("ok", "RUNNING", "42", name=reply["name"],
                                   payload=base64.b64encode(old).decode(), sha256=sha(old))
            older = control.receive(legacy)
            self.assertIsNone(older["skipped"])
            self.assertIsNone(older["missing"])
            self.assertEqual(older["truncated"], ["job.log"])
            self.assertNotEqual(str(target), older["archive_path"])
            self.assertEqual(sha(target.read_bytes()), reply["sha256"])

    def test_summary_linked_to_the_attempt_and_version(self):
        row = dict(id="42", label="ring_" + "a"*16, sha256=STAMP, state="COMPLETED")
        (self.folder / "intent.json").write_text(json.dumps(row))
        reply = manager.export(self.folder, row, "status")
        payload = base64.b64decode(reply["payload"])
        self.assertIn("intent.json", control.contents(payload, reply)["included"])
        for change in (dict(run_label="ring_" + "b"*16), dict(preset_sha256="b"*64)):
            with self.assertRaises(ValueError):
                control.contents(payload, dict(reply, **change))
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w") as z:
            z.writestr("status.txt", "status")
        with self.assertRaises(ValueError):
            control.contents(buf.getvalue(), reply)

    def test_bad_attachments_rejected(self):
        row = dict(id="42", state="RUNNING")
        with patch.object(control, "home", return_value=self.folder):
            out = manager.export(self.folder, row, "status")
            for change in (dict(name="../invalid.zip"), dict(name="NUL.zip"),
                           dict(sha256="0"*64), dict(payload="*")):
                with self.assertRaises(ValueError):
                    control.receive(dict(out, **change))
            for name, content in (("job.log", b"x"*(MIB+1)), ("result.json", b"{}"),
                                  ("intent.json", b'{"id":"43"}'), ("../file", b"")):
                buf = io.BytesIO()
                with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
                    z.writestr("status.txt", "test")
                    z.writestr(name, content)
                with self.assertRaises(ValueError):
                    control.contents(buf.getvalue(), row)
            with self.assertRaises(zipfile.BadZipFile):
                control.contents(b"not a zip", row)
            self.assertFalse((self.folder / "large-exports").exists())

    def test_single_node_filter_and_legacy_truncation(self):
        node = dict(node="n9", cards=4, cpus=4, free_mib=34000)
        caps = dict(partition="test", gpu_type="p100-16g", available=True, remaining=4,
                    active=0, queue_size=0, queue=[], nodes=9, four_gpu_candidates=[node],
                    candidates=[dict(node, cards=1, node=f"n{i}") for i in range(8)])

        def fake(*args, **kw):
            if args[0] == "squeue":
                return ""
            return json.dumps(dict(capabilities=caps, ok=True, installation="verified"))

        with patch.object(manager, "site", return_value=self.site), patch.object(manager, "command", fake):
            with self.assertRaisesRegex(RuntimeError, "账户"):
                manager.allocation()
            caps["account"] = "approved"
            self.assertEqual(manager.allocation(), ("n9", "approved"))
            caps["remaining"] = 3
            with self.assertRaises(RuntimeError):
                manager.allocation()
            caps["remaining"] = 4
            del caps["four_gpu_candidates"]
            with self.assertRaisesRegex(RuntimeError, "不完整"):
                manager.allocation()
            caps["nodes"] = 8
            with self.assertRaisesRegex(RuntimeError, "单节点"):
                manager.allocation()

    def test_five_operations_through_manager_without_ssh_or_slurm(self):
        """Drive the real request and journal readers with simulated Slurm responses."""
        self.folder = self.folder / "test runs"
        self.folder.mkdir()
        uid = self.folder.stat().st_uid
        stamp = datetime.now().isoformat(timespec="seconds")
        commands = []
        job = {}

        def scheduler(program, *args, **kwargs):
            commands.append(program)
            if program.endswith("tubectl"):
                self.assertEqual(args, ("doctor",))
                caps = dict(partition="test", gpu_type="p100-16g", available=True, remaining=4,
                            active=0, queue_size=0, queue=[], account="approved",
                            four_gpu_candidates=[dict(node="n9", cards=4, cpus=4, free_mib=34000)])
                return json.dumps(dict(ok=True, installation="verified", capabilities=caps))
            if program == "sbatch":
                run = kwargs["cwd"]
                job.update(json.loads((run / "intent.json").read_bytes()))
                self.assertEqual(job["state"], "SUBMITTING")
                self.assertEqual(job["account"], "approved")
                self.assertEqual(job["intent_version"], 2)
                self.assertEqual([a for a in args if a.startswith("--account=")], ["--account=approved"])
                self.assertEqual(args[-2:], (str(self.folder / "job.sh"), str(self.folder)))
                for option in ("--nodes=1", "--cpus-per-task=4", "--gres=gpu:p100-16g:4",
                               "--mem=32G", "--time=36:00:00", "--nodelist=n9"):
                    self.assertIn(option, args)
                (run / "job.log").write_bytes(b"synthetic log")
                return "42;test"
            if program == "squeue":
                return "42" if job and not job.get("finished") else ""
            if program == "scontrol":
                return (f"JobId=42 JobName={job['label']} Partition=test WorkDir={job['run']} "
                        f"UserId=test({uid}) Restarts=0 Command={self.folder / 'job.sh'} "
                        f"JobState=RUNNING SubmitTime={stamp} Account=approved")
            if program == "scancel":
                self.assertEqual(args[-1], "42")
                self.assertIn("--name=" + job["label"], args)
                return ""
            if program == "sacct":
                return f"42|{job['label']}|test|{uid}|{job['run']}|CANCELLED|test|0:15|{stamp}|0|approved"
            self.fail(program)

        def request(cfg, op, number):
            args = [op]
            if number:
                self.assertEqual(op, "cancel")
                self.assertEqual(cfg["expected_run"], job["label"])
                args.append(number)
            return manager.dispatch(args)

        def save(path, row):
            # The real manager also syncs the parent directory on its Linux host.
            path.write_bytes(json.dumps(row).encode())

        with patch.object(control, "config", return_value=self.cfg), \
             patch.object(control, "home", return_value=self.folder), \
             patch.object(control, "ssh", side_effect=request), \
             patch.object(manager, "ROOT", self.folder), patch.object(manager, "save", save), \
             patch.object(manager, "site", return_value=self.site), \
             patch.object(manager, "identity", return_value=("test", uid)), \
             patch.object(manager, "release", return_value=(self.folder, STAMP)), \
             patch.object(manager, "command", side_effect=scheduler):
            self.assertTrue(control.run(["status"])["can_submit"])
            self.assertEqual(control.run(["submit"])["state"], "RUNNING")
            self.assertFalse(control.run(["submit"])["ok"])
            self.assertIn("synthetic log", control.run(["logs"])["text"])
            self.assertTrue(control.run(["status"])["can_cancel"])
            self.assertEqual(control.run(["cancel", "42"])["state"], "CANCEL_REQUESTED")
            with self.assertRaises(ValueError):
                control.run(["cancel", "42"])
            job["finished"] = True
            self.assertEqual(control.run(["status"])["state"], "CANCELLED")
            result = control.run(["fetch"])
            self.assertEqual(result["run_label"], job["label"])
            self.assertEqual(result["physical_acceptance"], "not_performed")
            self.assertEqual(sha(Path(result["archive_path"]).read_bytes()), result["sha256"])
            self.assertFalse(control.run(["submit"])["ok"])
            self.assertEqual(commands.count("sbatch"), 1)
            self.assertEqual(commands.count("scancel"), 1)

    def test_lost_submit_reconciled_without_resubmission(self):
        # Simulate the journal writes in memory (directory fsync is Linux only).
        saved = {}
        def save(path, data):
            saved.update(data)
        with patch.object(manager, "release", return_value=(self.folder, STAMP)), \
             patch.object(manager, "site", return_value=self.site), \
             patch.object(manager, "identity", return_value=("test", 1)), \
             patch.object(manager, "allocation", return_value=("n9", "approved")), patch.object(manager, "save", save), \
             patch.object(manager, "command") as command:
            command.side_effect = subprocess.TimeoutExpired("sbatch", 12)
            with self.assertRaises(subprocess.TimeoutExpired):
                manager.submit(self.folder, [])
            self.assertEqual(saved["state"], "SUBMITTING")
            command.side_effect = None
            command.return_value = ""
            path = Path(saved["run"])
            reply = manager.submit(self.folder, [(path, saved)])
            self.assertEqual(reply["state"], "UNKNOWN")
            saved.update(state="FAILED", id="42")
            retry = manager.submit(self.folder, [(path, saved)])
            self.assertEqual(retry["id"], "42")
            self.assertEqual(sum(c.args[0] == "sbatch" for c in command.call_args_list), 1)

    def test_manager_checks_ownership_and_cancel_id(self):
        runs = self.folder / "runs"
        path = runs / ("1_ring_" + "a"*16)
        path.mkdir(parents=True)
        row = dict(id="42", state="RUNNING", node="n9", label=path.name[2:], run=str(path),
                   uid=path.stat().st_uid, user="test", sha256=STAMP, time=1, release=str(self.folder))
        (path / "intent.json").write_text(json.dumps(row))
        with patch.object(manager, "site", return_value=self.site), \
             patch.object(manager, "ROOT", self.folder), patch.object(manager, "command") as command, \
             patch.object(manager, "save") as saved, patch.object(manager, "identity") as identity, \
             patch.object(manager, "inspect", return_value=dict(row, live=True, submitted="time")):
            identity.return_value = ("another", row["uid"])
            self.assertFalse(manager.dispatch(["status"])["ok"])
            identity.return_value = ("test", row["uid"])
            with self.assertRaises(RuntimeError):
                manager.dispatch(["cancel", "43"])
            with patch.dict(os.environ, TUBE_LARGE_RUN="ring_" + "b"*16):
                with self.assertRaises(RuntimeError):
                    manager.dispatch(["cancel", "42"])
            command.assert_not_called()
            self.assertEqual(manager.dispatch(["cancel", "42"])["state"], "CANCEL_REQUESTED")
            self.assertTrue(saved.call_args.args[1]["cancel_requested"])
            self.assertEqual(command.call_args.args[0], "scancel")

    def test_new_version_requires_all_prior_attempts_resolved(self):
        path = self.folder / "runs" / ("1_ring_" + "a"*16)
        path.mkdir(parents=True)
        row = dict(id="42", state="COMPLETED", node="n9", label=path.name[2:], run=str(path),
                   uid=path.stat().st_uid, user="test", sha256="c"*64)
        (path / "intent.json").write_text(json.dumps(row))
        with patch.object(manager, "site", return_value=self.site), \
             patch.object(manager, "ROOT", self.folder), patch.object(manager, "command") as command, \
             patch.object(manager, "identity", return_value=("test", row["uid"])), \
             patch.object(manager, "release", return_value=(self.folder, STAMP)), \
             patch.object(manager, "allocation", return_value=("n9", "approved")) as node:
            preview = manager.dispatch(["status"])
            self.assertTrue(preview["can_submit"])
            self.assertEqual(preview["state"], "IDLE")
            self.assertEqual(manager.dispatch(["fetch"])["id"], "42")
            with patch.object(manager, "release", side_effect=FileNotFoundError("current")):
                previous = manager.dispatch(["status"])
                self.assertEqual(previous["id"], "42")
                self.assertFalse(previous.get("can_submit"))
            self.site["preset_sha256"] = row["sha256"]
            self.assertEqual(manager.dispatch(["status"])["state"], "COMPLETED")
            node.assert_called_once()
            command.assert_not_called()
            # An older record with the requested digest still blocks submission
            # if a more recent job transitions to a final state during inspection.
            self.site["preset_sha256"] = STAMP
            with patch.object(manager, "inspect", return_value=row):
                old = dict(row, sha256=STAMP, id="41")
                records = [(path, dict(row, state="RUNNING")), (path, old)]
                self.assertEqual(manager.submission_blocker(records, STAMP), (path, old))

    def live_job(self):
        path = self.folder / "runs" / ("1_ring_" + "a"*16)
        path.mkdir(parents=True)
        uid = path.stat().st_uid
        now = datetime.now()
        row = dict(id="42", state="PENDING", node="n9", label=path.name[2:], run=str(path),
                   uid=uid, user="test", sha256=STAMP, time=now.timestamp(), release=str(self.folder),
                   account="approved", submitted=now.isoformat(timespec="seconds"))
        (path / "intent.json").write_bytes(json.dumps(row).encode())
        calls = []
        simulation = dict(state="PENDING", account="approved", submitted=row["submitted"])

        def command(program, *args, **kw):
            if program == "squeue":
                return "" if simulation["state"] in manager.FINAL else "42"
            if program == "scontrol":
                return (f"JobId=42 JobName={row['label']} Partition=test WorkDir={path} "
                        f"UserId=test({uid}) Restarts=0 Command={self.folder / 'job.sh'} "
                        f"JobState={simulation['state']} SubmitTime={simulation['submitted']} "
                        f"Account={simulation['account']}")
            if program == "sacct":
                self.assertTrue(args[-1].endswith(",Account"))
                return (f"42|{row['label']}|test|{uid}|{path}|{simulation['state']}|test|0:15|"
                        f"{row['submitted']}|0|{simulation['account']}")
            if program == "scancel":
                calls.append(args)
                self.assertEqual(manager.load_run(path)["cancel_status"], "uncertain")
                self.assertIn("--account=approved", args)
                if simulation.get("failure"):
                    raise simulation["failure"]
                return ""
            self.fail(program)

        for key, value in dict(ROOT=self.folder, site=lambda: self.site, identity=lambda: ("test", uid),
                               command=command).items():
            mocked = patch.object(manager, key, value)
            mocked.start()
            self.addCleanup(mocked.stop)
        return path, simulation, calls

    def test_appending_logs_use_the_size_at_open_for_view_and_archive(self):
        path, sim, calls = self.live_job()
        sim["state"] = "RUNNING"
        stat = os.fstat

        def append_after_stat(fd):
            snapshot = stat(fd)
            if os.path.samestat(snapshot, log.stat()):
                with log.open("ab") as writer:
                    writer.write(b"B")
            return snapshot

        for op, name, limit in (("logs", "job.log", 16384), ("fetch", "job.log", MIB),
                                ("fetch", "events.jsonl", MIB)):
            log = path / name
            before = b"H" + b"A"*(limit - 2)
            log.write_bytes(before)
            # Cross the limit one byte at a time without pausing the writer.
            for size in (limit - 1, limit, limit + 1):
                with self.subTest(op=op, name=name, size=size):
                    with patch.object(os, "fstat", side_effect=append_after_stat):
                        result = manager.dispatch([op])
                    self.assertTrue(result["ok"])
                    self.assertEqual(log.read_bytes(), before + b"B")
                    if op == "logs":
                        self.assertEqual(result["text"].splitlines()[-1], before[-limit:].decode())
                        self.assertTrue(result["can_cancel"])
                    else:
                        blob = base64.b64decode(result["payload"])
                        listing = control.contents(blob, result)
                        self.assertIn(name, listing["truncated" if size > limit else "included"])
                        with zipfile.ZipFile(io.BytesIO(blob)) as archive:
                            target = name + ".tail" if size > limit else name
                            self.assertEqual(archive.read(target), before[-limit:])
                before += b"B"
        self.assertFalse(calls)

    def test_shrinking_log_never_publishes_a_partial_snapshot(self):
        path, sim, calls = self.live_job()
        sim["state"] = "RUNNING"
        log = path / "job.log"
        (path / "events.jsonl").write_bytes(b"{}\n")
        stat = os.fstat

        def shrink(fd):
            snapshot = stat(fd)
            if os.path.samestat(snapshot, log.stat()):
                log.write_bytes(b"part")
            return snapshot

        with patch.object(os, "fstat", side_effect=shrink):
            for op in ("logs", "fetch"):
                log.write_bytes(b"x" * (MIB + 1))
                result = manager.dispatch([op])
                self.assertTrue(result["ok"])
                self.assertIn("缩短", result["text"])
                if op == "logs":
                    self.assertTrue(result["can_cancel"])
                else:
                    listing = control.contents(base64.b64decode(result["payload"]), result)
                    self.assertIn("job.log", listing["skipped"])
                    self.assertIn("events.jsonl", listing["included"])
        self.assertIn("job.log", manager.dispatch(["fetch"])["included"])
        self.assertFalse(calls)

    def test_log_tail_respects_remaining_summary_budget(self):
        (self.folder / "summary.json").write_bytes(b"x"*(8*MIB - 3))
        (self.folder / "events.jsonl").write_bytes(b"ABCD")
        (self.folder / "job.log").write_bytes(b"E")
        with self.assertRaisesRegex(RuntimeError, "过大"):
            manager.read(self.folder / "events.jsonl", 3)
        result = manager.export(self.folder, dict(id="42", state="RUNNING"), "status")
        blob = base64.b64decode(result["payload"])
        listing = control.contents(blob, result)
        self.assertEqual(listing["truncated"], ["events.jsonl"])
        self.assertEqual(listing["skipped"], ["job.log"])
        with zipfile.ZipFile(io.BytesIO(blob)) as archive:
            self.assertEqual(archive.read("events.jsonl.tail"), b"BCD")

    def test_optional_progress_never_authorizes_or_blocks_an_operation(self):
        path, sim, calls = self.live_job()
        sim["state"] = "RUNNING"
        file = path / "progress.json"
        (path / "summary.json").write_bytes(b"{}")
        file.write_bytes(b'{"phase":"solve","step":3,"steps":5}')
        self.assertIn("3/5", manager.dispatch(["status"])["text"])
        self.assertIn("progress.json", manager.dispatch(["fetch"])["included"])
        # Count the root object and each nested container, not bracket characters in text.
        file.write_bytes(b'{"extra":' + b'['*63 + b'"[[["' + b']'*63 + b'}')
        self.assertIn("progress.json", manager.dispatch(["fetch"])["included"])
        file.write_bytes(b'{"extra":["NaN", "Infinity", 1e300, {"value":-1.5}]}')
        self.assertIn("progress.json", manager.dispatch(["fetch"])["included"])
        paired = br'{"extra":[{"\ud83c\udf00":"\ud83d\udcc8"}]}'
        file.write_bytes(paired)
        payload = base64.b64decode(manager.dispatch(["fetch"])["payload"])
        with zipfile.ZipFile(io.BytesIO(payload)) as archive:
            self.assertEqual(archive.read("progress.json"), paired)
        file.write_bytes(b"{}" + b" "*(2*MIB-2))
        self.assertIn("progress.json", manager.dispatch(["fetch"])["included"])
        original = (path / "intent.json").read_bytes()
        failures = [
            b'{"eta_s":[]}', b'{"elapsed_s":false}',
            b"{}" + b" "*(2*MIB-1), b'{"step":1e999}', b'{"ps":1e999}',
            b'{"extra":NaN}', b'{"extra":[Infinity]}', b'{"extra":{"value":-Infinity}}',
            b'{"extra":[{"value":1e999}]}',
            b'{"extra":"\xed\xa0\x80"}', b'{"\xed\xa0\x80":1}',
            br'{"extra":"\ud800"}', br'{"extra":[{"\udfff":0}]}',
            br'{"extra":[{"value":"\udfff"}]}', '{"extra":1}'.encode("utf-16"),
            b'{"message":"' + b'x'*2000 + br'\ud800"}',
            b'{"extra":' + b'{"nested":'*64 + b'0' + b'}'*65,
            b'{"extra":' + b'['*1300 + b'0' + b']'*1300 + b'}', b'{"step":',
            b'{"message":"\\ud800"}', b'{"phase":3}', b'{"step":-1}', b'{"step":true}',
            b'{"step":3,"step":1}', b"[]", b'{"step":3}',
        ]
        real = manager.read
        for i, data in enumerate(failures):
            with self.subTest(case=i):
                calls.clear()
                (path / "intent.json").write_bytes(original)
                file.write_bytes(data)

                def read(p, *args, **kwargs):
                    if p == file and i == len(failures)-1:
                        raise PermissionError("progress busy")
                    return real(p, *args, **kwargs)

                with patch.object(manager, "read", side_effect=read):
                    for op in ("status", "logs", "fetch"):
                        result = manager.dispatch([op])
                        self.assertTrue(result["ok"])
                        self.assertIn("进度异常", result["text"])
                        self.assertEqual(result["state"], "RUNNING")
                    self.assertIn("progress.json", result["skipped"])
                    self.assertIn("summary.json", result["included"])
                    control.contents(base64.b64decode(result["payload"]), result)
                    with patch.dict(sim, account="other"):
                        self.assertFalse(manager.dispatch(["status"])["can_cancel"])
                        with self.assertRaises(RuntimeError):
                            manager.dispatch(["cancel", "42"])
                    self.assertTrue(manager.dispatch(["status"])["can_cancel"])
                    self.assertTrue(manager.dispatch(["cancel", "42"])["ok"])
                    self.assertFalse(manager.dispatch(["status"])["can_cancel"])
                    self.assertEqual(len(calls), 1)

    def test_wrong_terminal_exit_type_only_allows_reading_valid_history(self):
        path, sim, calls = self.live_job()
        newer = path.parent / ("2_ring_" + "b"*16)
        newer.mkdir()
        for value in (1, 0, False, {}, None):
            row = dict(manager.load_run(path), intent_version=2, run=str(newer),
                       label=newer.name[2:], id="43", state="COMPLETED", exit=value)
            manager.save(newer / "intent.json", row)
            for op in ("status", "logs", "fetch"):
                reply = manager.dispatch([op])
                self.assertEqual(reply["id"], "42")
                self.assertIn(newer.name, reply["text"])
                self.assertFalse(reply.get("can_cancel"))
            self.assertFalse(manager.dispatch(["submit"])["ok"])
            self.assertFalse(manager.dispatch(["cancel", "42"])["ok"])
        self.assertFalse(calls)

    def test_invalid_status_text_cannot_hide_readable_history(self):
        path, _, calls = self.live_job()
        newer = path.parent / ("2_ring_" + "b"*16)
        newer.mkdir()
        for field, value in (("exit", "\ud800"), ("error", "坏"*24000), ("node", "\udfff")):
            with self.subTest(field=field):
                row = dict(manager.load_run(path), run=str(newer), label=newer.name[2:],
                           id="43", state="COMPLETED")
                row[field] = value
                (newer / "intent.json").write_bytes(json.dumps(row).encode())
                for op in ("status", "logs", "fetch"):
                    result = manager.dispatch([op])
                    self.assertEqual(result["id"], "42")
                    self.assertIn(newer.name, result["text"])
                    self.assertFalse(result.get("can_cancel"))
                    json.dumps(result, ensure_ascii=False).encode("utf-8")
                self.assertFalse(manager.dispatch(["submit"])["ok"])
                self.assertFalse(manager.dispatch(["cancel", "42"])["ok"])
        self.assertFalse(calls)

    def test_save_checks_encoding_before_creating_a_temp_file(self):
        file = self.folder / "intent.json"
        manager.save(file, {"state": "SUBMITTING"})
        original = file.read_bytes()
        for bad in (float("inf"), "\ud800", {"\udfff": 1}):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    manager.save(file, {"extra": [bad]})
                self.assertEqual(file.read_bytes(), original)
                self.assertEqual(list(self.folder.iterdir()), [file])

    def test_unwritable_journal_cannot_hide_readable_history(self):
        path, sim, calls = self.live_job()
        sim["state"] = "COMPLETED"
        row = manager.load_run(path)
        older = path.parent / ("0_ring_" + "b"*16)
        older.mkdir()
        manager.save(older / "intent.json", dict(row, run=str(older), label=older.name[2:],
                                               id="41", state="COMPLETED", exit="0:0"))
        file = path / "intent.json"
        prefix = json.dumps(row).encode()[:-1] + b',"extra":'
        for extra in (b'1e999', b'[NaN]', b'{"x":-Infinity}', br'"\ud800"', br'[{"\udfff":1}]',
                      b'"\xed\xa0\x80"', b'"\xed\xa0\xbc\xed\xbc\x80"'):
            with self.subTest(extra=extra):
                original = prefix + extra + b"}"
                file.write_bytes(original)
                for op in ("status", "logs", "fetch"):
                    reply = manager.dispatch([op])
                    self.assertTrue(reply["ok"])
                    self.assertEqual((reply["id"], reply["state"]), ("41", "COMPLETED"))
                    self.assertIn(path.name, reply["text"])
                    self.assertFalse(reply.get("can_submit") or reply.get("can_cancel"))
                control.contents(base64.b64decode(reply["payload"]), reply)
                self.assertFalse(manager.dispatch(["submit"])["ok"])
                self.assertFalse(manager.dispatch(["cancel", "42"])["ok"])
                self.assertEqual(file.read_bytes(), original)
                self.assertFalse(list(path.glob(".intent.json-*")))
        file.write_bytes(prefix + br'{"\ud83c\udf00":["\ud83d\udcc8",3]}}')
        result = manager.dispatch(["status"])
        self.assertEqual((result["id"], result["state"]), ("42", "COMPLETED"))
        self.assertEqual(manager.load_run(path)["extra"], {"\U0001f300": ["\U0001f4c8", 3]})
        self.assertFalse(calls)

    def test_malformed_submitted_isolates_only_the_damaged_journal(self):
        path, _, calls = self.live_job()
        row = manager.load_run(path)
        older = path.parent / ("0_ring_" + "b"*16)
        older.mkdir()
        manager.save(older / "intent.json", dict(row, run=str(older), label=older.name[2:],
                                               id="41", state="COMPLETED", exit="0:0"))
        file = path / "intent.json"
        for bad in (None, False, "", "not-a-time", "2026-02-30T10:00:00", "2026-12-31", 123, []):
            with self.subTest(submitted=bad):
                manager.save(file, dict(row, submitted=bad))
                original = file.read_bytes()
                for op in ("status", "logs", "fetch"):
                    reply = manager.dispatch([op])
                    self.assertTrue(reply["ok"])
                    self.assertEqual((reply["id"], reply["state"]), ("41", "COMPLETED"))
                    self.assertIn(path.name, reply["text"])
                    self.assertFalse(reply.get("can_submit") or reply.get("can_cancel"))
                control.contents(base64.b64decode(reply["payload"]), reply)
                for action in (["submit"], ["cancel", "41"], ["cancel", "42"]):
                    self.assertFalse(manager.dispatch(action)["ok"])
                self.assertEqual(file.read_bytes(), original)
        self.assertFalse(calls)

    def test_submitted_can_be_absent_but_must_match_when_present(self):
        path, sim, calls = self.live_job()
        row = manager.load_run(path)
        file = path / "intent.json"
        sim["state"] = "RUNNING"
        for version in ({}, {"intent_version": manager.INTENT_VERSION}):
            legacy = dict(row, **version)
            del legacy["submitted"]
            manager.save(file, legacy)
            self.assertTrue(manager.dispatch(["status"])["can_cancel"])
            self.assertEqual(manager.load_run(path)["submitted"], row["submitted"])
        # Even a one-second discrepancy inside the normal scheduling window
        # is an identity conflict, not a malformed record to skip.
        changed = datetime.fromisoformat(row["submitted"]) + timedelta(seconds=1)
        manager.save(file, dict(row, submitted=changed.isoformat(timespec="seconds")))
        original = file.read_bytes()
        with patch.object(manager, "release", return_value=(self.folder, STAMP)):
            for state in ("RUNNING", "COMPLETED"):
                sim["state"] = state
                for op in (["status"], ["logs"], ["fetch"], ["submit"], ["cancel", "42"]):
                    with self.subTest(state=state, op=op), self.assertRaisesRegex(RuntimeError, "提交时间不符"):
                        manager.dispatch(op)
        self.assertEqual(file.read_bytes(), original)
        self.assertFalse(calls)

    def test_invalid_accounting_start_is_read_only(self):
        path, sim, calls = self.live_job()
        row = manager.load_run(path)
        newer = path.parent / ("2_ring_" + "b"*16)
        newer.mkdir()
        with patch.object(manager, "command", return_value="") as command:
            for when in (1798704000000, 1e300, -1e300, True):
                with self.subTest(when=when):
                    manager.save(newer / "intent.json", dict(row, time=when, id="43", state="SUBMITTED",
                                                           label=newer.name[2:], run=str(newer)))
                    for op in ("status", "logs", "fetch"):
                        result = manager.dispatch([op])
                        self.assertTrue(result["ok"])
                        self.assertEqual((result["state"], result["id"]), ("UNKNOWN", "42"))
                        self.assertIn(newer.name, result["text"])
                        self.assertFalse(result.get("can_cancel"))
                    self.assertFalse(manager.dispatch(["submit"])["ok"])
                    self.assertFalse(manager.dispatch(["cancel", "42"])["ok"])
            self.assertEqual({c.args[0] for c in command.call_args_list}, {"squeue", "sacct"})
        self.assertFalse(calls)

    def test_conflicting_receipt_requires_full_identity_before_cancel(self):
        uid = self.folder.stat().st_uid
        with patch.object(manager, "ROOT", self.folder), patch.object(manager, "site", return_value=self.site), \
             patch.object(manager, "identity", return_value=("test", uid)), \
             patch.object(manager, "release", side_effect=lambda: (self.folder, self.site["preset_sha256"])), \
             patch.object(manager, "allocation", return_value=("n9", "approved")), \
             patch.object(subprocess, "Popen") as launch:
            launch.return_value.returncode = 1
            launch.return_value.communicate.return_value = ("42;test\n", "response lost")
            answer = manager.dispatch(["submit"])
            self.assertFalse(answer["ok"])
            self.assertEqual(answer["state"], "UNKNOWN")
            path = next((self.folder / "runs").iterdir())
            row = manager.load_run(path)
            self.assertEqual((row["state"], row["id"]), ("SUBMITTING", "42"))
            with patch.object(manager, "command", return_value="") as command:
                self.assertFalse(manager.dispatch(["submit"])["ok"])
                self.site["preset_sha256"] = "b"*64
                self.assertFalse(manager.dispatch(["status"]).get("can_submit"))
                with patch.dict(os.environ, TUBE_PRESET_SHA256=self.site["preset_sha256"]):
                    self.assertFalse(manager.dispatch(["submit"])["ok"])
                with self.assertRaises(RuntimeError):
                    manager.dispatch(["cancel", "42"])
                self.assertEqual({c.args[0] for c in command.call_args_list}, {"squeue", "sacct"})
            self.site["preset_sha256"] = STAMP
            fields = dict(JobId="42", JobName=row["label"], Partition="test", WorkDir=str(path),
                          UserId=f"test({uid})", Restarts="0", Command=str(self.folder / "job.sh"),
                          JobState="RUNNING", Account="approved",
                          SubmitTime=datetime.fromtimestamp(row["time"]).isoformat(timespec="seconds"))
            def scheduler(program, *args):
                if program == "squeue":
                    return fields["JobId"]
                if program == "scontrol":
                    return " ".join(k+"="+v for k, v in fields.items())
                self.fail(program)
            with patch.object(manager, "command", side_effect=scheduler) as command:
                for key, value in (("JobId", "43"), ("JobName", "another"), ("UserId", "other(1)"),
                                   ("WorkDir", "other"), ("Command", "other"), ("Partition", "other"),
                                   ("SubmitTime", "2020-01-01T00:00:00"), ("Account", "other")):
                    with self.subTest(field=key), patch.dict(fields, {key: value}), self.assertRaises(RuntimeError):
                        manager.dispatch(["cancel", "42"])
                    self.assertEqual(manager.load_run(path)["state"], "SUBMITTING")
                self.assertTrue(manager.dispatch(["status"])["can_cancel"])
                self.assertEqual(manager.load_run(path)["state"], "RUNNING")
                self.assertNotIn("scancel", [c.args[0] for c in command.call_args_list])
            launch.assert_called_once()

    def test_only_unambiguous_sbatch_rejection_is_final(self):
        rejection = "sbatch: error: Batch job submission failed: Invalid account or account/partition combination specified"
        for code, stdout, stderr, state, hint in [
            (1, "", rejection, "SUBMIT_FAILED", ""),
            (1, "42;test", rejection, "SUBMITTING", "42"),
            (1, "", "response lost", "SUBMITTING", ""),
            (1, "", "sbatch: error: Batch job submission failed: Socket timed out", "SUBMITTING", ""),
            (1, "", "", "SUBMITTING", ""),
            (-9, "42", rejection, "SUBMITTING", ""),
            (-9, "42\n", rejection, "SUBMITTING", "42"),
            (1, "42", rejection, "SUBMITTING", ""),
            (1, "42\r\n", rejection, "SUBMITTING", "42"),
            (0, "42;test\n43;test", "", "SUBMITTING", ""),
        ]:
            with self.subTest(code=code, stdout=stdout, stderr=stderr), \
                 tempfile.TemporaryDirectory(dir=self.folder) as directory, \
                 patch.object(manager, "ROOT", Path(directory)), patch.object(manager, "site", return_value=self.site), \
                 patch.object(manager, "identity", return_value=("test", self.folder.stat().st_uid)), \
                 patch.object(manager, "release", return_value=(self.folder, STAMP)), \
                 patch.object(manager, "allocation", return_value=("n9", "approved")), \
                 patch.object(subprocess, "Popen") as launch:
                launch.return_value.returncode = code
                launch.return_value.communicate.return_value = (stdout, stderr)
                reply = manager.dispatch(["submit"])
                self.assertFalse(reply["ok"])
                path = next((Path(directory) / "runs").iterdir())
                row = manager.load_run(path)
                self.assertEqual((row["state"], row["id"]), (state, hint))
                with patch.object(manager, "command", return_value="") as command:
                    self.assertIsNotNone(manager.submission_blocker([(path, row)], STAMP))
                    pending = manager.submission_blocker([(path, row)], "b"*64)
                    self.assertEqual(pending is None, state == "SUBMIT_FAILED")
                    self.assertEqual(command.called, state == "SUBMITTING")
                launch.assert_called_once()

    def test_timeout_keeps_job_hint_and_waits_for_verified_accounting(self):
        uid = self.folder.stat().st_uid
        with patch.object(manager, "ROOT", self.folder), patch.object(manager, "site", return_value=self.site), \
             patch.object(manager, "identity", return_value=("test", uid)), \
             patch.object(manager, "release", return_value=(self.folder, STAMP)), \
             patch.object(manager, "allocation", return_value=("n9", "approved")), \
             patch.object(manager, "command") as command:
            command.side_effect = subprocess.TimeoutExpired("sbatch", 12, output=b"42;test\n")
            with self.assertRaises(subprocess.TimeoutExpired):
                manager.dispatch(["submit"])
            path = next((self.folder / "runs").iterdir())
            row = manager.load_run(path)
            self.assertEqual((row["state"], row["id"]), ("SUBMITTING", "42"))
            when = datetime.fromtimestamp(row["time"]).isoformat(timespec="seconds")
            record = f"42|{row['label']}|test|{uid}|{path}|COMPLETED|test|0:0|{when}|0|"
            command.side_effect = ["", "", "", record+"other", "", record+"approved"]
            self.assertEqual(manager.dispatch(["status"])["state"], "UNKNOWN")
            self.assertEqual(manager.dispatch(["status"])["state"], "UNKNOWN")
            self.assertEqual(manager.load_run(path)["state"], "SUBMITTING")
            self.assertEqual(manager.dispatch(["status"])["state"], "COMPLETED")
            self.assertEqual(manager.load_run(path)["id"], "42")
            self.assertEqual([c.args[0] for c in command.call_args_list], ["sbatch"] + ["squeue", "sacct"]*3)

    def test_timeout_with_partial_job_number_reconciles_by_identity(self):
        self.assertEqual(manager.receipt_job("42", partial=True), "")
        self.assertEqual(manager.receipt_job(b"42\r\n", partial=True), "42")
        self.assertEqual(manager.receipt_job(b"42;test", partial=True), "42")
        self.assertEqual(manager.receipt_job(b"42;", partial=True), "42")
        self.assertEqual(manager.receipt_job("42;"), "")
        self.assertEqual(manager.receipt_job("42"), "42")
        self.assertEqual(manager.receipt_job("4 \n", partial=True), "")
        self.assertEqual(manager.receipt_job(b"4\n42\n", partial=True), "")
        uid = self.folder.stat().st_uid
        with patch.object(manager, "ROOT", self.folder), patch.object(manager, "site", return_value=self.site), \
             patch.object(manager, "identity", return_value=("test", uid)), \
             patch.object(manager, "release", return_value=(self.folder, STAMP)), \
             patch.object(manager, "allocation", return_value=("n9", "approved")), \
             patch.object(manager, "command") as command:
            command.side_effect = subprocess.TimeoutExpired("sbatch", 12, output=b"4")
            with self.assertRaises(subprocess.TimeoutExpired):
                manager.dispatch(["submit"])
            path = next((self.folder / "runs").iterdir())
            row = manager.load_run(path)
            self.assertEqual((row["state"], row["id"]), ("SUBMITTING", ""))
            when = datetime.fromtimestamp(row["time"]).isoformat(timespec="seconds")
            record = f"42|{row['label']}|test|{uid}|{path}|COMPLETED|test|0:0|{when}|0|"
            command.side_effect = ["", "", "", record+"other", "", record+"approved"]
            self.assertFalse(manager.dispatch(["submit"])["ok"])
            self.assertEqual(manager.dispatch(["status"])["state"], "UNKNOWN")
            self.assertEqual(manager.load_run(path)["id"], "")
            self.assertEqual(manager.dispatch(["status"])["state"], "COMPLETED")
            self.assertEqual(manager.load_run(path)["id"], "42")
            self.assertEqual([c.args[0] for c in command.call_args_list], ["sbatch"] + ["squeue", "sacct"]*3)

    def test_windows_sharing_error_retries_only_the_pending_rename(self):
        blocked = PermissionError("temporary sharing violation")
        blocked.winerror = 5
        with patch.object(manager.time, "sleep"), patch.object(Path, "replace", autospec=True) as move:
            move.side_effect = [blocked, None]
            manager.save(self.folder / "record.json", {"state": "SUBMITTING"})
            self.assertEqual(move.call_count, 2)
            self.assertEqual(move.call_args_list[0], move.call_args_list[1])
            move.reset_mock()
            move.side_effect = blocked
            with self.assertRaises(PermissionError):
                manager.save(self.folder / "other.json", {})
            self.assertEqual(move.call_count, 6)

    def test_signal_after_sbatch_start_keeps_other_versions_blocked(self):
        with patch.object(manager, "ROOT", self.folder), patch.object(manager, "site", return_value=self.site), \
             patch.object(manager, "identity", return_value=("test", self.folder.stat().st_uid)), \
             patch.object(manager, "release", side_effect=lambda: (self.folder, self.site["preset_sha256"])), \
             patch.object(manager, "allocation", return_value=("n9", "approved")), \
             patch.object(manager, "command") as command:
            command.side_effect = subprocess.CalledProcessError(-9, ["sbatch"])
            result = manager.dispatch(["submit"])
            self.assertFalse(result["ok"])
            self.assertEqual(result["state"], "UNKNOWN")
            path = next((self.folder / "runs").iterdir())
            self.assertEqual(manager.load_run(path)["state"], "SUBMITTING")
            command.side_effect = None
            command.return_value = ""
            self.site["preset_sha256"] = "b"*64
            self.assertFalse(manager.dispatch(["status"]).get("can_submit"))
            with patch.dict(os.environ, TUBE_PRESET_SHA256=self.site["preset_sha256"]):
                self.assertFalse(manager.dispatch(["submit"])["ok"])
            self.assertEqual(sum(c.args[0] == "sbatch" for c in command.call_args_list), 1)

    def test_unstarted_submission_stays_deduplicated_but_allows_new_version(self):
        with patch.object(manager, "ROOT", self.folder), patch.object(manager, "site", return_value=self.site), \
             patch.object(manager, "identity", return_value=("test", self.folder.stat().st_uid)), \
             patch.object(manager, "release", side_effect=lambda: (self.folder, self.site["preset_sha256"])), \
             patch.object(manager, "allocation", return_value=("n9", "approved")), \
             patch.object(manager, "command", side_effect=manager.NotStarted("no sbatch")) as command:
            first = manager.dispatch(["submit"])
            self.assertFalse(first["ok"])
            self.assertEqual(first["state"], "SUBMIT_FAILED")
            self.assertIn("未启动", first["text"])
            self.assertEqual(manager.dispatch(["submit"])["state"], "SUBMIT_FAILED")
            self.assertFalse(manager.dispatch(["status"]).get("can_submit"))
            self.site["preset_sha256"] = "b"*64
            self.assertTrue(manager.dispatch(["status"])["can_submit"])
            command.assert_called_once()

    def test_scheduler_errors_before_and_after_creation_are_distinct(self):
        with patch.object(subprocess, "Popen", side_effect=OSError("exec format")):
            with self.assertRaises(manager.NotStarted):
                manager.command("scancel")
        with patch.object(subprocess, "Popen") as launch:
            launch.return_value.communicate.side_effect = subprocess.TimeoutExpired("scancel", 12)
            with self.assertRaises(subprocess.TimeoutExpired):
                manager.command("scancel")
            launch.return_value.kill.assert_called_once()

        with patch.object(subprocess, "Popen") as launch:
            launch.return_value.communicate.return_value = ("", "")
            launch.return_value.__exit__.side_effect = PermissionError("closing a pipe")
            with self.assertRaisesRegex(subprocess.SubprocessError, "已启动"):
                manager.command("scancel")

    def test_unstarted_cancel_can_only_retry_after_fresh_checks(self):
        path, sim, calls = self.live_job()
        sim["failure"] = FileNotFoundError("scancel")
        self.assertFalse(manager.dispatch(["cancel", "42"])["ok"])
        self.assertEqual(manager.load_run(path)["cancel_status"], "not_sent")
        sim.update(state="RUNNING", failure=None)
        status = manager.dispatch(["status"])
        self.assertTrue(status["can_cancel"])
        self.assertEqual(status["state"], "RUNNING")
        self.assertEqual(len(calls), 1)
        with patch.dict(sim, submitted="2000-01-01T00:00:00"), self.assertRaisesRegex(RuntimeError, "时间"):
            manager.dispatch(["cancel", "42"])
        retried = manager.dispatch(["cancel", "42"])
        self.assertTrue(retried["ok"])
        self.assertNotIn("未启动", retried["text"])
        self.assertNotIn("--state=PENDING", calls[-1])
        self.assertEqual(manager.load_run(path)["cancel_status"], "sent")
        with self.assertRaises(RuntimeError):
            manager.dispatch(["cancel", "42"])
        self.assertEqual(len(calls), 2)

    def test_lost_cancel_keeps_live_state_and_reconciles_without_resend(self):
        path, sim, calls = self.live_job()
        sim["failure"] = subprocess.TimeoutExpired("scancel", 12)
        self.assertFalse(manager.dispatch(["cancel", "42"])["ok"])
        sim.update(state="RUNNING", failure=None)
        status = manager.dispatch(["status"])
        self.assertEqual(status["state"], "RUNNING")
        self.assertIn("回执不明", status["text"])
        self.assertFalse(status["can_cancel"])
        with self.assertRaises(RuntimeError):
            manager.dispatch(["cancel", "42"])
        sim.update(state="CANCELLED")
        self.assertEqual(manager.dispatch(["status"])["state"], "CANCELLED")
        self.assertEqual(len(calls), 1)

    def test_wrong_and_missing_accounts_cannot_authorize_control_or_completion(self):
        path, sim, calls = self.live_job()
        for account in ("default", ""):
            for state in ("RUNNING", "COMPLETED"):
                sim.update(account=account, state=state)
                status = manager.dispatch(["status"])
                self.assertEqual(status["state"], "UNKNOWN")
                self.assertFalse(status["can_cancel"])
                self.assertIn("账户", status["text"])
                with self.assertRaises(RuntimeError):
                    manager.dispatch(["cancel", "42"])
        self.assertEqual(manager.load_run(path)["state"], "PENDING")
        self.assertFalse(calls)

    def test_versioned_intent_cannot_lose_its_account_binding(self):
        path, _, calls = self.live_job()
        intent = path / "intent.json"
        row = manager.load_run(path)
        row["intent_version"] = 2
        intent.write_bytes(json.dumps(row).encode())
        self.assertTrue(manager.dispatch(["status"])["can_cancel"])
        del row["account"]
        for version in (2, 3, None, True):
            with self.subTest(version=version):
                data = json.dumps(dict(row, intent_version=version)).encode()
                intent.write_bytes(data)
                self.assertFalse(manager.dispatch(["status"]).get("can_cancel"))
                self.assertFalse(manager.dispatch(["cancel", "42"])["ok"])
                self.assertFalse(manager.dispatch(["submit"])["ok"])
                self.assertEqual(intent.read_bytes(), data)
        self.assertFalse(calls)

    def test_conflicting_approval_and_incomplete_staging_never_submit(self):
        with patch.object(manager, "release", return_value=(self.folder, STAMP)), \
             patch.object(manager, "identity", return_value=("test", 1)), \
             patch.object(manager, "allocation", return_value=("n9", "approved")), \
             patch.object(manager, "command") as command:
            with patch.dict(os.environ, TUBE_LARGE_ACCOUNT="other"), self.assertRaisesRegex(RuntimeError, "账户"):
                manager.submit(self.folder, [])
            with patch.object(manager, "save", side_effect=OSError()), self.assertRaises(OSError):
                manager.submit(self.folder, [])
            self.assertEqual(list(self.folder.glob("[0-9]*")), [])
            command.assert_not_called()

    def test_truncated_sbatch_exit_reconciles_without_binding_the_prefix(self):
        uid = self.folder.stat().st_uid
        for code in (-9, 1):
            with self.subTest(code=code), tempfile.TemporaryDirectory(dir=self.folder) as directory, \
                 patch.object(manager, "ROOT", Path(directory)), patch.object(manager, "site", return_value=self.site), \
                 patch.object(manager, "identity", return_value=("test", uid)), \
                 patch.object(manager, "release", return_value=(self.folder, STAMP)), \
                 patch.object(manager, "allocation", return_value=("n9", "approved")), \
                 patch.object(manager, "command") as command:
                command.side_effect = subprocess.CalledProcessError(code, "sbatch", output="4", stderr="lost")
                self.assertFalse(manager.dispatch(["submit"])["ok"])
                path = next((Path(directory) / "runs").iterdir())
                row = manager.load_run(path)
                self.assertEqual((row["state"], row["id"]), ("SUBMITTING", ""))
                self.assertEqual(row["receipt_fragment"], "4")
                when = datetime.fromtimestamp(row["time"]).isoformat(timespec="seconds")
                record = f"42|{row['label']}|test|{uid}|{path}|COMPLETED|test|0:0|{when}|0|"
                live = (f"JobId=42 JobName={row['label']} Partition=test WorkDir={path} "
                        f"UserId=test({uid}) Restarts=0 Command={self.folder / 'job.sh'} "
                        f"JobState=RUNNING SubmitTime={when} Account=")
                command.side_effect = ["", "", "42", live+"other", "42", live+"approved",
                                       "", record+"approved"]
                self.assertFalse(manager.dispatch(["submit"])["ok"])
                with self.assertRaises(RuntimeError):
                    manager.dispatch(["cancel", "42"])
                self.assertEqual(manager.load_run(path)["id"], "")
                active = manager.dispatch(["status"])
                self.assertEqual((active["id"], active["can_cancel"]), ("42", True))
                self.assertEqual(manager.dispatch(["status"])["state"], "COMPLETED")
                self.assertEqual([c.args[0] for c in command.call_args_list],
                                 ["sbatch", "squeue", "sacct"] + ["squeue", "scontrol"]*2 + ["squeue", "sacct"])

    def test_publication_marker_must_be_durable_before_sbatch(self):
        save = manager.save

        def fail_publication(path, row):
            if row.get("published"):
                raise OSError("publication failed")
            save(path, row)

        with patch.object(manager, "release", return_value=(self.folder, STAMP)), \
             patch.object(manager, "identity", return_value=("test", self.folder.stat().st_uid)), \
             patch.object(manager, "allocation", return_value=("n9", "approved")), \
             patch.object(manager, "site", return_value=self.site), \
             patch.object(manager, "save", side_effect=fail_publication), \
             patch.object(manager, "command") as command:
            with self.assertRaisesRegex(OSError, "publication failed"):
                manager.submit(self.folder, [])
            command.assert_not_called()
            path = next(self.folder.iterdir())
            self.assertFalse(path.name.startswith(".pending-"))
            self.assertEqual(manager.load_run(path)["state"], "SUBMITTING")

    def test_unacknowledged_run_cannot_be_hidden_as_unpublished_staging(self):
        uid = self.folder.stat().st_uid
        for response in (subprocess.TimeoutExpired("sbatch", 10), "malformed"):
            with self.subTest(response=response), tempfile.TemporaryDirectory(dir=self.folder) as directory, \
                 patch.object(manager, "ROOT", Path(directory)), patch.object(manager, "site", return_value=self.site), \
                 patch.object(manager, "identity", return_value=("test", uid)), \
                 patch.object(manager, "release", return_value=(self.folder, STAMP)), \
                 patch.object(manager, "allocation", return_value=("n9", "approved")), \
                 patch.object(manager, "command", side_effect=[response]) as command:
                if isinstance(response, subprocess.TimeoutExpired):
                    with self.assertRaises(subprocess.TimeoutExpired):
                        manager.dispatch(["submit"])
                else:
                    self.assertFalse(manager.dispatch(["submit"])["ok"])
                path = next((Path(directory) / "runs").iterdir())
                row = manager.load_run(path)
                self.assertEqual((row["state"], row["id"]), ("SUBMITTING", ""))
                path.rename(path.with_name(".pending-" + row["label"]))
                for action in (["status"], ["submit"], ["cancel", "42"]):
                    reply = manager.dispatch(action)
                    self.assertEqual(reply["state"], "UNKNOWN")
                    self.assertFalse(reply.get("can_submit") or reply.get("can_cancel"))
                self.assertEqual([c.args[0] for c in command.call_args_list], ["sbatch"])

    def test_only_unpublished_staging_is_ignored_alongside_a_live_job(self):
        path, _, calls = self.live_job()
        label = "ring_" + "b"*16
        pending = path.parent / (".pending-" + label)
        pending.mkdir()
        (path.parent / "notes").mkdir()
        (path.parent / "notes.txt").write_text("ok")
        row = dict(manager.load_run(path), intent_version=manager.INTENT_VERSION, id="", state="SUBMITTING",
                   label=label, run=str(path.parent / ("2_" + label)))
        del row["submitted"]
        self.assertTrue(manager.dispatch(["status"])["can_cancel"])
        manager.save(pending / "intent.json", row)
        self.assertTrue(manager.dispatch(["status"])["can_cancel"])
        manager.save(pending / "intent.json", dict(row, state="COMPLETED", id="43"))
        self.assertFalse(manager.dispatch(["status"]).get("can_cancel"))
        self.assertFalse(manager.dispatch(["submit"])["ok"])
        self.assertFalse(calls)

    def test_archived_intent_halts_control_and_preserves_other_history(self):
        path, _, calls = self.live_job()
        archive = path.parent / ("2_ring_" + "b"*16 + ".archive")
        archive.mkdir()
        manager.save(archive / "intent.json", dict(manager.load_run(path), state="COMPLETED"))
        for op in ("status", "logs", "fetch"):
            out = manager.dispatch([op])
            self.assertIn(archive.name, out["text"])
            self.assertEqual(out["id"], "42")
            self.assertFalse(out.get("can_cancel"))
            self.assertFalse(out.get("can_submit"))
        self.assertFalse(manager.dispatch(["cancel", "42"])["ok"])
        self.assertFalse(manager.dispatch(["submit"])["ok"])
        self.assertFalse(calls)

    def test_incomplete_history_preserves_verified_read_only_operations(self):
        path, sim, calls = self.live_job()
        damaged = path.parent / ("2_ring_" + "b"*16)
        damaged.mkdir()
        for data in (None, b"{", b"{}", b"[" * 2000 + b"]" * 2000):
            if data is not None:
                (damaged / "intent.json").write_bytes(data)
            for op in ("status", "logs", "fetch"):
                out = manager.dispatch([op])
                self.assertIn(damaged.name, out["text"])
                self.assertEqual(out["id"], "42")
                self.assertFalse(out.get("can_cancel"))
                self.assertFalse(out.get("can_submit"))
            self.assertFalse(manager.dispatch(["cancel", "42"])["ok"])
            self.assertFalse(manager.dispatch(["submit"])["ok"])
        self.assertFalse(calls)

    def test_offline_package_requires_full_manifest(self):
        # File-shape fixture only, never executed.
        names = ["job.sh", "model.py", "pair.py", "ring.py", "run_case.py", "manager.py"]
        names += ["tube_fdtd/"+n for n in ("__init__.py", "core.py", "cuda.py", "geometry.py",
                  "modes.py", "monitors.py", "pml.py", "probe.py", "wide_slab.py", "yee.cu")]
        source = self.folder / "release"
        (source / "tube_fdtd").mkdir(parents=True)
        data = b"# test\n"
        for name in names:
            (source / name).write_bytes(data)
        sums = source / "SHA256SUMS"
        sums.write_bytes(b"")
        with self.assertRaises(RuntimeError):
            package.build(source, sha(b""), self.folder)
        manifest = "".join(sha(data)+"  "+n+"\n" for n in names).encode()
        sums.write_bytes(manifest)
        path = package.build(source, sha(manifest), self.folder)
        with tarfile.open(path) as tf:
            self.assertEqual(set(tf.getnames()), set(names) | {"SHA256SUMS"})
        self.assertEqual(package.build(source, sha(manifest), self.folder), path)
        path.write_bytes(b"unrelated")
        with self.assertRaises(tarfile.ReadError):
            package.build(source, sha(manifest), self.folder)
        self.assertEqual(path.read_bytes(), b"unrelated")
        (source / "pair.py").write_bytes(b"# changed")
        with self.assertRaises(RuntimeError):
            package.build(source, sha(manifest), self.folder)


if __name__ == "__main__":
    unittest.main()
