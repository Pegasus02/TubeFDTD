"""Mac desktop launcher for the pinned v2 worker.

Darwin can reject RLIMIT_DATA even for a reduction of an unlimited soft
limit. Keep conversion isolated and supervise RSS from outside the parser.
This is a sampled limit, not an allocation-time guarantee.
"""
from pathlib import Path
import os
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import worker


def convert_once():
    # Reserve the protocol channel before any native libraries are loaded.
    with os.fdopen(os.dup(1), "wb") as output, open(os.devnull, "wb") as sink:
        os.dup2(sink.fileno(), 1)
        try:
            version = worker.identity(converter=True)
            import convert
            req = worker.decode(sys.stdin.buffer.read(worker.LIMIT + 1))
            if req["op"] == "import":
                event, body = convert.import_file(req["body"])
            else:
                event, body = convert.prepare(req["body"], version)
            result = dict(event=event, body=body)
        except Exception as exc:
            result = dict(error=worker.error_body(exc))
        output.write(worker.encode(result))


def conversion(op, body):
    cmd = [sys.executable, "-I", "-B", "-X", "utf8", __file__, "--convert"]
    data = worker.encode(dict(op=op, body=body))
    deadline = time.monotonic() + 120
    with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL) as proc:
        try:
            while True:
                try:
                    raw, _ = proc.communicate(data, timeout=0.05)
                    break
                except subprocess.TimeoutExpired:
                    data = None  # communicate resumes the original write
                if time.monotonic() > deadline:
                    raise worker.Fault("BUDGET", "模型转换超过 120 秒")
                rss = subprocess.run(["/bin/ps", "-o", "rss=", "-p", str(proc.pid)],
                                     stdout=subprocess.PIPE, timeout=2).stdout.strip()
                if proc.poll() is None and (not rss.isdigit() or int(rss) > 2 << 20):
                    raise worker.Fault("BUDGET", "转换进程内存超过 2 GiB 或无法核实")
        finally:
            if proc.poll() is None:
                proc.kill()
    worker.need(proc.returncode == 0 and len(raw) <= worker.LIMIT,
                "转换进程异常退出或超限", "project", "INCOMPLETE")
    reply = worker.decode(raw)
    if "error" in reply:
        raise worker.Fault(**reply["error"])
    return reply["event"], reply["body"]


if __name__ == "__main__":
    if sys.argv[1:] == ["--convert"]:
        convert_once()
    elif sys.argv[1:] == ["--stdio"]:
        worker.conversion = conversion
        sys.exit(worker.main())
    else:
        sys.exit(2)
