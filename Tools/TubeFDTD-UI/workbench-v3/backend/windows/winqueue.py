"""Single-slot Windows executor for the Workbench v1 service.

The wire field 'slurm' carries v1 status names only. No Slurm allocation is
created. The original v2 result and events stay in the run directory.
"""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import threading
import time
import uuid

if __name__ == "__main__":
    sys.path.insert(0, str(Path(__file__).resolve().parent))

import bundle
from storage import (MIB, ROOT, RELEASE, Journal, Refused, decode, encode, identity,
                     load, private, read, save, sha, uid)
from storage import RECORD_ERRORS as STORAGE_ERRORS

PART = "windows-local"
NODE = socket.gethostname().split(".")[0]
PYTHON = os.environ.get("TUBEFDTD_HOME_PYTHON") or sys.executable
STATE = "winqueue.json"
TERMINAL = {"exported": "COMPLETED", "cancelled": "CANCELLED", "failed": "FAILED"}


class Stop(Exception):
    pass


RECORD_ERRORS = (Stop, *STORAGE_ERRORS)


def _check(ok, reason="OWNER"):
    if not ok:
        raise Stop(reason)


def _worker(directory):
    return [PYTHON, "-I", "-B", "-X", "utf8", str(directory/"local/worker.py"), "--stdio"]


@contextlib.contextmanager
def _lock(path, wait=True):
    """Exclusive kernel lock, released on process exit, including crashes."""
    with path.open("a+b") as f:
        if os.name == "nt":
            import msvcrt
            f.seek(0)
            def acquire():
                msvcrt.locking(f.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            def acquire():
                fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
        deadline = time.monotonic() + 10
        while True:
            try:
                acquire()
                break
            except OSError:
                if not wait:
                    yield False
                    return
                if time.monotonic() >= deadline:
                    raise Stop("BUSY") from None
                time.sleep(.04)
        yield True


def _now():
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def _guard(run):
    return _lock(run/"queue.control")


def _state(run, intent, job=""):
    try:
        s = load(run/STATE)
    except FileNotFoundError:
        # A process can exit after the service commits a task but before the
        # supervisor has written a receipt. Keep the original task queryable.
        raise Stop("UNKNOWN") from None
    _check(run == ROOT/"tasks"/uid(run.name) and
           s["run_id"] == intent["run_id"] == run.name and
           s["job_id"] == "win-" + intent["token"] and
           intent["partition"] == s["scheduler"] == PART and
           sha(encode(intent)) == s["intent_sha256"] and (not job or job == s["job_id"]), "STALE")
    _check(s.get("error") != "QUEUE_REVIEW", "QUEUE_REVIEW")
    _check(type(s["submitted_ns"]) is int and s["submitted_ns"] > 0 and
           s["slurm_managed"] is False and type(s["terminal"]) is bool and s["live"] is (not s["terminal"]) and
           all(type(s[k]) is str for k in ("submit_time", "start_time", "exit", "node")) and
           s["submit_time"], "QUEUE_REVIEW")
    if s["terminal"]:
        _check(s["slurm"] in TERMINAL.values() and
               s["exit"] == ("0:0" if s["slurm"] == "COMPLETED" else "1:0"), "QUEUE_REVIEW")
        # A stale terminal flag cannot free a slot while a worker might still
        # be running. Only a pre-launch failure can lack an exit receipt.
        never_started = (s["slurm"] == "FAILED" and not s["start_time"] and not s["node"]
                         and ("launcher_pid" not in s or s.get("error") == "SUPERVISOR_LOST"))
        if not never_started or (run/"exit.json").exists():
            report = _exit_metadata(run, intent, load(run/"exit.json"))
            _check(all(s[k] == v for k, v in report.items()), "QUEUE_REVIEW")
    else:
        _check(not s["exit"] and s["slurm"] == ("RUNNING" if s["start_time"] else "PENDING"), "QUEUE_REVIEW")
    return s


def _children_exited(x):
    return all(not x.get(phase + "_started") or type(x[phase + "_exit"]) is int
               for phase in ("preflight", "launch"))


def _exit_metadata(run, intent, x):
    """Check the identity and terminal outcome without reading field arrays."""
    _check(_children_exited(x), "QUEUE_REVIEW")
    _check(intent["run_id"] == x["run_id"] == run.name and
           x["job_id"] == "win-" + intent["token"] and
           x["scheduler"] == x["partition"] == intent["partition"] == PART and
           x["slurm_managed"] is False and type(x["code"]) is int and
           type(x["submit_time"]) is str and x["submit_time"] and type(x["start_time"]) is str and
           type(x["node"]) is str and x["node"])
    if x["state"] == "exported":
        _check(x["start_time"] and not x.get("error") and x["code"] == 0
               and type(x["launch_exit"]) is int and type(x["preflight_exit"]) is int
               and x["launch_exit"] == x["preflight_exit"] == 0)
    else:
        _check(x["code"] == 1 and type(x["error"]) is str and x["error"] and
               (x["state"] == "cancelled") == (x["error"] == "CANCELLED"))
        if x["state"] == "cancelled":
            _check(load(run/"cancel.request")["job_id"] == x["job_id"])
    return dict(scheduler=PART, slurm_managed=False, terminal=True, live=False,
                job_id=x["job_id"], submit_time=x["submit_time"], start_time=x["start_time"],
                node=x["node"] if x["start_time"] else "", slurm=TERMINAL[x["state"]],
                exit=str(x["code"])+":0")


def _exit_report(run, s=None):
    """Reconstruct a terminal report under queue.live from independent evidence."""
    task = Journal(run, identity(), "cli").task
    x = load(run/"exit.json")
    report = _exit_metadata(run, load(run/"intent.json"), x)
    for key in ("job_id", "submit_time", "start_time", "node"):
        _check(not task.get(key) or task[key] == report[key])
        _check(s is None or s[key] == report[key])
    _check(not task["terminal"] or task["slurm"] == report["slurm"])
    if x["state"] == "exported":
        # Use the same complete log, manifest, payload and inventory checks as fetch.
        task = dict(task, **report)
        rows, log = bundle.worker_log(run, task)
        task["step"] = next((e["body"]["step"] for e in reversed(rows) if e["type"] == "progress"), 0)
        files = bundle.verify(run, task, rows, log)
        _check("inventory_sha256" not in task or sha(encode(files)) == task["inventory_sha256"], "HASH")
        execution = load(run/"result.json")["execution"]
        _check(execution["original_result_sha256"] == sha(read(run/"result.local.json")) and
               execution["original_log_sha256"] == sha(read(run/"worker.local.jsonl", 4*MIB)), "HASH")
    return report


def _recover(run, s):
    """Reconcile interrupted final writes. Never restart work automatically."""
    if s["terminal"] or (not (run/"exit.json").exists() and
                         time.time_ns()-s["submitted_ns"] < 30_000_000_000):
        return s
    with _lock(run/"queue.live", wait=False) as unused:
        if unused:
            if (run/"exit.json").exists():
                s.update(_exit_report(run, s))
            else:
                # A lost supervisor can leave a running child behind. Only a
                # never-started request can be closed safely without a receipt.
                _check(s["slurm"] == "PENDING" and not s["start_time"], "QUEUE_REVIEW")
                s.update(live=False, terminal=True, slurm="FAILED", exit="1:0", error="SUPERVISOR_LOST")
            save(run/STATE, s, replace=True)
    return s


def _observe(run, intent, job=""):
    """Caller holds queue.control. Preserve damaged state files for diagnosis."""
    try:
        s = _state(run, intent, job)
    except RECORD_ERRORS:
        with _lock(run/"queue.live", wait=False) as unused:
            _check(unused, "QUEUE_REVIEW")
            report = _exit_report(run)
            _check(not job or report["job_id"] == job, "STALE")
            return report, True
    return _recover(run, s), False


def _scan():
    rows, damaged, blocked = [], [], []
    for run in private(ROOT/"tasks").iterdir():
        try:
            uid(run.name)
        except (ValueError, Refused):
            continue
        try:
            with _guard(private(run)):
                s, isolated = _observe(run, load(run/"intent.json"))
            if isolated:
                damaged.append(run.name)
            elif not s["terminal"]:
                rows.append(s)
        except RECORD_ERRORS:
            damaged.append(run.name)
            blocked.append(run.name)
    rows.sort(key=lambda s: (s["submitted_ns"], s["run_id"]))
    return rows, damaged, blocked


def _next(job):
    try:
        rows, _, blocked = _scan()
    except (OSError, Refused):
        return False  # a temporarily unreadable task catalog cannot grant the slot
    return (not blocked and bool(rows) and rows[0]["job_id"] == job and
            all(s["slurm"] == "PENDING" for s in rows))


def capabilities():
    rows, damaged, blocked = _scan()
    probe = {}
    try:
        req = dict(v=2, id="device_probe", op="capabilities", body={})
        p = subprocess.run(_worker(RELEASE), cwd=RELEASE, input=encode(req).rstrip()+b"\n",
                           capture_output=True, timeout=45, check=True)
        for line in p.stdout.splitlines():
            event = json.loads(line)
            if event["type"] == "capabilities":
                dev = event["body"]
                probe[dev["engine"]] = dev
    except (subprocess.SubprocessError, OSError, ValueError, KeyError):
        probe.clear()
    cpu = probe.get("local.cpu", {})
    gpu = probe.get("local.gpu", {})
    card = next((d for d in gpu.get("devices", []) if d["index"] == 0), {})
    ready = (gpu.get("available") is True and "fp32" in gpu.get("precision", [])
             and card.get("free_bytes", 0) >= 2048*MIB)
    cpu_modes = [p for p in ("fp32", "fp64") if cpu.get("available") is True
                 and p in cpu.get("precision", [])]
    active = sum(s["slurm"] == "RUNNING" for s in rows)
    queue = [dict(job_id=s["job_id"], state=s["slurm"]) for s in rows]
    reason = "QUEUE_REVIEW " + blocked[0] if blocked else ("" if probe else "RUNTIME")
    return dict(scheduler=PART, partition=PART, slurm_managed=False, gpu_type=card.get("name", ""),
                quota=1, active=active, remaining=0 if blocked else max(0, 1-active), queue=queue[:32],
                damaged=damaged[:32], damaged_count=len(damaged), blocked=blocked[:32], blocked_count=len(blocked),
                queue_size=len(queue), nodes=1, candidates=[NODE], mem_mib=2048, seconds=300,
                cpu=cpu_modes,
                gpu=["fp32"] if ready else [], reserved_gpu=False, cpus=1, devices=probe,
                available=not blocked and bool(cpu_modes or ready), reason=reason)


def prepare(run, rid, gpu):
    _check(str(uuid.UUID(rid)) == rid and type(gpu) is bool)
    return dict(token=secrets.token_hex(16), run_id=rid, gpu=gpu, partition=PART,
                reserved_gpu=False, probe=False)


def submit(run, intent):
    _check(run == ROOT/"tasks"/str(uuid.UUID(intent["run_id"])) and
           intent == load(run/"intent.json") and intent["partition"] == PART)
    job = "win-" + intent["token"]
    command = [PYTHON, "-I", "-B", "-X", "utf8", str(Path(__file__).resolve()),
               "--execute", run.name, job]
    kwargs = dict(cwd=RELEASE, stdin=subprocess.DEVNULL, close_fds=True)
    if os.name == "nt":
        kwargs["creationflags"] = subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP
    else:
        kwargs["start_new_session"] = True
    with _guard(run):
        _check(not (run/STATE).exists(), "CONFLICT")
        s = dict(scheduler=PART, slurm_managed=False, job_id=job, run_id=run.name,
                 intent_sha256=sha(encode(intent)), submitted_ns=time.time_ns(), submit_time=_now(),
                 start_time="", live=True, terminal=False, exit="", node="", slurm="PENDING")
        save(run/STATE, s)
        try:
            with (run/"supervisor.log").open("xb") as log:
                proc = subprocess.Popen(command, stdout=log, stderr=log, **kwargs)
                # Reap the launcher while the endpoint is alive. A short-lived CLI
                # need not wait for it and exiting the CLI never cancels the job.
                threading.Thread(target=proc.wait, daemon=True).start()
        except OSError:
            s.update(terminal=True, live=False, slurm="FAILED", exit="1:0")
            save(run/STATE, s, replace=True)
            raise Stop("RUNTIME") from None
        s["launcher_pid"] = proc.pid
        save(run/STATE, s, replace=True)
    return job


def inspect_job(run, intent, job_id, attempt):
    with _guard(run):
        try:
            s, _ = _observe(run, intent, job_id)
        except RECORD_ERRORS:
            raise Stop("QUEUE_REVIEW") from None
        report = {k: s[k] for k in ("scheduler", "slurm_managed", "job_id", "slurm", "submit_time",
                                     "start_time", "live", "terminal", "exit", "node")}
        if "error" in s:
            report["error"] = s["error"]
        return report


def cancel(run, intent, job_id, attempt, submit_time, start_time):
    with contextlib.ExitStack() as stack:
        try:
            stack.enter_context(_guard(run))
            s = _state(run, intent, job_id)
            _check(job_id and not s["terminal"] and s["submit_time"] == submit_time and
                   s["start_time"] == start_time, "STALE")
            # A failed lookup cannot prove the absence of a completed result.
            for name in ("result.json", "exit.json"):
                try:
                    (run/name).lstat()
                except FileNotFoundError:
                    continue
                raise Stop("STALE")
        except Stop as exc:
            if str(exc) == "UNKNOWN":
                raise Stop("CANCEL_NOT_SENT") from None
            raise
        except OSError:
            raise Stop("CANCEL_NOT_SENT") from None
        except RECORD_ERRORS:
            raise Stop("QUEUE_REVIEW") from None
        request = run/"cancel.request"
        try:
            save(request, dict(job_id=job_id, requested=_now()))
        except RECORD_ERRORS:
            # The worker never removes this create-only marker. While holding
            # queue.control, require positive evidence of absence. Path.exists()
            # may also return False on access errors.
            try:
                request.lstat()
            except FileNotFoundError:
                try:
                    private(run)
                    _state(run, intent, job_id)
                except RECORD_ERRORS:
                    raise Stop("UNKNOWN") from None
                raise Stop("CANCEL_NOT_SENT") from None
            except OSError:
                pass
            raise Stop("UNKNOWN") from None


def _check_inputs(run, intent):
    files = intent["files"]
    manifest = load(RELEASE/"manifest.json")["files"]
    for name, digest in manifest.items():
        if name.startswith("local/"):
            _check(files.get(name) == digest, "HASH")
    for name, digest in files.items():
        path = run/name
        _check(path.resolve().is_relative_to(run.resolve()) and
               sha(read(path, 64*MIB)) == digest, "HASH")
    req = load(run/"request.json")
    body = req["body"]
    _check(body["run_id"] == run.name and body["bundle"] == "bundle" and
           body["input_sha256"] == files["bundle/input.json"] and
           body["target"]["engine"] == ("remote.gpu" if intent["gpu"] else "remote.cpu"), "HASH")
    return req


def _output(run, x, req, event, target):
    """Wrap only routing metadata and the matching exported-event digest."""
    raw = read(run/"result.json")
    m = decode(raw)
    _check(event["body"]["manifest_sha256"] == sha(raw) and
           m["engine"] == target["engine"] and m["precision"] == target["precision"] and
           m["device"]["id"] == x["device"]["id"] and m["device"]["index"] == target["device_index"]
           and m["input_sha256"] == x["input_sha256"] and m["eps_sha256"] == x["eps_sha256"] and
           m["id"] == req["id"] and m["run_id"] == run.name and m["allocation"] is None
           and m["job_id"] is None and m["node"] is None, "HASH")
    save(run/"result.local.json", raw)
    m.update(engine=x["engine"], node=NODE, job_id=x["job_id"],
             allocation=dict(job_partition=PART, scheduler=PART, slurm_managed=False),
             execution=dict(engine=target["engine"], scheduler=PART, original_result_sha256=sha(raw),
                            original_log_sha256=sha(read(run/"worker.local.jsonl", 4*MIB))))
    # Keep units in the worker's compact UTF-8 form counted by preflight.
    # Journal and request digests still use the original storage encoding.
    packed = encode(m, ensure_ascii=False)
    _check(len(packed) <= MIB, "BUDGET")
    save(run/"result.json", packed, replace=True)
    digest = sha(packed)
    event["body"]["manifest_sha256"] = digest
    return encode(event).rstrip()+b"\n", digest


@contextlib.contextmanager
def _event_log(path):
    """Detect short writes and verify the closed log against the event stream."""
    digest = hashlib.sha256()
    with path.open("xb", buffering=0) as stream:
        def write(line):
            _check(stream.write(line) == len(line), "SHORT_WRITE")
            digest.update(line)
        yield write
        os.fsync(stream.fileno())
    _check(sha(read(path, 4*MIB)) == digest.hexdigest(), "HASH")


@contextlib.contextmanager
def _child(run, x, phase, err):
    """Retain exit evidence even when reading or recording stdout raises."""
    proc = subprocess.Popen(_worker(run), cwd=run, stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE, stderr=err)
    x[phase + "_started"] = True
    try:
        with proc:
            yield proc
    finally:
        # Popen.__exit__ closes the pipes and waits, even on an exception.
        x[phase + "_exit"] = proc.returncode
    _check(type(proc.returncode) is int, "QUEUE_REVIEW")


def _invoke(run, req, x, err):
    target = dict(req["body"]["target"], profile=None, engine=x["local_engine"])
    pre = dict(v=2, id=req["id"], op="preflight",
               body=dict(bundle="bundle", input_sha256=x["input_sha256"], target=target))
    save(run/"preflight.request.json", pre)
    with _child(run, x, "preflight", err) as proc:
        try:
            output, _ = proc.communicate(encode(pre).rstrip()+b"\n", timeout=120)
        except subprocess.TimeoutExpired:
            proc.kill()
            raise
    save(run/"preflight.jsonl", output)
    check = json.loads(output.splitlines()[-1])
    _check(not x["preflight_exit"] and check["type"] == "checked", check["body"].get("code", "PREFLIGHT"))
    checked = check["body"]
    x["device"] = checked["device"]
    _check(checked["input_sha256"] == x["input_sha256"] and checked["eps_sha256"] == x["eps_sha256"]
           and checked["target"] == target, "HASH")
    _check(not (run/"cancel.request").exists(), "CANCELLED")
    launch = dict(req, body=dict(req["body"], target=target, ticket=checked["ticket"]))
    save(run/"launch.local.json", launch)
    seq = 0
    exported = None
    with _event_log(run/"worker.jsonl") as wire:
        with _event_log(run/"worker.local.jsonl") as raw, _child(run, x, "launch", err) as proc:
            request = encode(launch).rstrip()+b"\n"
            _check(proc.stdin.write(request) == len(request), "SHORT_WRITE")
            proc.stdin.close()
            for line in proc.stdout:
                raw(line)
                event = json.loads(line)
                seq += 1
                _check(event["id"] == req["id"] and event["run_id"] == run.name and
                       event["seq"] == seq and event["v"] == 2 and not exported, "GAP")
                if event["type"] == "state" and event["body"]["state"] == "exported":
                    exported = event
                else:
                    wire(line)
        if not exported:
            raise Stop("CANCELLED" if (run/"cancel.request").exists() else "WORKER")
        _check(x["launch_exit"] == 0, "WORKER")
        final_event, digest = _output(run, x, req, exported, target)
        wire(final_event)
    return digest


def _finish(run, s, x):
    if not _children_exited(x):
        # Keep the task nonterminal. The next supervisor must not take this slot.
        s.update(error="QUEUE_REVIEW")
        save(run/STATE, s, replace=True)
        return
    status = TERMINAL[x["state"]]
    s.update(slurm=status, terminal=True, live=False, exit=str(x["code"])+":0")
    save(run/"exit.json", x)
    save(run/STATE, s, replace=True)


def _execute(run, job):
    intent = load(run/"intent.json")
    with _guard(run):
        s = _state(run, intent, job)
        # A Windows venv launcher can have a different PID from its interpreter.
        _check("launcher_pid" in s and "pid" not in s and s["slurm"] == "PENDING", "STALE")
        s["pid"] = os.getpid()
        save(run/STATE, s, replace=True)
    x = dict(run_id=run.name, job_id=job, scheduler=PART, partition=PART, slurm_managed=False,
             submit_time=s["submit_time"], start_time="", node=NODE, code=1, state="failed",
             preflight_exit=None, launch_exit=None)
    try:
        while True:
            _check(not (run/"cancel.request").exists(), "CANCELLED")
            with _lock(ROOT/"windows.slot", wait=False) as acquired:
                if acquired and _next(job):
                    with _guard(run):
                        _check(not (run/"cancel.request").exists(), "CANCELLED")
                        s.update(slurm="RUNNING", start_time=_now(), node=NODE)
                        save(run/STATE, s, replace=True)
                    x["start_time"] = s["start_time"]
                    req = _check_inputs(run, intent)
                    target = req["body"]["target"]
                    x.update(input_sha256=req["body"]["input_sha256"],
                             eps_sha256=intent["files"]["bundle/eps.bin"], engine=target["engine"],
                             precision=target["precision"], local_engine=target["engine"].replace("remote.", "local."))
                    with (run/"stderr.log").open("xb") as err:
                        digest = _invoke(run, req, x, err)
                    break
            time.sleep(.25)
    except Exception as exc:
        x["error"] = str(exc) if isinstance(exc, (Refused, Stop)) else type(exc).__name__
        if x["error"] == "CANCELLED":
            x["state"] = "cancelled"
    else:
        # Commit success only after both event logs and stderr closed cleanly.
        x.update(result_sha256=digest, state="exported", code=0)
    with _guard(run):
        _finish(run, s, x)


if __name__ == "__main__":
    if len(sys.argv) != 4 or sys.argv[1] != "--execute":
        raise SystemExit(2)
    directory = ROOT/"tasks"/str(uuid.UUID(sys.argv[2]))
    with _lock(directory/"queue.live", wait=False) as owner:
        if owner:
            _execute(directory, sys.argv[3])
