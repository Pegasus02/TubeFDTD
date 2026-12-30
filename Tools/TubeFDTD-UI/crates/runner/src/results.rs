//! Validate a v1 run before exposing any field data, including on history reopen.
use crate::api::{Config, Fault, Run, Snapshot, State};
use crate::{digest, fault, read_file, validate};
use serde::Deserialize;
use std::{path::Path, sync::Arc};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    protocol: u32,
    run_id: String,
    config: Config,
    backend: String,
    precision: String,
    steps_done: u32,
    first_step: u32,
    sample_count: u32,
    dt_s: f64,
    frequency_hz: f64,
    flux_w_s2: f64,
    max_error_v_m: f64,
    example_pass: bool,
    arrays: [Array; 4],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Array {
    file: String,
    dtype: String,
    order: String,
    axes: Vec<String>,
    shape: Vec<u32>,
    unit: String,
    bytes: u64,
    sha256: String,
}

fn corrupt(message: impl Into<String>) -> Fault {
    fault("CORRUPT", message)
}

fn manifest(bytes: &[u8]) -> Result<Manifest, Fault> {
    let invalid = |err| corrupt(format!("result.json 清单格式错误（{err}）"));
    // Decode the original bytes directly, so duplicate keys cannot collapse.
    let result: Manifest = serde_json::from_slice(bytes).map_err(invalid)?;
    // Serde structs also accept positional sequences. v1 requires named objects.
    let doc: serde_json::Value = serde_json::from_slice(bytes).map_err(invalid)?;
    if !doc["config"].is_object()
        || !doc["arrays"]
            .as_array()
            .is_some_and(|a| a.iter().all(serde_json::Value::is_object))
    {
        return Err(corrupt("清单、配置与数组描述必须为 JSON 对象"));
    }
    Ok(result)
}

impl Manifest {
    fn check(&self, run: &Run, dt: f64, frequency: f64) -> Result<(), Fault> {
        if self.protocol != 1 {
            return Err(fault("VERSION", "不支持该结果清单版本"));
        }
        if self.run_id != run.id || self.config != run.config {
            return Err(corrupt("结果与本次任务编号或输入快照不符"));
        }
        if self.backend != "numpy" || self.precision != "float64" {
            return Err(corrupt("结果后端或精度不符"));
        }
        if self.steps_done != run.config.steps
            || self.first_step != 1
            || self.sample_count != run.config.steps
        {
            return Err(fault("INCOMPLETE", "实际步数、起始采样步或样本数不符"));
        }
        if !dt.is_finite()
            || dt <= 0.0
            || !frequency.is_finite()
            || frequency <= 0.0
            || frequency >= 0.5 / dt
            || self.dt_s.to_bits() != dt.to_bits()
            || self.frequency_hz.to_bits() != frequency.to_bits()
        {
            return Err(corrupt("时间步或频率无效，或与预检值不符"));
        }
        // A complete result can fail the example benchmark. Keep that diagnostic.
        if !self.flux_w_s2.is_finite()
            || !self.max_error_v_m.is_finite()
            || self.max_error_v_m < 0.0
            || self.example_pass != (self.max_error_v_m < 1e-11 && self.flux_w_s2 > 0.0)
        {
            return Err(corrupt("清单中误差、通量或示例判据不一致"));
        }
        Ok(())
    }
}

struct Layout<'a> {
    dtype: &'static str,
    axes: &'static [&'static str],
    shape: &'a [u32],
}

impl Layout<'_> {
    fn read<T, const WIDTH: usize>(
        &self,
        dir: &Path,
        result: &Manifest,
        name: &'static str,
        unit: &str,
        decode: impl Fn([u8; WIDTH]) -> T,
    ) -> Result<Arc<[T]>, Fault> {
        // All four names are required exactly once. Neither the path nor the
        // allocation limit may come from the result file.
        let desc = result
            .arrays
            .iter()
            .find(|a| a.file == name)
            .ok_or_else(|| corrupt(format!("清单缺少 {name}")))?;
        let size = self
            .shape
            .iter()
            .try_fold(WIDTH as u64, |n, &dim| n.checked_mul(u64::from(dim)))
            .ok_or_else(|| corrupt("数组字节数溢出"))?;
        if desc.dtype != self.dtype
            || desc.order != "C"
            || desc.axes != self.axes
            || desc.shape != self.shape
            || desc.unit != unit
            || desc.bytes != size
        {
            return Err(corrupt(format!("{name} 的类型、布局、单位或字节数不符")));
        }
        let raw = read_file(dir, name, size)?;
        if raw.len() as u64 != size || digest(&raw) != desc.sha256 {
            return Err(corrupt(format!("{name} 的长度或 SHA-256 不符")));
        }
        let (parts, _) = raw.as_chunks::<8>();
        if parts.iter().any(|&b| !f64::from_le_bytes(b).is_finite()) {
            return Err(corrupt(format!("{name} 含非有限数值")));
        }
        let (elements, _) = raw.as_chunks::<WIDTH>();
        Ok(elements.iter().copied().map(decode).collect())
    }
}

pub(crate) fn verify_history(
    dir: &Path,
    run: &Run,
    dt: f64,
    f: f64,
    pass: Option<bool>,
) -> Result<(), Fault> {
    use sha2::{Digest, Sha256};
    use std::{fs::File, io::Read};
    let m = manifest(&read_file(dir, "result.json", 65536)?)?;
    m.check(run, dt, f)?;
    if Some(m.example_pass) != pass {
        return Err(corrupt("验证结果与清单不符"));
    }
    let c = &run.config;
    let td = 24 * u64::from(c.nx) * u64::from(c.ny) * u64::from(c.nz);
    let fd = 48 * u64::from(c.ny - 1) * u64::from(c.nz - 1);
    for (name, bytes) in [
        ("e.bin", td),
        ("z0h.bin", td),
        ("spectrum_e.bin", fd),
        ("spectrum_h.bin", fd),
    ] {
        let entry = m
            .arrays
            .iter()
            .find(|a| a.file == name)
            .ok_or_else(|| corrupt(format!("清单缺少 {name}")))?;
        let file = File::open(crate::checked(&dir.join(name))?).map_err(crate::io)?;
        let mut hash = Sha256::new();
        let count = std::io::copy(&mut file.take(bytes + 1), &mut hash).map_err(crate::io)?;
        if entry.bytes != bytes
            || count != bytes
            || format!("{:x}", hash.finalize()) != entry.sha256
        {
            return Err(corrupt(format!("{name} 长度或摘要已改变")));
        }
    }
    Ok(())
}

fn complex(bytes: [u8; 16]) -> [f64; 2] {
    let (pair, _) = bytes.as_chunks::<8>();
    [f64::from_le_bytes(pair[0]), f64::from_le_bytes(pair[1])]
}

pub(crate) fn load(
    dir: &Path,
    mut run: Run,
    dt_s: f64,
    frequency_hz: f64,
) -> Result<Snapshot, Fault> {
    let c = &run.config;
    validate(c)?;
    if !matches!(run.state, State::Validating | State::Completed)
        || run.fault.is_some()
        || run.exit_code != Some(0)
        || run.steps_done != Some(c.steps)
    {
        return Err(fault("INCOMPLETE", "尚未确认进程正常退出并完成全部步数"));
    }
    let m = manifest(&read_file(dir, "result.json", 64 * 1024)?)?;
    m.check(&run, dt_s, frequency_hz)?;
    let time = Layout {
        dtype: "f64le",
        axes: &["c", "x", "y", "z"],
        shape: &[3, c.nx, c.ny, c.nz],
    };
    let spectrum = Layout {
        dtype: "c128le",
        axes: &["f", "c", "x", "y", "z"],
        shape: &[1, 3, 1, c.ny - 1, c.nz - 1],
    };
    let e = time.read(dir, &m, "e.bin", "V/m", f64::from_le_bytes)?;
    let z0h = time.read(dir, &m, "z0h.bin", "V/m", f64::from_le_bytes)?;
    let spectrum_e = spectrum.read(dir, &m, "spectrum_e.bin", "V·s/m", complex)?;
    let spectrum_h = spectrum.read(dir, &m, "spectrum_h.bin", "A·s/m", complex)?;
    run.state = State::Completed;
    Ok(Snapshot {
        run,
        dt_s,
        frequency_hz,
        flux_w_s2: m.flux_w_s2,
        max_error_v_m: m.max_error_v_m,
        example_pass: m.example_pass,
        e,
        z0h,
        spectrum_e,
        spectrum_h,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::fs;
    use tempfile::TempDir;

    const DT: f64 = 8.123_456_789_012_345e-17;
    const F: f64 = 1.876_543_210_987_654e14;
    const FLUX: f64 = 3.456_789_012_345_678e-45;

    // Synthetic, deliberately asymmetric data in the shape of fixture A.
    fn sentinel(spectrum: bool, magnetic: bool) -> Vec<u8> {
        let (nx, ny, nz) = if spectrum { (1, 5, 3) } else { (32, 6, 4) };
        let mut bytes = Vec::new();
        for c in 0..3 {
            for i in 0..nx {
                for j in 0..ny {
                    for k in 0..nz {
                        let v = f64::from(100000 * c + 1000 * i + 20 * j + k);
                        let re = if magnetic { -v - 1.0 } else { v };
                        bytes.extend(re.to_le_bytes());
                        if spectrum {
                            bytes.extend((-re - 1.0).to_le_bytes());
                        }
                    }
                }
            }
        }
        bytes
    }

    fn fixture() -> (TempDir, Run, Value) {
        let dir = tempfile::tempdir_in(dunce::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let mut m: Value = serde_json::from_str(include_str!(
            "../../../contracts/v1/fixtures/result.template.json"
        ))
        .unwrap();
        let run = Run {
            id: "synthetic-a".into(),
            config: serde_json::from_value(m["config"].clone()).unwrap(),
            state: State::Validating,
            steps_done: Some(96),
            created_at: String::new(),
            exit_code: Some(0),
            fault: None,
        };
        m["run_id"] = json!(run.id);
        m["dt_s"] = json!(DT);
        m["frequency_hz"] = json!(F);
        m["flux_w_s2"] = json!(FLUX);
        m["max_error_v_m"] = json!(1e-15);
        m["example_pass"] = json!(true);
        for (index, desc) in m["arrays"].as_array_mut().unwrap().iter_mut().enumerate() {
            let raw = sentinel(index >= 2, index % 2 == 1);
            desc["sha256"] = json!(digest(&raw));
            fs::write(dir.path().join(desc["file"].as_str().unwrap()), raw).unwrap();
        }
        (dir, run, m)
    }

    fn read(dir: &TempDir, run: &Run, m: &Value) -> Result<Snapshot, Fault> {
        fs::write(dir.path().join("result.json"), m.to_string()).unwrap();
        load(dir.path(), run.clone(), DT, F)
    }

    #[test]
    fn retains_si_bits_component_order_and_complex_pairs() {
        let (dir, run, m) = fixture();
        let s = read(&dir, &run, &m).unwrap();
        assert_eq!(s.run.state, State::Completed);
        assert_eq!(s.dt_s.to_bits(), DT.to_bits());
        assert_eq!(s.frequency_hz.to_bits(), F.to_bits());
        assert_eq!(s.flux_w_s2.to_bits(), FLUX.to_bits());
        assert_eq!(s.e.len(), 3 * 32 * 6 * 4);
        assert_eq!(s.e[((32 + 7) * 6 + 2) * 4 + 3], 107043.0);
        assert_eq!(s.z0h[2303], -231104.0);
        assert_eq!(s.spectrum_e.len(), 45);
        assert_eq!(s.spectrum_e[(5 + 2) * 3 + 1], [100041.0, -100042.0]);
        assert_eq!(s.spectrum_h[44], [-200083.0, 200082.0]);
    }

    #[test]
    fn failed_benchmark_is_distinct_from_incomplete_run() {
        let (dir, mut run, mut m) = fixture();
        m["max_error_v_m"] = json!(1e-11);
        assert!(read(&dir, &run, &m).is_err());
        m["example_pass"] = json!(false);
        assert!(!read(&dir, &run, &m).unwrap().example_pass);
        run.state = State::Cancelled;
        assert!(read(&dir, &run, &m).is_err());
        run.state = State::Completed;
        run.exit_code = Some(7);
        assert!(read(&dir, &run, &m).is_err());
        run.exit_code = Some(0);
        run.steps_done = Some(95);
        assert!(read(&dir, &run, &m).is_err());
    }

    #[test]
    fn rejects_wrong_identity_units_layout_and_summary() {
        let (dir, run, m) = fixture();
        for (path, replacement) in [
            ("/protocol", json!(2)),
            ("/config/monitor_i", json!(9)),
            ("/run_id", json!("other")),
            ("/steps_done", json!(95)),
            ("/sample_count", json!(95)),
            ("/first_step", json!(0)),
            ("/backend", json!("other")),
            ("/precision", json!("float32")),
            ("/dt_s", json!(f64::from_bits(DT.to_bits() + 1))),
            ("/frequency_hz", json!(F / 1e12)),
            ("/flux_w_s2", json!(0)),
            ("/max_error_v_m", json!(-1e-15)),
            ("/arrays/0/file", json!("../e.bin")),
            ("/arrays/0/bytes", json!(u64::MAX)),
            ("/arrays/0/order", json!("F")),
            ("/arrays/1/file", json!("e.bin")),
            ("/arrays/1/unit", json!("A/m")),
            ("/arrays/2/axes", json!(["f", "c", "x", "z", "y"])),
            ("/arrays/2/shape", json!([1, 3, 1, 3, 5])),
            ("/arrays/3/unit", json!("V·s/m")),
            ("/arrays/3/dtype", json!("f64le")),
            ("/arrays/3/sha256", json!("0".repeat(64))),
        ] {
            let mut bad = m.clone();
            *bad.pointer_mut(path).unwrap() = replacement;
            assert!(read(&dir, &run, &bad).is_err(), "{path}");
        }
    }

    #[test]
    fn rejects_duplicate_keys_even_inside_config_and_arrays() {
        let (_dir, _run, m) = fixture();
        let text = m.to_string();
        manifest(text.as_bytes()).unwrap();
        for field in [r#""protocol":1"#, r#""nx":32"#, r#""order":"C""#] {
            let bad = text.replacen(field, &format!("{field},{field}"), 1);
            assert!(manifest(bad.as_bytes()).is_err(), "{field}");
        }
    }

    #[test]
    fn rejects_wrong_length_digest_and_nonfinite_imaginary_part() {
        let (dir, run, mut m) = fixture();
        let file = dir.path().join("spectrum_h.bin");
        let mut bytes = fs::read(&file).unwrap();
        fs::write(&file, &bytes[1..]).unwrap();
        assert!(read(&dir, &run, &m).is_err());
        bytes.push(0);
        fs::write(&file, &bytes).unwrap();
        assert!(read(&dir, &run, &m).is_err());
        bytes.pop();
        bytes[0] ^= 1;
        fs::write(&file, &bytes).unwrap();
        assert!(read(&dir, &run, &m).is_err());
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            bytes[8..16].copy_from_slice(&value.to_le_bytes());
            m["arrays"][3]["sha256"] = json!(digest(&bytes));
            fs::write(&file, &bytes).unwrap();
            assert!(read(&dir, &run, &m).is_err());
        }
    }
}
