//! Shared preflight for the worker's compact result.json. Array bytes and
//! the input document have separate limits. Never use this to verify a file.
use serde_json::{json, Value};
use std::sync::OnceLock;

const LIMIT: usize = 1 << 20;
const INVALID: &str = "请检查监视频率。";
const TOO_LARGE: &str = "频率、通量和必要摘要已超过结果清单的 1 MiB 上限，请分批计算频点。";
const WARNING: &str = "通量数值和元数据可能使结果清单超过 1 MiB，建议分批计算频点。";

// The worker retains integer frequencies as integers. Python prints integral
// floats with .0 and uses scientific notation outside [1e-4, 1e16).
fn frequency_bytes(value: &Value) -> Option<usize> {
    if let Some(n) = value.as_u64() {
        return Some(n.checked_ilog10()? as usize + 1);
    }
    let n = value.as_f64().filter(|v| v.is_finite() && *v > 0.0)?;
    if n < 1e16 && n.fract() == 0.0 {
        return Some((n as u64).ilog10() as usize + 3);
    }
    let scientific = format!("{n:e}");
    let (mantissa, exponent) = scientific.split_once('e')?;
    let exp = exponent.parse::<i32>().ok()?;
    let digits = mantissa.len() - usize::from(mantissa.contains('.'));
    Some(match exp {
        -4..=-1 => digits + 1 + (-exp) as usize,
        0..=15 => digits + 1,
        _ => {
            // Out-of-range JSON integers may also have been decoded as f64.
            let width = mantissa.len() + 4 + usize::from(exp.unsigned_abs() >= 100);
            if n >= u64::MAX as f64 {
                width.min(20)
            } else {
                width
            }
        }
    })
}

// Match local/worker.py and local/engine.py. Keep the compact UTF-8 layout,
// with one digit for unknown sizes and room for six non-kernel hashes.
fn fixed_bytes() -> Result<usize, &'static str> {
    static BYTES: OnceLock<Option<usize>> = OnceLock::new();
    BYTES
        .get_or_init(|| {
            let adapter: Value =
                serde_json::from_slice(include_bytes!("local/adapter.json")).ok()?;
            let mut kernels = adapter["files"].as_object()?.clone();
            kernels.retain(|key, _| key.starts_with("src/"));
            let volume = |file| {
                json!({"file":file,"shape":[3,1,1,1],"dtype":"<f4",
                "axes":"CXYZ","unit":"V/m","order":"C","bytes":0,"sha256":""})
            };
            let header = json!({
                "schema":"tube-result/2.0","physical_acceptance":"not_performed",
                "input_sha256":"","eps_sha256":"",
                "versions":{"worker_sha256":"","adapter_manifest_sha256":"",
                            "kernel_files":kernels,"kernel_commit":adapter["kernel_commit"]},
                "arrays":[volume("e.bin"),volume("z0h.bin")],"monitor":[],"flux_w_s2":{}
            });
            Some(header.to_string().len() + 6 * 64 + 1) // final newline
        })
        .ok_or("无法读取内置的求解器文件清单。")
}

// The plane ID occurs in both filenames, the descriptor and the flux map.
// E and H use equal-width names and units. Serialize only the metadata,
// never clone the frequency list or allocate a matching flux vector.
fn plane_bytes(m: &Value, steps: u64, n: usize, first: bool) -> Option<usize> {
    let id = m["id"].as_str()?;
    let region = m["region"].as_array().filter(|r| r.len() == 3)?;
    let mut shape = [n as u64, 3, 1, 1, 1];
    let mut bytes = 48_u64.checked_mul(n as u64)?;
    for (extent, axis) in shape[2..].iter_mut().zip(region) {
        *extent = axis[1].as_u64()?.checked_sub(axis[0].as_u64()?)?;
        bytes = bytes.checked_mul(*extent)?;
    }
    let array = json!({"file":format!("{id}.e.bin"),"shape":shape,"dtype":"<c16",
        "axes":"FCXYZ","unit":"V·s/m","order":"C","bytes":bytes,"sha256":""});
    let monitor = json!({
        "id":id,"kind":"spectrum","axis":0,"region":region,"frequencies_hz":[],
        "normal":"+X","window":"rectangular","first_step":1,"last_step":steps,
        "sample_count":steps,"e_time":"n","h_time":"n-1/2","time_unit":"dt",
        "weighting":"dt*exp(+i2*pi*f*t)","normalization":"none",
        "sampling":"cell_center","flux_unit":"W·s²"
    });
    // Each spectrum follows a volume or another spectrum. The monitor
    // list and flux map only need commas between successive planes.
    let arrays = 2 * (1 + array.to_string().len() + 64);
    let flux = json!(id).to_string().len() + ":[]".len();
    Some(arrays + monitor.to_string().len() + flux + if first { 0 } else { 2 })
}

/// Only reject a proven overflow. Actual flux and runtime metadata are
/// unknown until export, where the worker checks the final bytes.
pub(crate) fn preflight(physics: &Value) -> Result<Option<&'static str>, &'static str> {
    let mut minimum = fixed_bytes()?;
    let steps = physics["steps"].as_u64().ok_or(INVALID)?;
    let mut points = 0;
    for monitor in physics["monitors"].as_array().ok_or(INVALID)? {
        let frequencies = monitor["frequencies_hz"]
            .as_array()
            .filter(|f| !f.is_empty())
            .ok_or(INVALID)?;
        minimum += plane_bytes(monitor, steps, frequencies.len(), points == 0)
            .ok_or("请检查监视面名称和区域。")?;
        // Both pairs of brackets are already present. Count n floats of
        // at least three bytes and 2*(n-1) commas across the two lists.
        minimum -= 2;
        for frequency in frequencies {
            minimum += frequency_bytes(frequency).ok_or(INVALID)? + 5;
            if minimum > LIMIT {
                return Err(TOO_LARGE);
            }
            points += 1;
        }
    }
    // A signed binary64 value can take 24 bytes instead of three. Leave
    // this as advice only, since the actual flux is not known yet.
    const RUNTIME_ALLOWANCE: usize = 4096;
    Ok((minimum + 21 * points + RUNTIME_ALLOWANCE >= LIMIT).then_some(WARNING))
}
