"""Private JSONL adapter for the v1 periodic plane-wave example (one request)."""
from datetime import date
import hashlib
from importlib.machinery import PathFinder
import json
import os
from pathlib import Path
import platform
import queue
import re
import sys
import threading
import traceback


ROOT = Path(__file__).resolve().parents[3]
RC = ROOT / "Tools" / "TubeFDTD-rc1"
LIMIT = 64 * 1024
BOUNDS = {"nx": (16, 64), "ny": (3, 16), "nz": (3, 16),
          "d_nm": (20, 100), "steps": (32, 256), "monitor_i": (0, 62)}
# Raw checkout bytes, d0159fb6ce5824fdf5510d803454feb290904187.
PIN = {
    "pyproject.toml": "a60d3ac23d9e1cc613b5f5a5661074ef86d03b699eaca8150478d117c877d1b3",
    "examples/plane_wave.py": "9a99df67fd14a79cbf3b35110398e61ff67d0e3e065891d115b41a60a6f0c1d5",
    "src/tube_fdtd/__init__.py": "20d1ea47ffb95411fce36a364fb9c0db6a0ab311861fa3daa517e8ff6c235e3c",
    "src/tube_fdtd/core.py": "9864eb2ed2895691cd6c6963b283d606e00312b1f31e00ff105b0e32f24be117",
    "src/tube_fdtd/monitors.py": "2ee6bb53818161fedb905ade20c714cf93a23fe2129558e467a30c338057aa9f",
    "src/tube_fdtd/pml.py": "f7533202df8ebfc00c6462ab8d9fda413ba9379429e839de0714f8fd644ef997",
    "src/tube_fdtd/probe.py": "b4ec6eba1f217acfdc994a1767a5fda8f744883a64b7acced52ecabf69483e73",
}


class Fault(Exception):
    def __init__(self, code, message, field=None):
        super().__init__(message)
        self.data = {"code": code, "field": field, "message": message}


def decode(raw):
    def unique(pairs):
        if len(dict(pairs)) != len(pairs):
            raise Fault("PROTOCOL", "JSON 含重复键")
        return dict(pairs)

    def unsigned(s):
        if not s.isdecimal() or len(s) > 10:
            raise Fault("INVALID_CONFIG", "控制消息只接受非负整数")
        return int(s)

    try:
        obj = json.loads(raw.decode("utf-8"), object_pairs_hook=unique,
                         parse_int=unsigned, parse_float=unsigned, parse_constant=unsigned)
    except (ValueError, RecursionError) as exc:
        raise Fault("PROTOCOL", "JSON 或 UTF-8 无效") from exc
    if not isinstance(obj, dict):
        raise Fault("PROTOCOL", "消息必须是 JSON 对象")
    return obj


def read_message():
    # Raw stdin avoids prefetched cancel bytes and a buffered lock at Python exit.
    raw = sys.stdin.buffer.raw.readline(LIMIT + 1)
    if not raw:
        raise Fault("PROCESS", "控制管道已关闭")
    if len(raw) > LIMIT or not raw.endswith(b"\n"):
        raise Fault("PROTOCOL", "消息过长或不完整")
    msg = decode(raw)
    if type(msg.get("protocol")) is not int or msg["protocol"] != 1:
        raise Fault("VERSION", "需要协议版本 1")
    if (not isinstance(msg.get("run_id"), str)
            or not re.fullmatch(r"[A-Za-z0-9_-]{1,128}", msg["run_id"])):
        raise Fault("PROTOCOL", "任务编号无效")
    return msg


def validate(c):
    if not isinstance(c, dict) or c.keys() != (BOUNDS.keys() | {"schema", "example"}):
        raise Fault("INVALID_CONFIG", "配置字段缺失或多余")
    if c["schema"] != "tube-ui/1":
        raise Fault("VERSION", "配置版本无效", "schema")
    if c["example"] != "plane_wave":
        raise Fault("INVALID_CONFIG", "仅支持平面波示例", "example")
    for field, (lo, hi) in BOUNDS.items():
        if type(c[field]) is not int or not lo <= c[field] <= hi:
            raise Fault("INVALID_CONFIG", f"{field} 应为 {lo} 到 {hi} 的整数", field)
    if c["monitor_i"] > c["nx"] - 2:
        raise Fault("INVALID_CONFIG", "监视面需要右侧相邻格", "monitor_i")


def read_file(path, limit):
    if path.resolve(strict=True) != path or not path.is_file():
        raise Fault("PATH", f"路径无效 {path.name}")
    with path.open("rb") as f:
        data = f.read(limit + 1)
    if len(data) > limit:
        raise Fault("PATH", f"文件过大 {path.name}")
    return data


def check_directory(run_id, c):
    cwd = Path.cwd().resolve(strict=True)
    parts = cwd.relative_to(ROOT / "Simulation" / "TubeFDTD").parts
    if (len(parts) != 5 or parts[1] != "RustUI" or parts[4] != run_id
            or parts[3] not in ("desktop", "audit", "direct", "fault-test")
            or date.fromisoformat(parts[0]).isoformat() != parts[0]):
        raise Fault("PATH", "任务目录与任务编号不匹配")
    saved = decode(read_file(cwd / "config.json", 16384))
    validate(saved)
    if saved != c:
        raise Fault("STALE", "配置快照与请求不一致")


def load_kernel():
    if sys.version_info < (3, 10) or sys.maxsize < 2**32:
        raise Fault("ENVIRONMENT", "需要 64 位 Python 3.10 或更高版本")
    sources = {}
    for name, expected in PIN.items():
        data = read_file(RC / name, 1024 * 1024)
        sources[name] = hashlib.sha256(data).hexdigest()
        if sources[name] != expected:
            raise Fault("IMPORT", f"提交版源码指纹不符 {name}")
        if name == "pyproject.toml":
            version = re.search(rb'^version = "([^"]+)"$', data.replace(b"\r", b""), re.M)[1].decode()

    import numpy as np
    if not (1, 24) <= tuple(map(int, np.__version__.split(".")[:2])) < (3, 0):
        raise Fault("ENVIRONMENT", "NumPy 版本需为 1.24 至 3.0 以下")
    src = RC / "src"
    modules = {"tube_fdtd": src / "tube_fdtd/__init__.py"}
    for name in ("core", "pml", "probe", "monitors"):
        modules[f"tube_fdtd.{name}"] = src / f"tube_fdtd/{name}.py"
    # A matching .py file does not by itself exclude a shadowing package or .pyd.
    for name, path in modules.items():
        search = src if name == "tube_fdtd" else path.parent
        spec = PathFinder.find_spec(name, [str(search)])
        if name in sys.modules or not spec or not spec.origin or Path(spec.origin) != path:
            raise Fault("IMPORT", f"提交版模块被遮蔽 {name}")
    sys.path.insert(0, str(src))
    # -B prevents writes. A non-directory cache prefix also excludes old bytecode.
    sys.pycache_prefix = str(Path(__file__).resolve())
    import tube_fdtd as kernel
    from tube_fdtd.monitors import Spectrum, Z0
    for name, path in modules.items():
        if Path(sys.modules[name].__file__).resolve() != path:
            raise Fault("IMPORT", f"实际导入路径不符 {name}")
    if version != "0.1.1rc1" or kernel.C0 != 299792458.0 or Z0 != 376.730313668:
        raise Fault("IMPORT", "内核版本或 SI 常数不符")
    env = dict(python_path=sys.executable, python_version=platform.python_version(),
               numpy_version=np.__version__, package_version=version, source_sha256=sources,
               module_path=str(Path(kernel.__file__).resolve()), backend="numpy", precision="float64")
    return np, kernel, Spectrum, env


def model(c, np, kernel, Spectrum):
    # Match examples/plane_wave.py, including operation order and staggered times.
    dx = float(c["d_nm"]) / 1e9
    nx, ny, nz, i = (c[key] for key in ("nx", "ny", "nz", "monitor_i"))
    grid = kernel.Grid([dx] * nx, [dx] * ny, [dx] * nz,
                       courant=0.9, x_order=4, x_closure="consistent")
    q = 2 * np.pi / nx
    k = 2 * np.sin(q / 2) * (1 + np.sin(q / 2)**2 / 6) / dx
    omega_dt = 2 * np.arcsin(kernel.C0 * grid.dt * k / 2)
    frequency = omega_dt / (2 * np.pi * grid.dt)
    phase = q * np.arange(nx)

    def fields(n):
        return (np.cos(phase - n * omega_dt)[:, None, None],
                np.cos(phase + q / 2 - (n - 0.5) * omega_dt)[:, None, None])

    plane = Spectrum(grid, (slice(i, i + 1), slice(0, ny - 1), slice(0, nz - 1)), [frequency])
    return grid, plane, fields


def publish(name, data):
    tmp = Path(name + ".part")
    with tmp.open("xb") as f:
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    if os.name == "nt":
        tmp.rename(name)  # Windows refuses to replace an existing target.
    else:
        os.link(tmp, name)
        tmp.unlink()


def export(run_id, c, np, solver, plane, fields, metrics):
    def array(name, values, unit):
        complex_field = np.iscomplexobj(values)
        if not np.isfinite(values).all():
            raise Fault("CORRUPT", f"{name} 含非有限数值")
        data = values.astype("<c16" if complex_field else "<f8", copy=False).tobytes(order="C")
        publish(name, data)
        return dict(file=name, dtype="c128le" if complex_field else "f64le", order="C",
                    axes=list("fcxyz" if complex_field else "cxyz"), shape=values.shape,
                    unit=unit, bytes=len(data), sha256=hashlib.sha256(data).hexdigest())

    ey, hz = fields(solver.steps)
    error = float(max(np.max(np.abs(solver.e[1] - ey)), np.max(np.abs(solver.h[2] - hz))))
    flux = float(plane.flux(axis=0)[0])
    se, sh = plane.result()
    arrays = [array("e.bin", solver.e, "V/m"), array("z0h.bin", solver.h, "V/m"),
              array("spectrum_e.bin", se, "V·s/m"), array("spectrum_h.bin", sh, "A·s/m")]
    result = dict(protocol=1, run_id=run_id, config=c, backend=solver.backend,
                  precision=str(solver.e.dtype), steps_done=solver.steps, **metrics,
                  first_step=plane.first_step, sample_count=plane.count, flux_w_s2=flux,
                  max_error_v_m=error, example_pass=error < 1e-11 and flux > 0, arrays=arrays)
    publish("result.json", json.dumps(result, ensure_ascii=False, allow_nan=False).encode("utf-8"))


def read_cancel(run_id, inbox):
    try:
        if read_message() != {"protocol": 1, "op": "cancel", "run_id": run_id}:
            raise Fault("PROTOCOL", "取消命令或任务编号错误")
        inbox.put(None)
    except Fault as exc:
        inbox.put(exc)
    except OSError:
        inbox.put(Fault("PROCESS", "无法读取控制管道"))


def main():
    seq, run_id = 0, "invalid"

    def emit(event, **payload):
        nonlocal seq
        seq += 1
        msg = dict(protocol=1, run_id=run_id, seq=seq, event=event, **payload)
        print(json.dumps(msg, allow_nan=False), flush=True)

    stage = "PROTOCOL"
    try:
        msg = read_message()
        run_id = msg["run_id"]
        if msg.keys() != {"protocol", "op", "run_id", "config"} or msg["op"] not in ("check", "run"):
            raise Fault("PROTOCOL", "首条消息需为 check 或 run")
        c = msg["config"]
        validate(c)
        if msg["op"] == "run":
            stage = "PATH"
            check_directory(run_id, c)
        stage = "IMPORT"
        np, kernel, Spectrum, env = load_kernel()
        stage = "PROCESS"
        grid, plane, fields = model(c, np, kernel, Spectrum)
        metrics = dict(dt_s=grid.dt, frequency_hz=float(plane.frequencies_hz[0]))
        if msg["op"] == "check":
            emit("checked", **metrics, **env)
            return 0

        inbox = queue.SimpleQueue()
        threading.Thread(target=read_cancel, args=(run_id, inbox), daemon=True).start()
        solver = kernel.Solver(grid, eps_r=1.0, pml=None, backend="numpy", dtype=np.float64)
        solver.e[1], solver.h[2] = fields(0)
        print(f"NumPy {np.__version__} FP64 | {grid.shape} | PML=0 | dt={grid.dt} s", file=sys.stderr)
        emit("started", pid=os.getpid())
        while True:
            if not inbox.empty():
                fault = inbox.get_nowait()
                if fault is not None:
                    raise fault
                emit("cancelled", steps_done=solver.steps)
                return 0
            if solver.steps == c["steps"]:
                break
            solver.step(min(16, c["steps"] - solver.steps), monitors=(plane,))
            emit("progress", steps_done=solver.steps)

        stage = "EXPORT"
        export(run_id, c, np, solver, plane, fields, metrics)
        emit("finished", steps_done=solver.steps, manifest="result.json")
        return 0
    except Exception as exc:
        traceback.print_exc(file=sys.stderr)
        if isinstance(exc, Fault):
            fault = exc
        elif stage == "IMPORT":
            fault = Fault(stage, f"无法导入 NumPy 或相邻 TubeFDTD 源码（{type(exc).__name__}）")
        elif stage == "PATH":
            fault = Fault(stage, "运行目录或配置快照无效")
        else:
            fault = Fault(stage, f"桥接失败，请查看 stderr.log（{type(exc).__name__}）")
        emit("failed", fault=fault.data)
        return 1


if __name__ == "__main__":
    sys.exit(main())
