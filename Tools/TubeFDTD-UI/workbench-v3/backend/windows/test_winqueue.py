"""Run offline after prepare.py --stage. No SSH connection or persistent service."""
import asyncio
from contextlib import ExitStack
import hashlib
import importlib.util
import json
import math
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock
import uuid
import zipfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import package
sys.path.insert(0, str(HERE.parent))
import release_files
sys.path.pop(0)


def write_fixture(destination, run, reply):
    """Produce the paired local and v1 layouts consumed by the Rust results tests."""
    root = Path(destination)
    if not root.is_absolute():
        raise ValueError("TUBE_WINDOWS_FIXTURE requires an absolute, new directory")
    root.mkdir(mode=0o700)
    task = reply["task"]
    verified = root/"backend-v1"/str(uuid.UUID(task["backend_id"]))/str(uuid.UUID(task["task_id"]))/"verified"
    cpu = root/"cpu"
    for folder in (cpu, verified):
        (folder/"bundle").mkdir(parents=True)
    shutil.copyfile(run/"result.local.json", cpu/"result.json")
    for name in reply["files"]:
        shutil.copyfile(run/name, verified/name)
        if name == "bundle/input.json" or name.endswith(".bin"):
            shutil.copyfile(run/name, cpu/name)
    (verified/"verification.json").write_bytes(json.dumps(reply).encode())
    manifest = (verified/"result.json").relative_to(root).as_posix()
    (root/"fetch.json").write_bytes(json.dumps(dict(reply, manifest=manifest)).encode())


class PackageTests(unittest.TestCase):
    def test_reproducible_archive(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            path = package.build(root)
            self.assertEqual(path.read_bytes(), package.build(root/"again").read_bytes())
            with zipfile.ZipFile(path) as archive:
                manifest = json.loads(archive.read(path.stem+"/manifest.json"))
                self.assertEqual(manifest["release"], path.stem)
                self.assertEqual(manifest["protocol"], 1)
                names = set(manifest["files"])
                self.assertEqual({k for k in names if not k.startswith("local/")},
                                 set(release_files.COMMON + package.WINDOWS))
                self.assertEqual(len(names), len(release_files.COMMON + package.WINDOWS) + 16)
                for name, digest in manifest["files"].items():
                    raw = archive.read(path.stem+"/"+name)
                    self.assertEqual(hashlib.sha256(raw).hexdigest(), digest)
                    if name in release_files.COMMON:
                        self.assertEqual(raw, (release_files.BACKEND/name).read_bytes().replace(b"\r\n", b"\n"))

    def test_execution_package_must_match_repository(self):
        with tempfile.TemporaryDirectory() as temp:
            stage = Path(temp).resolve()/"stage"
            shutil.copytree(package.STAGE, stage)
            index = stage/"SHA256SUMS"
            lines = index.read_bytes().splitlines(keepends=True)
            for bad in (lines[:-1], lines + [lines[0]], lines + [b"0"*64 + b"  local/other.py\n"]):
                index.write_bytes(b"".join(bad))
                with self.assertRaises(ValueError):
                    release_files.execution_files(stage)
            index.write_bytes(b"".join(lines))
            (stage/"local/worker.py").write_bytes(b"changed")
            with self.assertRaises(ValueError):
                release_files.execution_files(stage)
            # Even a self-consistent modified stage must still match adapter.json.
            index.write_bytes(b"".join(hashlib.sha256(b"changed").hexdigest().encode() + line[64:]
                                       if b"  local/worker.py" in line else line for line in lines))
            with self.assertRaises(ValueError):
                release_files.execution_files(stage)


@unittest.skipUnless(os.name == "nt", "Windows private store required")
class WinQueueTest(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        temp = stack.enter_context(tempfile.TemporaryDirectory())
        stack.enter_context(mock.patch.dict(os.environ))
        stack.enter_context(mock.patch.dict(sys.modules))
        stack.enter_context(mock.patch.object(sys, "path", sys.path.copy()))
        os.environ.pop("TUBEFDTD_HOME_PYTHON", None)
        home = Path(temp).resolve()
        archive = package.build(home)
        self.release = home/"releases"/archive.stem
        with zipfile.ZipFile(archive) as z:
            z.extractall(self.release.parent)
        root = home/"TubeFDTD_Workbench_03"
        for sub in ("tasks", "uploads", "audit", "clients", "staging"):
            (root/sub).mkdir(parents=True)
        sys.path.insert(0, str(self.release))
        import storage
        self.assertEqual(root, storage.ROOT)
        storage.save(root/"instance.json", dict(v=1, owner=storage.OWNER, uid=storage.UID,
                                               backend_id=str(uuid.uuid4())))

    def cli(self, op, **fields):
        import service
        r = service.handle(dict(v=1, op=op, **fields), cli=True)
        self.assertTrue(r["ok"], r)
        return r

    @unittest.skipUnless(importlib.util.find_spec("asyncssh"), "Optional AsyncSSH service dependency")
    def test_endpoint_offline(self):
        import endpoint
        import initialize
        self.assertEqual(initialize.RELEASE, self.release)

        async def decode_frame(data):
            stream = asyncio.StreamReader()
            stream.feed_data(data)
            stream.feed_eof()
            return await endpoint.read_request(stream)

        self.assertEqual(asyncio.run(decode_frame(b"{}\n")), b"{}\n")
        for data in (b"{}", b"{}\n{}\n", b" " * 65536 + b"\n"):
            with self.assertRaises(ValueError):
                asyncio.run(decode_frame(data))
        stage = endpoint.ROOT/"uploads"/str(uuid.uuid4())
        stage.mkdir()
        name = stage.relative_to(endpoint.HOME).as_posix()
        endpoint.grant({"stage": name})
        self.assertEqual(endpoint.resolve((name+"/input.json").encode())[1:],
                         (stage/"input.json", True, 1 << 20))
        for other in ("../input.json", "run.py", "bundle/result.json"):
            with self.assertRaises(endpoint.ssh.SFTPPermissionDenied):
                endpoint.resolve((name+"/"+other).encode())
        with mock.patch.object(endpoint.time, "monotonic", return_value=time.monotonic() + 601):
            with self.assertRaises(endpoint.ssh.SFTPPermissionDenied):
                endpoint.resolve((name+"/input.json").encode())

    def submission(self):
        import bundle
        import storage
        source = storage.ROOT/"source"
        source.mkdir()
        eps = struct.pack("<f", 1.0)*3*16**3
        freq = 1.93e14
        physics = dict(schema="tube-physics/2.0", steps=64, optimized=False,
            grid=dict(shape=[16]*3, origin_nm=[0]*3, pitch_nm=[50]*3, courant=.9,
                      x_order=2, x_closure="legacy"),
            boundary=dict(cpml_cells=[3]*3, order=3, target=1e-6, alpha_hz=0),
            source=dict(kind="soft_point", component="Ez", ijk=[7]*3, amplitude_v_m=1.,
                        center_step=10, sigma_steps=3, frequency_hz=freq),
            monitors=[dict(kind="spectrum", id="sample", axis=0, frequencies_hz=[freq],
                           region=[[9,10,1],[5,10,1],[5,10,1]])])
        adapter = self.release/"local/adapter.json"
        a = storage.load(adapter)
        item = dict(schema="tube-input/2.0", physics=physics, assets_sha256={},
                    scene_sha256="0"*64, kernel_commit=a["kernel_commit"],
                    worker_sha256=a["files"]["worker.py"], adapter_manifest_sha256=storage.sha(adapter.read_bytes()),
                    eps=dict(file="eps.bin", dtype="<f4", order="C", shape=[3,16,16,16],
                             sha256=storage.sha(eps)))
        raw = storage.encode(item)
        target = dict(engine="remote.cpu", precision="fp32")
        monitor = physics["monitors"][0]
        def validate(steps=100000, count=64, **overrides):
            monitors = [dict(dict(monitor, id=f"m{i}"), **overrides) for i in range(count)]
            spec = dict(physics, steps=steps, monitors=monitors)
            return bundle.validate(storage.encode(dict(item, physics=spec)), eps, target)

        self.assertEqual(validate(), 100000)
        for invalid in (dict(steps=100001), dict(count=65), dict(count=0),
                        dict(count=1, id="COM0"), dict(count=1, id="lPt0"),
                        dict(count=1, id="cOm1"), dict(count=1, frequencies_hz=[True])):
            with self.assertRaises(storage.Refused):
                validate(**invalid)
        storage.save(source/"input.json", raw)
        storage.save(source/"eps.bin", eps)
        return dict(v=1, op="submit-local", source=str(source), input_sha256=storage.sha(raw),
                    eps_sha256=storage.sha(eps), engine="remote.cpu", precision="fp32",
                    request_id=str(uuid.uuid4()))

    def test_routed_manifest_keeps_worker_utf8_and_final_digest(self):
        import storage
        import winqueue

        run = storage.ROOT/"sample"
        run.mkdir()
        (run/"worker.local.jsonl").write_bytes(b"")
        target = dict(engine="local.cpu", precision="fp32", device_index=0)
        device = dict(id="cpu", index=0)
        x = dict(engine="remote.cpu", job_id="win-"+"1"*32, device=device,
                 input_sha256="a"*64, eps_sha256="b"*64)
        manifest = dict(x, engine=target["engine"], precision="fp32", id="request",
                        job_id=None, node=None, allocation=None, run_id=run.name,
                        monitor=[dict(flux_unit="W·s²") for _ in range(64)])
        raw = storage.encode(manifest)
        (run/"result.json").write_bytes(raw)
        event = dict(body=dict(manifest_sha256=storage.sha(raw)))
        line, digest = winqueue._output(run, x, dict(id="request"), event, target)
        packed = (run/"result.json").read_bytes()
        self.assertEqual(packed.count("W·s²".encode()), 64)
        self.assertEqual(storage.decode(packed)["monitor"], manifest["monitor"])
        self.assertEqual(storage.sha(packed), digest)
        self.assertEqual(storage.decode(line)["body"]["manifest_sha256"], digest)
        self.assertEqual((run/"result.local.json").read_bytes(), raw)

    def test_reserved_flux_key_is_rejected_before_staging(self):
        import bundle
        import service
        import storage

        request = self.submission()
        source = Path(request["source"])
        item = storage.load(source/"input.json")
        eps = (source/"eps.bin").read_bytes()
        monitor = item["physics"]["monitors"][0]
        with mock.patch.object(service.scheduler, "prepare", side_effect=AssertionError()) as prepare, \
                mock.patch.object(service.scheduler, "submit", side_effect=AssertionError()) as submit:
            for name in ("sample", "Fixture_only", "fixture_ok", "fixture_only"):
                monitor["id"] = name
                raw = storage.encode(item)
                (source/"input.json").write_bytes(raw)
                for engine, precision in (("remote.cpu", "fp32"), ("remote.cpu", "fp64"), ("remote.gpu", "fp32")):
                    target = dict(engine=engine, precision=precision)
                    if name != "fixture_only":
                        self.assertEqual(bundle.validate(raw, eps, target), 64)
                        continue
                    with self.assertRaisesRegex(storage.Refused, "UNSUPPORTED"):
                        bundle.validate(raw, eps, target)
                    q = dict(request, request_id=str(uuid.uuid4()), input_sha256=storage.sha(raw), **target)
                    self.assertEqual(service.handle(q, cli=True).get("error"), "UNSUPPORTED")
            prepare.assert_not_called()
            submit.assert_not_called()
        self.assertEqual(list((storage.ROOT/"tasks").iterdir()), [])
        self.assertEqual(list((storage.ROOT/"staging").iterdir()), [])
        with self.assertRaisesRegex(storage.Refused, "UNSUPPORTED"):
            storage.decode(storage.encode({"flux_w_s2": {"fixture_only": [0.0]}}))

    def pending(self, submission):
        """Hold the launcher so the test can control supervisor timing."""
        import service
        import winqueue
        with mock.patch.object(winqueue.subprocess, "Popen", return_value=mock.Mock(pid=123)), \
                mock.patch.object(winqueue.threading, "Thread"):
            response = service.handle(dict(submission, request_id=str(uuid.uuid4())), cli=True)
        self.assertTrue(response["ok"], response)
        task = response["task"]
        self.assertEqual(task["slurm"], "PENDING")
        return winqueue.ROOT/"tasks"/task["task_id"], task["job_id"]

    def test_cli_eps_shape_and_monitor_frequencies_before_staging(self):
        import bundle
        import service
        import storage
        import tubectl

        source = Path(self.submission()["source"])
        item = storage.load(source/"input.json")
        p = item["physics"]
        p["grid"]["shape"] = [16, 16, 1]
        p["boundary"]["cpml_cells"] = [0, 0, 0]
        p["source"]["ijk"] = [2, 1, 0]
        p["monitors"][0]["region"] = [[4, 5, 1], [1, 2, 1], [0, 1, 1]]
        eps = struct.pack("<f", 1.) * (3*16*16)
        (source/"eps.bin").write_bytes(eps)
        dims = [3, 16, 16, 1]
        digest = storage.sha(eps)
        nyquist = bundle._nyquist(p["grid"])

        def submit(shape, frequencies, checksum=digest):
            item["eps"].update(shape=shape, sha256=checksum)
            p["monitors"][0]["frequencies_hz"] = frequencies
            (source/"input.json").write_bytes(storage.encode(item))
            return tubectl.run(dict(op="submit", bundle=source, engine="remote.cpu",
                                    precision="fp32", request_id=str(uuid.uuid4())))

        scheduler = service.scheduler
        with mock.patch.object(scheduler, "prepare", wraps=scheduler.prepare) as prepare, \
                mock.patch.object(scheduler, "submit", side_effect=scheduler.Stop("BLOCKED_FOR_TEST")) as launch:
            for bad in ([3., 16., 16., 1.], [3., 16, 16, 1], [3, 16, 16, True],
                        [3, 16, 16, 2], [3, 16, 16], None):
                with self.subTest(shape=bad):
                    self.assertEqual(submit(bad, [1.93e14]).get("error"), "BAD_GRID")
            for bad in ([True], [False], [], [1.93e14, False], [nyquist], [math.nextafter(nyquist, math.inf)]):
                with self.subTest(frequencies=bad):
                    self.assertEqual(submit(dims, bad).get("error"), "BAD_GRID")
            self.assertEqual(submit(dims, [1.93e14], "0"*64).get("error"), "HASH")
            prepare.assert_not_called()
            launch.assert_not_called()
            self.assertEqual(list((storage.ROOT/"tasks").iterdir()), [])
            self.assertEqual(list((storage.ROOT/"staging").iterdir()), [])

            response = submit(dims, [1.93e14, math.nextafter(nyquist, 0.)])
            self.assertTrue(response["ok"], response)
            self.assertEqual(response["task"]["evidence"], "BLOCKED_FOR_TEST")
            prepare.assert_called_once()
            launch.assert_called_once()

    def test_manifest_budget_precedes_task_creation_and_counts_all_monitors(self):
        import service
        import storage
        import tubectl

        source = Path(self.submission()["source"])
        item = storage.load(source/"input.json")
        p = item["physics"]
        monitor = dict(p["monitors"][0], region=[[7, 8, 1]]*3)
        frequencies = [10**14 + i*10**9 for i in range(60000)]

        def submit(*groups, width=3):
            p["monitors"] = [dict(monitor, id="m"+str(i).zfill(width-1), frequencies_hz=fs)
                             for i, fs in enumerate(groups)]
            raw = storage.encode(item)
            self.assertLess(len(raw), 1 << 20)
            (source/"input.json").write_bytes(raw)
            return tubectl.run(dict(op="submit", bundle=source, engine="remote.cpu",
                                    precision="fp64", request_id=str(uuid.uuid4())))

        scheduler = service.scheduler
        with mock.patch.object(scheduler, "prepare", wraps=scheduler.prepare) as prepare, \
                mock.patch.object(scheduler, "submit", side_effect=scheduler.Stop("BLOCKED_FOR_TEST")) as launch:
            for groups in [(frequencies,), (frequencies[:52406],), (frequencies[:52381],), (frequencies[:52380],),
                           (frequencies[:30000], frequencies[30000:]),
                           ([float(f) for f in frequencies[:50000]],)]:
                self.assertEqual(submit(*groups).get("error"), "BUDGET")
            for count, width in [(775, 64), (780, 64), (790, 3)]:
                self.assertEqual(submit(*([frequencies[:count]]*64), width=width).get("error"), "BUDGET")
            prepare.assert_not_called()
            launch.assert_not_called()
            self.assertEqual(list((storage.ROOT/"tasks").iterdir()), [])
            self.assertEqual(list((storage.ROOT/"staging").iterdir()), [])
            # Digit width matters. The same number of shorter frequencies fits.
            for fs in (frequencies[:5], frequencies[:50000], frequencies[:52000], list(range(1, 60001))):
                self.assertTrue(submit(fs)["ok"])
            for count, width in [(396, 3), (396, 64), (775, 3)]:
                self.assertTrue(submit(*([frequencies[:count]]*64), width=width)["ok"])
            self.assertEqual(prepare.call_count, 7)
            self.assertEqual(launch.call_count, 7)

    def test_cli_gpu_launch_limits_apply_before_staging(self):
        import bundle
        import service
        import storage
        import tubectl

        source = Path(self.submission()["source"])
        item = storage.load(source/"input.json")
        physics = item["physics"]
        physics["boundary"]["cpml_cells"] = [0]*3
        physics["source"]["ijk"] = [0]*3
        physics["monitors"][0]["region"] = [[0, 1, 1] for _ in range(3)]
        for axis, limit in enumerate((2*65535, 4*65535)):
            for count in (limit, limit+1):
                with self.subTest(axis=axis, count=count):
                    shape = [1, 1, 1]
                    shape[axis] = count
                    physics["grid"]["shape"] = shape
                    eps = struct.pack("<f", 1.) * (3*count)
                    item["eps"].update(shape=[3, *shape], sha256=storage.sha(eps))
                    raw = storage.encode(item)
                    self.assertEqual(bundle.validate(raw, eps, dict(engine="remote.cpu", precision="fp32")), 64)
                    if count == limit:
                        self.assertEqual(bundle.validate(raw, eps, dict(engine="remote.gpu", precision="fp32")), 64)
                        continue
                    (source/"input.json").write_bytes(raw)
                    (source/"eps.bin").write_bytes(eps)
                    with mock.patch.object(service.scheduler, "prepare", side_effect=AssertionError()) as prepare, \
                            mock.patch.object(service.scheduler, "submit") as submit:
                        reply = tubectl.run(dict(op="submit", bundle=source, engine="remote.gpu",
                                                 precision="fp32", request_id=str(uuid.uuid4())))
                        prepare.assert_not_called()
                        submit.assert_not_called()
                    self.assertEqual(reply.get("error"), "BUDGET")
                    self.assertEqual(list((storage.ROOT/"tasks").iterdir()), [])
                    self.assertEqual(list((storage.ROOT/"staging").iterdir()), [])

    def test_cli_directory_numbers_checked_before_scheduling(self):
        import service
        import storage
        import tubectl

        source = Path(self.submission()["source"])
        path = source/"input.json"
        original = path.read_bytes()

        def submit(section, key, value, precision="fp32"):
            item = storage.decode(original)
            item["physics"][section][key] = value
            path.write_bytes(storage.encode(item))
            # Let the actual CLI calculate the hashes from the modified file.
            return tubectl.run(dict(op="submit", bundle=source, engine="remote.cpu",
                                    precision=precision, request_id=str(uuid.uuid4())))

        scheduler = service.scheduler
        with mock.patch.object(scheduler, "prepare", wraps=scheduler.prepare) as prepare, \
                mock.patch.object(scheduler, "submit", side_effect=scheduler.Stop("BLOCKED_FOR_TEST")) as launch:
            for section, key, bad in (
                ("source", "amplitude_v_m", [True, "no", 0, 10**400, 1e-40, 1e39]),
                ("source", "center_step", [False, -1, 65]),
                ("source", "sigma_steps", [True, "3", 10**400]),
                ("source", "frequency_hz", [True, None, 1e30]),
                ("grid", "origin_nm", [[None]*3, [True]*3, [1e30, 0, 0]]),
                ("grid", "pitch_nm", [[True]*3, [1e-320]*3, [1e308]*3]),
                ("grid", "x_order", [2.0]),
                ("boundary", "alpha_hz", [True, 1e308]),
                ("boundary", "order", [2**63]),
            ):
                for value in bad:
                    with self.subTest(section=section, key=key, value=value):
                        response = submit(section, key, value)
                        self.assertFalse(response["ok"])
                        self.assertEqual(response["error"], "UNSUPPORTED" if key == "x_order" else "BAD_GRID")
            prepare.assert_not_called()
            launch.assert_not_called()
            self.assertEqual(list((storage.ROOT/"tasks").iterdir()), [])
            self.assertEqual(list((storage.ROOT/"staging").iterdir()), [])

            for section, key, value, precision in (
                ("source", "amplitude_v_m", -1, "fp32"),
                ("source", "amplitude_v_m", 2**-126, "fp32"),
                ("source", "amplitude_v_m", 1e-40, "fp64"),
                ("source", "center_step", 10.5, "fp32"),
                ("grid", "origin_nm", [-12.5, 0, 9], "fp32"),
            ):
                with self.subTest(section=section, key=key, value=value):
                    response = submit(section, key, value, precision)
                    self.assertTrue(response["ok"], response)
                    self.assertEqual(response["task"]["evidence"], "BLOCKED_FOR_TEST")
                    launch.assert_called_once()
                    launch.reset_mock()

    def capabilities(self):
        import storage
        import winqueue
        # A listed device alone does not prove that GPU execution is available.
        events = [
            dict(engine="local.cpu", available=True, precision=["fp64"], devices=[]),
            dict(engine="local.gpu", available=False, precision=["fp32"],
                 devices=[dict(index=0, free_bytes=4 << 30)]),
        ]
        data = b"".join(storage.encode(dict(type="capabilities", body=x)) for x in events)
        with mock.patch.object(winqueue.subprocess, "run", return_value=mock.Mock(stdout=data)):
            return self.cli("doctor")["capabilities"]

    def test_cancel_retries_only_before_publication_and_after_refresh(self):
        import service
        import storage
        import winqueue

        def cancel(t):
            guards = {k: t[k] for k in service.GUARDS + ("task_id",)}
            return service.handle(dict(v=1, op="cancel", **guards), cli=True)

        req = self.submission()
        for published in (False, True):
            with self.subTest(published=published):
                run, job = self.pending(req)
                request = run/"cancel.request"

                def fail(path, data):
                    self.assertEqual(path, request)
                    if published:
                        storage.save(path, data)
                    raise PermissionError("simulated write failure")

                before = self.cli("status", task_id=run.name)["task"]
                with mock.patch.object(winqueue, "save", side_effect=fail) as write:
                    answer = cancel(before)
                write.assert_called_once()
                self.assertEqual(answer["error"], "UNKNOWN" if published else "CANCEL_NOT_SENT")
                self.assertEqual(request.exists(), published)
                after = self.cli("status", task_id=run.name)["task"]
                self.assertGreater(after["revision"], before["revision"])
                self.assertEqual(after["slurm"], "PENDING")
                self.assertEqual(after["control"], "cancel_pending" if published else "none")
                with mock.patch.object(winqueue, "save", wraps=storage.save) as retry:
                    self.assertEqual(cancel(before)["error"], "STALE")
                    if published:
                        self.assertEqual(cancel(after)["error"], "STALE")
                        retry.assert_not_called()
                    else:
                        latest = cancel(after)["task"]
                        self.assertEqual(latest["control"], "cancel_requested")
                        self.assertEqual(cancel(latest)["error"], "STALE")
                        retry.assert_called_once()
                self.assertEqual(storage.load(request)["job_id"], job)

    def test_cancel_faults_before_delivery_allow_only_a_fresh_retry(self):
        import service
        import storage
        import winqueue

        def cancel(task):
            guards = {k: task[k] for k in service.GUARDS + ("task_id",)}
            return service.handle(dict(v=1, op="cancel", **guards), cli=True)

        req = self.submission()
        for fault in ("event_sync", "cursor", "output_check"):
            with self.subTest(fault=fault):
                run, job = self.pending(req)
                before = self.cli("status", task_id=run.name)["task"]
                save, stat = storage.save, Path.stat
                failed = []

                def write(path, data, *args, **kwargs):
                    if not failed and fault == "cursor" and path == run/"cursor":
                        failed.append(path)
                        raise PermissionError("cursor unavailable")
                    save(path, data, *args, **kwargs)
                    if not failed and fault == "event_sync" and path.parent == run/"events":
                        failed.append(path)
                        raise OSError("after event publication")

                def check(path, *args, **kwargs):
                    if not failed and fault == "output_check" and path == run/"result.json":
                        failed.append(path)
                        raise PermissionError("output unavailable")
                    return stat(path, *args, **kwargs)

                with mock.patch.object(storage, "save", write), mock.patch.object(Path, "stat", check), \
                        mock.patch.object(winqueue, "save", wraps=save) as publish:
                    reply = cancel(before)
                    publish.assert_not_called()
                self.assertEqual(len(failed), 1)
                self.assertEqual(reply.get("error"), "CANCEL_NOT_SENT")
                self.assertFalse((run/"cancel.request").exists())
                after = self.cli("status", task_id=run.name)["task"]
                self.assertEqual(after["control"], "none")
                self.assertGreater(after["revision"], before["revision"])
                self.assertEqual(cancel(before)["error"], "STALE")
                self.assertEqual(cancel(after)["task"]["control"], "cancel_requested")
                self.assertEqual(storage.load(run/"cancel.request")["job_id"], job)

    def test_retry_staging_rename_without_replacing_or_resubmitting(self):
        import service
        import storage
        original = Path.rename
        attempts = []

        def busy_once(src, dst):
            if src.parent == storage.ROOT/"staging":
                attempts.append((src, dst))
                if len(attempts) == 1:
                    raise PermissionError("temporary sharing violation")
            return original(src, dst)

        with mock.patch.object(Path, "rename", busy_once), \
                mock.patch.object(service.scheduler, "submit", wraps=service.scheduler.submit) as submit:
            run, _ = self.pending(self.submission())
        submit.assert_called_once()
        self.assertGreaterEqual(len(attempts), 2)
        self.assertEqual(set(attempts), {(attempts[0][0], run)})
        other = storage.ROOT/"staging"/str(uuid.uuid4())
        other.mkdir()
        original_intent = (run/"intent.json").read_bytes()
        with self.assertRaisesRegex(storage.Refused, "CONFLICT"):
            storage.publish_task(other, run)
        self.assertTrue(other.is_dir())
        self.assertEqual((run/"intent.json").read_bytes(), original_intent)

    def test_damaged_record_holds_queue_without_failing_waiter(self):
        import service
        import storage
        import winqueue as queue
        submission = self.submission()
        old, _ = self.pending(submission)
        run, job = self.pending(submission)
        (old/queue.STATE).write_bytes(b"{")

        def check_pending_and_cancel(_):
            with queue._lock(queue.ROOT/"windows.slot", wait=False) as free:
                self.assertTrue(free)  # a paused waiter must not monopolize the slot
            current = self.cli("status", task_id=run.name)["task"]
            self.assertEqual(current["slurm"], "PENDING")
            self.assertFalse((run/"exit.json").exists())
            self.cli("cancel", **{k: current[k] for k in service.GUARDS + ("task_id",)})

        with queue._lock(old/"queue.live"), queue._lock(run/"queue.live"), \
                mock.patch.object(queue, "time", wraps=time) as clock, \
                mock.patch.object(queue, "_invoke") as invoke:
            clock.sleep.side_effect = check_pending_and_cancel
            caps = self.capabilities()
            self.assertFalse(caps["available"])
            self.assertEqual((caps["damaged"], caps["blocked"], caps["remaining"]), ([old.name], [old.name], 0))
            self.assertEqual(caps["reason"], "QUEUE_REVIEW " + old.name)
            queue._execute(run, job)
            clock.sleep.assert_called_once()
            invoke.assert_not_called()
        self.assertEqual(self.cli("status", task_id=run.name)["task"]["slurm"], "CANCELLED")
        self.assertEqual(storage.load(run/"exit.json")["error"], "CANCELLED")
        self.assertEqual(self.capabilities()["blocked"], [old.name])  # no independent exit

    def test_missing_exit_cannot_free_a_running_slot(self):
        import storage
        import winqueue as queue
        submission = self.submission()
        _, waiter = self.pending(submission)
        old, _ = self.pending(submission)
        s = storage.load(old/queue.STATE)
        s.update(slurm="RUNNING", start_time=queue._now(), node=queue.NODE)
        storage.save(old/queue.STATE, s, replace=True)
        with queue._lock(old/"queue.live"):
            self.assertEqual(self.capabilities()["active"], 1)
            self.assertFalse(queue._next(waiter))  # even if clock ordering puts the waiter first
        s["submitted_ns"] -= 60_000_000_000
        storage.save(old/queue.STATE, s, replace=True)
        self.assertEqual(self.capabilities()["blocked"], [old.name])
        self.assertFalse(queue._next(waiter))
        self.assertEqual(self.cli("status", task_id=old.name)["task"]["evidence"], "QUEUE_REVIEW")
        self.assertEqual(storage.load(old/queue.STATE), s)

    def test_terminal_flag_alone_cannot_release_slot(self):
        import storage
        import winqueue as queue
        submission = self.submission()
        old, _ = self.pending(submission)
        waiter, job = self.pending(submission)
        state = storage.load(old/queue.STATE)
        for kind in ("COMPLETED", "FAILED", "CANCELLED"):
            stale = dict(state, terminal=True, live=False, start_time=queue._now(),
                         node=queue.NODE, slurm=kind, exit="0:0" if kind == "COMPLETED" else "1:0")
            storage.save(old/queue.STATE, stale, replace=True)
            self.assertFalse(queue._next(job))
            self.assertEqual(self.capabilities()["blocked"], [old.name])
            self.assertEqual(storage.load(waiter/queue.STATE)["slurm"], "PENDING")
            self.assertEqual(storage.load(old/queue.STATE), stale)
        # A confirmed failure to launch a supervisor never creates exit.json.
        never_started = dict(state, terminal=True, live=False, exit="1:0", slurm="FAILED")
        never_started.pop("launcher_pid")
        storage.save(old/queue.STATE, never_started, replace=True)
        self.assertTrue(queue._next(job))
        never_started.update(launcher_pid=123, error="SUPERVISOR_LOST")
        storage.save(old/queue.STATE, never_started, replace=True)
        self.assertTrue(queue._next(job))

    def test_log_failures_after_launch_never_publish_success(self):
        import service
        import storage
        import winqueue as queue
        submission = self.submission()
        original = Path.open

        class Fault:
            def __init__(self, stream):
                self.stream = stream

            def __enter__(self):
                return self

            def __exit__(self, *args):
                self.stream.close()
                if mode == "close":
                    hits.append(mode)
                    raise OSError("log close failed")

            def fileno(self):
                return self.stream.fileno()

            def write(self, line):
                if mode == "first" or json.loads(line)["body"].get("state") == "exported":
                    if mode != "close":
                        hits.append(mode)
                    if mode in ("first", "error"):
                        raise OSError("log write failed")
                    if mode == "short":
                        return self.stream.write(line[:-1])
                    if mode == "corrupt":
                        return self.stream.write(b"!" + line[1:])
                return self.stream.write(line)

        def opened(path, *args, **kwargs):
            stream = original(path, *args, **kwargs)
            if path == run/name and args and args[0] == "xb":
                return Fault(stream)
            return stream

        def save(path, data, **kwargs):
            if mode == "short" and path.name == queue.STATE and data["terminal"]:
                raise PermissionError("interrupted failure receipt")
            storage.save(path, data, **kwargs)

        for name, mode, error in (("worker.jsonl", "error", "OSError"),
                                  ("worker.jsonl", "short", "SHORT_WRITE"),
                                  ("worker.jsonl", "close", "OSError"),
                                  ("worker.jsonl", "corrupt", "HASH"),
                                  ("worker.local.jsonl", "first", "OSError"),
                                  ("stderr.log", "close", "OSError")):
            with self.subTest(name=name, mode=mode):
                run, job = self.pending(submission)
                self.assertTrue(queue._next(job))
                hits = []
                with queue._lock(run/"queue.live"), mock.patch.object(Path, "open", opened), \
                        mock.patch.object(queue, "save", save):
                    if mode == "short":
                        with self.assertRaisesRegex(PermissionError, "interrupted failure receipt"):
                            queue._execute(run, job)
                    else:
                        queue._execute(run, job)
                self.assertEqual(hits, [mode])
                receipt = storage.load(run/"exit.json")
                self.assertEqual((receipt["state"], receipt["code"], receipt["error"]), ("failed", 1, error))
                self.assertNotIn("result_sha256", receipt)
                self.assertEqual(receipt["preflight_exit"], 0)
                self.assertIs(type(receipt["launch_exit"]), int)
                if mode != "first":
                    self.assertEqual(receipt["launch_exit"], 0)
                status = self.cli("status", task_id=run.name)["task"]
                self.assertEqual((status["slurm"], status["evidence"]), ("FAILED", "confirmed"))
                self.assertNotEqual(status["integrity"], "verified")
                self.assertEqual(storage.load(run/queue.STATE)["slurm"], "FAILED")
                self.assertFalse(service.handle(dict(v=1, op="fetch", task_id=run.name), cli=True)["ok"])
                self.assertEqual(self.capabilities()["blocked"], [])
        _, waiter = self.pending(submission)
        self.assertTrue(queue._next(waiter))

    def test_unconfirmed_child_exit_blocks_dispatch(self):
        import storage
        import winqueue as queue
        submission = self.submission()
        run, job = self.pending(submission)
        _, waiter = self.pending(submission)
        original = queue.subprocess.Popen
        uncertain = mock.MagicMock(returncode=None)
        uncertain.stdin.write.side_effect = OSError("lost connection to worker")

        def start(*args, **kwargs):
            if (run/"launch.local.json").exists():
                return uncertain
            return original(*args, **kwargs)

        with queue._lock(run/"queue.live"), mock.patch.object(queue.subprocess, "Popen", start):
            queue._execute(run, job)
        uncertain.stdin.write.assert_called_once()
        self.assertFalse((run/"exit.json").exists())
        self.assertFalse(storage.load(run/queue.STATE)["terminal"])
        self.assertEqual(self.cli("status", task_id=run.name)["task"]["evidence"], "QUEUE_REVIEW")
        self.assertEqual(self.capabilities()["blocked"], [run.name])
        self.assertFalse(queue._next(waiter))

    def test_interrupted_finish_validates_receipt_and_isolates_bad_history(self):
        import storage
        import winqueue as queue
        submission = self.submission()
        run, job = self.pending(submission)

        def interrupt(path, data, **kwargs):
            if path.name == queue.STATE and data["terminal"]:
                raise PermissionError("simulated interruption after exit.json")
            storage.save(path, data, **kwargs)

        with queue._lock(run/"queue.live"), mock.patch.object(queue, "save", side_effect=interrupt):
            with self.assertRaises(PermissionError):
                queue._execute(run, job)
            self.assertEqual(storage.load(run/"exit.json")["state"], "exported")
            self.assertEqual(self.cli("status", task_id=run.name)["task"]["slurm"], "RUNNING")
        receipt = storage.load(run/"exit.json")
        for name, bad in (
            ("exit.json", b"{"),
            ("exit.json", storage.encode(dict(receipt, job_id="win-"+"a"*32))),
            ("exit.json", storage.encode(dict(receipt, start_time="wrong"))),
            ("worker.jsonl", b"\x00\n"),
            ("worker.local.jsonl", b"changed"),
            ("result.json", b"{}"),
            ("e.bin", b"truncated"),
        ):
            with self.subTest(name=name):
                original = (run/name).read_bytes()
                (run/name).write_bytes(bad)
                try:
                    status = self.cli("status", task_id=run.name)["task"]
                    self.assertEqual((status["slurm"], status["evidence"]), ("UNKNOWN", "QUEUE_REVIEW"))
                    self.assertFalse(status["terminal"])
                    self.assertEqual(storage.load(run/queue.STATE)["slurm"], "RUNNING")
                    self.assertEqual(self.capabilities()["blocked"], [run.name])
                finally:
                    (run/name).write_bytes(original)
        status = self.cli("status", task_id=run.name)["task"]
        self.assertEqual((status["slurm"], status["integrity"]), ("COMPLETED", "verified"))
        self.assertEqual(storage.load(run/queue.STATE)["slurm"], "COMPLETED")
        self.assertEqual(len(self.cli("fetch", task_id=run.name)["files"]), 10)

        # Normal scans check the small receipt without reopening all field arrays.
        with mock.patch.object(queue.bundle, "verify", side_effect=AssertionError("deep scan")):
            self.assertEqual(self.capabilities()["blocked"], [])
        storage.save(run/"exit.json", dict(receipt, job_id="win-wrong"), replace=True)
        self.assertEqual(self.capabilities()["blocked"], [run.name])
        storage.save(run/"exit.json", receipt, replace=True)
        (run/queue.STATE).write_bytes(b"{")
        with queue._lock(run/"queue.live"):
            self.assertEqual(self.capabilities()["blocked"], [run.name])
        caps = self.capabilities()
        self.assertTrue(caps["available"])
        self.assertEqual((caps["damaged"], caps["blocked"]), ([run.name], []))
        waiter, next_job = self.pending(submission)
        with queue._lock(waiter/"queue.live"), mock.patch.object(queue, "time", wraps=time) as clock:
            clock.sleep.side_effect = self.fail
            queue._execute(waiter, next_job)
        self.assertEqual(self.cli("status", task_id=waiter.name)["task"]["integrity"], "verified")
        self.assertEqual((run/queue.STATE).read_bytes(), b"{")

    def test_cpu_and_cancel(self):
        import bundle
        import storage
        import service
        import winqueue
        release = self.release
        root = storage.ROOT
        cli = self.cli
        hello = subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", str(release/"tubectl.py"), "hello"],
                               capture_output=True, check=True, timeout=15)
        self.assertEqual(json.loads(hello.stdout)["release"], release.name)
        self.assertEqual(cli("hello")["version"], "0.3.0-home-win1")
        self.assertIs(service.scheduler.prepare, winqueue.prepare)
        caps = self.capabilities()
        self.assertEqual(caps["scheduler"], "windows-local")
        self.assertEqual((caps["cpu"], caps["gpu"]), (["fp64"], []))
        self.assertTrue(caps["available"])
        self.assertFalse(caps["reserved_gpu"] or caps["slurm_managed"])
        submission = self.submission()

        # A fresh frontend exits while both jobs are still queued.
        bridge = ("import sys,json; sys.path.insert(0,sys.argv[1]); import service; "
                  "print(json.dumps(service.handle(json.load(sys.stdin),cli=True)))")
        with winqueue._lock(root/"windows.slot"):
            proc = subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", "-c", bridge, str(release)],
                                  input=storage.encode(submission), capture_output=True, timeout=20, check=True)
            response = json.loads(proc.stdout)
            self.assertTrue(response["ok"], response)
            first = response["task"]
            self.assertEqual(first["slurm"], "PENDING")
            self.assertEqual(service.handle(submission, cli=True)["task"]["job_id"], first["job_id"])
            self.assertEqual(service.handle(dict(submission, source=str(root/"gone")), cli=True)
                             ["task"]["task_id"], first["task_id"])
            self.assertTrue(first["job_id"].startswith("win-"))
            self.assertEqual(service.handle(dict(submission, precision="fp64"), cli=True)["error"], "CONFLICT")
            for op in ("detach", "attach", "status"):
                self.assertEqual(cli(op, task_id=first["task_id"])["task"]["control"], "none")
            clone_id = str(uuid.uuid4())
            second = cli("clone", task_id=first["task_id"], request_id=clone_id)["task"]
            self.assertEqual(second["parent"], first["task_id"])
            self.assertEqual(cli("clone", task_id=first["task_id"], request_id=clone_id)["task"]["task_id"],
                             second["task_id"])
            fields = {k:second[k] for k in service.GUARDS + ("task_id",)}
            self.assertEqual(service.handle(dict(v=1, op="cancel", **dict(fields, job_id=first["job_id"])),
                                            cli=True)["error"], "STALE")
            current = cli("status", task_id=second["task_id"])["task"]
            fields.update({k:current[k] for k in service.GUARDS})
            cli("cancel", **fields)
        for task, expected in ((first, "COMPLETED"), (second, "CANCELLED")):
            limit = time.monotonic() + 60
            run = root/"tasks"/task["task_id"]
            while True:
                status = cli("status", task_id=task["task_id"])["task"]
                if status["terminal"] or time.monotonic() > limit:
                    break
                time.sleep(.2)
            logs = lambda: [f.read_text("utf8",errors="replace")[-1500:] for f in
                            (run/"supervisor.log", run/"stderr.log", run/"preflight.jsonl", run/"worker.local.jsonl")
                            if f.is_file()]
            if status["slurm"] != expected:
                self.fail((status, logs()))
            if expected == "CANCELLED":
                self.assertFalse((run/"launch.lock").exists())
                continue
            self.assertEqual(status["integrity"], "verified", (status, logs()))
            with mock.patch.object(bundle, "verify", wraps=bundle.verify) as verify:
                completed = cli("fetch", task_id=task["task_id"])
            verify.assert_called_once()
            inventory = completed["files"]
            self.assertEqual(len(inventory), 10)
            self.assertEqual(cli("fetch", task_id=task["task_id"])["files"], inventory)
            result_size = sum(v[0] for k, v in inventory.items() if k == "result.json" or k.endswith(".bin"))
            with mock.patch.object(bundle, "RESULT_LIMIT", result_size):
                self.assertEqual(cli("fetch", task_id=task["task_id"])["files"], inventory)
            with mock.patch.object(bundle, "RESULT_LIMIT", result_size - 1):
                self.assertEqual(cli("status", task_id=task["task_id"])["task"]["error"], "BUDGET")
            self.assertEqual(cli("fetch", task_id=task["task_id"])["files"], inventory)
            self.assertEqual(status["inventory_sha256"], storage.sha(storage.encode(inventory)))
            for name, (size, digest) in inventory.items():
                contents = (run/name).read_bytes()
                self.assertEqual((len(contents), storage.sha(contents)), (size, digest))
            m = storage.load(run/"result.json")
            self.assertEqual(m["allocation"]["scheduler"], "windows-local")
            self.assertFalse(m["allocation"]["slurm_managed"])
            self.assertEqual(m["execution"]["original_result_sha256"], storage.sha((run/"result.local.json").read_bytes()))
            self.assertEqual(m["execution"]["original_log_sha256"], storage.sha((run/"worker.local.jsonl").read_bytes()))
            self.assertEqual(m["device"], storage.load(run/"result.local.json")["device"])
            self.assertEqual(m["physical_acceptance"], "not_performed")
            self.assertEqual(m["arrays"], storage.load(run/"result.local.json")["arrays"])
            print("Verified", m["backend"], m["steps_done"], "steps,", len(inventory), "files")
        if os.environ.get("TUBE_WINDOWS_FIXTURE"):
            write_fixture(os.environ["TUBE_WINDOWS_FIXTURE"], root/"tasks"/first["task_id"], completed)


if __name__ == "__main__":
    unittest.main(verbosity=2)
