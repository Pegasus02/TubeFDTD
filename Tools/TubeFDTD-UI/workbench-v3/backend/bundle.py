"""Login-side bounds and provenance checks only. No solver or GPU imports."""
import json
import math
import re
import struct
import sys

from storage import MIB, RELEASE, Refused, decode, load, read, require, sha

RESULT_LIMIT = 32 * MIB
INVENTORY_LIMIT = 44 * MIB


def keys(obj, names):
    require(type(obj) is dict and obj.keys() == set(names.split()), "UNSUPPORTED")


def _number(value):
    # Match local/engine.py without importing the solver on the login host.
    # bool is an int subclass, and JSON integers can exceed the float range.
    return type(value) in (int, float) and abs(value) <= sys.float_info.max


def _nyquist(grid):
    origin, shape, pitch = grid["origin_nm"], grid["shape"], grid["pitch_nm"]
    require(all(_number(o) for o in origin) and all(_number(h) and h > 0 for h in pitch),
            "BAD_GRID")
    try:
        require(all(math.isfinite(o + n*h) and o + h > o and o + n*h > o + (n-1)*h
                    for o, n, h in zip(origin, shape, pitch)), "BAD_GRID")
        # Follow Grid.dt for the supported second-order grid, including
        # rounding each cell width to metres before taking its reciprocal.
        dt = grid["courant"] / (299_792_458.0 * math.hypot(*(1.0 / (h / 1e9) for h in pitch)))
        require(dt > 0 and math.isfinite(dt) and math.isfinite(0.5 / dt), "BAD_GRID")
        return 0.5 / dt
    except ArithmeticError:
        raise Refused("BAD_GRID") from None


def _compact_size(value):
    return len(json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf8"))


def _manifest_header(meta):
    """Mirror manifest.rs with the pinned worker's compact result schema."""
    kernels = {k: v for k, v in meta["files"].items() if k.startswith("src/")}
    volumes = [dict(file=name, shape=[3, 1, 1, 1], dtype="<f4", axes="CXYZ",
                    unit="V/m", order="C", bytes=0, sha256="") for name in ("e.bin", "z0h.bin")]
    header = dict(schema="tube-result/2.0", physical_acceptance="not_performed",
                  input_sha256="", eps_sha256="", arrays=volumes, monitor=[], flux_w_s2={},
                  versions=dict(worker_sha256="", adapter_manifest_sha256="", kernel_files=kernels,
                                kernel_commit=meta["kernel_commit"]))
    # Input, eps, worker, adapter, two volumes and the final newline.
    return _compact_size(header) + 6*64 + 1


def _plane_bytes(m, steps, extent, first):
    """Count the two spectrum descriptors, monitor and flux entry once."""
    fs = m["frequencies_hz"]
    array = dict(file=m["id"]+".e.bin", shape=[len(fs), 3, *extent], dtype="<c16",
                 axes="FCXYZ", unit="V·s/m", order="C", bytes=48*len(fs)*math.prod(extent), sha256="")
    monitor = dict(m, frequencies_hz=[], normal="+X", window="rectangular", first_step=1,
                   last_step=steps, sample_count=steps, e_time="n", h_time="n-1/2", time_unit="dt",
                   weighting="dt*exp(+i2*pi*f*t)", normalization="none", sampling="cell_center",
                   flux_unit="W·s²")
    # Equal-width E/H filenames and units. Each array has a leading comma.
    arrays = 2*(1 + _compact_size(array) + 64)
    flux = _compact_size(m["id"]) + len(":[]")
    # Brackets already counted. Add frequencies, at least three bytes per
    # finite flux and 2*(n-1) commas, plus separators between planes.
    contents = sum(len(str(f)) + 5 for f in fs) - 2
    return arrays + _compact_size(monitor) + flux + contents + (0 if first else 2)


class MaterialRefusal(Refused):
    def __init__(self, conflict):
        super().__init__("MATERIAL_CONFLICT")
        self.detail = conflict.message[:450]


def validate(raw, eps, target):
    item = decode(raw)
    optical = "optical_scene" in item
    keys(item, "schema physics assets_sha256 scene_sha256 eps kernel_commit worker_sha256 adapter_manifest_sha256" +
         (" optical_scene" if optical else ""))
    if optical:
        sys.path.insert(0, str(RELEASE/"local"))
        try:
            from optics import MaterialConflict, verify_bundle
            try:
                verify_bundle(item)
            except MaterialConflict as conflict:
                raise MaterialRefusal(conflict) from None
        except MaterialRefusal:
            raise
        except Exception:
            raise Refused("UNSUPPORTED") from None
        finally:
            sys.path.pop(0)
    require(item["schema"] == "tube-input/2.0", "UNSUPPORTED")
    adapter = read(RELEASE/"local/adapter.json")
    meta = decode(adapter)
    require(item["kernel_commit"] == meta["kernel_commit"] and
            item["worker_sha256"] == meta["files"]["worker.py"] and
            item["adapter_manifest_sha256"] == sha(adapter), "STALE")
    require(re.fullmatch("[a-f0-9]{64}", item["scene_sha256"]) and
            all(re.fullmatch("[a-f0-9]{64}", val) and re.fullmatch("[A-Za-z][A-Za-z0-9_-]{0,63}", k)
                for k, val in item["assets_sha256"].items()), "HASH")
    p = item["physics"]
    keys(p, "schema grid boundary steps source monitors optimized")
    g, b, s = p["grid"], p["boundary"], p["source"]
    keys(g, "origin_nm shape pitch_nm courant x_order x_closure")
    keys(b, "cpml_cells order target alpha_hz")
    amp = "moment_cm" if optical and s["kind"] == "electric_dipole" else "amplitude_v_m"
    keys(s, f"kind component ijk {amp} center_step sigma_steps frequency_hz")
    require(p["schema"] == "tube-physics/2.0" and p["optimized"] is False and
            g["courant"] == 0.9 and type(g["x_order"]) is int and g["x_order"] == 2 and
            g["x_closure"] == "legacy" and
            (s["kind"] == "soft_point" or amp == "moment_cm") and s["component"] in ("Ex", "Ey", "Ez"), "UNSUPPORTED")
    shape, layers, pitch = g["shape"], b["cpml_cells"], g["pitch_nm"]
    require(all(type(a) is list and len(a) == 3 for a in (shape, layers, pitch, g["origin_nm"], s["ijk"]))
            and all(type(n) is int and type(m) is int and type(i) is int and 0 <= m <= i < n-m
                    for n, m, i in zip(shape, layers, s["ijk"]))
            and type(b["order"]) is int and 1 <= b["order"] < 2**63
            and _number(b["target"]) and 0 < b["target"] < 1
            and _number(b["alpha_hz"]) and b["alpha_hz"] >= 0
            and math.isfinite(2 * math.pi * b["alpha_hz"]), "BAD_GRID")
    nyquist = _nyquist(g)
    require(type(p["steps"]) is int and 1 <= p["steps"] <= 100000 and
            _number(s["center_step"]) and 0 <= s["center_step"] <= p["steps"] and
            _number(s["sigma_steps"]) and s["sigma_steps"] > 0 and
            _number(s[amp]) and s[amp] != 0 and
            _number(s["frequency_hz"]) and 0 < s["frequency_hz"] < nyquist, "BAD_GRID")
    if target["precision"] == "fp32":
        # The worker requires a normal, finite FP32 amplitude.
        require(2**-126 <= abs(s[amp]) <= (2 - 2**-23) * 2**127, "BAD_GRID")
    if target["engine"] == "remote.gpu":
        # Match local/engine.py and remote/src/verify.rs before staging a job.
        require(shape[0] <= 2*65535 and shape[1] <= 4*65535, "BUDGET")
    # JSON dimensions must also match the Rust reader by type. In Python,
    # list equality alone would accept 3.0 for 3 and True for a singleton axis.
    dims = item["eps"].get("shape") if type(item["eps"]) is dict else None
    require(type(dims) is list and dims == [3, *shape] and all(type(n) is int for n in dims), "BAD_GRID")
    require(item["eps"] == dict(file="eps.bin", dtype="<f4", order="C", shape=dims, sha256=sha(eps))
            and len(eps) == 12*math.prod(shape), "HASH")
    require(all(x >= 1 and math.isfinite(x) for x, in struct.iter_unpack("<f", eps)), "MISSING_MATERIAL")
    require(type(p["monitors"]) is list and 0 < len(p["monitors"]) <= 64, "UNSUPPORTED")
    names = set()
    manifest_minimum = _manifest_header(meta)
    size = math.prod(shape)*6*(4 if target["precision"] == "fp32" else 8)
    for m in p["monitors"]:
        keys(m, "id kind axis region frequencies_hz")
        name = m["id"]
        # This ID becomes a flux_w_s2 key, rejected by both remote decoders.
        require(name != "fixture_only", "UNSUPPORTED")
        require(re.fullmatch("[A-Za-z][A-Za-z0-9_-]{0,63}", name) and name.lower() not in names and
                not re.fullmatch(r"AUX|CON|PRN|NUL|(?:COM|LPT)[0-9]", name.upper()) and
                m["kind"] == "spectrum" and type(m["axis"]) is int and m["axis"] in (0, 1, 2) and
                type(m["region"]) is list and len(m["region"]) == 3 and
                all(type(v) is list and len(v) == 3 for v in m["region"]), "UNSUPPORTED")
        frequencies = m["frequencies_hz"]
        require(type(frequencies) is list and frequencies and
                all(_number(f) and 0 < f < nyquist for f in frequencies), "BAD_GRID")
        names.add(name.lower())
        for j, (lo, hi, step) in enumerate(m["region"]):
            require(type(lo) is int and type(hi) is int and type(step) is int and step == 1 and
                    layers[j] <= lo < hi <= shape[j]-layers[j] and (hi < shape[j] or shape[j] == 1) and
                    (j != m["axis"] or hi-lo == 1), "BAD_GRID")
        extent = [hi-lo for lo, hi, _ in m["region"]]
        size += 96 * len(frequencies) * math.prod(extent)
        manifest_minimum += _plane_bytes(m, p["steps"], extent, len(names) == 1)
    require(manifest_minimum <= MIB, "BUDGET")
    require(size + MIB < RESULT_LIMIT, "BUDGET")
    return p["steps"]


def worker_log(run, task):
    """Return the validated events and the exact bytes used for their receipt."""
    if not (run/"worker.jsonl").exists():
        return [], b""
    raw = read(run/"worker.jsonl", 4*MIB)
    rows = []
    step, exported = 0, False
    complete = task["terminal"] and task["slurm"] == "COMPLETED"
    for i, line in enumerate(raw.split(b"\n")[:-1], 1):
        row = decode(line)
        require(not exported and i == row["seq"] and row["run_id"] == task["task_id"] and row["v"] == 2
                and row["id"] == task["request_id"], "GAP")
        if row["type"] == "progress":
            require(row["body"]["total"] == task["total"] and type(row["body"]["step"]) is int and
                    step < row["body"]["step"] <= task["total"], "GAP")
            step = row["body"]["step"]
        elif complete:
            require(row["type"] == "state", "GAP")
            exported = row["body"]["state"] == "exported"
            require(not exported or step == task["total"], "GAP")
        rows.append(row)
    if complete:
        require(raw.endswith(b"\n"), "GAP")
    return rows, raw


def verify(run, task, rows, log):
    require(task["slurm"] == "COMPLETED" and task["exit"] == "0:0" and
            task["step"] == task["total"] and rows and rows[-1]["type"] == "state" and
            rows[-1]["body"]["state"] == "exported", "INCOMPLETE")
    exit_raw = read(run/"exit.json")
    x = decode(exit_raw)
    raw = read(run/"result.json")
    m = decode(raw)
    require(x["code"] == x["preflight_exit"] == x["launch_exit"] == 0 and x["state"] == "exported" and
            (isinstance(m["job_id"], str) or type(m["job_id"]) is int and m["job_id"] >= 0) and
            x["job_id"] == str(m["job_id"]) == task["job_id"] and
            x["submit_time"] == task["submit_time"] and x["start_time"] == task["start_time"] and
            x["node"] == task["node"].split(".")[0] == m["node"].split(".")[0] and
            x["device"]["id"] == m["device"]["id"] and x["partition"] == m["allocation"]["job_partition"] and
            x["run_id"] == m["run_id"] == task["task_id"] and
            m["id"] == task["request_id"] and m["schema"] == "tube-result/2.0" and
            x["result_sha256"] == rows[-1]["body"]["manifest_sha256"] == sha(raw) and
            m["steps_done"] == task["total"] and m["physical_acceptance"] == "not_performed" and
            all(m[k] == task[k] == x[k] for k in ("input_sha256","eps_sha256","engine","precision")), "HASH")
    data = read(run/"bundle/input.json")
    request = read(run/"request.json")
    require(sha(data) == task["input_sha256"] and sha(read(run/"bundle/eps.bin", 64*MIB)) == task["eps_sha256"]
            and sha(request) == load(run/"intent.json")["files"]["request.json"], "HASH")
    expected = {"e.bin", "z0h.bin"}
    for mon in decode(data)["physics"]["monitors"]:
        expected.update(mon["id"]+"."+field+".bin" for field in ("e", "h"))
    auxiliary = {"worker.jsonl": log, "stderr.log": read(run/"stderr.log", 4*MIB),
                 "exit.json": exit_raw, "result.json": raw, "request.json": request,
                 "bundle/input.json": data}
    files = {name: [len(body), sha(body)] for name, body in auxiliary.items()}
    remaining = RESULT_LIMIT - len(raw)
    for a in m["arrays"]:
        name = a["file"]
        require(name in expected, "INCOMPLETE")
        expected.remove(name)
        raw = read(run/name, remaining)
        require(0 < len(raw) == a["bytes"] and sha(raw) == a["sha256"], "HASH")
        files[name] = [len(raw), a["sha256"]]
        remaining -= len(raw)
    require(not expected)
    require(sum(size for size, _ in files.values()) <= INVENTORY_LIMIT, "BUDGET")
    return files
