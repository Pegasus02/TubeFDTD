"""Login-side bounds and provenance checks only. No solver or GPU imports."""
import math
import re
import struct

from storage import MIB, RELEASE, Refused, decode, load, read, require, save, sha


def keys(obj, names):
    require(type(obj) is dict and obj.keys() == set(names.split()), "UNSUPPORTED")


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
        import sys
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
            g["courant"] == 0.9 and g["x_order"] == 2 and g["x_closure"] == "legacy" and
            (s["kind"] == "soft_point" or amp == "moment_cm") and s["component"] in ("Ex", "Ey", "Ez"), "UNSUPPORTED")
    shape, layers, pitch = g["shape"], b["cpml_cells"], g["pitch_nm"]
    require(all(type(a) is list and len(a) == 3 for a in (shape, layers, pitch, g["origin_nm"], s["ijk"]))
            and all(type(n) is int and type(m) is int and type(i) is int and 0 <= m <= i < n-m
                    for n, m, i in zip(shape, layers, s["ijk"]))
            and all(h > 0 for h in pitch) and 0 < b["target"] < 1 and b["alpha_hz"] >= 0 and
            type(b["order"]) is int and b["order"] >= 1, "BAD_GRID")
    require(item["eps"] == dict(file="eps.bin", dtype="<f4", order="C", shape=[3, *shape], sha256=sha(eps))
            and len(eps) == 12*math.prod(shape), "HASH")
    require(all(x >= 1 and math.isfinite(x) for x, in struct.iter_unpack("<f", eps)), "MISSING_MATERIAL")
    nyquist = 299792458.0 * math.hypot(*(1e9/h for h in pitch)) / 1.8
    require(type(p["steps"]) is int and 1 <= p["steps"] <= 100000 and
            0 <= s["center_step"] <= p["steps"] and s["sigma_steps"] > 0 and
            s[amp] != 0 and 0 < s["frequency_hz"] < nyquist, "BAD_GRID")
    require(type(p["monitors"]) is list and 0 < len(p["monitors"]) <= 64, "UNSUPPORTED")
    names = set()
    size = math.prod(shape)*6*(4 if target["precision"] == "fp32" else 8)
    for m in p["monitors"]:
        keys(m, "id kind axis region frequencies_hz")
        name = m["id"]
        require(re.fullmatch("[A-Za-z][A-Za-z0-9_-]{0,63}", name) and name.lower() not in names and
                m["kind"] == "spectrum" and type(m["axis"]) is int and m["axis"] in (0, 1, 2) and
                len(m["region"]) == 3 and m["frequencies_hz"] and
                all(0 < f < nyquist for f in m["frequencies_hz"]), "UNSUPPORTED")
        names.add(name.lower())
        for j, (lo, hi, step) in enumerate(m["region"]):
            require(type(lo) is int and type(hi) is int and step == 1 and
                    layers[j] <= lo < hi <= shape[j]-layers[j] and (hi < shape[j] or shape[j] == 1) and
                    (j != m["axis"] or hi-lo == 1), "BAD_GRID")
        size += 96 * len(m["frequencies_hz"]) * math.prod(hi-lo for lo, hi, _ in m["region"])
    require(size < 31*MIB, "BUDGET")
    return p["steps"]


def worker_rows(run, task):
    if not (run/"worker.jsonl").exists():
        return []
    raw = read(run/"worker.jsonl", 4*MIB)
    rows = []
    for i, line in enumerate(raw.split(b"\n")[:-1], 1):
        row = decode(line)
        require(i == row["seq"] and row["run_id"] == task["task_id"] and row["v"] == 2
                and row["id"] == task["request_id"], "GAP")
        if row["type"] == "progress":
            require(row["body"]["total"] == task["total"] and
                    0 < row["body"]["step"] <= task["total"], "GAP")
        rows.append(row)
    if task["terminal"] and task["slurm"] == "COMPLETED":
        require(raw.endswith(b"\n"), "GAP")
    return rows


def verify(run, task, rows):
    require(task["slurm"] == "COMPLETED" and task["exit"] == "0:0" and
            task["step"] == task["total"] and rows and rows[-1]["type"] == "state" and
            rows[-1]["body"]["state"] == "exported", "INCOMPLETE")
    x = load(run/"exit.json")
    raw = read(run/"result.json")
    m = decode(raw)
    require(x["code"] == x["launch_exit"] == 0 and x["state"] == "exported" and
            x["job_id"] == str(m["job_id"]) == task["job_id"] and
            x["submit_time"] == task["submit_time"] and x["start_time"] == task["start_time"] and
            x["node"] == task["node"].split(".")[0] and
            x["run_id"] == m["run_id"] == task["task_id"] and
            m["id"] == task["request_id"] and m["schema"] == "tube-result/2.0" and
            x["result_sha256"] == rows[-1]["body"]["manifest_sha256"] == sha(raw) and
            m["steps_done"] == task["total"] and m["physical_acceptance"] == "not_performed" and
            all(m[k] == task[k] == x[k] for k in ("input_sha256","eps_sha256","engine","precision")), "HASH")
    data = read(run/"bundle/input.json")
    require(sha(data) == task["input_sha256"] and sha(read(run/"bundle/eps.bin", 64*MIB)) == task["eps_sha256"]
            and sha(read(run/"request.json")) == load(run/"intent.json")["files"]["request.json"], "HASH")
    expected = {"e.bin", "z0h.bin"}
    for mon in decode(data)["physics"]["monitors"]:
        expected.update(mon["id"]+"."+field+".bin" for field in ("e", "h"))
    files = {}
    remaining = 32*MIB
    for a in m["arrays"]:
        name = a["file"]
        require(name in expected, "INCOMPLETE")
        expected.remove(name)
        raw = read(run/name, remaining)
        require(0 < len(raw) == a["bytes"] and sha(raw) == a["sha256"], "HASH")
        files[name] = [len(raw), a["sha256"]]
        remaining -= len(raw)
    require(not expected)
    for name in ("worker.jsonl","stderr.log","exit.json","result.json","request.json","bundle/input.json"):
        raw = read(run/name, 4*MIB)
        files[name] = [len(raw), sha(raw)]
    return files
