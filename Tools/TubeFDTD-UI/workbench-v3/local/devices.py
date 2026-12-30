"""Process-local capability probes. No scheduler or shell calls."""
import ctypes as ct
import os
from pathlib import Path
import platform
import re
import sys
from functools import lru_cache

import numpy as np

from common import Fault, sha

MIB = 1 << 20
MEM_LIMIT = 2048 * MIB
PRECISIONS = {"cpu": ["fp32", "fp64"], "gpu": ["fp32"]}


def _proc(path):
    return Path(path).read_text(encoding="ascii", errors="replace")


def _host():
    if os.name == "nt":
        import winreg
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE,
                            r"HARDWARE\DESCRIPTION\System\CentralProcessor\0") as key:
            name = winreg.QueryValueEx(key, "ProcessorNameString")[0].strip()
        # MEMORYSTATUSEX = two DWORDs, then seven DWORDLONGs
        class Status(ct.Structure):
            _fields_ = [("length", ct.c_uint32), ("load", ct.c_uint32),
                        ("total", ct.c_uint64), ("free", ct.c_uint64),
                        ("others", ct.c_uint64 * 5)]
        status = Status(ct.sizeof(Status))
        if not ct.windll.kernel32.GlobalMemoryStatusEx(ct.byref(status)):
            raise ct.WinError()
        return name, status.free, status.total
    if sys.platform == "darwin":
        import subprocess
        def output(*args):
            return subprocess.check_output(args, text=True, timeout=5, env={"LC_ALL":"C"})
        total = int(output("/usr/sbin/sysctl","-n","hw.memsize"))
        vm = output("/usr/bin/vm_stat")
        size = int(re.search(r"page size of (\d+) bytes", vm)[1])
        available = sum(int(v) for v in re.findall(r"Pages (?:free|inactive|speculative):\s+(\d+)", vm))
        if not 0 < size * available <= total:
            raise Fault("BUDGET", "无法核实 macOS 可用内存")
        return platform.machine(), available * size, total
    cpu = re.search(r"^model name\s*:\s*(.+)", _proc("/proc/cpuinfo"), re.M)
    mem = dict(re.findall(r"^(MemAvailable|MemTotal):\s*(\d+)", _proc("/proc/meminfo"), re.M))
    total, free = int(mem["MemTotal"]) * 1024, int(mem["MemAvailable"]) * 1024
    # Consider both Slurm memory modes and Linux cgroup v1/v2 if exposed.
    for key in ("SLURM_MEM_PER_NODE", "SLURM_MEM_PER_CPU"):
        value = os.getenv(key, "")
        if value.isdecimal() and int(value):
            free = min(free, int(value) * MIB)
    for line in _proc("/proc/self/cgroup").splitlines():
        _, controllers, cpath = line.split(":", 2)
        if ".." in Path(cpath).parts:
            continue
        if controllers == "":
            base, limit, usage = Path("/sys/fs/cgroup"), "memory.max", "memory.current"
        elif "memory" in controllers.split(","):
            base = Path("/sys/fs/cgroup/memory")
            limit, usage = "memory.limit_in_bytes", "memory.usage_in_bytes"
        else:
            continue
        parent = base / cpath.lstrip("/")
        while parent == base or base in parent.parents:
            if (parent / limit).is_file():
                value = _proc(parent / limit).strip()
                if value.isdecimal():
                    free = min(free, max(0, int(value) - int(_proc(parent / usage))))
            parent = parent.parent
    return cpu[1].strip() if cpu else platform.machine(), free, total


def host():
    try:
        name, free, total = _host()
    except (OSError, ValueError, KeyError) as exc:
        raise Fault("BUDGET", "无法确认物理内存", "target", "请检查系统内存状态与进程权限") from exc
    return dict(index=None, name=name, threads=1, id=sha(name.encode())[:16],
                free_bytes=free, total_bytes=total)


def peak_rss():
    if os.name != "nt":
        import resource
        return int(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss) * (1 if sys.platform == "darwin" else 1024)

    class Counters(ct.Structure):
        _fields_ = [("size", ct.c_uint32), ("faults", ct.c_uint32),
                    ("peak", ct.c_size_t), ("rest", ct.c_size_t * 7)]
    counters = Counters(ct.sizeof(Counters))
    if ct.windll.psapi.GetProcessMemoryInfo(ct.c_void_p(-1), ct.byref(counters), counters.size):
        return counters.peak
    return None


def _driver():
    try:
        dll = (ct.WinDLL("nvml.dll", winmode=0x800) if os.name == "nt"
               else ct.CDLL("libnvidia-ml.so.1"))
        if dll.nvmlInit_v2() == 0:
            try:
                result = ct.create_string_buffer(96)
                if dll.nvmlSystemGetDriverVersion(result, len(result)) == 0:
                    return result.value.decode("ascii")
            finally:
                dll.nvmlShutdown()
    except (OSError, AttributeError, UnicodeError):
        pass
    return None  # CUDA driver API version is still read from the active runtime.


_dll_handles = []


@lru_cache(maxsize=1)
def cuda():
    if os.name == "nt":
        nvidia = Path(sys.prefix) / "Lib/site-packages/nvidia"
        folders = [nvidia / part / "bin" for part in ("cuda_runtime", "cuda_nvrtc", "cuda_nvcc")]
        if all(path.is_dir() for path in folders):
            _dll_handles.extend(os.add_dll_directory(str(path)) for path in folders)
            os.environ["PATH"] = os.pathsep.join([*map(str, folders), os.getenv("PATH", "")])
            os.environ["CUDA_PATH"] = str(nvidia / "cuda_runtime")
    import cupy as cp
    from cupy_backends.cuda.libs import nvrtc
    if cp.cuda.runtime.getDeviceCount() < 1:
        raise Fault("NO_DEVICE", "未发现可见的 NVIDIA GPU", "target.device_index", "请检查分配与驱动")
    versions = dict(cupy=cp.__version__, driver=_driver(),
                    driver_api=cp.cuda.runtime.driverGetVersion(),
                    cuda_runtime=cp.cuda.get_local_runtime_version(),
                    nvrtc=list(nvrtc.getVersion()))
    return cp, versions


def _card(cp, index, absorbing):
    from tube_fdtd.cuda import compile_kernels
    if not 0 <= index < cp.cuda.runtime.getDeviceCount():
        raise Fault("NO_DEVICE", "所选逻辑卡号不可用", "target.device_index", "请刷新可见设备列表")
    with cp.cuda.Device(index):
        runtime = cp.cuda.runtime
        if runtime.getDevice() != index:
            raise Fault("NO_DEVICE", "实际设备与所选卡号不符", "target.device_index", "请重新预检")
        props = runtime.getDeviceProperties(index)
        name = props["name"].decode("utf8", "replace")
        token = props.get("uuid") or cp.cuda.Device(index).pci_bus_id.encode("ascii")
        free, total = runtime.memGetInfo()
        if free >= MEM_LIMIT:
            # Resolve the real rc1 kernel and spectrum primitives without time stepping.
            compile_kernels(absorbing=absorbing)
            cp.exp(cp.asarray([1j], dtype=cp.complex128))
            cp.cuda.get_current_stream().synchronize()
            free, total = runtime.memGetInfo()
        return dict(index=index, id=sha(token)[:16], name=name, free_bytes=free, total_bytes=total,
                    compute_capability=f"{props['major']}.{props['minor']}")


def _gpu_fault(exc):
    return Fault("NO_DEVICE", f"GPU 探测或 NVRTC 编译失败（{type(exc).__name__}）",
                 "target.device_index", "请检查 NVIDIA 驱动、CuPy、CUDA runtime、头文件与 NVRTC 版本")


def capabilities(engine):
    if engine not in ("local.cpu", "local.gpu", "remote.cpu", "remote.gpu"):
        raise Fault("UNSUPPORTED", "未知计算引擎", "target.engine", "请选择已列出的 CPU 或 GPU")
    kind = engine.split(".")[1]
    devices, reasons = [], []
    try:
        if kind == "cpu":
            devices.append(host())
        else:
            cp, _ = cuda()
            for index in range(cp.cuda.runtime.getDeviceCount()):
                try:
                    devices.append(_card(cp, index, True))
                except Exception as exc:
                    reasons.append(f"GPU {index} {_gpu_fault(exc)}")
    except Exception as exc:
        reasons.append(str(exc if isinstance(exc, Fault) else _gpu_fault(exc)))
    usable = any(d["free_bytes"] >= (MEM_LIMIT if kind == "gpu" else 1) for d in devices)
    if not usable and devices:
        reasons.append("可用显存低于 2 GiB" if kind == "gpu" else "无空闲内存")
    return dict(engine=engine, available=usable, reason="。".join(reasons) or None,
                precision=PRECISIONS[kind], devices=devices)


def select(target, absorbing):
    fields = {"engine", "precision", "device_index", "profile"}
    if not isinstance(target, dict) or target.keys() != fields:
        raise Fault("UNSUPPORTED", "计算目标字段缺失或未知", "target", "请重新选择引擎")
    engine, index = target["engine"], target["device_index"]
    if engine not in ("local.cpu", "local.gpu", "remote.cpu", "remote.gpu"):
        raise Fault("UNSUPPORTED", "未知计算引擎", "target.engine", "请选择已列出的 CPU 或 GPU")
    kind, remote = engine.split(".")[1], engine.startswith("remote.")
    profile = target["profile"]
    if ((remote and not (isinstance(profile, str) and profile.strip()))
            or (not remote and profile is not None)):
        raise Fault("UNSUPPORTED", "配置引用与计算目标不符", "target.profile", "仅远程任务需要配置名")
    if target["precision"] not in PRECISIONS[kind]:
        raise Fault("UNSUPPORTED", "当前设备不支持请求的精度", "target.precision",
                    "GPU 仅支持 fp32，CPU 可选 fp32 或 fp64")
    if (sys.version_info < (3, 10) or sys.maxsize < 2**32 or
            not (1, 24) <= tuple(map(int, np.__version__.split(".")[:2])) < (3, 0)):
        raise Fault("UNSUPPORTED", "运行库不兼容", "target", "需要 64 位 Python ≥3.10、NumPy ≥1.24 且 <3")
    versions = dict(python=platform.python_version(), numpy=np.__version__, cupy=None,
                    cuda_runtime=None, nvrtc=None, driver=None, driver_api=None)
    cpu = host()
    if kind == "cpu":
        if index is not None:
            raise Fault("NO_DEVICE", "CPU 不使用卡号", "target.device_index", "请将卡号设为 null")
        return cpu, cpu, versions
    if type(index) is not int or index < 0 or (remote and index != 0):
        raise Fault("NO_DEVICE", "需要明确的可见卡号", "target.device_index", "单卡远程任务卡号为 0")
    try:
        cp, gpu_versions = cuda()
        if remote and cp.cuda.runtime.getDeviceCount() != 1:
            raise Fault("NO_DEVICE", "远程单卡任务的可见设备数量不为 1", "target", "请核对 Slurm 分配")
        card = _card(cp, index, absorbing)
    except Fault:
        raise
    except Exception as exc:
        raise _gpu_fault(exc) from exc
    return cpu, card, dict(versions, **gpu_versions)
