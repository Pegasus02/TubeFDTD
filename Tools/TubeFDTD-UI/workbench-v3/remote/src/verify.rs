//! Verify the original bytes, never a re-serialization. Only locally derived
//! filenames are opened. The caller owns the private, canonical task root and
//! verifies the Slurm receipt, allocation and exit separately.
use crate::{sha, strict};
#[path = "../../manifest.rs"]
mod manifest;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Read,
    path::Path,
};

const KERNEL: &str = "d0159fb6ce5824fdf5510d803454feb290904187";
const JSON_LIMIT: u64 = 1 << 20;
const RESULT_LIMIT: u64 = 32 << 20;
const LIMIT: &str = "BUDGET:远程结果超过 32 MiB 或数组尺寸溢出";
const INCOMPLETE: &str = "INCOMPLETE:回读文件缺失、截断或仍在变化";
const INVALID: &str = "UNSUPPORTED:数值包与 2.0 规格不符，需在本机重新准备";
const GRID: &str = "BAD_GRID:核对三轴网格、吸收层、时间步和激励位置";
const MONITOR: &str = "BAD_GRID:核对监视面、采样索引和频率";
const META: &str = "INCOMPLETE:数组清单的文件、形状、类型、轴序、单位或字节数不符";
const HASH: &str = "HASH:文件 SHA-256 与本次清单或请求不符";

fn require(ok: bool, why: &str) -> Result<(), String> {
    if ok {
        Ok(())
    } else {
        Err(why.to_owned())
    }
}

fn read(root: &Path, file: &str, limit: u64) -> Result<Vec<u8>, String> {
    let p = root.join(file);
    let io = |_| INCOMPLETE;
    let meta = fs::symlink_metadata(&p).map_err(io)?;
    require(
        meta.is_file()
            && !meta.is_symlink()
            && p.canonicalize().map_err(io)? == root.canonicalize().map_err(io)?.join(file),
        "UNSUPPORTED:只可读取本任务目录内无重定向的普通文件",
    )?;
    require(meta.len() <= limit, "BUDGET:回读文件超出预期长度")?;
    let mut data = Vec::with_capacity(meta.len() as usize);
    File::open(p)
        .map_err(io)?
        .take(limit + 1)
        .read_to_end(&mut data)
        .map_err(io)?;
    require(data.len() as u64 == meta.len(), INCOMPLETE)?;
    Ok(data)
}

fn fields(value: &Value, names: &[&str]) -> bool {
    value.as_object().is_some_and(|obj| {
        obj.len() == names.len() && names.iter().all(|name| obj.contains_key(*name))
    })
}

fn digest(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
    })
}

fn id(s: &str) -> bool {
    s.len() <= 64
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

fn valid_name(s: &str) -> bool {
    let name = s.to_ascii_uppercase();
    id(s)
        && !matches!(name.as_str(), "AUX" | "CON" | "PRN" | "NUL")
        && !matches!(
            name.as_bytes(),
            [b'C', b'O', b'M', b'0'..=b'9'] | [b'L', b'P', b'T', b'0'..=b'9']
        )
}

fn size(shape: &[u64], width: u64) -> Result<u64, String> {
    shape.iter().try_fold(width, |bytes, &dim| {
        bytes
            .checked_mul(dim)
            .filter(|n| (1..=RESULT_LIMIT).contains(n))
            .ok_or_else(|| LIMIT.into())
    })
}

fn indices(v: &Value) -> Result<[u64; 3], String> {
    serde_json::from_value(v.clone()).map_err(|_| GRID.into())
}

fn number(v: &Value) -> bool {
    v.as_f64().is_some_and(f64::is_finite)
}

// Mirrors Grid.dt for comparison only. The solver always uses its own Grid.
fn grid_dt(grid: &Value) -> Result<f64, String> {
    let pitch: [f64; 3] = serde_json::from_value(grid["pitch_nm"].clone()).map_err(|_| GRID)?;
    require(pitch.iter().all(|&x| x.is_finite() && x > 0.0), GRID)?;
    let [x, y, z] = pitch.map(|x| 1.0 / (x / 1e9));
    let dt = 0.9 / (299_792_458.0 * x.hypot(y).hypot(z));
    require(dt.is_finite() && dt > 0.0 && (0.5 / dt).is_finite(), GRID)?;
    Ok(dt)
}

struct Layout {
    shape: Vec<u64>,
    dtype: &'static str,
    unit: &'static str,
    bytes: u64,
}

/// Derive all expected names and shapes from the frozen job, without consulting
/// the untrusted result manifest. Case-fold monitor IDs for Windows collisions.
fn layouts(physics: &Value, fp64: bool) -> Result<BTreeMap<String, Layout>, String> {
    let grid = &physics["grid"];
    let shape = indices(&grid["shape"])?;
    let cpml = indices(&physics["boundary"]["cpml_cells"])?;
    let dt = grid_dt(grid)?;
    let monitors = physics["monitors"]
        .as_array()
        .filter(|m| !m.is_empty())
        .ok_or(MONITOR)?;
    let mut items = BTreeMap::new();
    // The v1 backend requires array bytes < 31 MiB, leaving room for result.json.
    let mut budget = RESULT_LIMIT - JSON_LIMIT - 1;
    let mut add = |name, shape: Vec<u64>, dtype, unit, width| -> Result<(), String> {
        let bytes = size(&shape, width)?;
        budget = budget
            .checked_sub(bytes)
            .ok_or("BUDGET:普通远端任务的结果数组须小于 31 MiB")?;
        items.insert(
            name,
            Layout {
                shape,
                dtype,
                unit,
                bytes,
            },
        );
        Ok(())
    };
    let (dtype, width) = if fp64 { ("<f8", 8) } else { ("<f4", 4) };
    for name in ["e.bin", "z0h.bin"] {
        add(
            name.to_owned(),
            [vec![3], shape.to_vec()].concat(),
            dtype,
            "V/m",
            width,
        )?;
    }
    let mut ids = std::collections::BTreeSet::new();
    for mon in monitors {
        let name = mon["id"].as_str().ok_or(MONITOR)?;
        let axis = mon["axis"].as_u64().filter(|&x| x < 3).ok_or(MONITOR)?;
        let freq = mon["frequencies_hz"].as_array().ok_or(MONITOR)?;
        require(
            valid_name(name) && ids.insert(name.to_ascii_lowercase()),
            "BAD_GRID:远端监视面 ID 重复或无效，请避开 AUX、CON、PRN、NUL、COM0–9 和 LPT0–9",
        )?;
        require(
            fields(mon, &["id", "kind", "axis", "region", "frequencies_hz"])
                && mon["kind"] == "spectrum"
                && !freq.is_empty()
                && freq
                    .iter()
                    .all(|f| f.as_f64().is_some_and(|v| v > 0.0 && v < 0.5 / dt)),
            MONITOR,
        )?;
        let region = mon["region"]
            .as_array()
            .filter(|r| r.len() == 3)
            .ok_or(MONITOR)?;
        let mut dims = vec![freq.len() as u64, 3];
        for (i, slice) in region.iter().enumerate() {
            let [start, stop, stride] = indices(slice)?;
            require(
                cpml[i] <= start
                    && start < stop
                    && stop <= shape[i].saturating_sub(cpml[i])
                    && stride == 1,
                MONITOR,
            )?;
            let count = stop - start;
            require(
                (i as u64 != axis || count == 1) && (shape[i] == 1 || stop < shape[i]),
                MONITOR,
            )?;
            dims.push(count);
        }
        add(format!("{name}.e.bin"), dims.clone(), "<c16", "V·s/m", 16)?;
        add(format!("{name}.h.bin"), dims, "<c16", "A·s/m", 16)?;
    }
    Ok(items)
}

/// Reject free-form fields before upload, even when their enclosing hash is valid.
fn physics(v: &Value) -> Result<(), String> {
    let g = &v["grid"];
    let b = &v["boundary"];
    let s = &v["source"];
    let dipole = s["kind"] == "electric_dipole";
    let amplitude = if dipole { "moment_cm" } else { "amplitude_v_m" };
    require(
        fields(
            v,
            &[
                "schema",
                "grid",
                "boundary",
                "source",
                "monitors",
                "steps",
                "optimized",
            ],
        ) && v["schema"] == "tube-physics/2.0"
            && v["optimized"] == false
            && v["steps"].as_u64().is_some_and(|n| n > 0)
            && fields(
                g,
                &[
                    "origin_nm",
                    "shape",
                    "pitch_nm",
                    "courant",
                    "x_order",
                    "x_closure",
                ],
            )
            && g["origin_nm"]
                .as_array()
                .is_some_and(|a| a.len() == 3 && a.iter().all(number))
            && g["courant"] == 0.9
            && g["x_order"] == 2
            && g["x_closure"] == "legacy"
            && fields(b, &["cpml_cells", "order", "target", "alpha_hz"])
            && b["order"].as_u64().is_some_and(|v| v > 0)
            && b["target"].as_f64().is_some_and(|v| v > 0.0 && v < 1.0)
            && b["alpha_hz"].as_f64().is_some_and(|v| v >= 0.0)
            && fields(
                s,
                &[
                    "kind",
                    "component",
                    "ijk",
                    amplitude,
                    "center_step",
                    "sigma_steps",
                    "frequency_hz",
                ],
            )
            && (dipole || s["kind"] == "soft_point")
            && matches!(s["component"].as_str(), Some("Ex" | "Ey" | "Ez"))
            && s[amplitude].as_f64().is_some_and(|v| v != 0.0)
            && s["center_step"]
                .as_f64()
                .is_some_and(|x| x >= 0.0 && x <= v["steps"].as_f64().unwrap_or_default())
            && s["sigma_steps"].as_f64().is_some_and(|v| v > 0.0),
        INVALID,
    )?;
    let nyquist = 0.5 / grid_dt(g)?;
    require(
        s["frequency_hz"]
            .as_f64()
            .is_some_and(|v| v > 0.0 && v < nyquist),
        GRID,
    )?;
    let shape = indices(&g["shape"])?;
    let cpml = indices(&b["cpml_cells"])?;
    let ijk = indices(&s["ijk"])?;
    require(
        (0..3).all(|i| {
            cpml[i] < shape[i].div_ceil(2) && cpml[i] <= ijk[i] && ijk[i] < shape[i] - cpml[i]
        }),
        GRID,
    )?;
    layouts(v, false)?;
    Ok(())
}

pub fn input(bundle: &Path, input_sha: &str) -> Result<Value, String> {
    let v = input_metadata(bundle, input_sha)?;
    let eps = &v["eps"];
    let [x, y, z] = indices(&v["physics"]["grid"]["shape"])?;
    let expected = size(&[3, x, y, z], 4)?;
    let bytes = read(bundle, "eps.bin", expected)?;
    require(bytes.len() as u64 == expected, INCOMPLETE)?;
    require(eps["sha256"] == sha(&bytes), HASH)?;
    require(
        bytes.as_chunks::<4>().0.iter().all(|&b| {
            let value = f32::from_le_bytes(b);
            value.is_finite() && value >= 1.0
        }),
        "MISSING_MATERIAL:电边介电常数须为不小于 1 的有限值",
    )?;
    Ok(v)
}

/// A clean client receives frozen metadata with the result. The raw eps field
/// remains at the backend and is checked there before and after the solve.
pub(super) fn input_metadata(bundle: &Path, input_sha: &str) -> Result<Value, String> {
    let bytes = read(bundle, "input.json", JSON_LIMIT)?;
    require(sha(&bytes) == input_sha, HASH)?;
    let v = strict(&bytes)?;
    let eps = &v["eps"];
    let mut core = v.clone();
    if let Some(raw) = core.as_object_mut().ok_or(INVALID)?.remove("optical_scene") {
        let bytes = raw.as_str().ok_or(INVALID)?.as_bytes();
        require(sha(bytes) == v["scene_sha256"], HASH)?;
        let doc = strict(bytes)?;
        require(
            doc["schema"] == "tube-scene/2.0"
                && doc["physics"] == v["physics"]
                && doc["optics"]["accepted"].is_array(),
            INVALID,
        )?;
    } else {
        require(v["physics"]["source"]["kind"] == "soft_point", INVALID)?;
    }
    require(
        fields(
            &core,
            &[
                "schema",
                "physics",
                "scene_sha256",
                "assets_sha256",
                "eps",
                "kernel_commit",
                "worker_sha256",
                "adapter_manifest_sha256",
            ],
        ) && v["schema"] == "tube-input/2.0"
            && v["kernel_commit"] == KERNEL
            && digest(&v["scene_sha256"])
            && digest(&v["worker_sha256"])
            && digest(&v["adapter_manifest_sha256"])
            && v["assets_sha256"]
                .as_object()
                .is_some_and(|m| m.iter().all(|(name, hash)| id(name) && digest(hash)))
            && fields(eps, &["file", "shape", "dtype", "order", "sha256"])
            && eps["file"] == "eps.bin"
            && eps["dtype"] == "<f4"
            && eps["order"] == "C",
        INVALID,
    )?;
    physics(&v["physics"])?;
    let [x, y, z] = indices(&v["physics"]["grid"]["shape"])?;
    require(eps["shape"] == json!([3, x, y, z]), GRID)?;
    require(digest(&eps["sha256"]), HASH)?;
    Ok(v)
}

/// Same estimates as local/engine.py::_budget. This is the client-side
/// preflight only. The worker rechecks live device and cgroup limits in Slurm.
pub fn estimate(input: &Value, target: &Value) -> Result<(u64, u64, u64), String> {
    let p = &input["physics"];
    // Submission policy only. Previously verified history remains readable.
    require(
        p["steps"]
            .as_u64()
            .is_some_and(|n| (1..=100_000).contains(&n)),
        "BAD_GRID:普通远端任务限 1–100000 步",
    )?;
    let monitors = p["monitors"]
        .as_array()
        .filter(|m| (1..=64).contains(&m.len()))
        .ok_or("UNSUPPORTED:普通远端任务限 1–64 个监视面")?;
    require(
        monitors.iter().all(|m| m["id"] != "fixture_only"),
        "UNSUPPORTED:普通远端保留监视面 ID fixture_only，请在源模型改名并重新准备",
    )?;
    // Keep input_metadata readable for history and pending-request lookup.
    require(
        input["assets_sha256"].get("fixture_only").is_none(),
        "UNSUPPORTED:普通远端保留 CAD 网格节点 ID fixture_only，请在源模型改名并重新准备",
    )?;
    let (gpu, width) = match (target["engine"].as_str(), target["precision"].as_str()) {
        (Some("remote.cpu"), Some("fp32")) => (false, 4_u64),
        (Some("remote.cpu"), Some("fp64")) => (false, 8),
        (Some("remote.gpu"), Some("fp32")) => (true, 4),
        _ => return Err("UNSUPPORTED:远程 GPU 只支持 fp32，CPU 支持 fp32 和 fp64".into()),
    };
    let shape = indices(&p["grid"]["shape"])?;
    let layers = indices(&p["boundary"]["cpml_cells"])?;
    require((0..3).all(|i| layers[i] < shape[i].div_ceil(2)), GRID)?;
    let src = &p["source"];
    let amplitude = src
        .get("moment_cm")
        .unwrap_or(&src["amplitude_v_m"])
        .as_f64()
        .ok_or(GRID)?
        .abs();
    require(
        width == 8 || (f32::MIN_POSITIVE as f64..=f32::MAX as f64).contains(&amplitude),
        GRID,
    )?;
    require(
        !gpu || (shape[0] <= 2 * 65535 && shape[1] <= 4 * 65535),
        "BUDGET:CUDA 网格超出启动范围",
    )?;
    // layouts limits total output bytes before any resource arithmetic.
    // This bounds cells, axis sizes, PML slabs and spectra well within u64.
    let outputs: u64 = layouts(p, width == 8)?.values().map(|a| a.bytes).sum();
    manifest::preflight(p).map_err(|reason| format!("BUDGET:{reason}"))?;
    let cells = shape.iter().product::<u64>();
    let spectra = outputs - width * 6 * cells;
    let slabs = (0..3)
        .map(|i| 2 * layers[i] * (cells / shape[i]))
        .sum::<u64>();
    let axes = shape.iter().sum::<u64>();
    let state =
        width * (9 * cells + 2 * axes + 4 * slabs + 8 * layers.iter().sum::<u64>()) + spectra;
    let host = ((if gpu { 512 } else { 256 }) << 20)
        + 24 * cells
        + 64 * axes
        + state
        + 4 * outputs
        + 8 * width * cells;
    let device = if gpu {
        (1024 << 20) + 2 * state + spectra
    } else {
        0
    };
    let host = (host * 5).div_ceil(4);
    require(host < 2 << 30, "BUDGET:加 25% 余量后主存预估超过 2 GiB")?;
    Ok((host, (device * 5).div_ceil(4), outputs))
}

fn arrays(
    root: &Path,
    items: &Value,
    physics: &Value,
    fp64: bool,
    manifest_bytes: u64,
) -> Result<(), String> {
    let expected = layouts(physics, fp64)?;
    let list = items
        .as_array()
        .filter(|a| a.len() == expected.len())
        .ok_or(META)?;
    let mut descriptors = BTreeMap::new();
    for item in list {
        let key = item["file"].as_str().ok_or(META)?;
        require(descriptors.insert(key, item).is_none(), META)?;
    }
    let mut budget = RESULT_LIMIT - manifest_bytes;
    for (file, layout) in expected {
        budget = budget.checked_sub(layout.bytes).ok_or(LIMIT)?;
        let d = descriptors.get(file.as_str()).ok_or(META)?;
        let axes = if layout.dtype == "<c16" {
            "FCXYZ"
        } else {
            "CXYZ"
        };
        require(
            fields(
                d,
                &[
                    "file", "shape", "dtype", "order", "axes", "unit", "bytes", "sha256",
                ],
            ) && d["shape"] == json!(layout.shape)
                && d["bytes"] == layout.bytes
                && d["order"] == "C"
                && d["dtype"] == layout.dtype
                && d["unit"] == layout.unit
                && d["axes"] == axes,
            META,
        )?;
        let raw = read(root, &file, layout.bytes)?;
        require(raw.len() as u64 == layout.bytes, INCOMPLETE)?;
        require(d["sha256"] == sha(&raw), HASH)?;
        let finite = match layout.dtype {
            "<f4" => raw
                .as_chunks::<4>()
                .0
                .iter()
                .all(|&v| f32::from_le_bytes(v).is_finite()),
            // <c16 has two consecutive f64 values. Inspect both.
            _ => raw
                .as_chunks::<8>()
                .0
                .iter()
                .all(|&v| f64::from_le_bytes(v).is_finite()),
        };
        require(finite, "INCOMPLETE:时域场或复谱包含非有限数")?;
    }
    Ok(())
}

fn spectra(v: &Value, p: &Value) -> Result<(), String> {
    let dt = grid_dt(&p["grid"])?;
    let reason = "INCOMPLETE:时间步、监视面、频率、采样窗口或谱通量不符";
    require(
        v["steps_done"] == p["steps"]
            && v["dt_s"]
                .as_f64()
                .is_some_and(|x| (x / dt - 1.0).abs() < 1e-13),
        reason,
    )?;
    let monitors = p["monitors"].as_array().ok_or(MONITOR)?;
    let items = v["monitor"]
        .as_array()
        .filter(|a| a.len() == monitors.len())
        .ok_or(reason)?;
    let flux = v["flux_w_s2"]
        .as_object()
        .filter(|m| m.len() == monitors.len())
        .ok_or(reason)?;
    for (original, m) in monitors.iter().zip(items) {
        let id = original["id"].as_str().ok_or(MONITOR)?;
        let normal = match original["axis"].as_u64() {
            Some(0) => "+X",
            Some(1) => "+Y",
            Some(2) => "+Z",
            _ => return Err(MONITOR.into()),
        };
        let values = flux.get(id).and_then(Value::as_array).ok_or(reason)?;
        require(
            m["id"] == id
                && m["kind"] == "spectrum"
                && m["region"] == original["region"]
                && m["axis"] == original["axis"]
                && m["normal"] == normal
                && m["frequencies_hz"] == original["frequencies_hz"]
                && m["first_step"] == 1
                && m["last_step"] == p["steps"]
                && m["sample_count"] == p["steps"]
                && m["window"] == "rectangular"
                && m["e_time"] == "n"
                && m["h_time"] == "n-1/2"
                && m["time_unit"] == "dt"
                && m["weighting"] == "dt*exp(+i2*pi*f*t)"
                && m["normalization"] == "none"
                && m["sampling"] == "cell_center"
                && m["flux_unit"] == "W·s²"
                && values.len() == original["frequencies_hz"].as_array().ok_or(MONITOR)?.len()
                && values.iter().all(number),
            reason,
        )?;
    }
    Ok(())
}

fn nonempty(v: &Value) -> bool {
    v.as_str()
        .is_some_and(|s| !s.trim().is_empty() && !s.contains(char::is_control))
}

fn device(v: &Value, target: &Value, input: &Value) -> Result<(), String> {
    let ver = &v["versions"];
    require(
        ver["kernel_commit"] == input["kernel_commit"]
            && ver["worker_sha256"] == input["worker_sha256"]
            && ver["adapter_manifest_sha256"] == input["adapter_manifest_sha256"]
            && nonempty(&ver["python"])
            && nonempty(&ver["numpy"]),
        "HASH:求解程序、适配层或运行库版本记录缺失或不符",
    )?;
    let dev = &v["device"];
    let ok = match target["engine"].as_str() {
        Some("remote.cpu") => {
            v["backend"] == "numpy"
                && dev["threads"] == 1
                && dev["index"].is_null()
                && ver["cupy"].is_null()
                && ver["cuda_runtime"].is_null()
                && matches!(target["precision"].as_str(), Some("fp32" | "fp64"))
        }
        Some("remote.gpu") => {
            v["backend"] == "cuda"
                && target["precision"] == "fp32"
                && dev["index"] == 0
                && v["resources"]["actual_cuda_index"] == 0
                && nonempty(&dev["id"])
                && nonempty(&ver["cupy"])
                && (nonempty(&ver["driver"]) || number(&ver["driver_api"]))
                && number(&ver["cuda_runtime"])
                && dev["free_bytes"].as_u64().is_some_and(|n| n >= 2 << 30)
        }
        _ => false,
    };
    require(
        ok && nonempty(&dev["name"])
            && dev["index"] == target["device_index"]
            && v["precision"] == target["precision"]
            && v["engine"] == target["engine"],
        "NO_DEVICE:回读的引擎、设备、精度或运行库与请求不符",
    )
}

pub fn result(dir: &Path, input: &Value, request: &Value, job_id: &str) -> Result<Value, String> {
    let bytes = read(dir, "result.json", JSON_LIMIT)?;
    let v = strict(&bytes)?;
    let body = &request["body"];
    let p = &input["physics"];
    require(
        v["schema"] == "tube-result/2.0"
            && v.get("fixture_only").is_none()
            && v["physical_acceptance"] == "not_performed",
        "UNSUPPORTED:结果版本或验收标记不符",
    )?;
    require(
        v["id"] == request["id"]
            && v["run_id"] == body["run_id"]
            && nonempty(&v["node"])
            && nonempty(&v["allocation"]["job_partition"])
            && (v["job_id"] == job_id
                || v["job_id"]
                    .as_u64()
                    .is_some_and(|n| n.to_string() == job_id)),
        "STALE:请求、运行标识或调度作业号不匹配",
    )?;
    require(
        v["input_sha256"] == body["input_sha256"] && v["eps_sha256"] == input["eps"]["sha256"],
        HASH,
    )?;
    device(&v, &body["target"], input)?;
    spectra(&v, p)?;
    arrays(
        dir,
        &v["arrays"],
        p,
        v["precision"] == "fp64",
        bytes.len() as u64,
    )?;
    Ok(v)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tempfile::TempDir;

    pub(crate) fn inert_result() -> (TempDir, Value) {
        let f = Fixture::new();
        (f.tmp, f.result)
    }

    // Inert synthetic arrays exercise the actual production decoder. No upload,
    // solver, scheduler or permanent result directory is involved.
    struct Fixture {
        tmp: TempDir,
        input: Value,
        launch: Value,
        result: Value,
    }
    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let scene = include_bytes!("../../spec/fixtures/imported.json");
            let physics = strict(scene).unwrap()["physics"].clone();
            let static_case = strict(include_bytes!("../../spec/fixtures/protocol.json")).unwrap();
            let target = strict(include_bytes!("../../spec/fixtures/targets.json")).unwrap();
            let eps = 1.0_f32.to_le_bytes().repeat(3 * 64 * 40 * 48);
            let input = json!({
                "schema":"tube-input/2.0", "scene_sha256":sha(scene), "assets_sha256":{},
                "physics":physics, "kernel_commit":KERNEL,
                "worker_sha256":sha(b"mock worker"), "adapter_manifest_sha256":sha(b"mock manifest"),
                "eps":{"file":"eps.bin","dtype":"<f4","shape":[3,64,40,48],"order":"C","sha256":sha(&eps)}
            });
            let bytes = serde_json::to_vec(&input).unwrap();
            fs::write(tmp.path().join("eps.bin"), eps).unwrap();
            fs::write(tmp.path().join("input.json"), &bytes).unwrap();
            let launch = json!({
                "v":2,"id":"test","op":"launch",
                "body":{"run_id":"2937bab8-aef6-453b-8161-daaaaaaabbbb","target":target[2],
                "input_sha256":sha(&bytes),"bundle":"bundle","ticket":"mock"}
            });
            let mut arrays = vec![];
            for (i, expected) in static_case["expected_files"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
            {
                let file = expected[0].as_str().unwrap();
                let n = [1_474_560, 1_474_560, 54_720, 54_720][i];
                let binary = vec![0_u8; n];
                fs::write(tmp.path().join(file), &binary).unwrap();
                arrays.push(json!({"file":file,"dtype":expected[1],"shape":expected[2],
                    "order":"C","axes":if i < 2 {"CXYZ"} else {"FCXYZ"},
                    "unit":(["V/m","V/m","V·s/m","A·s/m"][i]),"bytes":n,"sha256":sha(&binary)}));
            }
            let mut m = physics["monitors"][0].clone();
            m["first_step"] = json!(1);
            m["last_step"] = json!(160);
            m["sample_count"] = json!(160);
            m["normal"] = json!("+X");
            m["e_time"] = json!("n");
            m["h_time"] = json!("n-1/2");
            m["time_unit"] = json!("dt");
            m["weighting"] = json!("dt*exp(+i2*pi*f*t)");
            m["normalization"] = json!("none");
            m["sampling"] = json!("cell_center");
            m["flux_unit"] = json!("W·s²");
            m["window"] = json!("rectangular");
            let result = json!({
                "schema":"tube-result/2.0","id":launch["id"],"run_id":launch["body"]["run_id"],
                "input_sha256":sha(&bytes),"eps_sha256":input["eps"]["sha256"],"job_id":"123",
                "node":"synthetic","allocation":{"job_partition":"synthetic","cpus_per_task":"1",
                    "job_num_nodes":"1","ntasks":"1","mem_per_node":"2048"},
                "engine":"remote.cpu","backend":"numpy","device":{"index":null,"name":"Synthetic CPU",
                    "threads":1,"id":"synthetic_id","free_bytes":2_u64<<30,"total_bytes":2_u64<<30},
                "precision":"fp32","versions":{"kernel_commit":KERNEL,"worker_sha256":input["worker_sha256"],
                    "adapter_manifest_sha256":input["adapter_manifest_sha256"],"numpy":"1.26","python":"3.11",
                    "cupy":null,"driver":null,"driver_api":null,"cuda_runtime":null,"nvrtc":null},
                "resources":{"estimated_host_bytes":366025400,"estimated_device_bytes":0,"margin_percent":25},
                "steps_done":160,"dt_s":0.9 * 50e-9 / (299792458.0 * 3_f64.sqrt()),
                "monitor":[m],"flux_w_s2":{"out":[0.0]},"arrays":arrays,"physical_acceptance":"not_performed"
            });
            Self {
                tmp,
                input,
                launch,
                result,
            }
        }

        fn check(&self, manifest: &Value) -> Result<Value, String> {
            fs::write(self.tmp.path().join("result.json"), manifest.to_string()).unwrap();
            result(self.tmp.path(), &self.input, &self.launch, "123")
        }

        fn check_input(&self, value: &Value) -> Result<Value, String> {
            let bytes = value.to_string();
            fs::write(self.tmp.path().join("input.json"), &bytes).unwrap();
            input(self.tmp.path(), &sha(bytes.as_bytes()))
        }
    }

    #[test]
    fn static_input_requires_exact_digest_finite_eps_and_no_free_text() {
        let f = Fixture::new();
        assert_eq!(f.check_input(&f.input).unwrap(), f.input);
        assert_eq!(input(f.tmp.path(), "stale").unwrap_err(), HASH);
        for (path, value) in [
            ("/eps/file", json!("../eps.bin")),
            ("/eps/dtype", json!("<f8")),
            ("/kernel_commit", json!("unknown")),
            ("/physics/monitors/0/id", json!("CON")),
            ("/physics/monitors/0/id", json!("../out")),
            ("/physics/monitors/0/region/1/2", json!(0)),
            ("/physics/monitors/0/region/1/1", json!(40)),
            ("/physics/grid/shape/0", json!(u64::MAX)),
            ("/physics/source/center_step", json!("text")),
        ] {
            let mut bad = f.input.clone();
            *bad.pointer_mut(path).unwrap() = value;
            assert!(f.check_input(&bad).is_err(), "{path}");
        }
        let mut bad = f.input.clone();
        bad["physics"]["extra"] = json!("private metadata");
        assert!(f.check_input(&bad).is_err());
        let path = f.tmp.path().join("eps.bin");
        let mut raw = fs::read(&path).unwrap();
        raw[12..16].copy_from_slice(&f32::NAN.to_le_bytes());
        fs::write(&path, &raw).unwrap();
        bad = f.input.clone();
        bad["eps"]["sha256"] = json!(sha(&raw));
        assert!(f
            .check_input(&bad)
            .unwrap_err()
            .starts_with("MISSING_MATERIAL:"));
    }

    #[test]
    fn verifies_cpu_and_single_gpu_without_fallback() {
        let mut f = Fixture::new();
        assert_eq!(f.check(&f.result).unwrap(), f.result);
        let mut inert = f.result.clone();
        inert["fixture_only"] = json!(true);
        assert!(f.check(&inert).is_err());
        f.launch["body"]["target"] =
            strict(include_bytes!("../../spec/fixtures/targets.json")).unwrap()[3].clone();
        assert!(f.check(&f.result).is_err());
        f.result["engine"] = json!("remote.gpu");
        f.result["resources"] = json!({"actual_cuda_index":0});
        f.result["backend"] = json!("cuda");
        f.result["device"] =
            json!({"name":"Synthetic GPU","index":0,"id":"anonymous","free_bytes":3_u64<<30});
        f.result["versions"]["cupy"] = json!("13");
        f.result["versions"]["cuda_runtime"] = json!(12080);
        f.result["versions"]["driver_api"] = json!(12080);
        assert!(f.check(&f.result).is_ok());
        f.result["device"]["index"] = json!(1);
        assert!(f.check(&f.result).is_err());
        f.result["device"]["index"] = json!(0);
        f.result["device"]["free_bytes"] = json!(1024);
        assert!(f.check(&f.result).is_err());
    }

    #[test]
    fn cpu_fp64_requires_wider_fields_and_unchanged_complex_spectra() {
        let mut f = Fixture::new();
        f.launch["body"]["target"]["precision"] = json!("fp64");
        f.result["precision"] = json!("fp64");
        f.result["resources"]["estimated_host_bytes"] = json!(392123920);
        assert_eq!(f.check(&f.result).unwrap_err(), META);
        let field = vec![0_u8; 2_949_120];
        for i in 0..2 {
            let d = &mut f.result["arrays"][i];
            fs::write(f.tmp.path().join(d["file"].as_str().unwrap()), &field).unwrap();
            d["dtype"] = json!("<f8");
            d["bytes"] = json!(field.len());
            d["sha256"] = json!(sha(&field));
        }
        assert!(f.check(&f.result).is_ok());
        f.result["arrays"][2]["dtype"] = json!("<c8");
        assert_eq!(f.check(&f.result).unwrap_err(), META);
    }

    #[test]
    fn rejects_stale_manifest_changed_sampling_layout_and_wrong_precision() {
        let f = Fixture::new();
        for (path, value) in [
            ("/id", json!("other")),
            ("/job_id", json!("1234")),
            ("/run_id", json!("other")),
            ("/input_sha256", json!(sha(b"changed"))),
            ("/versions/worker_sha256", json!(sha(b"wrong worker"))),
            ("/precision", json!("fp64")),
            ("/device/threads", json!(2)),
            ("/steps_done", json!(159)),
            ("/dt_s", json!(1e-17)),
            ("/monitor/0/axis", json!(1)),
            ("/monitor/0/h_time", json!("n")),
            ("/allocation/job_partition", Value::Null),
            ("/flux_w_s2/out", json!([])),
            ("/arrays/0/file", json!("../e.bin")),
            ("/arrays/1/file", json!("e.bin")),
            ("/arrays/1/dtype", json!("<f8")),
            ("/arrays/2/shape/4", json!(40)),
            ("/arrays/3/axes", json!("FCZYX")),
            ("/arrays/3/bytes", json!(u64::MAX)),
            ("/arrays/3/unit", json!("V/m")),
        ] {
            let mut bad = f.result.clone();
            *bad.pointer_mut(path).unwrap() = value;
            assert!(f.check(&bad).is_err(), "{path}");
        }
    }

    #[test]
    fn rejects_partial_corrupt_or_nonfinite_complex_downloads() {
        let mut f = Fixture::new();
        let file = f.tmp.path().join("out.h.bin");
        let mut raw = fs::read(&file).unwrap();
        fs::rename(&file, f.tmp.path().join("out.h.bin.part")).unwrap();
        assert_eq!(f.check(&f.result).unwrap_err(), INCOMPLETE);
        fs::write(&file, &raw[1..]).unwrap();
        assert_eq!(f.check(&f.result).unwrap_err(), INCOMPLETE);
        raw[8..16].copy_from_slice(&f64::INFINITY.to_le_bytes());
        fs::write(&file, &raw).unwrap();
        assert_eq!(f.check(&f.result).unwrap_err(), HASH);
        f.result["arrays"][3]["sha256"] = json!(sha(&raw));
        assert!(f.check(&f.result).unwrap_err().contains("非有限"));
    }

    #[test]
    fn fixture_marker_is_reserved_for_submission_only() {
        let f = Fixture::new();
        let mut input = f.input.clone();
        for name in ["sample", "fixture_only", "Fixture_only", "fixture_ok"] {
            input["physics"]["monitors"][0]["id"] = json!(name);
            let historical = f.check_input(&input).unwrap();
            for (engine, precision) in [
                ("remote.cpu", "fp32"),
                ("remote.cpu", "fp64"),
                ("remote.gpu", "fp32"),
            ] {
                let target = json!({"engine":engine,"precision":precision});
                let ready = estimate(&historical, &target);
                if name == "fixture_only" {
                    assert!(ready.unwrap_err().contains("fixture_only"));
                } else {
                    ready.unwrap();
                }
            }
        }
    }

    #[test]
    fn upload_rejects_reserved_mesh_keys_without_blocking_historical_input() {
        let f = Fixture::new();
        let mut input = f.input.clone();
        for name in ["lower", "fixture_only", "Fixture_only", "fixture_ok"] {
            input["assets_sha256"] = json!({"other":sha(b"another mesh")});
            input["assets_sha256"][name] = json!(sha(b"mesh"));
            let historical = f.check_input(&input).unwrap();
            for (engine, precision) in [
                ("remote.cpu", "fp32"),
                ("remote.cpu", "fp64"),
                ("remote.gpu", "fp32"),
            ] {
                let target = json!({"engine":engine,"precision":precision});
                let ready = estimate(&historical, &target);
                if name == "fixture_only" {
                    let reason = ready.unwrap_err();
                    assert!(reason.starts_with("UNSUPPORTED:") && reason.contains("CAD"));
                    assert!(reason.contains("fixture_only") && reason.contains("改名"));
                } else {
                    ready.unwrap();
                }
            }
        }
    }

    #[test]
    fn backend_limits_apply_before_upload() {
        let mut input = Fixture::new().input;
        let target = json!({"engine":"remote.cpu","precision":"fp32"});
        let mon = input["physics"]["monitors"][0].clone();
        for id in ["com0", "LpT0", "COM1", "lpt9"] {
            input["physics"]["monitors"][0]["id"] = json!(id);
            assert!(estimate(&input, &target).unwrap_err().contains("监视面 ID"));
        }
        input["physics"]["monitors"] = Value::Array(
            (0..64)
                .map(|i| {
                    let mut m = mon.clone();
                    m["id"] = json!(format!("m{i}"));
                    m
                })
                .collect(),
        );
        input["physics"]["steps"] = json!(100_000);
        assert!(estimate(&input, &target).is_ok());
        for n in [0, 100_001] {
            input["physics"]["steps"] = json!(n);
            assert!(estimate(&input, &target).unwrap_err().contains("100000"));
        }
        input["physics"]["steps"] = json!(1);
        input["physics"]["monitors"]
            .as_array_mut()
            .unwrap()
            .push(mon);
        assert!(estimate(&input, &target).unwrap_err().contains("64"));
    }

    #[test]
    fn manifest_budget_is_independent_of_array_bytes_before_upload() {
        let mut input = Fixture::new().input;
        let target = json!({"engine":"remote.cpu","precision":"fp64"});
        let p = &mut input["physics"];
        p["boundary"]["cpml_cells"] = json!([0, 0, 0]);
        p["monitors"][0]["region"] = json!([[0, 1, 1], [0, 1, 1], [0, 1, 1]]);
        for (n, first, allowed) in [
            (5, 100_000_000_000_000_u64, true),
            (50_000, 100_000_000_000_000, true),
            (60_000, 100_000_000_000_000, false),
            (60_000, 1, true),
        ] {
            let fs: Vec<Value> = (first..first + n).map(Value::from).collect();
            input["physics"]["monitors"][0]["frequencies_hz"] = Value::Array(fs);
            let result = estimate(&input, &target);
            if allowed {
                assert!(result.is_ok(), "{result:?}");
            } else {
                assert!(result.unwrap_err().starts_with("BUDGET:频率"));
            }
        }
    }

    #[test]
    fn output_budget_matches_preview_on_both_sides_of_31_mib() {
        let mut input = Fixture::new().input;
        let target = json!({"engine":"remote.cpu","precision":"fp32"});
        let p = &mut input["physics"];
        p["boundary"]["cpml_cells"] = json!([0, 0, 0]);
        p["monitors"][0]["region"] = json!([[0, 1, 1], [0, 1, 1], [0, 1, 1]]);
        p["monitors"][0]["frequencies_hz"] = json!([1.0]);
        // Two 3-vector volumes and one complex 3-vector E/H pair.
        p["grid"]["shape"] = json!([1_354_406, 1, 1]);
        assert_eq!(estimate(&input, &target).unwrap().2, (31 << 20) - 16);
        input["physics"]["grid"]["shape"] = json!([1_354_407, 1, 1]);
        assert!(estimate(&input, &target).unwrap_err().contains("31 MiB"));
    }

    #[test]
    fn estimates_for_frozen_case_include_25_percent_margin() {
        let f = Fixture::new();
        let mut targets = strict(include_bytes!("../../spec/fixtures/targets.json")).unwrap();
        assert_eq!(
            estimate(&f.input, &targets[2]).unwrap(),
            (366025400, 0, 3058560)
        );
        assert_eq!(
            estimate(&f.input, &targets[3]).unwrap(),
            (701569720, 1355463120, 3058560)
        );
        targets[2]["precision"] = json!("fp64");
        targets[3]["precision"] = json!("fp64");
        assert_eq!(
            estimate(&f.input, &targets[2]).unwrap(),
            (392123920, 0, 6007680)
        );
        assert!(estimate(&f.input, &targets[3]).is_err());
    }
}
