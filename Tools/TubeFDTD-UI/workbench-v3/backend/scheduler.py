"""TubeFDTD v1 Slurm driver for a zero-weight P100 partition.

Only the server supplies execution policy. Call submit under the instance lock,
after committing the attempt. An ambiguous submission is reconciled, never sent
again. No solver, CAD module or CUDA code is imported on the login host.
"""
from datetime import datetime
from functools import wraps
import hashlib
import os
from pathlib import Path
import re
import secrets
import subprocess
import uuid

# Site settings are fixed when the backend is packaged, never by an RPC caller.
PART = "gpu-example"
GPU = "p100-16g"
GPU_KEY = "gres/gpu:" + GPU
PYTHON = ".venvs/tubefdtd/bin/python"
MEM = 2048
SECONDS = 300
CARD_CAP = 4
JOB = r"[1-9][0-9]{0,15}"
TERMINAL = frozenset({"COMPLETED", "FAILED", "CANCELLED", "TIMEOUT", "NODE_FAIL",
                     "OUT_OF_MEMORY", "PREEMPTED", "BOOT_FAIL", "DEADLINE", "REVOKED"})


class Stop(Exception):
    """Stable error code only, never forward Slurm stderr over the API."""


def _check(test, code="OWNER"):
    if not test:
        raise Stop(code)


def _guard(fn):
    @wraps(fn)
    def checked(*args, **kwargs):
        try:
            return fn(*args, **kwargs)
        except (OSError, KeyError, IndexError, TypeError, ValueError, OverflowError,
                AttributeError, subprocess.SubprocessError):
            raise Stop("INCOMPLETE") from None
    return checked


def _identity():
    import pwd
    uid = os.getuid()
    user = pwd.getpwuid(uid).pw_name
    _check(uid == os.geteuid() and re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}", user))
    return user, str(uid)


def _environment(user):
    # No SBATCH_/SCANCEL_/SQUEUE_ overrides, forwarding sockets, user shell
    # commands or arbitrary application variables are passed to a batch job.
    return dict(HOME=str(Path.home()), USER=user, LOGNAME=user, PATH="/usr/bin:/bin",
                LANG="C.UTF-8", SLURM_TIME_FORMAT="standard")


def _call(*args):
    user, _ = _identity()
    try:
        out = subprocess.run(args, env=_environment(user), stdin=subprocess.DEVNULL, timeout=12,
                             capture_output=True, check=True, encoding="utf-8")
    except (OSError, subprocess.SubprocessError, UnicodeError):
        raise Stop("SLURM") from None
    _check(len(out.stdout) < 8 * 1024 * 1024, "SLURM")
    return out.stdout.strip()


def _fields(line):
    return dict(item.split("=", 1) for item in line.split() if "=" in item)


def _tres(line):
    return _fields(line.replace(",", " "))


def _quota():
    user, _ = _identity()
    p = _fields(_call("scontrol", "show", "partition", PART, "-o"))
    _check(p.get("PartitionName") == PART and p.get("State") == "UP"
           and p.get("PreemptMode") == "OFF", "NO_QUOTA")
    weights = _tres(p.get("TRESBillingWeights", ""))
    _check(all(float(weights.get(k, "1")) == 0 for k in ("CPU", "Mem", "GRES/gpu"))
           and all(float(v) == 0 for v in weights.values()), "NO_QUOTA")
    assoc = _call("sacctmgr", "-nP", "show", "assoc", "where", "user=" + user,
                  "format=Account,Partition,QOS,GrpTRES,MaxTRES")
    choices = []
    for row in assoc.splitlines():
        account, partition, qos, group, maximum = row.split("|")[:5]
        if partition not in ("", PART) or "normal" not in qos.split(","):
            continue
        limits = [_tres(tres) for tres in (group, maximum)]
        if not any(GPU_KEY in lim for lim in limits):
            continue
        cap = min([CARD_CAP] + [int(lim[k]) for lim in limits
                               for k in ("gres/gpu", GPU_KEY) if k in lim])
        if cap > 0:
            choices.append((account, cap))
    _check(len(choices) == 1 and re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}",
                                            choices[0][0]), "NO_QUOTA")
    return choices[0]


def _queue(quota):
    # Count pending reservations too. Unknown/heterogeneous requests consume the
    # entire remaining allowance until their attribution can be established.
    rows = _call("squeue", "--me", "--array", "-h", "-t", "all", "-o", "%T|%b|%D|%P")
    queue = []
    for row in rows.splitlines():
        state, tres, nodes, partition = row.split("|")
        if state in TERMINAL:
            continue
        match = re.fullmatch(r"(?:gres/)?gpu:p100-16g:([1-9][0-9]*)", tres)
        count = (int(match[1]) * int(nodes) if match and nodes.isdigit()
                 and int(nodes) > 0 and partition == PART else None)
        queue.append({"state": state, "cards": count})
    return sum(q["cards"] or quota for q in queue), queue


def _nodes():
    candidates = []
    for row in _call("scontrol", "show", "nodes", "-o").splitlines():
        n = _fields(row)
        if PART not in n.get("Partitions", "").split(",") or n.get("State") not in ("IDLE", "MIXED"):
            continue
        total, used = _tres(n["CfgTRES"]), _tres(n["AllocTRES"])
        cards = int(total.get(GPU_KEY, 0)) - max(int(used.get(k, 0)) for k in ("gres/gpu", GPU_KEY))
        cores = int(n["CPUTot"]) - int(n["CPUAlloc"])
        if cards <= 0 or cores <= 0 or not n.get("FreeMem", "").isdigit():
            continue
        free = min(int(n["FreeMem"]), int(n["RealMemory"]) - int(n["AllocMem"]))
        if free >= MEM and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", n["NodeName"]):
            candidates.append(dict(node=n["NodeName"], cards=cards, cpus=cores, free_mib=free))
    return sorted(candidates, key=lambda d: (-d["free_mib"], -d["cards"], d["node"]))


def _resources():
    account, quota = _quota()
    active, queue = _queue(quota)
    nodes = _nodes()
    runtime = os.access(Path.home() / PYTHON, os.X_OK)
    reason = ("RUNTIME" if not runtime else "BUSY" if active >= quota else
              "NO_DEVICE" if not nodes else "")
    # The UI displays only a few nodes. Filter the full list before truncating it.
    four_gpu = [n for n in nodes if n["cards"] >= 4 and n["cpus"] >= 4 and n["free_mib"] >= 34000]
    caps = dict(scheduler="slurm", slurm_managed=True, four_gpu_candidates=four_gpu[:8],
                account=account,
                partition=PART, gpu_type=GPU, quota=quota, active=active,
                remaining=max(0, quota - active), queue=queue[:32], queue_size=len(queue),
                nodes=len(nodes), candidates=nodes[:8], mem_mib=MEM, seconds=SECONDS,
                cpu=["fp32", "fp64"], gpu=["fp32"], reserved_gpu=True, cpus=1,
                available=not reason, reason=reason)
    return caps, account


@_guard
def capabilities():
    return _resources()[0]


def _script(gpu):
    load = ". /etc/profile.d/lmod.sh\nmodule load cuda/12.8\n" if gpu else ""
    return (f'#!/bin/bash\nset -e\numask 077\n{load}'
            f'exec "$HOME/{PYTHON}" -I -B -X utf8 node.py\n').encode("ascii")


@_guard
def prepare(run: Path, rid: str, gpu: bool):
    _check(str(uuid.UUID(rid)) == rid and type(gpu) is bool, "CONFIG")
    token = secrets.token_hex(16)
    with (run / "job.sh").open("xb") as stream:
        stream.write(_script(gpu))
        stream.flush()
        os.fsync(stream.fileno())
    return dict(name="tw" + token, token=token, run_id=rid, partition=PART,
                gpu=gpu, reserved_gpu=True, probe=False)


def _bound(run, intent):
    _, uid = _identity()
    _check(run.resolve() == run and run.is_dir() and str(run.stat().st_uid) == uid
           and run.stat().st_mode & 0o077 == 0, "PERMISSION")
    _check(run.name == intent["run_id"] == str(uuid.UUID(intent["run_id"]))
           and re.fullmatch(r"[0-9a-f]{32}", intent["token"])
           and intent["name"] == "tw" + intent["token"] and intent["partition"] == PART
           and intent["reserved_gpu"] is True and intent["probe"] is False
           and type(intent["gpu"]) is bool)


@_guard
def submit(run: Path, intent: dict) -> str:
    _bound(run, intent)
    script = run / "job.sh"
    data = _script(intent["gpu"])
    _check(not script.is_symlink() and script.is_file() and script.stat().st_nlink == 1
           and script.read_bytes() == data
           and hashlib.sha256(data).hexdigest() == intent["files"]["job.sh"], "HASH")
    caps, account = _resources()
    _check(caps["available"], caps["reason"])
    args = ["sbatch", "--parsable", "--nodes=1", "--ntasks=1", "--cpus-per-task=1",
            "--no-requeue", "--account=" + account, "--qos=normal", f"--mem={MEM}M",
            "--time=00:%02d:%02d" % divmod(SECONDS, 60), "--partition=" + PART,
            "--job-name=" + intent["name"], "--chdir=" + str(run),
            "--output=slurm.log", "--error=slurm.err", "--gres=gpu:" + GPU + ":1",
            "--nodelist=" + caps["candidates"][0]["node"], str(script)]
    try:
        number = _call(*args).split(";")[0]
        _check(re.fullmatch(JOB, number))
    except Stop:
        raise Stop("UNKNOWN") from None
    return number


def _timestamp(value):
    return datetime.strptime(value, "%Y-%m-%dT%H:%M:%S").timestamp()


def _identity_times(attempt, state, submitted, started):
    # The attempt marker precedes the final capacity check and the one sbatch.
    _check(-30 <= _timestamp(submitted) - attempt <= 120, "STALE")
    if state == "PENDING":
        return ""  # StartTime can be an estimate until Slurm dispatches.
    if started in ("", "Unknown", "None", "N/A"):
        _check(state != "RUNNING", "UNKNOWN")
        return ""
    _check(_timestamp(started) >= _timestamp(submitted), "STALE")
    return started


@_guard
def inspect_job(run: Path, intent: dict, job_id: str, attempt: int):
    """Use two independent views. Missing/duplicate associations never resubmit."""
    _bound(run, intent)
    user, uid = _identity()
    name = intent["name"]
    _check(job_id == "" or re.fullmatch(JOB, job_id))
    since = datetime.fromtimestamp(attempt - 120).isoformat(timespec="seconds")
    rows = _call("sacct", "-XnPD", "--name=" + name, "-u", user, "-S", since,
                 "--format=JobIDRaw,JobName,User,UID,WorkDir,State,Partition,ExitCode,"
                 "NodeList,Submit,Start,Restarts").splitlines()
    _check(len(rows) <= 1, "UNKNOWN")
    history = None
    if rows:
        job, label, owner, owner_id, folder, raw, part, code, node, submit, start, restarts = (
            rows[0].split("|")[:12])
        _check(re.fullmatch(JOB, job) and (not job_id or job == job_id)
               and (label, owner, owner_id, folder, part) == (name, user, uid, str(run), PART))
        _check(restarts == "0", "STALE")
        state = raw.split()[0]
        start = _identity_times(attempt, state, submit, start)
        history = dict(job_id=job, slurm=state, submit_time=submit, start_time=start,
                       exit=code if state in TERMINAL else "", terminal=state in TERMINAL,
                       node=node if start else "", live=False)
        job_id = job
    live = _call("squeue", "--me", "-h", "--name=" + name, "-o", "%i").splitlines()
    _check(len(live) <= 1, "UNKNOWN")
    if not live:
        _check(history is not None, "UNKNOWN")
        return history
    job = live[0]
    _check(re.fullmatch(JOB, job) and (not job_id or job == job_id))
    row = _call("scontrol", "show", "job", job, "-o")
    _check(len(row.splitlines()) == 1, "UNKNOWN")
    fields = _fields(row)
    _check(fields["JobId"] == job and fields["JobName"] == name
           and fields["UserId"] == f"{user}({uid})" and fields["Partition"] == PART
           and fields["WorkDir"] == str(run) and fields["Command"] == str(run / "job.sh"))
    _check(fields["Restarts"] == "0", "STALE")
    state, submit = fields["JobState"], fields["SubmitTime"]
    start = _identity_times(attempt, state, submit, fields["StartTime"])
    if history:
        _check(history["submit_time"] == submit and
               (not history["start_time"] or history["start_time"] == start), "STALE")
        if history["terminal"]:
            _check(state == history["slurm"], "UNKNOWN")
            return history
    return dict(job_id=job, slurm=state, submit_time=submit, start_time=start, exit="",
                terminal=False, node=fields["NodeList"] if start else "", live=True)


@_guard
def cancel(run: Path, intent: dict, job_id: str, attempt: int, submit_time: str, start_time: str):
    user, _ = _identity()
    _check(re.fullmatch(JOB, job_id) and submit_time, "STALE")
    try:
        job = inspect_job(run, intent, job_id, attempt)
    except Stop as exc:
        if str(exc) == "UNKNOWN":
            raise Stop("CANCEL_NOT_SENT") from None
        raise
    _check(job["live"] and job["slurm"] in {"PENDING", "RUNNING"}
           and job["job_id"] == job_id and job["submit_time"] == submit_time
           and job["start_time"] == start_time, "STALE")
    # Re-apply all Slurm filters in one controller RPC, including state so an
    # old pending-state click cannot stop an allocation that just started.
    args = ["scancel", "--ctld", "--user=" + user, "--name=" + intent["name"],
            "--partition=" + PART, "--state=" + job["slurm"], job_id]
    # Separate exec failure from all errors after launch. A timeout, nonzero
    # exit or lost acknowledgement cannot rule out delivery to the controller.
    try:
        child = subprocess.Popen(args, env=_environment(user), stdin=subprocess.DEVNULL,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    except OSError:
        raise Stop("CANCEL_NOT_SENT") from None
    except subprocess.SubprocessError:
        raise Stop("UNKNOWN") from None
    try:
        with child:
            try:
                code = child.wait(timeout=12)
            except subprocess.TimeoutExpired:
                child.kill()
                raise
    except Exception:
        # Once started even an unexpected error must leave control pending.
        raise Stop("UNKNOWN") from None
    _check(code == 0, "UNKNOWN")
