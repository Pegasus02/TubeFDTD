use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use wire::Env;

pub fn validate(c: &Config) -> Result<u64, Fault> {
    let bad = |code: &str, key: &str, why: String| Fault {
        field: Some(key.into()),
        ..fault(code, why)
    };
    if c.schema != "tube-ui/1" {
        return Err(bad("VERSION", "schema", "需要 tube-ui/1 配置".into()));
    }
    if c.example != "plane_wave" {
        return Err(bad("INVALID_CONFIG", "example", "仅支持平面波示例".into()));
    }
    for (key, v, min, max) in [
        ("nx", c.nx, 16, 64),
        ("ny", c.ny, 3, 16),
        ("nz", c.nz, 3, 16),
        ("d_nm", c.d_nm, 20, 100),
        ("steps", c.steps, 32, 256),
        ("monitor_i", c.monitor_i, 0, c.nx.saturating_sub(2)),
    ] {
        if !(min..=max).contains(&v) {
            return Err(bad(
                "INVALID_CONFIG",
                key,
                format!("{key} 需要 {min} 到 {max} 的整数"),
            ));
        }
    }
    let [x, y, z, n] = [c.nx, c.ny, c.nz, c.steps].map(u64::from);
    let over = || fault("BUDGET", "超过本机小型回归预算");
    let v = x
        .checked_mul(y)
        .and_then(|a| a.checked_mul(z))
        .ok_or_else(over)?;
    if v > 16384 || v.checked_mul(n).ok_or_else(over)? > 4194304 {
        return Err(over());
    }
    v.checked_mul(48)
        .and_then(|a| a.checked_add(96 * (y - 1) * (z - 1)))
        .filter(|r| *r <= 808032)
        .ok_or_else(over)
}

fn budget(bytes: u64, ram: u64, disk: u64) -> Result<(), Fault> {
    if ram < 256 << 20 || disk < (16 << 20) + 2 * bytes {
        return Err(fault(
            "BUDGET",
            format!(
                "需要至少 256 MiB 可用内存和 {} 字节磁盘空间，可用 {ram} 和 {disk} 字节",
                (16 << 20) + 2 * bytes
            ),
        ));
    }
    Ok(())
}

fn sources() -> BTreeMap<String, String> {
    include_str!("rc1.sha256")
        .lines()
        .map(|line| {
            let (hash, path) = line.split_once("  ").unwrap();
            (path.to_owned(), hash.to_owned())
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    pub interpreter: PathBuf,
    pub venv: PathBuf,
    pub worker: PathBuf,
    pub python_sha256: String,
    pub worker_sha256: String,
}
impl Launch {
    pub fn inspect(paths: &Paths) -> Result<Self, Fault> {
        let python = checked(&paths.python)?;
        if !python.is_file()
            || !python
                .file_name()
                .is_some_and(|s| s.eq_ignore_ascii_case("python.exe"))
        {
            return Err(fault("ENVIRONMENT", "请选择本机 python.exe"));
        }
        // The Windows venv shim creates a second PID. Start its base executable
        // with the same CPython launcher hint, so child.id() is the solver PID.
        let mut interpreter = python.clone();
        let parent = python.parent().unwrap();
        if parent
            .file_name()
            .is_some_and(|s| s.eq_ignore_ascii_case("Scripts"))
        {
            let root = parent.parent().unwrap();
            let data = read_file(root, "pyvenv.cfg", 16384)?;
            let path = std::str::from_utf8(&data)
                .ok()
                .and_then(|s| s.lines().find_map(|l| l.strip_prefix("executable = ")))
                .ok_or_else(|| fault("ENVIRONMENT", "无法确定虚拟环境的基础解释器"))?;
            interpreter = checked(Path::new(path))?;
            if !interpreter.is_absolute()
                || !interpreter
                    .file_name()
                    .is_some_and(|s| s.eq_ignore_ascii_case("python.exe"))
            {
                return Err(fault("ENVIRONMENT", "基础解释器路径无效"));
            }
        }
        let worker = checked(&paths.script())?;
        let worker_sha256 = fingerprint(worker.parent().unwrap(), "worker.py", 1024 * 1024)?;
        if worker_sha256 != digest(include_bytes!("../../../bridge/worker.py")) {
            return Err(fault("IMPORT", "桥接脚本与当前程序不匹配，请重新构建"));
        }
        let root = checked(&paths.source())?;
        for (name, hash) in sources() {
            let p = root.join(&name);
            let actual = fingerprint(
                p.parent().unwrap(),
                p.file_name().unwrap().to_str().unwrap(),
                1024 * 1024,
            )?;
            if actual != hash {
                return Err(fault("IMPORT", format!("源码摘要不匹配，{name}")));
            }
        }
        let python_sha256 = fingerprint(
            interpreter.parent().unwrap(),
            interpreter.file_name().unwrap().to_str().unwrap(),
            64 << 20,
        )?;
        Ok(Self {
            interpreter,
            venv: python,
            worker,
            python_sha256,
            worker_sha256,
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Environment {
    pub env: Env,
    pub launch: Launch,
    pub ram_bytes: u64,
    pub disk_bytes: u64,
    pub output_bytes: u64,
    pub checked_at: String,
    pub commit: String,
    pub pml_layers: [u32; 3],
    pub boundary: String,
    pub courant: f64,
    pub eps_r: f64,
    pub x_order: u32,
    pub x_closure: String,
}
const REV: &str = "d0159fb6ce5824fdf5510d803454feb290904187";
impl Environment {
    pub fn matches(&self, other: &Self) -> bool {
        self.env == other.env && self.launch == other.launch
    }
    pub fn validate(&self, c: &Config) -> Result<(), Fault> {
        let e = &self.env;
        if self.commit != REV
            || e.package_version != "0.1.1rc1"
            || e.source_sha256 != sources()
            || e.backend != "numpy"
            || e.precision != "float64"
            || self.pml_layers != [0; 3]
            || self.boundary != "periodic"
            || self.courant != 0.9
            || self.eps_r != 1.0
            || self.x_order != 4
            || self.x_closure != "consistent"
            || self.output_bytes != validate(c)?
            || e.python_path != self.launch.venv
        {
            return Err(fault("IMPORT", "内核版本、后端、边界或指纹不匹配"));
        }
        let version = |s: &str| -> Option<(u32, u32)> {
            let mut parts = s.split('.');
            Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
        };
        if !version(&e.python_version).is_some_and(|v| v >= (3, 10))
            || !version(&e.numpy_version).is_some_and(|v| ((1, 24)..(3, 0)).contains(&v))
        {
            return Err(fault(
                "ENVIRONMENT",
                "需要 Python ≥ 3.10 及 NumPy ≥ 1.24 且 < 3",
            ));
        }
        let d = f64::from(c.d_nm) / 1e9;
        let dt = 0.9 / (299792458.0 * ((7.0 / 6.0) / d).hypot(1.0 / d).hypot(1.0 / d));
        let s = (std::f64::consts::PI / f64::from(c.nx)).sin();
        let k = 2.0 * s * (1.0 + s * s / 6.0) / d;
        let f = (299792458.0 * dt * k / 2.0).asin() / (std::f64::consts::PI * dt);
        if !e.dt_s.is_finite()
            || !e.frequency_hz.is_finite()
            || (dt - e.dt_s).abs() > 1e-13 * dt
            || (f - e.frequency_hz).abs() > 1e-13 * f
            || e.frequency_hz >= 0.5 / e.dt_s
        {
            return Err(fault("PROTOCOL", "时间步或频率与离散关系不符"));
        }
        budget(self.output_bytes, self.ram_bytes, self.disk_bytes)
    }
}

pub fn check(paths: &Paths, c: &Config, bus: &Bus) -> Result<Environment, Fault> {
    let output_bytes = validate(c)?;
    let dir = paths.lane()?;
    tempfile::NamedTempFile::new_in(&dir).map_err(io)?;
    let (ram_bytes, disk_bytes) = platform::available(&dir)?;
    budget(output_bytes, ram_bytes, disk_bytes)?;
    let launch = Launch::inspect(paths)?;
    let id = unique()?;
    let task = process::Task {
        bus,
        launch: &launch,
        dir: &dir,
        id: &id,
        config: c,
        run: false,
    };
    let output = task.execute(|_, _, _, _| Ok(()))?;
    let wire::End::Checked(env) = output.end? else {
        return Err(fault("PROTOCOL", "缺少预检事件"));
    };
    if env.python_version != "3.11.9" || env.numpy_version != "1.26.4" {
        return Err(fault("ENVIRONMENT", format!(
            "当前为 Python {} 和 NumPy {}，本版求解需 Python 3.11.9 和 NumPy 1.26.4。请检查 TubeFDTD 虚拟环境。",
            env.python_version, env.numpy_version
        )));
    }
    if env.module_path != paths.source().join("src/tube_fdtd/__init__.py") {
        return Err(fault("IMPORT", "实际导入的包不在相邻 rc1 源码目录"));
    }
    let result = Environment {
        env,
        launch,
        ram_bytes,
        disk_bytes,
        output_bytes,
        checked_at: stamp(),
        commit: REV.into(),
        pml_layers: [0; 3],
        boundary: "periodic".into(),
        courant: 0.9,
        eps_r: 1.0,
        x_order: 4,
        x_closure: "consistent".into(),
    };
    result.validate(c)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn limits_and_units() {
        let mut c = sample();
        assert_eq!(validate(&c).unwrap(), 38304);
        assert_eq!((f64::from(c.d_nm) / 1e9).to_bits(), 50e-9f64.to_bits());
        c.nx = 64;
        c.ny = 16;
        c.nz = 16;
        c.steps = 256;
        c.monitor_i = 62;
        c.d_nm = 20;
        assert_eq!(validate(&c).unwrap(), 808032);
        c.nx = 16;
        assert_eq!(
            validate(&c).unwrap_err().field.as_deref(),
            Some("monitor_i")
        );
        c.nx = u32::MAX;
        assert!(validate(&c).is_err());
        c.nx = 0;
        assert!(validate(&c).is_err());
    }

    #[test]
    fn ram_and_disk_shortfalls_are_distinguished_from_invalid_inputs() {
        for bytes in [validate(&sample()).unwrap(), 808032] {
            let ram = 256 << 20;
            let disk = (16 << 20) + 2 * bytes;
            budget(bytes, ram, disk).unwrap();
            for (available_ram, available_disk) in [(ram - 1, disk), (ram, disk - 1)] {
                let error = budget(bytes, available_ram, available_disk).unwrap_err();
                println!("simulated available resources: {error:?}");
                assert_eq!(error.code, "BUDGET");
                assert!(error.message.contains(&available_ram.to_string()));
                assert!(error.message.contains(&available_disk.to_string()));
                assert!(error.field.is_none());
            }
        }
    }
}
