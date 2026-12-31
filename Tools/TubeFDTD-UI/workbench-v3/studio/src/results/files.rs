use super::*;
use crate::{
    project::{check, inside, io, objects, parse, read, sha, text},
    Result,
};
use serde::de::DeserializeOwned;

const BAD: &str = "结果与冻结输入或数组布局不一致";
fn decode<T: DeserializeOwned>(v: &Value) -> Result<T> {
    serde_json::from_value(v.clone()).map_err(io)
}

pub(super) fn load(path: &Path) -> Result<Frame> {
    open(path, None)
}
pub(super) fn fetched(path: &Path, receipt: &Value) -> Result<Frame> {
    open(path, Some(receipt))
}

// Keep the receipt as text, including opaque Windows job identifiers. Only
// legacy unsigned manifest numbers can match a string via decimal formatting.
fn matches_job(job: &Value, receipt: &Value) -> bool {
    receipt.as_str().is_some_and(|id| {
        !id.trim().is_empty()
            && !id.contains(char::is_control)
            && (job == id || job.as_u64().is_some_and(|n| n.to_string() == id))
    })
}

fn device_label(m: &Value) -> Result<String> {
    let device = &m["device"];
    let id = text(&device["id"])?;
    let mut label = match device["name"].as_str() {
        Some(name) if !name.is_empty() && name != id => format!("{name} ({id})"),
        _ => id.to_owned(),
    };
    if let Some(index) = device["index"].as_u64() {
        label.push_str(&format!("  ·  卡 {index}"));
    }
    if let Some(threads) = device["threads"].as_u64() {
        label.push_str(&format!("  ·  {threads} 线程"));
    }
    match &m["job_id"] {
        Value::String(job) => label.push_str(&format!("  ·  作业 {job}")),
        job if job.is_u64() => label.push_str(&format!("  ·  作业 {job}")),
        _ => {}
    }
    Ok(label)
}

fn identifier(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

// Only try an older layout if the newer path is absent. A present but damaged
// snapshot must never be masked by another file in the task directory.
fn snapshot(dir: &Path, names: &[&str], digest: &Value, limit: u64) -> Result<Option<Vec<u8>>> {
    for name in names {
        let path = inside(dir, name)?;
        if path.try_exists().map_err(io)? {
            let bytes = read(&path, limit)?;
            check(sha(&bytes) == *digest, "任务快照与原摘要不符")?;
            return Ok(Some(bytes));
        }
    }
    Ok(None)
}

// Descriptors are consumed exactly once using names, dimensions, and units
// derived from the frozen input. Never allocate from a declared byte count.
struct Arrays<'a> {
    dir: std::path::PathBuf,
    budget: usize,
    remaining: std::collections::BTreeMap<&'a str, &'a Value>,
}

impl<'a> Arrays<'a> {
    fn new(dir: &Path, descriptors: &'a Value, budget: usize) -> Result<Self> {
        let mut remaining = std::collections::BTreeMap::new();
        for d in objects(descriptors)? {
            check(remaining.insert(text(&d["file"])?, d).is_none(), BAD)?;
        }
        Ok(Self {
            // On Windows this yields a verbatim filesystem path, including
            // for local COM0/LPT0 spectra. Keep bare result.json usable.
            dir: dir.join(".").canonicalize().map_err(io)?,
            budget,
            remaining,
        })
    }

    fn field(&mut self, name: &str, shape: &[usize], kind: &str, unit: &str) -> Result<Vec<f64>> {
        let d = self.remaining.remove(name).ok_or(BAD)?;
        let width = match kind {
            "<f4" => 4,
            "<f8" => 8,
            "<c16" => 16,
            _ => return Err(BAD.into()),
        };
        let len = shape
            .iter()
            .try_fold(width, |a: usize, b| a.checked_mul(*b))
            .ok_or(BAD)?;
        self.budget = self.budget.checked_sub(len).ok_or(BAD)?;
        check(
            d["shape"] == json!(shape)
                && d["dtype"] == kind
                && d["unit"] == unit
                && d["bytes"] == len
                && d["order"] == "C"
                && d["axes"] == if width == 16 { "FCXYZ" } else { "CXYZ" },
            BAD,
        )?;
        let path = inside(&self.dir, name)?;
        let meta = path.symlink_metadata().map_err(io)?;
        check(
            meta.is_file() && meta.len() == len as u64 && path.canonicalize().map_err(io)? == path,
            BAD,
        )?;
        let bytes = read(&path, len as u64)?;
        check(bytes.len() == len && d["sha256"] == sha(&bytes), BAD)?;
        let data: Vec<f64> = if width == 4 {
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&x| f32::from_le_bytes(x) as f64)
                .collect()
        } else {
            bytes
                .as_chunks::<8>()
                .0
                .iter()
                .map(|&x| f64::from_le_bytes(x))
                .collect()
        };
        check(data.iter().all(|x| x.is_finite()), BAD)?;
        if width == 16 {
            let (pairs, remainder) = data.as_chunks::<2>();
            check(
                remainder.is_empty() && pairs.iter().all(|[re, im]| re.hypot(*im).is_finite()),
                BAD,
            )?;
        }
        Ok(data)
    }
}

fn open(path: &Path, receipt: Option<&Value>) -> Result<Frame> {
    let dir = path.parent().ok_or(BAD)?;
    check(path == inside(dir, "result.json")?, BAD)?;
    let raw = read(path, 1 << 20)?;
    let m = parse(&raw)?;
    if m["protocol"] == 1 && receipt.is_none() {
        return legacy(dir);
    }
    check(
        m["schema"] == "tube-result/2.0"
            && m.get("fixture_only").is_none()
            && identifier(text(&m["run_id"])?)
            && m["physical_acceptance"] == "not_performed",
        BAD,
    )?;
    let remote = matches!(m["engine"].as_str(), Some("remote.cpu" | "remote.gpu"));
    if let Some(r) = receipt {
        check(
            remote
                && r["manifest_sha256"] == sha(&raw)
                && r["task_id"] == m["run_id"]
                && matches_job(&m["job_id"], &r["job_id"])
                && ["engine", "precision", "input_sha256", "eps_sha256"]
                    .iter()
                    .all(|k| r[*k] == m[*k]),
            BAD,
        )?;
    }
    let input_raw = snapshot(
        dir,
        &["bundle/input.json", "input.json", "input/input.json"],
        &m["input_sha256"],
        1 << 20,
    )?
    .ok_or("缺少冻结输入快照")?;
    let input = parse(&input_raw)?;
    let eps = text(&m["eps_sha256"])?;
    check(
        input["schema"] == "tube-input/2.0"
            && input["physics"]["schema"] == "tube-physics/2.0"
            && eps.len() == 64
            && eps.bytes().all(|b| b.is_ascii_hexdigit())
            && input["eps"]["sha256"] == eps,
        BAD,
    )?;
    let project = if receipt.is_some() {
        None
    } else {
        snapshot(
            dir,
            &[
                "project.json",
                "input/project.json",
                "snapshot/project.json",
                "bundle/project.json",
            ],
            &input["scene_sha256"],
            8 << 20,
        )?
    };
    let config = if let Some(project) = project {
        crate::optics::check_snapshot(&input, &project)?;
        let scene = parse(&project)?;
        check(
            scene["schema"] == "tube-scene/2.0" && scene["physics"] == input["physics"],
            BAD,
        )?;
        scene
    } else {
        crate::optics::recovered(&input)?.unwrap_or_else(|| input.clone())
    };
    let p = &input["physics"];
    let grid = &p["grid"];
    let n: [usize; 3] = decode(&grid["shape"])?;
    let origin: [f64; 3] = decode(&grid["origin_nm"])?;
    let pitch: [f64; 3] = decode(&grid["pitch_nm"])?;
    let steps: usize = decode(&p["steps"])?;
    let dt: f64 = decode(&m["dt_s"])?;
    check(
        (0..3).all(|axis| {
            let (count, lo, dx) = (n[axis], origin[axis], pitch[axis]);
            let hi = lo + count as f64 * dx;
            count > 0 && hi.is_finite() && lo + dx > lo && hi > lo + (count - 1) as f64 * dx
        }) && dt > 0.
            && (0.5 / dt).is_finite()
            && (steps as f64 * dt).is_finite()
            && steps > 0
            && m["steps_done"] == steps,
        BAD,
    )?;
    let gpu = match text(&m["engine"])? {
        "local.cpu" | "remote.cpu" => false,
        "local.gpu" | "remote.gpu" => true,
        _ => return Err(BAD.into()),
    };
    check(m["backend"] == if gpu { "cuda" } else { "numpy" }, BAD)?;
    let dtype = match text(&m["precision"])? {
        "fp64" if !gpu => "<f8",
        "fp32" => "<f4",
        _ => return Err(BAD.into()),
    };
    let budget = if remote {
        (32usize << 20) - raw.len()
    } else {
        128usize << 20
    };
    let mut arrays = Arrays::new(dir, &m["arrays"], budget)?;
    let dims = [3, n[0], n[1], n[2]];
    let time = [
        arrays.field("e.bin", &dims, dtype, "V/m")?,
        arrays.field("z0h.bin", &dims, dtype, "V/m")?,
    ];
    let mut monitors = Vec::new();
    let mut names = std::collections::HashSet::new();
    let specs = objects(&p["monitors"])?;
    check(
        !specs.is_empty()
            && specs.len() == objects(&m["monitor"])?.len()
            && m["flux_w_s2"]
                .as_object()
                .is_some_and(|v| v.len() == specs.len()),
        BAD,
    )?;
    for (s, a) in specs.iter().zip(objects(&m["monitor"])?) {
        check(
            ["id", "axis", "region", "frequencies_hz", "kind"]
                .iter()
                .all(|k| s[*k] == a[*k])
                && a["first_step"] == 1
                && a["last_step"] == steps
                && a["sample_count"] == steps
                && a["kind"] == "spectrum"
                && a["window"] == "rectangular"
                && a["time_unit"] == "dt"
                && a["e_time"] == "n"
                && a["h_time"] == "n-1/2"
                && a["weighting"] == "dt*exp(+i2*pi*f*t)"
                && a["flux_unit"] == "W·s²"
                && a["sampling"] == "cell_center"
                && a["normalization"] == "none",
            BAD,
        )?;
        let name = text(&s["id"])?;
        let axis: usize = decode(&s["axis"])?;
        let region: [[usize; 3]; 3] = decode(&s["region"])?;
        let hz: Vec<f64> = decode(&s["frequencies_hz"])?;
        let flux: Vec<f64> = decode(&m["flux_w_s2"][name])?;
        check(
            crate::editor::valid_monitor_id(&s["id"], remote)
                && names.insert(name.to_ascii_lowercase())
                && axis < 3
                && a["normal"] == format!("+{}", AXIS[axis])
                && !hz.is_empty()
                && hz.len() == flux.len()
                && hz.iter().all(|&v| v > 0. && v < 0.5 / dt)
                && flux.iter().all(|v| v.is_finite())
                && region
                    .iter()
                    .zip(n)
                    .all(|(&[l, h, t], max)| l < h && h <= max && t == 1),
            BAD,
        )?;
        let shape = region.map(|[l, h, _]| h - l);
        check(shape[axis] == 1, BAD)?;
        let size = [hz.len(), 3, shape[0], shape[1], shape[2]];
        let e = arrays.field(&format!("{name}.e.bin"), &size, "<c16", "V·s/m")?;
        let h = arrays.field(&format!("{name}.h.bin"), &size, "<c16", "A·s/m")?;
        monitors.push(Monitor {
            name: name.into(),
            axis,
            start: region.map(|r| r[0]),
            shape,
            hz,
            flux,
            field: [e, h],
        });
    }
    check(arrays.remaining.is_empty(), BAD)?;
    Ok(Frame {
        id: decode(&m["run_id"])?,
        stamp: m["created_at"].as_str().unwrap_or_default().into(),
        engine: decode(&m["engine"])?,
        device: device_label(&m)?,
        precision: decode(&m["precision"])?,
        config,
        input_hash: decode(&m["input_sha256"])?,
        legacy_check: None,
        n,
        origin,
        pitch,
        steps,
        dt,
        field: time,
        monitors,
    })
}

fn legacy(dir: &Path) -> Result<Frame> {
    let s = tube_runner::reopen_directory(dir).map_err(|e| e.message)?;
    let c = &s.run.config;
    let n = [c.nx, c.ny, c.nz].map(|v| v as usize);
    let config = json!(c);
    Ok(Frame {
        id: s.run.id,
        stamp: s.run.created_at,
        engine: "CPU".into(),
        device: "CPU".into(),
        precision: "fp64".into(),
        config,
        input_hash: String::new(),
        legacy_check: Some(s.example_pass),
        n,
        origin: [0.; 3],
        pitch: [c.d_nm as f64; 3],
        steps: c.steps as usize,
        dt: s.dt_s,
        field: [s.e.to_vec(), s.z0h.to_vec()],
        monitors: vec![Monitor {
            name: "spectrum".into(),
            axis: 0,
            start: [c.monitor_i as usize, 0, 0],
            shape: [1, n[1] - 1, n[2] - 1],
            hz: vec![s.frequency_hz],
            flux: vec![s.flux_w_s2],
            field: [
                s.spectrum_e.as_flattened().to_vec(),
                s.spectrum_h.as_flattened().to_vec(),
            ],
        }],
    })
}
