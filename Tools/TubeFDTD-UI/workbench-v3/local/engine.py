"""Headless rc1 adapter for a frozen XYZ electric-edge permittivity bundle.

CPU and CUDA share the same Yee geometry, source law, collocation and window.
The worker pins rc1 and thread settings before importing this module.
"""
from contextlib import nullcontext
import math
from pathlib import Path, PureWindowsPath
import re
import shutil
import time

import numpy as np
from tube_fdtd import Grid, PML, Solver
from tube_fdtd.monitors import Spectrum

from common import Fault, atomic, sha
from devices import MEM_LIMIT, MIB, capabilities, cuda, peak_rss, select

_RECOVER = "请按 tube-physics/2.0 恢复字段并重新预检"


def _require(ok, field, message, hint=_RECOVER, code="BAD_GRID"):
    if not ok:
        raise Fault(code, message, field, hint)


def _keys(obj, fields, field):
    _require(isinstance(obj, dict) and obj.keys() == set(fields.split()), field,
             "配置字段缺失或多余", code="UNSUPPORTED")


def _number(x):
    return type(x) in (int, float) and abs(x) <= 1.7976931348623157e308


def _xyz(v, condition):
    return isinstance(v, list) and len(v) == 3 and all(condition(x) for x in v)


def _grid(g):
    widths = (np.full(n, float(h) / 1e9) for n, h in zip(g["shape"], g["pitch_nm"]))
    return Grid(*widths, courant=g["courant"], x_order=g["x_order"], x_closure=g["x_closure"])


def validate(physics):
    """Check sizes before allocation and reject combinations rc1 cannot represent."""
    p = physics
    _keys(p, "schema grid boundary steps source monitors optimized", "physics")
    _require(p["schema"] == "tube-physics/2.0" and p["optimized"] is False, "physics",
             "需要 2.0 物理配置并关闭 optimized", code="UNSUPPORTED")
    g, b, src = p["grid"], p["boundary"], p["source"]
    _keys(g, "origin_nm shape pitch_nm courant x_order x_closure", "grid")
    shape, pitch, origin = g["shape"], g["pitch_nm"], g["origin_nm"]
    _require(_xyz(shape, lambda x: type(x) is int and x > 0), "grid.shape",
             "网格计数须为三个正整数", "按 XYZ 填写含吸收层的总格数")
    _require(math.prod(shape) * (12 + 24) < 128*MIB, "grid.shape",
             "仅输入与 FP32 原场已超过 128 MiB 暂存预算", "请减小计算域或调整网格", "BUDGET")
    _require(_xyz(origin, _number) and _xyz(pitch, lambda x: _number(x) and x > 0),
             "grid", "网格原点和格距须有限，格距必须为正")
    _require(all(math.isfinite(o + n * h) and o + h > o and
                 o + n * h > o + (n-1) * h for o, n, h in zip(origin, shape, pitch)),
             "grid", "原点和坐标范围超出浮点分辨能力", "请将原点移近网格并核对 nm 单位")
    _require(g["courant"] == 0.9 and type(g["x_order"]) is int and
             g["x_order"] == 2 and g["x_closure"] == "legacy", "grid",
             "v2 仅支持 courant=0.9、x_order=2、x_closure=legacy", code="UNSUPPORTED")
    try:
        dt = _grid(g).dt
    except (ArithmeticError, ValueError) as exc:
        raise Fault("BAD_GRID", "无法生成有限的时间步长", "grid.pitch_nm", "请核对网格单位") from exc
    _require(math.isfinite(0.5 / dt) and dt > 0, "grid.pitch_nm", "时间步长超出可用范围")
    _keys(b, "cpml_cells order target alpha_hz", "boundary")
    layers = b["cpml_cells"]
    _require(_xyz(layers, lambda x: type(x) is int and x >= 0)
             and all(2*m < n for m, n in zip(layers, shape)), "boundary.cpml_cells",
             "CPML 必须保留内部网格", "每轴两侧各 m 格，2m 须小于总格数，0 表示周期")
    _require(type(b["order"]) is int and 1 <= b["order"] < 2**63 and _number(b["target"])
             and 0 < b["target"] < 1 and _number(b["alpha_hz"])
             and b["alpha_hz"] >= 0 and math.isfinite(2*math.pi*b["alpha_hz"]),
             "boundary", "阶数须为正整数，目标反射幅度在 (0,1) 内，α 须非负且角频率有限")
    _require(type(p["steps"]) is int and 0 < p["steps"] < 2**63, "steps", "步数必须为正整数")
    amp = "moment_cm" if src.get("kind") == "electric_dipole" else "amplitude_v_m"
    _keys(src, f"kind component ijk {amp} center_step sigma_steps frequency_hz", "source")
    _require(src["kind"] in ("soft_point","electric_dipole") and src["component"] in ("Ex", "Ey", "Ez"),
             "source", "仅支持电偶极或软点激励", "请选择 Ex、Ey 或 Ez", "UNSUPPORTED")
    _require(_xyz(src["ijk"], lambda x: type(x) is int) and
             all(m <= i < n-m for i, n, m in zip(src["ijk"], shape, layers)),
             "source.ijk", "激励点在域外或吸收层内", "请将激励移至有效内区", "OUT_OF_DOMAIN")
    _require(_number(src["center_step"]) and 0 <= src["center_step"] <= p["steps"]
             and _number(src["sigma_steps"]) and src["sigma_steps"] > 0, "source",
             "请将脉冲中心放在时间窗内并设置正的脉宽")
    _require(_number(src[amp]) and src[amp] != 0,
             "source."+amp, "激励幅度须为有限非零实数")
    nyquist = 0.5 / dt
    _require(_number(src["frequency_hz"]) and 0 < src["frequency_hz"] < nyquist,
             "source.frequency_hz", "载频越界", f"频率须在 0 和 {nyquist:.8g} Hz 之间")
    _require(isinstance(p["monitors"], list) and p["monitors"],
             "monitors", "至少需要一个通量监视面")
    names = set()
    for k, mon in enumerate(p["monitors"]):
        loc = f"monitors[{k}]"
        _keys(mon, "id kind axis region frequencies_hz", loc)
        key, axis = mon["id"], mon["axis"]
        _require(isinstance(key, str) and re.fullmatch(r"[A-Za-z][A-Za-z0-9_-]{0,63}", key)
                 and key.lower() not in names and not PureWindowsPath(key).is_reserved(),
                 loc + ".id", "监视器编号无效、重名或为系统保留名", "请使用不同的字母开头英文标识")
        names.add(key.lower())
        _require(mon["kind"] == "spectrum" and type(axis) is int and axis in (0, 1, 2),
                 loc, "仅支持 spectrum 监视面", "正向法轴 X、Y、Z 分别填 0、1、2", "UNSUPPORTED")
        fs = mon["frequencies_hz"]
        _require(isinstance(fs, list) and fs and all(_number(f) and 0 < f < nyquist for f in fs),
                 loc + ".frequencies_hz", "监视频率越界", f"频率须在 0 和 {nyquist:.8g} Hz 之间")
        _require(_xyz(mon["region"], lambda v: _xyz(v, lambda x: type(x) is int)), loc,
                 "监视范围须为三个 [start,stop,1] 整数区间")
        for j, ((lo, hi, stride), n, m) in enumerate(zip(mon["region"], shape, layers)):
            _require(m <= lo < hi <= n-m and (n == 1 or hi < n), loc + ".region",
                     "监视范围越界或缺少上邻格", "请将右开区间移入有效域并预留插值邻格")
            _require(stride == 1 and (j != axis or hi-lo == 1), loc + ".region",
                     "通量积分需要连续监视面", "请将法轴长度和各轴步距设为 1")
    _require(_spectral_bytes(p) < 128*MIB, "monitors", "频谱输出超过 128 MiB",
             "请缩小监视面或减少频点", "BUDGET")


def _spectral_bytes(p):
    return sum(2 * 3 * 16 * len(m["frequencies_hz"]) *
               math.prod(b-a for a, b, _ in m["region"]) for m in p["monitors"])


def _budget(p, width, gpu):
    # Staggered fields and inverse epsilon, metric vectors, CPML histories,
    # coefficients, spectra, copies for export, pooled buffers and JIT reserve.
    shape, layers = p["grid"]["shape"], p["boundary"]["cpml_cells"]
    v, spectra = math.prod(shape), _spectral_bytes(p)
    slabs = sum(2*m*(v//n) for m, n in zip(layers, shape))
    state = width * (9*v + 2*sum(shape) + 4*slabs + 8*sum(layers)) + spectra
    outputs = width * 6*v + spectra
    host_bytes = ((512 if gpu else 256)*MIB + 24*v + 64*sum(shape) + state
                  + 4*outputs + 8*width*v)
    device_bytes = 1024*MIB + 2*state + spectra if gpu else 0
    # Return estimates inclusive of 25% margin, rounded up.
    return (5*host_bytes+3)//4, (5*device_bytes+3)//4, outputs


def check(physics, target):
    validate(physics)
    p = physics
    layers = p["boundary"]["cpml_cells"]
    cpu, device, versions = select(target, any(layers))
    gpu = target["engine"].endswith(".gpu")
    width = 4 if target["precision"] == "fp32" else 8
    amplitude = abs(p["source"].get("moment_cm",p["source"].get("amplitude_v_m")))
    _require(width == 8 or np.finfo(np.float32).tiny <= amplitude <= np.finfo(np.float32).max,
             "source.amplitude_v_m", "激励幅度超出 FP32 正规数范围", "请调整幅度或选择 CPU FP64")
    shape = p["grid"]["shape"]
    _require(not gpu or (shape[0] <= 2*65535 and shape[1] <= 4*65535),
             "grid.shape", "CUDA 启动范围超限", "请减小 X 或 Y 格数", "BUDGET")
    h, d, out = _budget(p, width, gpu)
    hint = "请缩小计算域、监视面或减少频点，再重新预检"
    _require(h < min(MEM_LIMIT, cpu["free_bytes"]), "grid.shape",
             f"含 25% 余量需主存 {h} B，超过可用主存或 2 GiB 预算", hint, "BUDGET")
    _require(not gpu or (device["free_bytes"] >= MEM_LIMIT and d < device["free_bytes"]),
             "target.device_index", f"含余量需显存 {d} B，预检空闲显存至少 2 GiB",
             "请选择空闲显存充足的已分配卡，或稍后重试", "BUDGET")
    _require(out + 12*math.prod(shape) + MIB < 128*MIB and out + MIB < shutil.disk_usage(".").free,
             "grid.shape", f"预计输出 {out} B，超过可用空间或暂存预算", hint, "BUDGET")
    _require(not target["engine"].startswith("remote.") or out + MIB < 32*MIB, "grid.shape",
             f"预计输出 {out} B，超过 32 MiB 远程回读预算", hint, "BUDGET")
    warnings = ["CPML 层数较少，未验收反射性能"] if any(0 < m <= 3 for m in layers) else []
    return dict(estimated_host_bytes=h, estimated_device_bytes=d, output_bytes=out,
                warnings=warnings, device=device, versions=versions)


class _Point:
    def __init__(self, source, eps=None, grid=None):
        self.src = source
        self.index = (("Ex", "Ey", "Ez").index(source["component"]), *source["ijk"])
        if source["kind"] == "electric_dipole":
            # Negative difference of dipole moment over the edge dual volume.
            volume = math.prod(float(h)/1e9 for h in grid["pitch_nm"])
            self.scale = source["moment_cm"] / (8.8541878128e-12 * float(eps[self.index]) * volume)
            _require(math.isfinite(self.scale) and self.scale != 0, "source", "偶极源幅度与体积超限")
        # Keep a one-element view for in-place CUDA updates, no host readback.
        self.region = tuple(slice(i, i+1) for i in self.index)

    def bind(self, solver):
        self.dt = solver.grid.dt
        self.dtype = solver.e.dtype.type

    def add_h(self, solver):
        pass

    def add_e(self, solver):
        t = solver.steps + 1 - self.src["center_step"]
        phase = 2*math.pi*self.src["frequency_hz"]*self.dt
        if self.src["kind"] == "electric_dipole":
            def signal(k):
                u = k / self.src["sigma_steps"]
                return math.exp(-0.5*u*u)*math.sin(-phase*k)
            value = self.scale * (signal(t-1) - signal(t))
        else:
            u = t / self.src["sigma_steps"]
            value = self.src["amplitude_v_m"] * math.exp(-0.5*u*u) * math.cos(
                2*math.pi*self.src["frequency_hz"]*t*self.dt)
        solver.e[self.region] += self.dtype(value)


def solve(physics, target, eps, emit, cancelled):
    start = time.monotonic()
    def poll():
        if cancelled():
            raise Fault("CANCELLED", "任务已取消")
        if time.monotonic() - start >= 300:
            raise Fault("BUDGET", "超过本轮 5 分钟预算", "steps", "请缩小网格或减少步数并重新预检")
    poll()
    checked = check(physics, target)
    poll()
    grid = _grid(physics["grid"])
    _require(eps.shape == (3, *grid.shape) and eps.dtype == np.dtype("<f4")
             and eps.flags.c_contiguous and np.isfinite(eps).all() and eps.min() >= 1,
             "eps", "需要有效的 CXYZ 小端 FP32 电边材料数组", "请重新生成数值包", "HASH")
    use_gpu = target["engine"].endswith(".gpu")
    cp = cuda()[0] if use_gpu else None
    backend = "cuda" if use_gpu else "numpy"
    dtype = np.float32 if target["precision"] == "fp32" else np.float64
    b = physics["boundary"]
    pml = (PML(tuple(b["cpml_cells"]), b["order"], b["target"], b["alpha_hz"])
           if any(b["cpml_cells"]) else None)
    source = _Point(physics["source"],eps,physics["grid"])
    planes = [Spectrum(grid, tuple(slice(*v) for v in m["region"]), m["frequencies_hz"])
              for m in physics["monitors"]]
    arrays, flux, monitors = [], {}, []
    def publish(name, array, unit):
        poll()
        _require(np.isfinite(array).all(), name, "计算产生非有限值", "请检查激励幅度和参数", "INCOMPLETE")
        a = np.ascontiguousarray(array, dtype=array.dtype.newbyteorder("<"))
        raw = a.tobytes()
        _require(not Path(name).exists(), name, "任务输出已存在", "请创建新任务", "STALE")
        atomic(name, raw)
        arrays.append(dict(file=name, shape=list(a.shape), dtype=a.dtype.str, order="C",
                           axes="FCXYZ" if a.ndim == 5 else "CXYZ", unit=unit,
                           bytes=len(raw), sha256=sha(raw)))

    total = physics["steps"]
    resources = dict(estimated_host_bytes=checked["estimated_host_bytes"],
                     estimated_device_bytes=checked["estimated_device_bytes"], margin_percent=25)
    with cp.cuda.Device(target["device_index"]) if use_gpu else nullcontext():
        try:
            with np.errstate(over="raise", divide="raise", invalid="raise"):
                solver = Solver(grid, eps_r=eps, backend=backend, dtype=dtype, pml=pml, optimized=False)
        except ArithmeticError as exc:
            raise Fault("BAD_GRID", "网格或 CPML 系数超出可用数值范围", "boundary",
                        "请核对格距、阶数和吸收层参数") from exc
        solver.synchronize()
        _require(solver.backend == backend and solver.e.dtype == dtype and solver.h.dtype == dtype
                 and (not use_gpu or solver.e.device.id == solver.h.device.id == target["device_index"]),
                 "target", "求解器设备或精度不匹配", "请检查设备选择后重新预检", "NO_DEVICE")
        emit("state", {"state": "running"})
        started = time.monotonic()
        while solver.steps < total:
            poll()
            solver.step(min(8, total - solver.steps), source=source, monitors=planes)
            solver.synchronize()
            emit("progress", dict(step=solver.steps, total=total,
                                  elapsed_ms=int((time.monotonic()-started)*1000)))
        poll()
        emit("state", {"state": "solver_exited"})
        emit("state", {"state": "exporting"})
        for filename, field in (("e.bin", solver.e), ("z0h.bin", solver.h)):
            publish(filename, cp.asnumpy(field) if use_gpu else field, "V/m")
        for spec, plane in zip(physics["monitors"], planes):
            key = spec["id"]
            _require(plane.first_step == 1 and plane.count == total, key, "采样窗口不完整",
                     "请重新启动任务", "INCOMPLETE")
            e, h = plane.result()
            publish(f"{key}.e.bin", e, "V·s/m")
            publish(f"{key}.h.bin", h, "A·s/m")
            value = plane.flux(spec["axis"])
            _require(np.isfinite(value).all(), key, "谱通量非有限", "请检查参数", "INCOMPLETE")
            flux[key] = value.tolist()
            monitors.append(dict(spec, normal="+" + "XYZ"[spec["axis"]], window="rectangular",
                                 first_step=1, last_step=total, sample_count=plane.count,
                                 e_time="n", h_time="n-1/2", time_unit="dt", weighting="dt*exp(+i2*pi*f*t)",
                                 normalization="none", sampling="cell_center", flux_unit="W·s²"))
        solver.synchronize()
        if use_gpu:
            resources.update(cupy_pool_reserved_bytes=cp.get_default_memory_pool().total_bytes(),
                             device_free_after_bytes=cp.cuda.runtime.memGetInfo()[0],
                             actual_cuda_index=cp.cuda.runtime.getDevice())
        resources.update(process_peak_rss_bytes=peak_rss())
    poll()
    return dict(backend=solver.backend, device=checked["device"], precision=target["precision"],
                versions=checked["versions"], dt_s=grid.dt, steps_done=solver.steps,
                monitor=monitors, flux_w_s2=flux, arrays=arrays, resources=resources)
