use super::*;
use serde::Deserialize;
pub(crate) const INVALID: &str = "CONFIG:请检查本机远程配置、路径、分区和资源限制";
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Profile {
    host: String,
    port: u16,
    user: Option<String>,
    fingerprint: String,
    pub workdir: String,
    python: String,
    gpu_partition: String,
    cpu_partition: String,
    cpu_reserved_gpu: bool,
    gpu_type: String,
    account: Option<String>,
    pub mem_mib: u64,
    seconds: u32,
    cuda_module: Option<String>,
}
impl Profile {
    pub fn load(target: &Value) -> Res<Self> {
        let name = string(&target["profile"])?;
        guard(ident(name), INVALID)?;
        let path = std::env::var_os("TUBEFDTD_PROFILES")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("TubeFDTD/profiles"))
            })
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|p| PathBuf::from(p).join("Library/Application Support/TubeFDTD/profiles"))
            })
            .ok_or(INVALID)?;
        guard(path.is_absolute(), INVALID)?;
        let file = path.join(format!("{name}.json"));
        guard(
            file.try_exists().map_err(io)?,
            "CONFIG:找不到本机远程配置，请按 remote/README.md 在 profiles 目录创建对应的 JSON 文件",
        )?;
        let raw = read(&file, MIB).map_err(|_| INVALID)?;
        let mut p: Self = serde_json::from_value(strict(&raw)?).map_err(|_| INVALID)?;
        if p.user.is_none() && name == "cluster-test" {
            p.user = std::env::var("TUBEFDTD_SSH_USER").ok()
        }
        p.validate()?;
        Ok(p)
    }
    pub fn validate(&self) -> Res<()> {
        self.ssh().validate()?;
        guard(
            safe_path(&self.workdir)
                && safe_path(self.python.strip_prefix('/').unwrap_or(&self.python))
                && matches!(
                    self.python.rsplit('/').next(),
                    Some(
                        "python"
                            | "python3"
                            | "python3.10"
                            | "python3.11"
                            | "python3.12"
                            | "python3.13"
                    )
                )
                && self.account.as_deref().is_none_or(ident)
                && [&self.gpu_partition, &self.cpu_partition, &self.gpu_type]
                    .iter()
                    .all(|x| ident(x))
                && self
                    .cuda_module
                    .as_deref()
                    .is_none_or(|m| matches!(m, "cuda/12.8" | "cuda/12.9"))
                && (512..=2048).contains(&self.mem_mib)
                && (1..=300).contains(&self.seconds),
            INVALID,
        )
    }
    pub fn ssh(&self) -> ssh::Ssh {
        ssh::Ssh {
            host: self.host.clone(),
            port: self.port,
            user: self.user.clone(),
            fingerprint: self.fingerprint.clone(),
        }
    }
    pub fn options(&self, target: &Value) -> Value {
        let gpu = target["engine"] == "remote.gpu";
        json!({"workdir":self.workdir,"python":self.python,"partition":if gpu{&self.gpu_partition}else{&self.cpu_partition},
          "gpu":gpu,"gpu_type":self.gpu_type,"reserved_gpu":gpu||self.cpu_reserved_gpu,
          "account":self.account,"mem_mib":self.mem_mib,"seconds":self.seconds})
    }
    pub fn binding(&self, target: &Value) -> String {
        sha(json!([
            self.host,
            self.port,
            self.user,
            self.fingerprint,
            self.options(target),
            self.cuda_module,
            sha(include_bytes!("../node.py")),
            sha(include_bytes!("../gateway.py"))
        ])
        .to_string()
        .as_bytes())
    }
    // Only a validated interpreter pathname and one of two fixed CUDA modules.
    pub fn script(&self, gpu: bool) -> Res<Vec<u8>> {
        self.validate()?;
        let module = match (gpu, self.cuda_module.as_deref()) {
            (true, Some("cuda/12.8")) => ". /etc/profile.d/lmod.sh\nmodule load cuda/12.8\n",
            (true, Some("cuda/12.9")) => ". /etc/profile.d/lmod.sh\nmodule load cuda/12.9\n",
            _ => "",
        };
        let prefix = if self.python.starts_with('/') {
            ""
        } else {
            "$HOME/"
        };
        Ok(format!(
            "#!/bin/bash\nset -e\numask 077\n{module}exec \"{prefix}{}\" -I -B -X utf8 node.py\n",
            self.python
        )
        .into_bytes())
    }
}
pub(crate) trait Link {
    fn rpc(&self, data: &Value) -> Res<Value>;
    fn files(&self, dir: &Path, batch: &str) -> Res<()>;
}
impl Link for ssh::Ssh {
    fn rpc(&self, data: &Value) -> Res<Value> {
        // Windows SSH sends one fixed command. The login helper reads JSON only
        // after the exact, application-owned module has been consumed.
        let src = include_bytes!("../gateway.py");
        let command=format!("/usr/bin/python3 -I -B -c 'import sys;exec(compile(sys.stdin.buffer.read({}),\"tube-gateway\",\"exec\"))'",src.len());
        let mut payload = src.to_vec();
        payload.extend_from_slice(data.to_string().as_bytes());
        let v = strict(&self.exec(&command, &payload)?)?;
        if let Some(reason) = v["error"].as_str() {
            return Err(reason_text(reason));
        }
        Ok(v)
    }
    fn files(&self, dir: &Path, batch: &str) -> Res<()> {
        self.transfer(dir, batch)
    }
}
pub(crate) fn reason_text(code: &str) -> String {
    match code {
        "NO_QUOTA" => "NO_QUOTA:分区、零计费权重或现有配额无法确认，未改用其他分区",
        "BUSY" => "BUSY:账户有排队或运行中的任务，稍后重新检查",
        "NO_DEVICE" | "GPU_BUSY" => "NO_DEVICE:没有符合约束的空闲节点或设备",
        "PERMISSION" => "PERMISSION:远端目录访问被拒绝，请核对所有权和 0700 权限",
        "OWNER" => "OWNER:运行标识、用户、作业号或工作目录不符，禁止重发和取消",
        "DUPLICATE" => "DUPLICATE:本次运行已登记，请恢复原任务",
        "HASH" => "HASH:远端文件校验失败，请在新任务中重新准备",
        "INCOMPLETE" => "INCOMPLETE:远端日志或输入文件不完整",
        "BUDGET" => "BUDGET:资源需求超过预检额度",
        "RUNTIME" => "RUNTIME:远程解释器或计算运行库不可用",
        "CONFIG" => INVALID,
        "UNKNOWN" => "UNKNOWN:尚未匹配唯一的调度记录，请稍后恢复原任务",
        _ => "SLURM:调度服务未确认操作，请核查队列或稍后重连",
    }
    .into()
}
