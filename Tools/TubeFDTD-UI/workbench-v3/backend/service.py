"""TubeFDTD v1. A single request per process. Exiting is never a control command."""
import hmac
import os
import re
import time
import uuid

import bundle
import scheduler
from storage import (HOME, ROOT, RELEASE, VERSION, MIB, OWNER, Refused, Journal,
                     audit, encode, identity, load, locked, private, read, require,
                     save, sha, sync_dir, task_id, uid)

SPEC = ("request_id", "input_sha256", "eps_sha256", "engine", "precision")
GUARDS = ("revision", "job_id", "submit_time", "start_time")
OPS = {"hello", "pair", "revoke", "clients", "audit", "list", "capabilities", "stage",
       "submit", "clone", "attach", "detach", "status", "cancel", "logs", "events", "fetch"}
ADMIN = {"approve", "deny", "doctor", "submit-local"}


def client(q, instance, op):
    require(q["backend_id"] == instance["backend_id"] and q["owner"] == OWNER, "IDENTITY")
    cid = uid(q["client_id"])
    path = private(ROOT/"clients") / (cid+".json")
    require(re.fullmatch("[0-9a-f]{64}", q["proof"]), "IDENTITY")
    digest = sha(q["proof"].encode())
    if not path.exists():
        require(op == "pair", "IDENTITY")
        save(path, dict(client_id=cid, created=int(time.time()), status="pending", digest=digest))
    row = load(path)
    require(row["client_id"] == cid and hmac.compare_digest(row["digest"], digest), "IDENTITY")
    require(row["status"] != "revoked", "REVOKED")
    require(op == "pair" or row["status"] == "active", "PENDING")
    if op == "revoke":
        row["status"] = "revoked"
        save(path, row, replace=True)
    return row["status"]


def spec(q):
    item = {k: q[k] for k in SPEC}
    uid(item["request_id"])
    for field in ("input_sha256", "eps_sha256"):
        require(re.fullmatch("[0-9a-f]{64}", item[field]), "HASH")
    require((item["engine"], item["precision"]) in (
        ("remote.gpu", "fp32"), ("remote.cpu", "fp32"), ("remote.cpu", "fp64")), "UNSUPPORTED")
    return item


def accept(q, op, instance, actor):
    origin = ""
    if op == "clone":
        origin = uid(q["task_id"])
        old = Journal(private(ROOT/"tasks")/origin, instance, actor)
        source = private(old.path/"bundle")
        fields = spec(dict(old.task, request_id=uid(q["request_id"])))
    elif op == "submit-local":
        source = private(q["source"])
        fields = spec(q)
    else:
        fields = spec(q)
    rid = task_id(instance, fields["request_id"])
    run = private(ROOT/"tasks")/rid
    if os.path.lexists(run):
        existing = Journal(run, instance, actor)
        require(spec(existing.task) == fields and existing.task["parent"] == origin, "CONFLICT")
        return dict(task=refresh(existing))
    if op == "stage":
        stage = private(ROOT/"uploads")/str(uuid.uuid4())
        stage.mkdir()
        save(stage/"reservation.json", dict(actor=actor, **fields))
        return dict(stage=stage.relative_to(HOME).as_posix())
    if op == "submit":
        source = private(ROOT/"uploads") / uid(q["stage"].split("/")[-1])
        require(source.relative_to(HOME).as_posix() == q["stage"] and
                load(private(source)/"reservation.json") == dict(actor=actor, **fields), "CONFLICT")
    raw = read(source/"input.json")
    eps = read(source/"eps.bin", 64*MIB)
    require(sha(raw) == fields["input_sha256"] and sha(eps) == fields["eps_sha256"], "HASH")
    total = bundle.validate(raw, eps, fields)
    temp = private(ROOT/"staging")/str(uuid.uuid4())
    temp.mkdir()
    (temp/"events").mkdir()
    (temp/"bundle").mkdir()
    save(temp/"bundle/input.json", raw)
    save(temp/"bundle/eps.bin", eps)
    gpu = fields["engine"] == "remote.gpu"
    intent = scheduler.prepare(temp, rid, gpu)
    target = dict(engine=fields["engine"], precision=fields["precision"], profile="backend-v1",
                  device_index=0 if gpu else None)
    request = dict(v=2, id=fields["request_id"], op="launch",
                   body=dict(run_id=rid, target=target, input_sha256=fields["input_sha256"],
                             ticket="", bundle="bundle"))
    save(temp/"request.json", request)
    for name, digest in load(RELEASE/"manifest.json")["files"].items():
        if name.startswith("local/") or name == "node.py":
            raw = read(RELEASE/name, 8*MIB)
            require(sha(raw) == digest, "HASH")
            (temp/name).parent.mkdir(parents=True, exist_ok=True)
            save(temp/name, raw)
    intent["files"] = {x.relative_to(temp).as_posix(): sha(read(x, 64*MIB))
                       for x in temp.rglob("*") if x.is_file()}
    for name in intent["files"]:
        (temp/name).chmod(0o400)
    save(temp/"intent.json", intent)
    (temp/"intent.json").chmod(0o400)
    accepted = int(time.time())
    task = dict(**fields, parent=origin, task_id=rid, backend_id=instance["backend_id"], owner=OWNER,
                version=VERSION, release=RELEASE.name, intent_sha256=sha(encode(intent)),
                accepted=accepted, attempt=accepted, revision=1, slurm="UNKNOWN", job_id="",
                submit_time="", start_time="", step=0, total=total, terminal=False, exit="",
                solver_exit=None, integrity="pending", control="none", evidence="UNKNOWN")
    Journal(temp, instance, actor, initial=task)
    # The existence of this directory is the one-way fence. No retry can reach sbatch.
    temp.rename(run)
    sync_dir(run.parent)
    j = Journal(run, instance, actor)
    try:
        job_id = scheduler.submit(run, intent)
    except scheduler.Stop as exc:
        reason = str(exc)
        j.add("submission_uncertain" if reason == "UNKNOWN" else "precheck_failed",
              dict(evidence=reason, terminal=reason != "UNKNOWN",
                   slurm="UNKNOWN" if reason == "UNKNOWN" else "NOT_SUBMITTED"), bump=True)
    else:
        j.add("receipt", dict(job_id=job_id, slurm="SUBMITTED"), bump=True)
    return dict(task=refresh(j))


def refresh(j):
    old = j.task
    t = dict(old)
    run = j.path
    if not t["terminal"]:
        try:
            live = scheduler.inspect_job(run, load(run/"intent.json"), t["job_id"], t["attempt"])
            for field in ("job_id", "submit_time", "start_time"):
                require(not t[field] or t[field] == live[field], "STALE")
            t.update(live, evidence="confirmed")
        except (scheduler.Stop, Refused) as exc:
            t.update(evidence=str(exc), slurm="UNKNOWN")
    if t["slurm"] != "NOT_SUBMITTED":
        try:
            rows = bundle.worker_rows(run, t)
            step = next((e["body"]["step"] for e in reversed(rows) if e["type"] == "progress"), 0)
            require(step >= t["step"], "GAP")
            t["step"] = step
            if (run/"exit.json").exists():
                x = load(run/"exit.json")
                require(x["run_id"] == t["task_id"] and x["job_id"] == t["job_id"], "OWNER")
                t.update(solver_exit=x.get("launch_exit"), node_exit=x["code"], error=x.get("error",""))
            if t["terminal"] and t["slurm"] == "COMPLETED":
                inventory = bundle.verify(run, t, rows)
                digest = sha(encode(inventory))
                require(t.get("inventory_sha256", digest) == digest, "HASH")
                t.update(integrity="verified", inventory_sha256=digest, error="")
            elif t["terminal"]:
                t["integrity"] = "unavailable"
        except (OSError, ValueError, KeyError, TypeError, Refused) as exc:
            t.update(integrity="failed", error=str(exc) if isinstance(exc, Refused) else "INCOMPLETE")
    if old != t:
        changed = any(old[k] != t[k] for k in ("job_id","slurm","submit_time","start_time","terminal"))
        j.add("observed", t, bump=changed)
    return j.task


def control(j, q):
    t = refresh(j)
    require(type(q["revision"]) is int and all(q[k] == t[k] for k in GUARDS)
            and t["control"] == "none" and t["evidence"] == "confirmed" and
            not t["terminal"] and t["job_id"] and t["submit_time"], "STALE")
    j.add("cancel_intent", dict(control="cancel_pending"), bump=True)
    try:
        scheduler.cancel(j.path, load(j.path/"intent.json"), t["job_id"], t["attempt"],
                         t["submit_time"], t["start_time"])
    except scheduler.Stop as exc:
        j.add("cancel_uncertain" if str(exc) == "UNKNOWN" else "cancel_rejected",
              dict(control="cancel_pending" if str(exc) == "UNKNOWN" else "none"), bump=True)
        raise
    j.add("cancel_requested", dict(control="cancel_requested"), bump=True)
    return dict(task=j.task)


def dispatch(q, instance, actor):
    op = q["op"]
    if op == "hello":
        return dict(version=VERSION, release=RELEASE.name,
                    adapter_sha256=sha(read(RELEASE/"local/adapter.json")))
    if actor != "cli":
        status = client(q, instance, op)
        if op in ("pair", "revoke"):
            return dict(status=status, client_id=actor)
    if op in ("approve", "deny"):
        path = private(ROOT/"clients")/(uid(q["client_id"])+".json")
        row = load(path)
        require(row["status"] in ("pending", "active"), "REVOKED")
        row["status"] = "active" if op == "approve" else "revoked"
        save(path, row, replace=True)
        return dict(status=row["status"], client_id=row["client_id"])
    if op == "clients":
        return dict(clients=[{k:v for k,v in load(f).items() if k in ("created","status","client_id")}
                             for f in sorted(private(ROOT/"clients").glob("*.json"))])
    if op == "audit":
        return dict(audit=[load(f) for f in sorted(private(ROOT/"audit").glob("*.json"))[-100:]])
    if op == "doctor":
        manifest = load(RELEASE/"manifest.json")
        for name, digest in manifest["files"].items():
            require(sha(read(RELEASE/name, 8*MIB)) == digest, "HASH")
        return dict(capabilities=scheduler.capabilities(), release=RELEASE.name, version=VERSION,
                    installation="verified", entries=len(manifest["files"]))
    if op == "capabilities":
        return dict(capabilities=scheduler.capabilities())
    if op in ("submit-local","submit","stage","clone"):
        return accept(q, op, instance, actor)
    if op == "list":
        tasks, failures = [], []
        for directory in private(ROOT/"tasks").iterdir():
            try:
                uid(directory.name)
                j = Journal(directory, instance, actor)
                tasks.append(j.task if j.task["terminal"] else refresh(j))
            except (OSError, Refused, ValueError, KeyError, TypeError):
                failures.append(directory.name)
        return dict(tasks=sorted(tasks, key=lambda t:t["accepted"], reverse=True), damaged=failures)
    j = Journal(private(ROOT/"tasks")/uid(q["task_id"]), instance, actor)
    if op == "cancel":
        try:
            return control(j, q)
        except (Refused, scheduler.Stop) as e:
            j.add("control_denied", reason=str(e))
            raise
    if op in ("events","logs"):
        rows = j.rows if op == "events" else bundle.worker_rows(j.path, j.task)
        after = q.get("after",0)
        require(type(after) is int and 0 <= after <= len(rows), "GAP")
        return dict(events=rows[after:after+64], more=len(rows) > after+64)
    if op in ("attach","detach"):
        j.add(op, connection="attached" if op == "attach" else "detached")
    if op in ("attach","status","detach"):
        return dict(task=refresh(j) if op != "detach" else j.task)
    if op == "fetch":
        t = refresh(j)
        require(t["integrity"] == "verified", "INCOMPLETE")
        files = bundle.verify(j.path, t, bundle.worker_rows(j.path,t))
        require(sha(encode(files)) == t["inventory_sha256"], "HASH")
        return dict(task=t, dir=j.path.relative_to(HOME).as_posix(), files=files)
    raise Refused("UNSUPPORTED")


def handle(q, cli=False):
    with locked():
        inst = identity()
        op, actor, fields = "invalid", "cli" if cli else "unknown", {}
        try:
            require(type(q) is dict and type(q.get("v")) is int and q["v"] == 1, "PROTOCOL")
            require(q["op"] in OPS or (cli and q["op"] in ADMIN), "UNSUPPORTED")
            op = q["op"]
            if not cli and op != "hello":
                actor = uid(q["client_id"])
            for key in ("task_id","request_id","client_id"):
                if key in q:
                    fields[key] = uid(q[key])
            result = dispatch(q, inst, actor)
        except Exception as e:
            code = str(e) if isinstance(e, (Refused, scheduler.Stop)) else (
                "INCOMPLETE" if isinstance(e, OSError) else "UNSUPPORTED")
            audit(op, actor, code, **fields)
            if isinstance(e,bundle.MaterialRefusal):
                return dict(ok=False, v=1, error=code, detail=e.detail)
            return dict(ok=False, v=1, error=code)
        audit(op, actor, "ok", **fields)
        return dict(ok=True, v=1, backend_id=inst["backend_id"], owner=OWNER, **result)
