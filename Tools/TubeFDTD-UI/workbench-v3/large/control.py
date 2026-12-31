"""Windows client for the separately installed four-GPU ring manager."""
import base64
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from threading import Timer
import zipfile

if __package__:
    from . import preset_protocol as wire
else:
    # The desktop starts this file with -I. Only add its verified directory.
    if sys.flags.isolated:
        sys.path.insert(0, str(Path(__file__).resolve().parent))
    import preset_protocol as wire

JOB, PIN, MIB = wire.JOB, wire.PIN, wire.MIB
LOGS, FILES = wire.LOGS, frozenset(wire.FILES)
OPTIONS = (
    "BatchMode=yes", "PreferredAuthentications=publickey", "PasswordAuthentication=no",
    "KbdInteractiveAuthentication=no", "ProxyCommand=none", "PermitLocalCommand=no",
    "RemoteCommand=none", "KnownHostsCommand=none", "StrictHostKeyChecking=yes",
    "UpdateHostKeys=no", "GlobalKnownHostsFile=none", "VerifyHostKeyDNS=no",
    "HostKeyAlias=tube-pinned", "UserKnownHostsFile=hosts", "HostKeyAlgorithms=ssh-ed25519",
    "ForwardAgent=no", "ForwardX11=no", "ClearAllForwardings=yes", "CanonicalizeHostname=no",
    "ControlMaster=no", "ControlPath=none", "ConnectTimeout=8", "ConnectionAttempts=1",
    "ServerAliveInterval=5", "ServerAliveCountMax=2", "RequestTTY=no", "LogLevel=ERROR",
)


def check(condition, message):
    if not condition:
        raise ValueError(message)


def home():
    return Path(os.environ["LOCALAPPDATA"]) / "TubeFDTD"


def config():
    folder = Path(os.environ["TUBEFDTD_PROFILES"]) if "TUBEFDTD_PROFILES" in os.environ else home() / "profiles"
    check(folder.is_absolute(), "请使用绝对路径配置站点目录")

    def load(name):
        path = folder / (name + ".json")
        check(path.is_file() and path.stat().st_size <= 65536, "请检查站点配置 " + path.name)
        return wire.object_from(path.read_bytes())

    cfg = load("large")
    cfg.setdefault("preset_sha256", "")
    check(set(cfg) == {"profile", "manager", "ed25519_key", "preset_sha256"}
          and all(isinstance(value, str) for value in cfg.values())
          and re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_-]{0,63}", cfg["profile"])
          and re.fullmatch(r"(?:[A-Za-z0-9_][A-Za-z0-9_.-]*/)+manager\.py", cfg["manager"])
          and (cfg["preset_sha256"] == "" or re.fullmatch(PIN, cfg["preset_sha256"])),
          "请核对 large.json 中的预设版本和管理器配置")
    profile = load(cfg["profile"])
    host, user, port = (profile.get(k) for k in ("host", "user", "port"))
    check(isinstance(host, str) and re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,252}", host)
          and ".." not in host and isinstance(user, str)
          and re.fullmatch(r"[a-zA-Z0-9_][a-zA-Z0-9._-]{0,63}", user)
          and type(port) is int and 1 <= port <= 65535, "请在站点配置中指定主机、端口和用户")
    key = base64.b64decode(cfg["ed25519_key"], validate=True)
    check(len(key) == 51 and key.startswith(b"\0\0\0\x0bssh-ed25519\0\0\0\x20"),
          "请在 large.json 中配置已核实的 Ed25519 主机公钥")
    digest = hashlib.sha256(key).digest()
    pin = "SHA256:" + base64.b64encode(digest).decode("ascii").rstrip("=")
    check(pin == profile.get("fingerprint"), "主机公钥与站点可信指纹不符")
    return dict(cfg, host=host, user=user, port=port)


def target_digest(cfg):
    # Bind a confirmation to the effective SSH destination, manager and preset.
    # No private key, ordinary pairing token or model enters the controller.
    destination = {k: v for k, v in cfg.items() if k not in ("expected_run", "expected_account")}
    return hashlib.sha256(json.dumps(destination, sort_keys=True).encode("ascii")).hexdigest()


def ssh(cfg, op, job=""):
    # The manager path and arguments are validated literals. No user scripts,
    # job input, profile contents or pairing material are forwarded to the host.
    program = Path(os.environ["SystemRoot"]) / "System32/OpenSSH/ssh.exe"
    check(program.is_absolute() and program.is_file(), "未安装系统 OpenSSH 客户端")
    command = "python3 -I -B ~/" + cfg["manager"] + " " + op
    if op == "submit":
        check(re.fullmatch(wire.ACCOUNT, cfg["expected_account"]), "核准账户无效")
        command = "TUBE_LARGE_ACCOUNT=" + cfg["expected_account"] + " " + command
    if op == "cancel":
        command += " " + job
    if op == "cancel" and cfg.get("expected_run"):
        command = "TUBE_LARGE_RUN=" + cfg["expected_run"] + " " + command
    if op == "submit" or (op == "cancel" and cfg.get("expected_run")):
        command = "TUBE_PRESET_SHA256=" + cfg["preset_sha256"] + " " + command
    args = [str(program), "-T", "-F", "none"]
    for option in OPTIONS:
        args.extend(["-o", option])
    args.extend(["-p", str(cfg["port"]), "-l", cfg["user"], cfg["host"], command])
    limit, timeout = (wire.FETCH_BYTES, 120) if op == "fetch" else (256*1024, 60)
    with tempfile.TemporaryDirectory(prefix="tube-ssh-") as temp:
        line = "tube-pinned ssh-ed25519 " + cfg["ed25519_key"] + "\n"
        (Path(temp) / "hosts").write_bytes(line.encode("ascii"))
        with subprocess.Popen(args, cwd=temp, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              stderr=subprocess.DEVNULL, env=dict(os.environ, SSH_ASKPASS_REQUIRE="never"),
                              creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0)) as process:
            timer = Timer(timeout, process.kill)
            timer.start()
            try:
                raw = process.stdout.read(limit + 1)
                if len(raw) > limit:
                    process.kill()
                    raise ValueError("大规模控制回执超限，请重新核实任务")
                status = process.wait()
            finally:
                timer.cancel()
    return decode_reply(raw, status)


def decode_reply(raw, status):
    # A legacy manager may exit nonzero with an explicit structured rejection.
    try:
        reply = wire.object_from(raw)
    except (ValueError, UnicodeError):
        reply = None
    if status:
        check(isinstance(reply, dict) and reply.get("ok") is False,
              "SSH 连接失败或超时，请检查站点并重新查询，勿重复提交")
    return reply


def contents(payload, reply):
    """Read a bounded summary in memory. Never extract paths from a remote ZIP."""
    with zipfile.ZipFile(io.BytesIO(payload)) as archive:
        names = archive.namelist()
        allowed = FILES | {s + ".tail" for s in LOGS} | {"manifest.json", "status.txt"}
        check(len(names) == len(set(names)) and set(names) <= allowed and "status.txt" in names,
              "摘要目录有重复项、未知文件或缺少状态")
        check(not reply.get("run_label") or "intent.json" in names, "摘要缺少任务归属记录")
        budget = wire.SUMMARY_BYTES
        for item in archive.infolist():
            name = item.filename.removesuffix(".tail")
            limit = wire.limit_for(name, budget)
            check(item.file_size <= limit and item.orig_filename == item.filename and
                  item.compress_type in (zipfile.ZIP_DEFLATED, zipfile.ZIP_STORED),
                  "摘要文件格式或大小超限")
            data = archive.read(item)  # also checks the CRC
            check(len(data) == item.file_size, "摘要文件大小不一致")
            if name in FILES:
                budget -= len(data)
            if name == "intent.json":
                intent = wire.object_from(data)
                check(intent.get("id") == reply["id"], "摘要作业号不符")
                if reply.get("run_label"):
                    check(intent.get("label") == reply["run_label"]
                          and intent.get("sha256") == reply.get("preset_sha256"),
                          "摘要任务与预设版本不符")
        included = sorted(FILES.intersection(names))
        truncated = sorted(s for s in LOGS if s + ".tail" in names)
        check(not set(included).intersection(truncated), "日志文件重复")
        if "manifest.json" not in names:
            # An old manager cannot distinguish oversized and missing files.
            check(not any(k in reply for k in wire.LISTS) and not reply.get("run_label"),
                  "新版摘要缺少收取清单")
            return dict(included=included, truncated=truncated, skipped=None, missing=None)
        fields = wire.LISTS
        listing = wire.object_from(archive.read("manifest.json"))
        check(set(listing) == set(fields) and all(isinstance(listing[k], list)
              and all(isinstance(n, str) for n in listing[k])
              and listing[k] == reply.get(k) for k in fields)
              and sorted(listing["included"]) == included and sorted(listing["truncated"]) == truncated
              and sorted(n for k in fields for n in listing[k]) == sorted(FILES), "摘要清单核验失败")
        return listing


def receive(reply):
    name = reply["name"]
    check(re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,120}\.zip", name, re.ASCII | re.I)
          and ".." not in name and not re.fullmatch(r"CON|PRN|AUX|NUL|COM\d|LPT\d",
                                                    name.split(".")[0], re.I), "远端归档名不合法")
    check(len(reply["payload"]) <= wire.FETCH_BYTES, "摘要回执过大")
    payload = base64.b64decode(reply["payload"], validate=True)
    digest = hashlib.sha256(payload).hexdigest()
    check(digest == reply["sha256"] and len(payload) <= wire.ARCHIVE_BYTES, "摘要过大或 SHA-256 核验失败")
    listing = contents(payload, reply)
    folder = home() / "large-exports"
    folder.mkdir(exist_ok=True, parents=True)
    path = folder / name
    if path.exists() and (path.stat().st_size != len(payload) or path.read_bytes() != payload):
        path = path.with_name(path.stem + "-" + digest[:16] + ".zip")
    if not path.exists():
        with tempfile.TemporaryDirectory(dir=folder) as temp:
            staged = Path(temp) / name
            staged.write_bytes(payload)
            try:
                os.link(staged, path)  # atomically publish without replacing a concurrent export
            except FileExistsError:
                pass
    check(not path.is_symlink() and path.stat().st_size == len(payload)
          and path.read_bytes() == payload, "本机导出文件摘要不符")
    return dict(archive_path=str(path), sha256=digest, physical_acceptance="not_performed", **listing)


def request(cfg, op, job=""):
    reply = ssh(cfg, op, job)
    check(isinstance(reply, dict) and type(reply.get("ok")) is bool, "远端响应格式错误")
    fields = ("text", "id", "state", "preset_sha256", "run_label")
    out = {k: reply.get(k, "") for k in fields}
    out["ok"] = reply["ok"]
    check(all(isinstance(out[k], str) for k in fields)
          and (not out["id"] or re.fullmatch(JOB, out["id"]))
          and (not out["run_label"] or re.fullmatch(wire.LABEL, out["run_label"]))
          and (not out["preset_sha256"] or re.fullmatch(PIN, out["preset_sha256"])),
          "远端状态字段错误")
    out.update(profile=cfg["profile"], target_sha256=target_digest(cfg))
    if op == "cancel" and out["ok"]:
        check(out["id"] == job, "取消回执的作业号不符，请刷新状态")
    if op == "submit" and out["ok"]:
        check(out["id"] and out["state"] and out["state"] not in ("IDLE", "UNKNOWN", "SUBMIT_FAILED")
              and out["preset_sha256"] in ("", cfg["preset_sha256"]),
              "提交回执与预设不符，请核实状态，勿重复提交")
    account = reply.get("approved_account")
    out["approved_account"] = account if isinstance(account, str) and re.fullmatch(wire.ACCOUNT, account) else ""
    out["can_submit"] = (op == "status" and out["ok"] and out["state"] == "IDLE" and not out["id"]
                         and bool(out["approved_account"])
                         and reply.get("can_submit") is True and bool(cfg["preset_sha256"])
                         and out["preset_sha256"] == cfg["preset_sha256"])
    out["can_cancel"] = (op == "status" and out["ok"] and bool(out["id"])
                         and out["state"] in ("PENDING", "RUNNING")
                         and reply.get("can_cancel", not out["run_label"]) is True
                         and bool(cfg["preset_sha256"])
                         and (out["preset_sha256"] == cfg["preset_sha256"]
                              or not (out["preset_sha256"] or out["run_label"])))
    if op == "status" and out["state"] in ("PENDING", "RUNNING") and not out["can_cancel"]:
        out["text"] += "\n预设版本或活动作业尚未核实，仅允许查看和收取摘要。"
    if op == "status" and out["state"] == "IDLE" and (
            not cfg["preset_sha256"] or out["preset_sha256"] != cfg["preset_sha256"]):
        out["text"] += "\n管理器未确认授权预设版本，提交已停用。"
    if op == "status" and reply.get("can_submit") and not out["approved_account"]:
        out["text"] += "\n管理器未返回核准账户，提交已停用。"
    if op == "fetch" and out["ok"]:
        out.update(receive(reply))
        out["text"] += "\n已核验摘要 ZIP，完整数据保留在计算端。尚未做物理验收。\n" + out["archive_path"]
        for k, label in (("truncated", "截尾"), ("skipped", "已跳过"), ("missing", "缺少")):
            if out[k]:
                out["text"] += "\n" + label + " " + ", ".join(out[k])
        if out["skipped"] is None:
            out["text"] += "\n旧版管理器未区分缺少与超限文件。"
    return out


def run(argv):
    op, job = wire.arguments(argv)
    cfg = config()
    target = target_digest(cfg)
    check(os.environ.get("TUBE_LARGE_TARGET", target) == target,
          "目标站点或预设已变化，请刷新状态并重新核对")
    if op in ("submit", "cancel"):
        check(cfg["preset_sha256"], "请在 large.json 核对预设摘要，当前仅允许查看与收取摘要")
        check(os.environ.get("TUBE_PRESET_SHA256", cfg["preset_sha256"]) == cfg["preset_sha256"],
              "确认后预设版本已变化，请刷新状态并重新核对")
        status = request(cfg, "status")
        if op == "cancel":
            check(status["can_cancel"] and status["id"] == job
                  and os.environ.get("TUBE_LARGE_RUN", status["run_label"]) == status["run_label"],
                  "作业号、预设或运行状态变化，未取消")
            if status["run_label"]:
                cfg = dict(cfg, expected_run=status["run_label"])
        elif not status["can_submit"]:
            return dict(status, ok=False, text="未重复提交，请核对最近状态。\n" + status["text"])
        else:
            account = status["approved_account"]
            check(os.environ.get("TUBE_LARGE_ACCOUNT", account) == account,
                  "核准账户已变化，请刷新后重新确认")
            cfg = dict(cfg, expected_account=account)
    return request(cfg, op, job)


if __name__ == "__main__":
    try:
        answer = run(sys.argv[1:])
    except Exception as exc:
        answer = dict(ok=False, text=str(exc)[:2048], id="", state="error", can_submit=False)
    sys.stdout.buffer.write((json.dumps(answer, ensure_ascii=False) + "\n").encode("utf-8"))
    sys.exit(0 if answer["ok"] else 1)
