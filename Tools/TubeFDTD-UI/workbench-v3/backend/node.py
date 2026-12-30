"""One private Slurm batch directory. Never execute a solver on the login host."""
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import re
import socket
import stat
import subprocess
import sys
import time
import uuid


MIB = 1024 ** 2
ENV = os.environ
KERNEL = "d0159fb6ce5824fdf5510d803454feb290904187"


class Refused(Exception):
    def __init__(self, code, status=65):
        self.code, self.status = code, status
        super().__init__(code)


def require(test, code="INCOMPLETE"):
    if not test:
        raise Refused(code)


def encode(value):
    return (json.dumps(value, separators=(",", ":"), allow_nan=False) + "\n").encode()


def decode(raw):
    def obj(pairs):
        value = dict(pairs)
        require(len(pairs) == len(value) and "fixture_only" not in value, "UNSUPPORTED")
        return value

    def finite(token):
        x = float(token)
        require(math.isfinite(x), "UNSUPPORTED")
        return x

    require(len(raw) <= MIB, "BUDGET")
    return json.loads(raw.decode("utf-8"), object_pairs_hook=obj, parse_constant=finite,
                      parse_float=finite)


def read_json(path):
    source = Path(path)
    require(not source.is_symlink() and source.is_file())
    with source.open("rb") as stream:
        return decode(stream.read(MIB + 1))


def publish(name, data):
    with open(name + ".part", "xb") as stream:
        stream.write(data)
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(name + ".part", name)


def check_files(intent):
    files = intent["files"]
    required = {"node.py"}
    if not intent["probe"]:
        required.update(("local/worker.py", "local/adapter.json", "bundle/input.json",
                         "bundle/eps.bin", "request.json"))
    require(required <= files.keys() and len(files) <= 256, "HASH")
    left = 128 * MIB
    for name, expected in files.items():
        file = Path()
        for part in name.split("/"):
            require(re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}", part), "PERMISSION")
            file /= part
            require(not file.is_symlink(), "PERMISSION")
        require(file.is_file() and file.stat().st_nlink == 1, "HASH")
        digest = hashlib.sha256()
        with file.open("rb") as stream:
            while True:
                chunk = stream.read(MIB)
                if not chunk:
                    break
                left -= len(chunk)
                require(left >= 0, "BUDGET")
                digest.update(chunk)
        require(digest.hexdigest() == expected, "HASH")
    # In particular, no shadow modules or cached bytecode in a deployed package.
    for name in ("local", "TubeFDTD-rc1", "bundle"):
        for item in Path(name).rglob("*"):
            require(not item.is_symlink() and (item.is_dir() or item.as_posix() in files),
                    "HASH")


def output(argv, code):
    try:
        done = subprocess.run(argv, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              stderr=subprocess.DEVNULL, check=True, timeout=30)
    except (OSError, subprocess.SubprocessError):
        raise Refused(code) from None
    require(len(done.stdout) <= MIB, code)
    return done.stdout.decode("utf-8").strip()


def allocation(intent, job):
    """Cross-check a live Slurm allocation before importing any solver code."""
    require(re.fullmatch(r"[1-9][0-9]{0,15}", job), "NO_QUOTA")
    require(re.fullmatch("[0-9a-f]{32}", intent["token"]) and
            intent["name"] == "tw" + intent["token"] and
            str(uuid.UUID(intent["run_id"])) == intent["run_id"] and
            type(intent["gpu"]) is bool and type(intent["probe"]) is bool and
            type(intent.get("reserved_gpu", False)) is bool, "STALE")
    info = output(["scontrol", "show", "job", job, "-o"], "NO_QUOTA")
    # Slurm's -o response is not shell input. Read only its fixed metadata.
    keys = ("JobId", "JobState", "NodeList", "UserId", "JobName", "Partition",
            "WorkDir", "NumNodes", "AllocTRES", "SubmitTime", "StartTime", "Restarts",
            "Command")
    fields = {k: value for k, _, value in (x.partition("=") for x in info.split()) if k in keys}
    node = socket.gethostname().split(".")[0]
    require(re.fullmatch(r"[A-Za-z0-9_-]+", node) and not node.lower().startswith("login")
            and fields["JobId"] == job and fields["JobState"] == "RUNNING"
            and fields["NodeList"].split(".")[0] == node
            and fields["UserId"].endswith("(" + str(os.getuid()) + ")")
            and fields["JobName"] == ENV["SLURM_JOB_NAME"] == intent["name"]
            and fields["Partition"] == ENV["SLURM_JOB_PARTITION"] == intent["partition"]
            and Path(fields["WorkDir"]).samefile(Path.cwd())
            and Path(fields["Command"]) == Path.cwd() / "job.sh"
            and fields["Restarts"] == "0", "PERMISSION")
    require(fields["NumNodes"] == ENV["SLURM_JOB_NUM_NODES"] == "1"
            and ENV["SLURM_CPUS_PER_TASK"] == ENV["SLURM_NTASKS"] == "1", "NO_QUOTA")
    receipt = Path("job.id")
    if receipt.exists():
        require(not receipt.is_symlink() and stat.S_ISREG(receipt.stat().st_mode)
                and receipt.stat().st_size <= 32 and receipt.read_bytes() == job.encode(),
                "STALE")
    mem = int(ENV["SLURM_MEM_PER_NODE"])
    require(0 < mem <= 2048, "BUDGET")
    reserved = intent.get("reserved_gpu", intent["gpu"])
    require(reserved or not intent["gpu"], "NO_DEVICE")
    tres = dict(pair.split("=", 1) for pair in fields["AllocTRES"].split(",") if "=" in pair)
    require(tres.get("gres/gpu", "0") == str(int(reserved)), "NO_QUOTA")
    physical = ENV.get("SLURM_JOB_GPUS") or ENV.get("SLURM_STEP_GPUS", "")
    visible = ENV.get("CUDA_VISIBLE_DEVICES", "")
    if reserved:
        selector = r"(?:[0-9]{1,3}|GPU-[0-9a-fA-F-]{8,36})"
        require(re.fullmatch(selector, visible), "NO_DEVICE")
        require(not physical or re.fullmatch(selector, physical), "NO_DEVICE")
    else:
        require(not physical, "NO_QUOTA")
    for key in ("OMP_NUM_THREADS", "OPENBLAS_NUM_THREADS", "MKL_NUM_THREADS",
                "NUMEXPR_NUM_THREADS", "BLIS_NUM_THREADS", "VECLIB_MAXIMUM_THREADS"):
        ENV[key] = "1"
    if not intent["gpu"]:
        ENV["CUDA_VISIBLE_DEVICES"] = ""
    # On cgroup-isolated nodes Slurm's global index need not match the
    # nvidia-smi index. Use only the visible device and verify CUDA's PCI ID.
    return node, mem, visible if reserved else None, fields["SubmitTime"], fields["StartTime"]


def available_memory(mem):
    available = mem * MIB
    for line in Path("/proc/meminfo").read_text().splitlines():
        if line.startswith("MemAvailable:"):
            available = min(available, 1024 * int(line.split()[1]))
            break
    else:
        raise Refused("BUDGET")
    for line in Path("/proc/self/cgroup").read_text().splitlines():
        _, controllers, path = line.split(":", 2)
        if ".." in Path(path).parts:
            continue
        if not controllers:
            root = Path("/sys/fs/cgroup")
            maximum, used = "memory.max", "memory.current"
        elif "memory" in controllers.split(","):
            root = Path("/sys/fs/cgroup/memory")
            maximum, used = "memory.limit_in_bytes", "memory.usage_in_bytes"
        else:
            continue
        group = root / path.lstrip("/")
        while group != root:
            if (group / maximum).is_file() and (group / used).is_file():
                cap = (group / maximum).read_text().strip()
                if cap.isdigit():
                    available = min(available, int(cap) - int((group / used).read_text()))
            group = group.parent
    require(available > 0, "BUDGET")
    return available


def idle_card(selector):
    args = ["nvidia-smi", "-i", selector, "--format=csv,noheader,nounits"]
    data = output(args + ["--query-gpu=uuid,name,pci.bus_id,memory.free,memory.total,"
                          "utilization.gpu,driver_version"], "NO_DEVICE")
    require(len(data.splitlines()) == 1, "NO_DEVICE")
    key, name, pci, free, total, utilization, driver = [s.strip() for s in data.split(",")]
    require(re.fullmatch("GPU-[a-fA-F0-9-]{36}", key), "NO_DEVICE")
    processes = output(args + ["--query-compute-apps=pid"], "NO_DEVICE")
    require(utilization == "0" and not processes, "GPU_BUSY")
    require(2048 <= int(free) <= int(total), "BUDGET")
    return dict(name=name, free_bytes=int(free) * MIB, total_bytes=int(total) * MIB,
                pci=pci, driver=driver, uuid_sha256=hashlib.sha256(key.encode()).hexdigest())


# Keep the CUDA context out of the supervisor while the worker is running.
CHECK_CPU = """import json, numpy
print(json.dumps(dict(numpy=numpy.__version__)))
"""
CHECK_GPU = """import hashlib, json, numpy, cupy
from cupy_backends.cuda.libs import nvrtc
runtime = cupy.cuda.runtime
if runtime.getDeviceCount() != 1:
    raise RuntimeError()
device = cupy.cuda.Device(0)
device.use()
free, total = runtime.memGetInfo()
uid = runtime.getDeviceProperties(0).get("uuid") or device.pci_bus_id.encode("ascii")
print(json.dumps(dict(numpy=numpy.__version__, cupy=cupy.__version__,
                      pci=device.pci_bus_id, driver_api=runtime.driverGetVersion(),
                      cuda_runtime=cupy.cuda.get_local_runtime_version(),
                      device_id=hashlib.sha256(uid).hexdigest()[:16],
                      nvrtc=nvrtc.getVersion(), free_bytes=free, total_bytes=total)))
"""


def environment(record, gpu, card):
    if card is not None:
        record["reserved_device"] = idle_card(card)
    versions = decode(output([sys.executable, "-I", "-B", "-X", "utf8", "-c",
                              CHECK_GPU if gpu else CHECK_CPU],
                             "NO_DEVICE" if gpu else "RUNTIME").encode())
    require(sys.version_info >= (3, 10) and sys.maxsize >= 2**32 and
            (1, 24) <= tuple(map(int, versions["numpy"].split(".")[:2])) < (3, 0), "RUNTIME")
    if gpu:
        hardware = record["reserved_device"]
        require(versions.pop("pci").upper().lstrip("0") == hardware["pci"].upper().lstrip("0"),
                "NO_DEVICE")
        free = min(versions.pop("free_bytes"), hardware["free_bytes"])
        require(free >= 2048 * MIB, "BUDGET")
        record["device"] = dict(hardware, index=0, id=versions.pop("device_id"), free_bytes=free,
                                total_bytes=versions.pop("total_bytes"))
    else:
        cpu = re.search(r"^model name\s*:\s*(.+)", Path("/proc/cpuinfo").read_text(
            encoding="ascii", errors="replace"), re.M)
        name = cpu[1] if cpu else platform.machine()
        require(ENV["CUDA_VISIBLE_DEVICES"] == "" and name, "NO_DEVICE")
        record["device"] = dict(name=name, threads=1, cuda_visible=False,
                                id=hashlib.sha256(name.encode()).hexdigest()[:16])
    record["versions"] = dict(versions, python=platform.python_version())


def run_worker(request, record, log=None):
    """Record only checked JSON envelopes and error codes, never raw stderr."""
    op = request["op"]
    run = request["body"].get("run_id")
    command = [sys.executable, "-I", "-B", "-X", "utf8", "local/worker.py", "--stdio"]
    seq, size, checked, error, final = 0, 0, None, None, None
    last_sync = 0
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL) as process:
        try:
            with process.stdin:
                process.stdin.write(encode(request))
            while True:
                raw = process.stdout.readline(MIB + 1)
                if not raw:
                    break
                size += len(raw)
                seq += 1
                require(size <= 4 * MIB and raw.endswith(b"\n"), "INCOMPLETE")
                event = decode(raw)
                require(event["v"] == 2 and event["id"] == request["id"]
                        and event["seq"] == seq and event["run_id"] == run, "STALE")
                kind, body = event["type"], event["body"]
                if kind == "checked" and op == "preflight":
                    require(checked is None)
                    checked = body
                elif kind == "error":
                    code = body["code"]
                    error = code if re.fullmatch("[A-Z_]{2,32}", code) else "WORKER"
                elif kind == "state":
                    final = body["state"]
                elif kind in ("exported", "cancelled"):
                    final = kind
                elif kind != "progress":
                    raise Refused("UNSUPPORTED")
                if log is not None:
                    log.write(raw)
                    log.flush()
                    # Close-to-open NFS readers must see live progress even if
                    # the compute host has not yet closed the worker journal.
                    now = time.monotonic()
                    if kind != "progress" or now - last_sync >= 1:
                        os.fsync(log.fileno())
                        last_sync = now
            rc = process.wait()
        finally:
            if process.poll() is None:
                process.kill()
                process.wait()
            record[op + "_exit"] = process.returncode
    if rc != 0 or error is not None:
        raise Refused(error or "WORKER", (128 - rc if rc < 0 else rc) or 65)
    if op == "preflight":
        require(checked is not None)
        return checked
    require(final in ("exported", "cancelled"))
    return final


def run(intent, record):
    request = read_json("request.json")
    require(request["v"] == 2 and request["op"] == "launch", "UNSUPPORTED")
    body = request["body"]
    target = body["target"]
    gpu = intent["gpu"]
    require(body["run_id"] == intent["run_id"] and body["bundle"] == "bundle"
            and target["engine"] == ("remote.gpu" if gpu else "remote.cpu")
            and (type(target["device_index"]) is int and target["device_index"] == 0
                 if gpu else target["device_index"] is None)
            and target["precision"] in (("fp32",) if gpu else ("fp32", "fp64")), "STALE")
    package = read_json("bundle/input.json")
    files = intent["files"]
    require(package["schema"] == "tube-input/2.0" and package["kernel_commit"] == KERNEL
            and files["bundle/input.json"] == body["input_sha256"]
            and files["bundle/eps.bin"] == package["eps"]["sha256"]
            and files["local/adapter.json"] == package["adapter_manifest_sha256"]
            and files["local/worker.py"] == package["worker_sha256"], "HASH")
    record.update(input_sha256=body["input_sha256"], eps_sha256=package["eps"]["sha256"],
                  worker_sha256=package["worker_sha256"], kernel_commit=KERNEL,
                  adapter_manifest_sha256=package["adapter_manifest_sha256"],
                  engine=target["engine"], precision=target["precision"])

    # A submitted ticket may concern a different machine or a queued job.
    # Bind a fresh one under the exact allocation, without modifying request.json.
    preflight = dict(v=2, op="preflight", id="p" + intent["token"],
                     body={k: body[k] for k in ("bundle", "target", "input_sha256")})
    checked = run_worker(preflight, record)
    require(checked["target"] == target and checked["input_sha256"] == record["input_sha256"]
            and checked["eps_sha256"] == record["eps_sha256"]
            and checked["device"]["id"] == record["device"]["id"]
            and re.fullmatch(r"v2\.\d+\.[a-f0-9]{64}", checked["ticket"]), "STALE")
    host = checked["estimated_host_bytes"]
    device = checked["estimated_device_bytes"]
    free_host = available_memory(record["mem_mib"])
    # local/engine.py::_budget already adds and rounds up the 25% reserve.
    require(type(host) is int and 0 < host < free_host, "BUDGET")
    if gpu:
        require(type(device) is int and 0 < device < record["device"]["free_bytes"],
                "BUDGET")
    record.update(estimated_host_bytes=host, estimated_device_bytes=device,
                  launch_host_free_bytes=free_host)
    check_files(intent)
    body["ticket"] = checked["ticket"]
    with open("worker.jsonl", "xb") as log:
        state = run_worker(request, record, log)
    check_files(intent)
    record["state"] = state
    if state == "cancelled":
        return
    result = read_json("result.json")
    require(result["schema"] == "tube-result/2.0" and result["id"] == request["id"]
            and result["run_id"] == record["run_id"] and str(result["job_id"]) == record["job_id"]
            and result["node"].split(".")[0] == record["node"]
            and result["allocation"]["job_partition"] == record["partition"]
            and result["input_sha256"] == record["input_sha256"]
            and result["eps_sha256"] == record["eps_sha256"]
            and result["backend"] == ("cuda" if gpu else "numpy")
            and result["engine"] == target["engine"]
            and result["precision"] == target["precision"]
            and result["device"]["id"] == record["device"]["id"]
            and result["physical_acceptance"] == "not_performed", "STALE")
    record["result_sha256"] = hashlib.sha256(Path("result.json").read_bytes()).hexdigest()


def main():
    os.umask(0o077)
    job = ENV.get("SLURM_JOB_ID", "")
    if not re.fullmatch("[1-9][0-9]{0,15}", job):
        return 77
    try:
        intent = read_json("intent.json")
        if any(os.path.lexists(f) for f in ("exit.json", "result.json", "worker.jsonl",
                                            "stderr.log", "node.started")):
            return 73
        with open("node.started", "xb") as marker:
            marker.write(encode(dict(job_id=job)))
    except Exception:
        return 73
    record = dict(job_id=job, run_id=intent.get("run_id"), token=intent.get("token"),
                  probe=intent.get("probe"), start_utc_s=int(time.time()), code=65,
                  node=None, device=None, physical_acceptance="not_performed")
    phase = "allocation"
    try:
        node, mem, card, submitted, started = allocation(intent, job)
        record.update(node=node, partition=intent["partition"], mem_mib=mem,
                      cpus=1, reserved_gpu=card is not None, gpu=intent["gpu"],
                      submit_time=submitted, start_time=started)
        phase = "files"
        check_files(intent)
        phase = "environment"
        record["host_free_bytes"] = available_memory(mem)
        environment(record, intent["gpu"], card)
        publish("allocation.json", encode({k: v for k, v in record.items() if k != "code"}))
        if intent["probe"]:
            record["state"] = "probed"
        else:
            phase = "worker"
            run(intent, record)
        record["code"] = 0
    except Refused as exc:
        record.update(error=exc.code, code=exc.status, phase=phase)
    except Exception:
        record.update(error="INCOMPLETE", phase=phase)
    record["end_utc_s"] = int(time.time())
    publish("stderr.log", encode({k: record[k] for k in ("phase", "error", "code")
                                  if k in record}) if record["code"] else b"")
    publish("exit.json", encode(record))
    return record["code"]


if __name__ == "__main__":
    sys.exit(main())
