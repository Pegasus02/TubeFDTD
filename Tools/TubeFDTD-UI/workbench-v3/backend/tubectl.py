"""Owner CLI and one-frame RPC entrypoint. No persistent login process."""
import argparse
import os
from pathlib import Path
import sys
import time
import subprocess
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import scheduler
from storage import ROOT, RELEASE, HOME, MIB, Refused, decode, encode, private, read, require, save, sha
from service import handle


def parse():
    label = "Windows workstation queue" if os.name == "nt" else "user-owned Slurm backend"
    p = argparse.ArgumentParser(prog="tubectl", description=f"TubeFDTD v1 • {label}")
    commands = p.add_subparsers(dest="op", required=True)
    for op in ("hello","clients","audit","doctor","capabilities","rpc"):
        commands.add_parser(op)
    catalog = commands.add_parser("list", help="完整列表超过限额时请使用 --page-size")
    catalog.add_argument("--page-size", type=int, default=argparse.SUPPRESS,
                         help="每页 1–512 条，响应 next 非空时可继续读取")
    catalog.add_argument("--after", default=argparse.SUPPRESS,
                         help="与 --page-size 一起使用，原样传入上一页的 next")
    for op in ("approve","deny"):
        commands.add_parser(op).add_argument("client_id")
    audit = commands.add_parser("check", help="验证 tube-optics/1 或便携工程并列出近似")
    audit.add_argument("file", type=Path)
    sub = commands.add_parser("submit")
    sub.add_argument("--accept",action="append",default=[],help="已核实的单个近似 ID，可重复指定")
    sub.add_argument("--box",action="append",default=[],help="盒体尺寸调整，如 o2:x:500，单位 nm")
    sub.add_argument("bundle", type=Path)
    sub.add_argument("--request-id", required=True)
    sub.add_argument("--engine", choices=["remote.gpu","remote.cpu"], required=True)
    sub.add_argument("--precision", choices=["fp32","fp64"], default="fp32")
    for op in ("clone","status","attach","detach","events","logs","cancel","fetch"):
        cmd = commands.add_parser(op)
        cmd.add_argument("task_id")
        if op == "clone":
            cmd.add_argument("--request-id", required=True)
        if op == "cancel":
            cmd.add_argument("--revision", type=int, required=True)
            for field in ("job-id","submit-time","start-time"):
                cmd.add_argument("--"+field, required=True)
        if op in ("events","logs"):
            cmd.add_argument("--after", type=int, default=0)
            cmd.add_argument("--follow", action="store_true")
        if op == "fetch":
            cmd.add_argument("--to", type=Path)
    return vars(p.parse_args())


def copy_results(reply, dest):
    dest = dest.absolute()
    dest.mkdir(mode=0o700, exist_ok=True)
    private(dest)
    base = HOME / reply["dir"]
    # A failed copy may be repeated into the same directory. Never replace changed files.
    for name, (size, digest) in reply["files"].items():
        path = dest/name
        path.parent.mkdir(exist_ok=True)
        private(path.parent)
        if not os.path.lexists(path):
            raw = read(base/name, size)
            require(len(raw) == size and sha(raw) == digest, "HASH")
            save(path, raw)
        require(sha(read(path, size)) == digest, "HASH")
    reply["copied"] = len(reply["files"])


def optical_file(file, dest=None, options=()):
    # Use a sealed copy and a separate process. It cannot execute project data.
    # No CAD parser, GPU runtime or solver is used on the login host.
    with tempfile.TemporaryDirectory(dir=private(ROOT/"staging"), prefix="read_") as tmp:
        name=Path(tmp)/"input.json"
        save(name,read(file.absolute(),8*MIB))
        python = scheduler.PYTHON if os.name == "nt" else str(HOME/scheduler.PYTHON)
        env = dict(os.environ) if os.name == "nt" else {"PATH": "/usr/bin:/bin"}
        env.update(HOME=str(HOME), OPENBLAS_NUM_THREADS="1", OMP_NUM_THREADS="1")
        args=[python,"-I","-B","-X","utf8",str(RELEASE/"local/optics.py"),
              "prepare" if dest else "check", str(name),*options]
        if dest:
            args+=["--out",str(dest)]
        proc=subprocess.run(args,stdin=subprocess.DEVNULL,cwd=tmp,capture_output=True,timeout=30,
                            env=env)
        require(proc.returncode in (0,3) and len(proc.stdout)<=4*MIB,"UNSUPPORTED")
        return decode(proc.stdout)


def run(args):
    q = dict(args, v=1)
    follow = q.pop("follow", False)
    dest = q.pop("to", None)
    if q["op"] == "check":
        report = optical_file(q["file"])
        return dict(v=1,ok=report["status"]!="blocked",**report)
    if q["op"] == "submit":
        path=q.pop("bundle").absolute()
        options=["--"+k+"="+item for k in ("accept","box") for item in q.pop(k,[])]
        if path.is_file():
            with tempfile.TemporaryDirectory(dir=private(ROOT/"staging"), prefix="convert_") as tmp:
                dest=Path(tmp)/"frozen"
                report=optical_file(path,dest,options)
                if report["status"]!="mapped":
                    return dict(v=1,ok=False,error="UNSUPPORTED",report=report)
                # The service freezes the input before returning, independent of this process.
                q.update(op="submit-local",source=dest/"bundle",input_sha256=report["input_sha256"],
                         eps_sha256=report["eps_sha256"])
                return handle(q,cli=True)
        require(not options,"UNSUPPORTED")
        base = private(path)
        q.update(op="submit-local", source=base, input_sha256=sha(read(base/"input.json")),
                 eps_sha256=sha(read(base/"eps.bin", 64*MIB)))
    while True:
        result = handle(q, cli=True)
        if dest and result["ok"]:
            copy_results(result, dest)
        if not follow or not result["ok"]:
            return result
        if result["events"]:
            sys.stdout.buffer.write(encode(result))
            sys.stdout.flush()
            q["after"] = result["events"][-1]["seq"]
        if not result["more"]:
            check = handle(dict(v=1, op="status", task_id=q["task_id"]), cli=True)
            if not check["ok"]:
                return check
            if check["task"]["terminal"]:
                last = handle(q, cli=True)
                if not last["ok"] or not last["events"]:
                    return check if last["ok"] else last
                continue
            time.sleep(3)


def main():
    os.umask(0o077)
    args = parse()
    rpc = args["op"] == "rpc"
    try:
        if rpc:
            data = sys.stdin.buffer.readline(65537)
            require(data.endswith(b"\n") and len(data) <= 65536, "PROTOCOL")
            result = handle(decode(data))
        else:
            result = run(args)
    except Exception as exc:
        result = dict(v=1, ok=False, error=str(exc) if isinstance(exc, Refused) else "INCOMPLETE")
    sys.stdout.buffer.write(encode(result))
    return 0 if rpc or result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
