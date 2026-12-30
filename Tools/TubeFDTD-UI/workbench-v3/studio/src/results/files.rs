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
            && m["physical_acceptance"] == "not_performed",
        BAD,
    )?;
    if let Some(r) = receipt {
        check(
            r["manifest_sha256"] == sha(&raw)
                && r["task_id"] == m["run_id"]
                && [
                    "job_id",
                    "engine",
                    "precision",
                    "input_sha256",
                    "eps_sha256",
                ]
                .iter()
                .all(|k| r[*k] == m[*k]),
            BAD,
        )?;
    }
    let input_raw = read(&inside(dir, "bundle/input.json")?, 1 << 20)?;
    let input = parse(&input_raw)?;
    check(
        m["input_sha256"] == sha(&input_raw)
            && input["schema"] == "tube-input/2.0"
            && input["eps"]["sha256"] == m["eps_sha256"],
        BAD,
    )?;
    let config = if receipt.is_none() && inside(dir, "project.json")?.exists() {
        let project = read(&inside(dir, "project.json")?, 8 << 20)?;
        check(input["scene_sha256"] == sha(&project), BAD)?;
        crate::optics::check_snapshot(&input, &project)?;
        parse(&project)?
    } else {
        crate::optics::recovered(&input)?.unwrap_or_else(|| input.clone())
    };
    let p = &input["physics"];
    let grid = &p["grid"];
    let n: [usize; 3] = decode(&grid["shape"])?;
    let pitch: [f64; 3] = decode(&grid["pitch_nm"])?;
    let steps: usize = decode(&p["steps"])?;
    let dt: f64 = decode(&m["dt_s"])?;
    check(
        n.iter().all(|&x| x > 0)
            && pitch.iter().all(|&x| x > 0.)
            && dt > 0.
            && steps > 0
            && m["steps_done"] == steps,
        BAD,
    )?;
    let dtype = match text(&m["precision"])? {
        "fp64" => "<f8",
        "fp32" => "<f4",
        _ => return Err(BAD.into()),
    };
    let mut arrays = std::collections::BTreeMap::new();
    for d in objects(&m["arrays"])? {
        check(arrays.insert(text(&d["file"])?, d).is_none(), BAD)?;
    }
    let mut budget = 128usize << 20;
    let mut field = |name: &str, shape: &[usize], kind: &str, unit: &str| -> Result<Vec<f64>> {
        let d = arrays.remove(name).ok_or(BAD)?;
        let width = match kind {
            "<f4" => 4,
            "<f8" => 8,
            _ => 16,
        };
        let len = shape
            .iter()
            .try_fold(width, |a: usize, b| a.checked_mul(*b))
            .ok_or(BAD)?;
        budget = budget.checked_sub(len).ok_or(BAD)?;
        check(
            d["shape"] == json!(shape)
                && d["dtype"] == kind
                && d["unit"] == unit
                && d["bytes"] == len
                && d["order"] == "C"
                && d["axes"] == if width == 16 { "FCXYZ" } else { "CXYZ" },
            BAD,
        )?;
        let bytes = read(&inside(dir, name)?, len as u64)?;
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
        Ok(data)
    };
    let dims = [3, n[0], n[1], n[2]];
    let time = [
        field("e.bin", &dims, dtype, "V/m")?,
        field("z0h.bin", &dims, dtype, "V/m")?,
    ];
    let mut monitors = Vec::new();
    let specs = objects(&p["monitors"])?;
    check(
        !specs.is_empty() && specs.len() == objects(&m["monitor"])?.len(),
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
            !name.contains('/')
                && axis < 3
                && !hz.is_empty()
                && hz.len() == flux.len()
                && hz.iter().all(|&v| v > 0.)
                && region
                    .iter()
                    .zip(n)
                    .all(|(&[l, h, t], max)| l < h && h <= max && t == 1),
            BAD,
        )?;
        let shape = region.map(|[l, h, _]| h - l);
        check(shape[axis] == 1, BAD)?;
        let size = [hz.len(), 3, shape[0], shape[1], shape[2]];
        let e = field(&format!("{name}.e.bin"), &size, "<c16", "V·s/m")?;
        let h = field(&format!("{name}.h.bin"), &size, "<c16", "A·s/m")?;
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
    check(arrays.is_empty(), BAD)?;
    Ok(Frame {
        id: decode(&m["run_id"])?,
        stamp: m["created_at"].as_str().unwrap_or_default().into(),
        engine: decode(&m["engine"])?,
        device: decode(&m["device"]["id"])?,
        precision: decode(&m["precision"])?,
        config,
        input_hash: decode(&m["input_sha256"])?,
        legacy_check: None,
        n,
        origin: decode(&grid["origin_nm"])?,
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
