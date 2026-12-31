"""Slurm controller for a separately provisioned, pinned four-GPU ring preset."""
import base64
import datetime as dt
from functools import lru_cache
import hashlib
import io
import json
import math
import os
from pathlib import Path
import re
import secrets
import stat
import subprocess
import sys
import time
import zipfile

if __package__:
    from . import preset_protocol as wire
else:
    if sys.flags.isolated:
        sys.path.insert(0, str(Path(__file__).absolute().parent.resolve()))
    import preset_protocol as wire

# Resolve the directory, not a manager.py symlink into a versioned release.
ROOT = Path(__file__).absolute().parent.resolve()
JOB, MIB = wire.JOB, wire.MIB
INTENT_VERSION = 2
FINAL = {"COMPLETED", "FAILED", "TIMEOUT", "CANCELLED", "OUT_OF_MEMORY", "PREEMPTED",
         "BOOT_FAIL", "DEADLINE", "NODE_FAIL", "REVOKED", "SUBMIT_FAILED", "SPECIAL_EXIT"}


def require(condition, text):
    if not condition:
        raise RuntimeError(text)


def identity():
    import pwd
    return pwd.getpwuid(os.getuid()).pw_name, os.getuid()


def reply(text, state, job="", ok=True, **extra):
    return dict(ok=ok, text=text, state=state, id=job, **extra)


class NotStarted(OSError):
    """No scheduler process was created."""


def command(*args, cwd=None, timeout=12):
    # Never inherit a user's default sbatch options, filters or output format.
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("SBATCH_", "SQUEUE_", "SACCT_", "SCANCEL_", "TUBE_LARGE_"))
           and k != "TUBE_PRESET_SHA256"}
    env.update(LC_ALL="C.UTF-8", SLURM_TIME_FORMAT="standard")
    try:
        child = subprocess.Popen(args, cwd=cwd, env=env, stdin=subprocess.DEVNULL,
                                 stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                 encoding="utf-8", errors="replace")
    except OSError as exc:
        raise NotStarted(str(exc)) from exc
    try:
        with child:
            try:
                stdout, stderr = child.communicate(timeout=timeout)
            except BaseException:
                child.kill()
                raise
    except OSError as exc:
        # A failed read, kill or pipe close does not undo the launch.
        raise subprocess.SubprocessError("调度进程已启动，读取回执失败") from exc
    if child.returncode:
        raise subprocess.CalledProcessError(child.returncode, args, output=stdout, stderr=stderr)
    return stdout.strip()


def publish(move, destination):
    # The Windows offline harness can briefly lose rename access. Retry only
    # the same atomic operation, never a journal write or scheduler command.
    for attempt in range(6):
        try:
            move(destination)
            return
        except PermissionError as exc:
            if getattr(exc, "winerror", None) not in (5, 32, 33) or attempt == 5:
                raise
            time.sleep(0.01 * 2**attempt)


def journal_bytes(data):
    return json.dumps(data, ensure_ascii=False, sort_keys=True, allow_nan=False).encode("utf-8")


def save(path, data):
    payload = journal_bytes(data)
    tmp = path.with_name("." + path.name + "-" + secrets.token_hex(6))
    with tmp.open("xb") as out:
        out.write(payload)
        out.flush()
        os.fsync(out.fileno())
    publish(tmp.replace, path)
    sync_directory(path.parent)


def sync_directory(directory):
    d = os.open(str(directory), os.O_RDONLY)
    try:
        os.fsync(d)
    finally:
        os.close(d)


class LogShortRead(OSError):
    """The open log shrank after its read window was selected."""


def read_bounded(path, limit, tail):
    """Return bytes and whether the start of a log was omitted."""
    require(path.is_file() and not path.is_symlink(), "不是普通文件 " + path.name)
    with path.open("rb") as f:
        if tail:
            # Both the archive name and the read window describe this open
            # file at fstat. Bytes appended later belong to the next request.
            end = os.fstat(f.fileno()).st_size
            start = max(0, end - limit)
            f.seek(start)
            data = f.read(end - start)
            if len(data) != end - start:
                raise LogShortRead(path.name + " 在读取时缩短，本次已跳过，请刷新重试。")
            return data, start > 0
        data = f.read(limit + 1)
    require(len(data) <= limit, path.name + " 过大")
    return data, False


def read(path, limit=2*MIB, tail=False):
    return read_bounded(path, limit, tail)[0]


@lru_cache(maxsize=1)
def site():
    config = wire.object_from(read(ROOT / "site.json", 16384))
    require(set(config) == {"doctor", "partition", "gpu_type", "preset_sha256"},
            "请在部署目录配置 site.json")
    for field in ("partition", "gpu_type"):
        require(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}", config[field]),
                "分区或卡型配置无效")
    require(re.fullmatch(r"(?:[A-Za-z0-9_][A-Za-z0-9_.-]*/)+tubectl", config["doctor"]),
            "请配置相对主目录的 tubectl 路径")
    require(re.fullmatch(wire.PIN, config["preset_sha256"]), "请核对预设版本摘要")
    return config


def release():
    root = (ROOT / "current").resolve(strict=True)
    require(root.is_relative_to(ROOT) and root != ROOT and root.is_dir(),
            "需在整圆预设目录内指定冻结版本")
    _, stamp = verify_release(root, site()["preset_sha256"])
    require(os.access(root / "job.sh", os.X_OK), "站点作业脚本缺少执行权限")
    return root, stamp


def verify_release(root, expected):
    """Both local packaging and the server use the exact same allowlist."""
    manifest = read(root / "SHA256SUMS")
    stamp = hashlib.sha256(manifest).hexdigest()
    require(stamp == expected, "冻结版本与核定摘要不符")
    files = {}
    required = {"job.sh", "model.py", "pair.py", "ring.py", "run_case.py", "manager.py"}
    required.update("tube_fdtd/" + s for s in (
        "__init__.py", "core.py", "cuda.py", "geometry.py", "modes.py",
        "monitors.py", "pml.py", "probe.py", "wide_slab.py", "yee.cu"))
    for line in manifest.decode("utf-8-sig").splitlines():
        if not line.strip():
            continue
        m = re.fullmatch(r"([a-fA-F0-9]{64}) [ *](.+)", line)
        require(m, "SHA256SUMS 格式错误")
        path = root / m[2]
        require(m[2] in required and m[2] not in files and path.resolve() == path,
                "冻结目录包含无效路径")
        files[m[2]] = read(path, 16*MIB)
        require(hashlib.sha256(files[m[2]]).hexdigest() == m[1].lower(),
                "冻结文件摘要不符 " + path.name)
    require(files.keys() == required, "预设文件清单不完整")
    files["SHA256SUMS"] = manifest
    return files, stamp


def allocation():
    result = wire.object_from(command(str(Path.home() / site()["doctor"]), "doctor", timeout=22))
    caps = result["capabilities"]
    require(result.get("ok") is True and result.get("installation") == "verified"
            and caps.get("scheduler", "slurm") == "slurm" and caps.get("slurm_managed", True) is True
            and caps["partition"] == site()["partition"] and caps["gpu_type"] == site()["gpu_type"],
            "Slurm 环境未通过核验")
    require(caps["available"] is True and all(type(caps[k]) is int
            for k in ("remaining", "queue_size", "active")) and caps["remaining"] >= 4
            and caps["queue_size"] == caps["active"] == 0 and caps["queue"] == [],
            "四卡配额或用户队列尚未空闲")
    nodes = caps["four_gpu_candidates"] if "four_gpu_candidates" in caps else caps["candidates"]
    options = [c for c in nodes if all(type(c[k]) is int for k in ("cards", "cpus", "free_mib"))
               and c["cards"] >= 4 and c["cpus"] >= 4
               and c["free_mib"] >= 34000 and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", c["node"])]
    if not options and "four_gpu_candidates" not in caps and caps.get("nodes", len(nodes)) > len(nodes):
        raise RuntimeError("旧服务展示的候选节点不完整，无法核实四卡单节点")
    require(options, "没有同时满足四卡、四核和 34000 MiB 空闲内存的单节点")
    account = caps.get("account")
    require(isinstance(account, str) and re.fullmatch(wire.ACCOUNT, account),
            "站点诊断缺少核准账户，请更新服务后再提交")
    require(not command("squeue", "--me", "--array", "-h", "-o", "%i"), "用户队列刚有新任务")
    selected = max(options, key=lambda c: (c["free_mib"], c["cards"], c["cpus"]))
    return selected["node"], account


def accounting_start(when):
    require(type(when) in (int, float) and math.isfinite(when) and when >= 0, "提交时间无效")
    try:
        return dt.datetime.fromtimestamp(max(0, when - 120)).isoformat(timespec="seconds")
    except (ValueError, OverflowError, OSError) as exc:
        raise RuntimeError("提交时间超出调度查询范围") from exc


def submitted_datetime(value):
    # Slurm's standard SubmitTime includes a time of day. fromisoformat()
    # alone also accepts a bare date and supplies midnight.
    require(isinstance(value, str) and re.match(r"[0-9]{4}-[0-9]{2}-[0-9]{2}[T ][0-9]{2}:[0-9]{2}:[0-9]{2}", value),
            "作业提交时间格式无效")
    try:
        return dt.datetime.fromisoformat(value)
    except ValueError as exc:
        raise RuntimeError("作业提交时间格式无效") from exc


def load_run(path, *, pending=False):
    name, uid = identity()
    require(path.resolve() == path and path.stat().st_uid == uid, "任务目录归属不符")
    # json.loads(bytes) also accepts UTF-16 and passes through invalid UTF-8
    # surrogates. Decode strictly first, retaining support for a UTF-8 BOM.
    row = wire.object_from(read(path / "intent.json").decode("utf-8-sig"))
    # Reconciliation writes back the entire object, including unknown fields.
    # Catch non-finite numbers and unpaired escapes before selecting this run.
    journal_bytes(row)
    if pending:
        # A crash before rename can leave a complete intent pointing at the
        # future run directory. No scheduler call precedes that rename.
        target = Path(row["run"])
        require(path.name == ".pending-" + row["label"] and target.parent == path.parent
                and re.fullmatch(r"[0-9]+_ring_[a-f0-9]{16}", target.name)
                and row["state"] == "SUBMITTING" and not row["id"]
                and not any(k in row for k in ("published", "submitted", "cancel_requested", "cancel_status",
                                               "receipt_fragment", "exit", "error")),
                "临时目录与未发布的意图不符")
        path = target
    # Unversioned journals predate mandatory account binding. A damaged new
    # intent may not silently fall back to the older cancellation rules.
    if "intent_version" in row:
        require(type(row["intent_version"]) is int and row["intent_version"] == INTENT_VERSION
                and "account" in row, "任务记录版本或核准账户缺失")
    require(row["user"] == name
            and row["uid"] == uid and row["run"] == str(path)
            and re.fullmatch(wire.LABEL, row["label"]) and re.fullmatch(wire.PIN, row["sha256"])
            and (row["id"] == "" or re.fullmatch(JOB, row["id"]))
            and row["label"] == path.name.split("_", 1)[1], "任务路径或所有者不符")
    require(isinstance(row["node"], str) and isinstance(row["state"], str) and row["state"]
            and (row["id"] or row["state"] in {"SUBMITTING", "SUBMIT_FAILED", "UNKNOWN"})
            and ("receipt_fragment" not in row or re.fullmatch(JOB, row["receipt_fragment"]))
            and ("account" not in row or re.fullmatch(wire.ACCOUNT, row["account"]))
            and type(row.get("cancel_requested", False)) is bool
            and row.get("cancel_status") in (None, "not_sent", "uncertain", "sent")
            and (not row.get("cancel_status")
                 or row.get("cancel_requested") is (row["cancel_status"] != "not_sent"))
            and isinstance(row.get("error", ""), str)
            and isinstance(row.get("exit", ""), str),
            "任务记录不完整")
    # Reserve room in status.txt for progress, the run path and diagnostics.
    fields = ("state", "node", "exit", "error")
    require(sum(len(row.get(k, "").encode("utf-8")) for k in fields) <= wire.METADATA_BYTES // 2,
            "任务状态文字超限")
    if "submitted" in row:
        # Only validate structure here. A different, valid timestamp is an
        # identity conflict for inspect(), never a reason to skip a job.
        submitted_datetime(row["submitted"])
    if row["state"] not in FINAL:
        accounting_start(row["time"])
        require(Path(row["release"]).is_absolute(), "版本目录不完整")
    return row


def inspect(path, r):
    if r["state"] in FINAL:
        return r
    name = r["label"]
    # A lost sbatch response is reconciled by unique name, user and workdir.
    live = command("squeue", "--me", "--name=" + name, "-h", "-o", "%i").splitlines()
    require(len(live) <= 1, "多个作业同名，停止控制")
    if live:
        jid = live[0].strip()
        require(re.fullmatch(JOB, jid) and r["id"] in ("", jid), "作业号不符")
        line = command("scontrol", "show", "job", jid, "-o")
        require(len(line.splitlines()) == 1, "作业记录不唯一")
        # scontrol -o prints a single line. Values such as WorkDir can contain
        # spaces. Split only before a new key, and reject ambiguous ownership.
        fields = {}
        for field in re.split(r"\s+(?=[^\s=]+=)", line.strip()):
            key, sep, value = field.partition("=")
            require(sep and key not in fields, "调度字段缺失或重复，停止控制")
            fields[key] = value
        expected = {"JobId": jid, "JobName": name, "Partition": site()["partition"], "WorkDir": str(path),
                    "UserId": "%s(%s)" % (r["user"], r["uid"]), "Restarts": "0"}
        script = str(Path(r["release"]) / "job.sh")
        require(all(fields.get(k) == v for k, v in expected.items())
                and fields.get("Command") == script, "Slurm 归属、目录或作业脚本不符")
        state, submitted = fields["JobState"], fields["SubmitTime"]
        code = fields.get("ExitCode", "")
        account = fields.get("Account")
    else:
        since = accounting_start(r["time"])
        rows = command("sacct", "-XnPD", "--name=" + name, "-u", r["user"], "-S", since,
                       "--format=JobIDRaw,JobName,User,UID,WorkDir,State,Partition,ExitCode,Submit,Restarts,Account").splitlines()
        if not rows:
            return dict(r, state="UNKNOWN")
        require(len(rows) == 1, "Slurm 账本记录不唯一")
        jid, label, owner, uid, folder, raw, part, code, submitted, restarts, *extra = rows[0].split("|")
        account = extra[0] if extra else None
        require(re.fullmatch(JOB, jid) and r["id"] in ("", jid)
                and (label, owner, uid, folder, part, restarts) ==
                (name, r["user"], str(r["uid"]), str(path), site()["partition"], "0"), "Slurm 账本归属不符")
        state = raw.split()[0]
    require(-30 <= submitted_datetime(submitted).timestamp() - r["time"] <= 120
            and r.get("submitted", submitted) == submitted, "作业提交时间不符")
    # Legacy intents predate account binding. A new intent must never become
    # final (or controllable) based on an unverified accounting record.
    if "account" in r and account != r["account"]:
        return dict(r, state="UNKNOWN", error="调度记录缺少核准账户或账户不符，暂停控制。")
    updated = dict(r, id=jid, state=state, submitted=submitted, exit=code if state in FINAL else "")
    if updated != r:
        save(path / "intent.json", updated)
    return dict(updated, live=bool(live))


def check_progress_values(value, remaining=64):
    # The nesting tolerated by json.loads varies between Python runtimes.
    require(remaining > 0, "进度记录嵌套过深")
    # JSON escape sequences can introduce unpaired surrogates in keys and
    # values even when the original bytes are valid UTF-8.
    if isinstance(value, dict):
        for key in value:
            key.encode("utf-8")
    for child in value.values() if isinstance(value, dict) else value:
        if isinstance(child, (dict, list)):
            check_progress_values(child, remaining - 1)
        elif isinstance(child, str):
            child.encode("utf-8")
        elif isinstance(child, float):
            # json.loads accepts NaN and Infinity and may overflow to infinity.
            require(math.isfinite(child), "进度数值无效")


def optional_progress(path):
    """Read once so status and the summary archive refer to the same bounded bytes."""
    file = path / "progress.json"
    try:
        if not file.exists() and not file.is_symlink():
            return "", None
        raw = read(file)
        value = wire.object_from(raw.decode("utf-8-sig"))
        check_progress_values(value)
        step, total = (value.get(k, 0) for k in ("step", "steps"))
        require(all(type(n) is int and 0 <= n < 2**63 for n in (step, total)), "步数无效")
        times = [0 if t is None else t for t in map(value.get, ("ps", "elapsed_s", "eta_s"))]
        require(all(type(n) in (float, int) and math.isfinite(n) for n in times), "时间无效")
        phase, message = (value.get(k, "") for k in ("phase", "message"))
        require(isinstance(phase, str) and isinstance(message, str), "进度文字无效")
        text = ("\n%s  %d/%d 步  %.5g ps\n已用 %.1f s  预计剩余 %.1f s\n%s" %
                (phase[:256], step, total, *times, message[:2000]))
        return text, raw
    except (OSError, RuntimeError, ValueError, TypeError, OverflowError):
        return "\n进度异常，已跳过 progress.json。作业状态以调度记录为准。", None


def progress(path, r, detail=None):
    line = "整圆预设  作业 %s  %s  %s" % (r["id"] or "待核验", r["state"], r["node"])
    if r.get("exit"):
        line += "  退出码 " + r["exit"]
    if r["state"] == "UNKNOWN":
        line += "\n调度记录待核实，禁止重复提交。"
        if not r["id"] and r.get("receipt_fragment"):
            line += "\n提交回执可能截断，数字片段 %s 仅供诊断。" % r["receipt_fragment"]
    if r["state"] not in FINAL:
        if r.get("cancel_status") == "sent":
            line += "\n取消命令已受理，等待调度终态。"
        elif r.get("cancel_requested"):
            line += "\n取消回执不明，请核对调度记录，禁止重复取消。"
        elif r.get("cancel_status") == "not_sent":
            line += "\n取消命令未启动。修复命令环境并刷新后可手动重试。"
    if r.get("error"):
        line += "\n" + r["error"]
    line += optional_progress(path)[0] if detail is None else detail
    return line + "\n" + str(path)


def submission_blocker(records, stamp):
    """The status preview and locked submission must agree about prior attempts."""
    for path, old in records:
        row = old if old["state"] in FINAL else inspect(path, old)
        if row["sha256"] == stamp or row["state"] not in FINAL:
            return path, row
    return None


def receipt_text(output):
    # TimeoutExpired can carry bytes even when the process uses text mode.
    if isinstance(output, bytes):
        return output.decode("utf-8", "replace")
    return output or ""


def receipt_job(output, *, partial=False):
    # Any abnormal exit can leave a numeric prefix. Require an actual ID
    # delimiter on the same line before constraining reconciliation.
    match = re.fullmatch(rf"({JOB})(;[A-Za-z0-9_.-]*)?(\r?\n)?", receipt_text(output))
    if match and ((partial and not (match[2] or match[3])) or (not partial and match[2] == ";")):
        return ""
    return match[1] if match else ""


def submission_rejected(exc):
    # Generic transport errors also start with "Batch job submission failed".
    # Only a specific refusal without conflicting stdout is definitive.
    if exc.returncode <= 0 or (exc.stdout or "").strip():
        return False
    reason = (exc.stderr or "").strip()
    if reason == "rejected":
        return True
    prefix = "sbatch: error: Batch job submission failed: "
    return reason.startswith(prefix) and reason[len(prefix):] in {
        "Invalid account or account/partition combination specified",
        "Invalid partition name specified",
        "Requested node configuration is not available",
        "Job violates accounting/QOS policy (job submit limit, user's size and/or time limits)",
    }


def submit(runs, records):
    root, stamp = release()
    require(os.environ.get("TUBE_PRESET_SHA256", stamp) == stamp, "请求的预设版本不一致")
    previous = submission_blocker(records, stamp)
    if previous:
        path, r = previous
        if r["sha256"] == stamp:
            return reply("该版本已有提交记录，未重复提交。\n" + progress(path, r),
                         r["state"], r["id"], r["state"] not in {"UNKNOWN", "SUBMIT_FAILED"})
        return reply("已有活跃或待核实作业。\n" + progress(path, r), r["state"], r["id"], False)
    selected, account = allocation()
    require(os.environ.get("TUBE_LARGE_ACCOUNT", account) == account,
            "核准账户已变更，请刷新后重新确认")
    require(release() == (root, stamp), "预设在核对资源时发生变化，请刷新")
    user, uid = identity()
    label = "ring_" + secrets.token_hex(8)
    path = runs / (str(time.time_ns()) + "_" + label)
    pending = runs / (".pending-" + label)
    pending.mkdir(mode=0o700)
    r = dict(intent_version=INTENT_VERSION, time=time.time(), label=label, user=user, uid=uid, run=str(path),
             release=str(root), sha256=stamp, node=selected, account=account, state="SUBMITTING", id="")
    # No scheduler command can run before the complete intent is visible.
    save(pending / "intent.json", r)
    publish(pending.rename, path)
    sync_directory(runs)
    # An empty or lost reply can leave the intent otherwise identical to a
    # staging record. Persist publication before sbatch can have side effects.
    r["published"] = True
    save(path / "intent.json", r)
    try:
        answer = command("sbatch", "--parsable", "--nodes=1", "--ntasks=1", "--cpus-per-task=4",
                         "--no-requeue", "--account=" + account, "--qos=normal", "--mem=32G", "--time=36:00:00",
                         "--partition=" + site()["partition"], "--job-name=" + label, "--chdir=" + str(path),
                         "--output=job.log", "--error=job.log", "--gres=gpu:" + site()["gpu_type"] + ":4",
                         "--nodelist=" + selected, str(root / "job.sh"), str(root), cwd=path)
        job = receipt_job(answer)
        if not job:
            return reply("提交回执格式不明，请刷新状态核对，勿重复提交。", "UNKNOWN", ok=False)
    except (NotStarted, subprocess.CalledProcessError, subprocess.TimeoutExpired) as exc:
        if not isinstance(exc, NotStarted) and (
                isinstance(exc, subprocess.TimeoutExpired) or not submission_rejected(exc)):
            # A hint constrains subsequent reconciliation. Only inspect() can
            # establish ownership, account, submission time and live status.
            output = receipt_text(exc.stdout)
            hint = receipt_job(output, partial=True)
            if hint:
                r["id"] = hint
            elif re.fullmatch(JOB, output):
                r["receipt_fragment"] = output
            if hint or "receipt_fragment" in r:
                save(path / "intent.json", r)
            if isinstance(exc, subprocess.TimeoutExpired):
                raise
            return reply("sbatch 回执不明，请刷新状态核对，勿重复提交。", "UNKNOWN", hint, ok=False)
        reason = ("sbatch 未启动，未发出提交请求。" if isinstance(exc, NotStarted)
                  else (exc.stderr or "sbatch 失败")[:600])
        r.update(state="SUBMIT_FAILED", error=reason)
        save(path / "intent.json", r)
        return reply(progress(path, r), r["state"], ok=False)
    r.update(id=job, state="SUBMITTED")
    save(path / "intent.json", r)
    try:
        checked = inspect(path, r)
    except (OSError, RuntimeError, KeyError, ValueError, subprocess.SubprocessError):
        checked = dict(r, state="UNKNOWN", error="已收到作业号，尚未核实调度记录及账户。")
    return reply(progress(path, checked), checked["state"], job, ok=checked["state"] != "UNKNOWN",
                 preset_sha256=stamp, run_label=label)


def export(path, r, text, snapshot=None):
    buf = io.BytesIO()
    listing = {key: [] for key in wire.LISTS}
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as archive:
        left = wire.SUMMARY_BYTES
        for name in wire.FILES:
            if name == "progress.json":
                detail, data = snapshot if snapshot is not None else optional_progress(path)
                if data is None or len(data) > left:
                    listing["skipped" if detail else "missing"].append(name)
                else:
                    archive.writestr(name, data)
                    listing["included"].append(name)
                    left -= len(data)
                continue
            file = path / name
            if not file.is_file() or file.is_symlink():
                listing["missing"].append(name)
                continue
            log = name in wire.LOGS
            limit = wire.limit_for(name, left)
            if not log and file.stat().st_size > limit:
                listing["skipped"].append(name)
                continue
            try:
                data, truncated = read_bounded(file, limit, tail=log)
            except LogShortRead as exc:
                listing["skipped"].append(name)
                text += "\n" + str(exc)
                continue
            if truncated and not limit:
                listing["skipped"].append(name)
                continue
            target = name + ".tail" if truncated else name
            listing["truncated" if truncated else "included"].append(name)
            archive.writestr(target, data)
            left -= len(data)
        archive.writestr("status.txt", text + "\n")
        archive.writestr("manifest.json", json.dumps(listing, sort_keys=True))
    blob = buf.getvalue()
    return reply(text, r["state"], r["id"], name="ring-" + path.name + ".zip",
                 run_label=r.get("label", ""), preset_sha256=r.get("sha256", ""),
                 physical_acceptance="not_performed",
                 payload=base64.b64encode(blob).decode(), sha256=hashlib.sha256(blob).hexdigest(),
                 **listing)


def idle_status():
    _, stamp = release()
    try:
        _, account = allocation()
    except (OSError, RuntimeError, KeyError, ValueError, TypeError, subprocess.SubprocessError) as exc:
        return reply("当前版本尚无作业，资源尚未核实。 " + str(exc)[:300], "IDLE",
                     can_submit=False, preset_sha256=stamp)
    return reply("当前版本尚无作业，已核实单节点四卡资源。卡型 " + site()["gpu_type"]
                 + "  核准账户 " + account, "IDLE",
                 can_submit=True, preset_sha256=stamp, approved_account=account)


def cancel(path, r):
    # The lock covers both writes and the process launch. A crash between
    # writes, a timeout or a nonzero exit is ambiguous, never an automatic retry.
    intent = {k: v for k, v in r.items() if k != "live"}
    intent.update(cancel_requested=True, cancel_status="uncertain")
    save(path / "intent.json", intent)
    filters = ["--user=" + r["user"], "--name=" + r["label"], "--partition=" + site()["partition"]]
    if "account" in r:
        filters.append("--account=" + r["account"])
    try:
        # The confirmed allocation can move from PENDING to RUNNING while the
        # command starts. Bind its identity, not a transient state filter.
        command("scancel", "--ctld", *filters, r["id"])
    except (NotStarted, FileNotFoundError, PermissionError):
        intent.update(cancel_requested=False, cancel_status="not_sent")
        save(path / "intent.json", intent)
        return reply(progress(path, intent), r["state"], r["id"], ok=False)
    except (OSError, subprocess.SubprocessError):
        return reply(progress(path, intent), r["state"], r["id"], ok=False)
    intent.update(cancel_status="sent")
    save(path / "intent.json", intent)
    return reply(progress(path, intent), "CANCEL_REQUESTED", r["id"])


def check_unlisted(path):
    # Never read through a link or silently lose deduplication when a run
    # is renamed. Ignore unrelated files and directories without an intent.
    mode = path.lstat().st_mode
    require(not stat.S_ISLNK(mode), "账本目录含未核实的链接")
    if not stat.S_ISDIR(mode):
        return
    try:
        (path / "intent.json").lstat()
    except FileNotFoundError:
        return
    require(path.name.startswith(".pending-"), "任务目录名称异常")
    load_run(path, pending=True)


def dispatch(args):
    op, job = wire.arguments(args)
    site()
    runs = ROOT / "runs"
    runs.mkdir(mode=0o700, exist_ok=True)
    require(runs.resolve() == runs and runs.stat().st_uid == identity()[1], "运行目录归属不符")
    records, damaged = [], []
    for p in sorted(runs.iterdir(), reverse=True):
        try:
            if re.fullmatch(r"[0-9]+_" + wire.LABEL, p.name):
                records.append((p, load_run(p)))
            else:
                check_unlisted(p)
        except (OSError, RuntimeError, KeyError, TypeError, ValueError, OverflowError):
            damaged.append(ascii(p.name)[1:-1])
    warning = ""
    if damaged:
        warning = "账本有 %d 项待核实，暂停提交与取消。%s\n" % (len(damaged), "、".join(damaged[:3]))
        if op in ("submit", "cancel") or not records:
            return reply(warning, "UNKNOWN", ok=False)
        warning += "以下为最近一条可核实的记录。\n"
    if op == "submit":
        return submit(runs, records)
    if not records:
        require(op == "status", "暂无作业，请先查询状态")
        return idle_status()
    path, saved = records[0]
    r = inspect(path, saved)
    active = bool(not damaged and not r.get("cancel_requested") and r.get("live")
                  and r["state"] in ("PENDING", "RUNNING"))
    if op == "cancel":
        require(active and r["id"] == job and os.environ.get("TUBE_LARGE_RUN", r["label"]) == r["label"]
                and os.environ.get("TUBE_PRESET_SHA256", r["sha256"]) == r["sha256"],
                "仅可取消最近一次已核实且仍在排队或运行的整圆预设作业")
        return cancel(path, r)
    snapshot = optional_progress(path)
    text = warning + progress(path, r, snapshot[0])
    # Keep the latest job visible after a release change. Only a never-submitted
    # version with no outstanding attempts can obtain a new IDLE receipt.
    if (op == "status" and not damaged and r["state"] in FINAL
            and not submission_blocker([(path, r), *records[1:]], site()["preset_sha256"])):
        try:
            preview = idle_status()
        except (OSError, ValueError, RuntimeError) as exc:
            text += "\n新版本未通过核验，仍显示上一版作业。 " + str(exc)[:300]
        else:
            preview["text"] += "\n日志与摘要仍对应上一版作业。\n" + text
            return preview
    if op == "fetch":
        return export(path, r, text, snapshot)
    if op == "logs":
        log = path / "job.log"
        try:
            text += "\n" + (read(log, 16384, tail=True).decode("utf-8", "replace") if log.is_file()
                             else "尚无作业日志。")
        except LogShortRead as exc:
            text += "\n" + str(exc)
    return reply(text, r["state"], r["id"], preset_sha256=r["sha256"],
                 run_label=r["label"], can_cancel=active)


def main(args):
    import fcntl
    os.umask(0o077)
    with (ROOT / ".manager.lock").open("a+b") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return dispatch(args)


if __name__ == "__main__":
    try:
        result = main(sys.argv[1:])
    except BlockingIOError:
        result = reply("已有管理操作，请稍后刷新。", "BUSY", ok=False)
    except subprocess.CalledProcessError as exc:
        result = reply(Path(exc.cmd[0]).name + " 查询失败 " + (exc.stderr or "")[:400], "ERROR", ok=False)
    except subprocess.TimeoutExpired:
        result = reply("调度响应超时，请先查询状态。", "UNKNOWN", ok=False)
    except Exception as exc:
        result = reply(str(exc)[:800], "ERROR", ok=False)
    sys.stdout.buffer.write((json.dumps(result, ensure_ascii=False) + "\n").encode("utf-8"))
