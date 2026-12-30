"""Fixed login-side RPC. Only JSON data follows this embedded program on stdin.
No CAD, solver import, time stepping or arbitrary shell on the login host.
"""
import datetime
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pwd
import re
import subprocess
import sys
import time

MIB = 1 << 20
HOME = Path.home().resolve()
USER = pwd.getpwuid(os.getuid()).pw_name
TERM = {"COMPLETED", "FAILED", "CANCELLED", "TIMEOUT", "NODE_FAIL",
        "OUT_OF_MEMORY", "PREEMPTED", "BOOT_FAIL", "DEADLINE", "REVOKED"}


class Stop(Exception):
    pass


def check(ok, reason="OWNER"):
    if not ok:
        raise Stop(reason)


def call(*args, optional=False):
    r = subprocess.run(args, stdin=subprocess.DEVNULL, capture_output=True,
                       text=True, timeout=12, check=False)
    if r.returncode and not optional:
        err = r.stderr.lower()
        if "account" in err or "qos" in err or "limit" in err:
            raise Stop("NO_QUOTA")
        if "permission" in err or "access denied" in err:
            raise Stop("PERMISSION")
        raise Stop("SLURM")
    return r.stdout.strip() if not r.returncode else ""


def fields(line):
    return dict(item.split("=", 1) for item in line.split() if "=" in item)


def safe(path, relative=True):
    s = path if relative else path.removeprefix("/")
    return 0 < len(s) <= 240 and all(
        x not in (".", "..") and re.fullmatch(r"[a-zA-Z0-9_.][a-zA-Z0-9_.-]*", x)
        for x in s.split("/"))


def size(tres, name):
    return int(fields(tres.replace(",", " ")).get(name, "0"))


def resources(c):
    part, kind = c["partition"], c["gpu_type"]
    mem, reserve = c["mem_mib"], c["reserved_gpu"]
    check(all(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]{0,63}", v)
              for v in (part, kind)), "CONFIG")
    check(512 <= mem <= 2048 and 0 < c["seconds"] <= 300, "BUDGET")
    check(reserve or not c["gpu"], "CONFIG")
    interp = c["python"]
    check(safe(interp, False) and re.fullmatch(r"python(3(\.\d+)?)?", Path(interp).name), "CONFIG")
    check(os.access(HOME / interp, os.X_OK), "RUNTIME")
    # Deliberately never infer CPU entitlement from a visible partition.
    p = fields(call("scontrol", "show", "partition", part, "-o"))
    check(p.get("PartitionName") == part and p.get("State") == "UP"
          and p.get("PreemptMode") == "OFF", "NO_QUOTA")
    weights = fields(p.get("TRESBillingWeights", "").replace(",", " "))
    check(all(float(weights.get(key, "1")) == 0 for key in
              (["CPU", "Mem", "GRES/gpu"] if reserve else ["CPU", "Mem"])), "NO_QUOTA")
    assoc = call("sacctmgr", "-nP", "show", "assoc", "where", "user=" + USER,
                 "format=Account,Partition,QOS,GrpTRES,MaxTRES")
    matches = []
    for line in assoc.splitlines():
        account, partition, qos, group, maximum = line.split("|")[:5]
        if partition in ("", part) and "normal" in qos.split(",") and (
                not c.get("account") or account == c["account"]):
            key = "gres/gpu:" + kind if reserve else "cpu"
            limits = [size(v, key) for v in (group, maximum)
                      if key in fields(v.replace(",", " "))]
            if limits and min(limits) > 0:
                matches.append((account, min(limits)))
    check(len(matches) == 1, "NO_QUOTA")
    account, quota = matches[0]
    check(re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}", account), "NO_QUOTA")
    # One job at a time. Avoid competing even with unrelated user allocations.
    queue = call("squeue", "--me", "-h", "-o", "%i|%T|%b")
    check(not queue, "BUSY")
    nodes = []
    for line in call("scontrol", "show", "nodes", "-o").splitlines():
        n = fields(line)
        if part not in n.get("Partitions", "").split(",") or n.get("State") not in ("IDLE", "MIXED"):
            continue
        key = "gres/gpu:" + kind
        remaining = size(n["CfgTRES"], key) - size(n["AllocTRES"], key)
        if (not reserve or remaining > 0) and int(n["CPUAlloc"]) < int(n["CPUTot"]) \
                and n.get("FreeMem", "").isdigit() and int(n["FreeMem"]) >= mem \
                and int(n["RealMemory"]) - int(n["AllocMem"]) >= mem:
            nodes.append(n["NodeName"])
    check(nodes and all(re.fullmatch(r"[A-Za-z0-9_.-]+", s) for s in nodes), "NO_DEVICE")
    return {"quota": quota, "nodes": len(nodes), "active": 0}, account, nodes


def owned_dir(p):
    check(p.is_dir() and p.resolve() == p and p.stat().st_uid == os.getuid()
          and p.stat().st_mode & 0o077 == 0, "PERMISSION")


def regular(p, limit=MIB):
    check(p.is_file() and p.resolve() == p and p.stat().st_uid == os.getuid()
          and p.stat().st_nlink == 1, "INCOMPLETE")
    check(p.stat().st_size <= limit, "BUDGET")
    return p.read_bytes()


def digest(data):
    return hashlib.sha256(data).hexdigest()


def durable(path, data):
    with path.open("xb") as stream:
        stream.write(data)
        stream.flush()
        os.fsync(stream.fileno())


def info(base, req):
    raw = regular(base / "intent.json")
    check(digest(raw) == req["intent_sha"])
    obj = json.loads(raw)
    check(obj["run_id"] == req["run_id"] and obj["token"] == req["token"]
          and obj["name"] == "tw" + req["token"] and obj["partition"] == req["config"]["partition"])
    return obj


def launch(root, stage, run, req):
    c = req["config"]
    owned_dir(stage)
    intent = info(stage, req)
    check({"job.sh", "node.py"} <= intent["files"].keys(), "HASH")
    total = 0
    for name, expected in intent["files"].items():
        check(safe(name), "HASH")
        data = regular(stage / name, 128 * MIB - total)
        total += len(data)
        check(digest(data) == expected, "HASH")
    # Serialize the final quota check and sbatch across simultaneous clients.
    with (root / "submission.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        check(not run.exists(), "DUPLICATE")
        _, account, nodes = resources(c)
        stage.rename(run)
        durable(run / "attempt", str(int(time.time())).encode())
        seconds = c["seconds"]
        # --exclude is unnecessary: Slurm arbitrates live resource allocation.
        args = ["sbatch", "--parsable", "--nodes=1", "--ntasks=1", "--cpus-per-task=1",
                "--no-requeue", "--account=" + account, "--qos=normal",
                "--mem=%dM" % c["mem_mib"], "--time=00:%02d:%02d" % divmod(seconds, 60),
                "--partition=" + c["partition"], "--job-name=" + intent["name"],
                "--chdir=" + str(run), "--output=slurm.log", "--error=slurm.err"]
        if c["reserved_gpu"]:
            args.append("--gres=gpu:" + c["gpu_type"] + ":1")
        # Only select a node from the just-inspected idle capacity.
        args += ["--nodelist=" + nodes[0], str(run / "job.sh")]
        try:
            number = call(*args).split(";")[0]
        except subprocess.TimeoutExpired:
            raise Stop("UNKNOWN") from None
        check(re.fullmatch(r"[1-9][0-9]{0,15}", number), "UNKNOWN")
        durable(run / "job.id", number.encode())
        return {"state": "submitted", "job_id": number}


def identify(run, req, meta):
    name, part = meta["name"], meta["partition"]
    receipt = run / "job.id"
    job = regular(receipt, 32).decode() if receipt.exists() else ""
    if req.get("job_id"):
        check(not job or job == req["job_id"])
        job = req["job_id"]
    check(not job or re.fullmatch(r"[1-9][0-9]{0,15}", job))
    start = datetime.datetime.fromtimestamp(int(regular(run / "attempt", 32)) - 120)
    # Query the live queue and accounting independently; lagging accounting is normal.
    live = call("squeue", "--me", "-h", "--name=" + name, "-o", "%i|%j|%u|%Z|%T|%P|%R")
    hist = call("sacct", "-XnP", "--name=" + name, "-S", start.isoformat(timespec="seconds"),
                "--format=JobIDRaw,JobName,User,WorkDir,State,Partition,ExitCode,NodeList", optional=True)
    candidates = {}
    for rows, current in ((hist, False), (live, True)):
        for line in rows.splitlines():
            f = line.split("|")
            check(len(f) >= (7 if current else 8) and f[1:4] == [name, USER, str(run)] and f[5] == part)
            check(re.fullmatch(r"[1-9][0-9]{0,15}", f[0]) and (not job or f[0] == job))
            candidates[f[0]] = (f[4].split()[0], "" if current else f[6],
                                "" if current else f[7], current)
    check(len(candidates) == 1, "UNKNOWN")
    job, (state, code, node, live) = next(iter(candidates.items()))
    if live:
        obj = fields(call("scontrol", "show", "job", job, "-o"))
        check(obj["JobId"] == job and obj["JobName"] == name and obj["Partition"] == part
              and obj["UserId"].split("(")[0] == USER and obj["WorkDir"] == str(run))
        state = obj["JobState"]
    if req["action"] == "cancel":
        check(req.get("job_id") == job and live and state in {"PENDING", "RUNNING", "CONFIGURING"})
        call("scancel", "--user=" + USER, "--name=" + name, job)
        return {"state": "cancel_requested", "job_id": job}
    out = {"state": "queued" if state in {"PENDING", "CONFIGURING", "SUSPENDED"} else
           "running" if state in {"RUNNING", "COMPLETING", "STAGE_OUT"} else "unknown",
           "job_id": job, "slurm": state}
    log = run / "worker.jsonl"
    if log.exists():
        data = regular(log, 8 * MIB)
        for row in reversed(data.split(b"\n")[:-1]):
            if len(row) <= MIB:
                evt = json.loads(row)
                if evt.get("type") == "progress" and evt.get("run_id") == meta["run_id"]:
                    out["progress"] = {k: evt["body"][k] for k in ("step", "total", "elapsed_ms")}
                    break
    if state in TERM and not live:
        ok = state == "COMPLETED" and code == "0:0"
        out.update(node=node, exit=code, state="exported" if ok else
                   "cancelled" if state == "CANCELLED" else "failed")
        # Never read a path named by the remote result manifest.
        names = ["exit.json", "stderr.log", "worker.jsonl", "result.json"]
        if ok and not meta["probe"]:
            names += [f.name for f in run.glob("*.bin")
                      if re.fullmatch(r"(?:[a-zA-Z][a-zA-Z0-9_-]{0,63}\.)?(?:z0h|e|h)\.bin", f.name)]
        remaining, inventory = 32 * MIB, {}
        for basename in names:
            path = run / basename
            if path.exists():
                raw = regular(path, remaining)
                remaining -= len(raw)
                inventory[basename] = [len(raw), digest(raw)]
        out["files"] = inventory
    return out


def dispatch(req):
    os.umask(0o077)
    c = req["config"]
    if req["action"] == "capacity":
        return resources(c)[0]
    rid = req["run_id"]
    check(re.fullmatch(r"[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}", rid)
          and re.fullmatch(r"[a-f0-9]{32}", req["token"]) and safe(c["workdir"]), "CONFIG")
    root = HOME
    for component in c["workdir"].split("/"):
        root /= component
        if req["action"] == "stage":
            root.mkdir(mode=0o700, exist_ok=True)
        owned_dir(root)
    stage, run = root / (rid + ".partial"), root / rid
    if req["action"] == "stage":
        check(not run.exists() and not stage.exists(), "DUPLICATE")
        stage.mkdir(mode=0o700)
        return {"state": "transferring"}
    if req["action"] == "submit":
        return launch(root, stage, run, req)
    check(req["action"] in ("status", "cancel"), "CONFIG")
    check(run.exists(), "UNKNOWN")
    owned_dir(run)
    return identify(run, req, info(run, req))


if __name__ == "__main__":
    try:
        reply = dispatch(json.load(sys.stdin))
    except Stop as e:
        reply = {"error": str(e)}
    except PermissionError:
        reply = {"error": "PERMISSION"}
    except (OSError, subprocess.SubprocessError):
        reply = {"error": "SLURM"}
    except (ValueError, KeyError, TypeError, IndexError):
        reply = {"error": "INCOMPLETE"}
    print(json.dumps(reply, separators=(",", ":"), allow_nan=False))
