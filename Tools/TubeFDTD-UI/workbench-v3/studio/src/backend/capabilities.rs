//! Ordinary backend v1 capabilities and preflight, independent of the GUI.
//! The uploader separately validates immutable bytes before any transfer.
use super::{check, Result, Value};
#[path = "../../../manifest.rs"]
pub(crate) mod manifest;

/// The three targets that the v1 worker accepts. No GPU FP64 wire request.
#[derive(Default, Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Target {
    #[default]
    Gpu32,
    Cpu32,
    Cpu64,
}

impl Target {
    pub(super) fn engine(self) -> &'static str {
        match self {
            Self::Gpu32 => "remote.gpu",
            Self::Cpu32 | Self::Cpu64 => "remote.cpu",
        }
    }

    pub(super) fn precision(self) -> &'static str {
        if self == Self::Cpu64 {
            "fp64"
        } else {
            "fp32"
        }
    }

    fn supported(self, caps: &Value) -> bool {
        let key = if self == Self::Gpu32 { "gpu" } else { "cpu" };
        caps[key]
            .as_array()
            .is_some_and(|items| items.iter().any(|p| p == self.precision()))
    }

    fn available(self, caps: &Value) -> bool {
        caps["available"] == true && self.supported(caps)
    }

    pub(super) fn can_clone(caps: &Value, task: &Value) -> bool {
        [Self::Cpu32, Self::Cpu64, Self::Gpu32]
            .into_iter()
            .any(|mode| {
                task["engine"] == mode.engine()
                    && task["precision"] == mode.precision()
                    && mode.available(caps)
            })
    }

    pub(super) fn prepared_submission_ready(
        self,
        caps: &Value,
        physics: &Value,
        assets_sha256: &Value,
    ) -> Result<Option<&'static str>> {
        // Only mesh IDs that become keys in the frozen input are reserved.
        check(
            assets_sha256.is_object(),
            "缺少 CAD 资产摘要表，请重新准备工程。",
        )?;
        check(
            assets_sha256.get("fixture_only").is_none(),
            "普通远端保留 CAD 网格节点 ID fixture_only，请在源模型改名并重新准备。",
        )?;
        self.submission_ready(caps, physics)
    }

    pub(super) fn submission_ready(
        self,
        caps: &Value,
        physics: &Value,
    ) -> Result<Option<&'static str>> {
        check(caps["available"] == true, "后端暂不可用，请核对资源。")?;
        check(
            self.supported(caps),
            "已选引擎或精度当前不可用，已保留选择。请刷新资源或手动切换。",
        )?;
        check(
            physics["steps"]
                .as_u64()
                .is_some_and(|n| (1..=100_000).contains(&n)),
            "普通远端任务限 1–100000 步。",
        )?;
        let source = &physics["source"];
        let amplitude = match source["kind"].as_str() {
            Some("soft_point") => &source["amplitude_v_m"],
            Some("electric_dipole") => &source["moment_cm"],
            _ => return Err("请检查激励类型并重新准备工程。".into()),
        }
        .as_f64()
        .filter(|v| v.is_finite() && *v != 0.0)
        .ok_or("激励幅度或偶极矩须为有限非零数。")?;
        check(
            self == Self::Cpu64
                || (f32::MIN_POSITIVE as f64..=f32::MAX as f64).contains(&amplitude.abs()),
            "激励幅度或偶极矩超出 FP32 正规数范围。请调整数值或选择可用的 CPU FP64。",
        )?;
        if self == Self::Gpu32 {
            let shape = &physics["grid"]["shape"];
            check(
                shape[0]
                    .as_u64()
                    .is_some_and(|n| (1..=2 * 65_535).contains(&n))
                    && shape[1]
                        .as_u64()
                        .is_some_and(|n| (1..=4 * 65_535).contains(&n)),
                "CUDA 网格要求 X 轴 1–131070 格、Y 轴 1–262140 格。请调整网格或选择可用的 CPU。",
            )?;
        }
        let monitors = physics["monitors"]
            .as_array()
            .filter(|m| (1..=64).contains(&m.len()))
            .ok_or("普通远端任务限 1–64 个监视面。")?;
        let mut ids = std::collections::HashSet::new();
        for m in monitors {
            // The ID becomes a flux_w_s2 key. Only new remote submissions
            // reserve this exact spelling, not local projects or history.
            check(
                m["id"] != "fixture_only",
                "普通远端保留监视面 ID fixture_only，请在源模型改名并重新准备。",
            )?;
            check(
                crate::editor::valid_monitor_id(&m["id"], true),
                "普通远端监视面 ID 无效。COM0 和 LPT0 仅供本机兼容，请在源模型改名并重新准备。",
            )?;
            check(
                ids.insert(m["id"].as_str().unwrap_or_default().to_ascii_lowercase()),
                "监视面 ID 重复，大小写视为相同。",
            )?;
        }
        check(
            output_bytes(physics, self == Self::Cpu64).is_some_and(|n| n < 31 << 20),
            "无法核实结果大小或数组达到 31 MiB，请检查网格和监视面。",
        )?;
        manifest::preflight(physics).map_err(String::from)
    }
}

pub(super) struct Modes {
    pub(super) gpu: bool,
    pub(super) cpu32: bool,
    pub(super) cpu64: bool,
}

impl Modes {
    pub(super) fn read(caps: &Value) -> Self {
        Self {
            gpu: Target::Gpu32.supported(caps),
            cpu32: Target::Cpu32.supported(caps),
            cpu64: Target::Cpu64.supported(caps),
        }
    }

    pub(super) fn any(&self) -> bool {
        self.gpu || self.cpu32 || self.cpu64
    }

    pub(super) fn cpu(&self, prefer64: bool) -> Target {
        if self.cpu64 && (prefer64 || !self.cpu32) {
            Target::Cpu64
        } else {
            Target::Cpu32
        }
    }

    // Recommend only once. A refresh may disable submission but cannot
    // change a displayed target, including its precision.
    pub(super) fn select(&self, current: Option<Target>, dipole: bool) -> Option<Target> {
        match current {
            Some(_) => current,
            None if self.gpu => Some(Target::Gpu32),
            None if self.cpu32 || self.cpu64 => Some(self.cpu(dipole)),
            None => None,
        }
    }
}

pub(super) fn queue_labels(caps: &Value) -> (&'static str, &'static str) {
    if caps["scheduler"] == "windows-local" || caps["partition"] == "windows-local" {
        ("Windows 单槽队列", "并发槽位")
    } else if caps["slurm_managed"] == true
        || caps["scheduler"] == "slurm"
        || (caps["scheduler"].is_null()
            && caps["slurm_managed"].is_null()
            && caps["partition"].is_string()
            && caps["reserved_gpu"] == true)
    {
        ("Slurm 资源", "卡配额")
    } else {
        ("后端资源", "配额")
    }
}

pub(super) fn queue_notice(caps: &Value) -> Option<String> {
    // The Windows service caps each example list at 32 IDs. Counts cover
    // all records, and every blocked record is also in the damaged total.
    let damaged = caps["damaged_count"].as_u64()?;
    let blocked = caps["blocked_count"].as_u64()?;
    if blocked > 0 {
        let id = caps["blocked"][0].as_str()?;
        Some(format!(
            "{damaged} 条队列记录异常，其中 {blocked} 条可能仍占槽。已暂停派发，保留排队请求。请先核查 {id}"
        ))
    } else if damaged > 0 {
        let id = caps["damaged"][0].as_str()?;
        Some(format!(
            "已隔离 {damaged} 条异常记录。相关任务已结束，不影响排队。首条任务 {id}"
        ))
    } else {
        None
    }
}

pub(super) fn precisions(caps: &Value, key: &str) -> &'static str {
    if !caps[key].is_array() {
        return "待刷新";
    }
    let modes = Modes::read(caps);
    match key {
        "gpu" if modes.gpu => "FP32",
        "cpu" if modes.cpu32 && modes.cpu64 => "FP32 / FP64",
        "cpu" if modes.cpu32 => "FP32",
        "cpu" if modes.cpu64 => "FP64",
        _ => "不可用",
    }
}

pub(super) fn reservation(caps: &Value) -> &'static str {
    match caps["reserved_gpu"].as_bool() {
        Some(true) => "CPU 任务也预留一张卡",
        Some(false) => "CPU 任务不预留 GPU",
        None => "CPU 预留策略待核实",
    }
}

// Two 3-component real volumes, plus two 3-component complex128 spectra per plane.
fn output_bytes(physics: &Value, fp64: bool) -> Option<u64> {
    let shape = physics["grid"]["shape"].as_array()?;
    if shape.len() != 3 {
        return None;
    }
    let mut bytes = shape
        .iter()
        .try_fold(if fp64 { 48_u64 } else { 24 }, |n, d| {
            n.checked_mul(d.as_u64().filter(|&v| v > 0)?)
        })?;
    for m in physics["monitors"].as_array()? {
        let dims = m["region"].as_array()?;
        let count = m["frequencies_hz"].as_array()?.len();
        if dims.len() != 3 || count == 0 {
            return None;
        }
        let mut spectrum = 96_u64.checked_mul(count as u64)?;
        for (i, dim) in dims.iter().enumerate() {
            if dim.as_array()?.len() != 3 || dim[2] != 1 || dim[1].as_u64()? > shape[i].as_u64()? {
                return None;
            }
            let extent = dim[1].as_u64()?.checked_sub(dim[0].as_u64()?)?;
            if extent == 0 {
                return None;
            }
            spectrum = spectrum.checked_mul(extent)?;
        }
        bytes = bytes.checked_add(spectrum)?;
    }
    Some(bytes)
}
