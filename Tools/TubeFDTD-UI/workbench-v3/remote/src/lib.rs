//! Nonblocking TubeFDTD 2.0 remote Port. All external processes run off the UI thread.
pub mod backend;
mod config;
mod jobs;
pub use jobs::read_history;
mod journal;
pub use journal::Journal;
mod ssh;
mod verify;
use config::{reason_text, Link, Profile};
use serde::{
    de::{self, Visitor},
    Deserialize,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use tube_api::Port;
type Res<T> = Result<T, String>;
const MIB: u64 = 1 << 20;
const BAD: &str = "UNSUPPORTED:请使用 v2 请求、合法标识和受控相对路径";
const HASH: &str = "HASH:本次输入、程序或回传文件的摘要不一致";
const SHORT: &str = "INCOMPLETE:文件缺失、截断或不是本次完整导出";
const LIMIT: &str = "BUDGET:超出资源或回读限制，请缩小工程";
const STALE: &str = "STALE:配置、版本、任务或票据不符，请核对后重新预检";
fn io(e: std::io::Error) -> String {
    format!(
        "PERMISSION:请检查本地文件、目录权限和可用空间（系统代码 {}）",
        e.raw_os_error().unwrap_or(0)
    )
}
// Only local, idempotent file operations may wait for a sharing lock.
// Never retry an SSH command, sbatch or a partially written event here.
fn local_retry<T>(mut op: impl FnMut() -> std::io::Result<T>) -> Res<T> {
    for millis in [25, 50, 100, 200, 400, 800] {
        match op() {
            Ok(v) => return Ok(v),
            Err(err) if cfg!(windows) && matches!(err.raw_os_error(), Some(5 | 32 | 33)) => {
                thread::sleep(Duration::from_millis(millis))
            }
            Err(err) => return Err(io(err)),
        }
    }
    op().map_err(io)
}
fn guard(ok: bool, s: &str) -> Res<()> {
    if ok {
        Ok(())
    } else {
        Err(s.into())
    }
}
fn string(v: &Value) -> Res<&str> {
    v.as_str().ok_or_else(|| BAD.into())
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn token() -> Res<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| "RUNTIME:系统随机源不可用")?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}
fn ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|x| x.is_ascii_alphanumeric() || b"_-".contains(&x))
}
fn uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit() && !b.is_ascii_uppercase()
            }
        })
}
fn safe_path(s: &str) -> bool {
    s.len() <= 240
        && s.split('/').all(|p| {
            !p.is_empty()
                && !p.ends_with('.')
                && !p.starts_with('-')
                && p.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                && !matches!(
                    p.split('.').next().unwrap().to_uppercase().as_str(),
                    "CON" | "AUX" | "NUL" | "PRN"
                )
        })
}
fn read(p: &Path, max: u64) -> Res<Vec<u8>> {
    let meta = fs::symlink_metadata(p).map_err(|_| SHORT)?;
    guard(
        meta.is_file()
            && p.canonicalize().map_err(io)?
                == p.parent()
                    .ok_or(BAD)?
                    .canonicalize()
                    .map_err(io)?
                    .join(p.file_name().ok_or(BAD)?),
        BAD,
    )?;
    guard(meta.len() <= max, LIMIT)?;
    let mut buf = Vec::new();
    File::open(p)
        .map_err(io)?
        .take(max + 1)
        .read_to_end(&mut buf)
        .map_err(io)?;
    guard(buf.len() as u64 == meta.len(), SHORT)?;
    Ok(buf)
}
fn persist(dir: &Path, name: &str, v: &Value) -> Res<()> {
    local_retry(|| {
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        writeln!(tmp, "{v}")?;
        tmp.as_file().sync_all()?;
        tmp.persist(dir.join(name)).map_err(|e| e.error)?;
        Ok(())
    })
}
fn folder(dir: &Path, name: &str) -> Res<PathBuf> {
    guard(safe_path(name), BAD)?;
    let p = dir.join(name);
    let root = dir.canonicalize().map_err(io)?;
    guard(
        p.is_dir() && p.canonicalize().map_err(io)? == root.join(name),
        BAD,
    )?;
    Ok(p)
}
struct Unique(Value);
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Unique;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                write!(f, "v2 JSON")
            }
            fn visit_map<A: de::MapAccess<'de>>(self, mut a: A) -> Result<Unique, A::Error> {
                let mut m = serde_json::Map::new();
                while let Some(k) = a.next_key::<String>()? {
                    if m.contains_key(&k) {
                        return Err(de::Error::custom("duplicate"));
                    }
                    m.insert(k, a.next_value::<Unique>()?.0);
                }
                Ok(Unique(Value::Object(m)))
            }
            fn visit_seq<A: de::SeqAccess<'de>>(self, mut a: A) -> Result<Unique, A::Error> {
                let mut v = Vec::new();
                while let Some(x) = a.next_element::<Unique>()? {
                    v.push(x.0)
                }
                Ok(Unique(Value::Array(v)))
            }
            fn visit_u64<E>(self, x: u64) -> Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_i64<E>(self, x: i64) -> Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_f64<E: de::Error>(self, x: f64) -> Result<Unique, E> {
                if !x.is_finite() {
                    return Err(E::custom("invalid"));
                }
                Ok(Unique(x.into()))
            }
            fn visit_str<E>(self, x: &str) -> Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_unit<E>(self) -> Result<Unique, E> {
                Ok(Unique(Value::Null))
            }
            fn visit_bool<E>(self, x: bool) -> Result<Unique, E> {
                Ok(Unique(x.into()))
            }
        }
        d.deserialize_any(V)
    }
}
fn strict(raw: &[u8]) -> Res<Value> {
    guard(raw.len() <= MIB as usize, LIMIT)?;
    serde_json::from_slice::<Unique>(raw)
        .map(|v| v.0)
        .map_err(|_| BAD.into())
}
fn exact(v: &Value, names: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|m| m.len() == names.len() && names.iter().all(|k| m.contains_key(*k)))
}
fn target(t: &Value) -> Res<()> {
    guard(
        exact(t, &["engine", "device_index", "precision", "profile"])
            && ident(string(&t["profile"])?)
            && match t["engine"].as_str() {
                Some("remote.cpu") => {
                    t["device_index"].is_null()
                        && (t["precision"] == "fp32" || t["precision"] == "fp64")
                }
                Some("remote.gpu") => t["device_index"] == 0 && t["precision"] == "fp32",
                _ => false,
            },
        "NO_DEVICE:远程 GPU 仅可用分配后的 0 号卡和 fp32，CPU 无卡号",
    )
}
fn parse(data: &str) -> Res<Value> {
    guard(
        !data.contains(['\r', '\n']) && data.len() < MIB as usize,
        BAD,
    )?;
    let v = strict(data.as_bytes())?;
    let b = &v["body"];
    let id = string(&v["id"])?;
    guard(
        exact(&v, &["v", "id", "op", "body"])
            && v["v"] == tube_api::WIRE_VERSION
            && !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)),
        BAD,
    )?;
    let fields: &[&str] = match string(&v["op"])? {
        "capabilities" if exact(b, &[]) => return Ok(v),
        "capabilities" => &["target"],
        "preflight" => &["bundle", "input_sha256", "target"],
        "launch" => &["run_id", "bundle", "input_sha256", "target", "ticket"],
        "probe" => &["run_id", "target"],
        "cancel" | "query" | "resume" | "read" => &["run_id"],
        _ => return Err(BAD.into()),
    };
    guard(exact(b, fields), BAD)?;
    if let Some(r) = b.get("run_id") {
        guard(uuid(string(r)?), BAD)?
    }
    if let Some(t) = b.get("target") {
        target(t)?
    }
    Ok(v)
}
struct Response {
    tx: mpsc::Sender<String>,
    id: Value,
    run: Value,
    seq: u64,
}
impl Response {
    fn emit(&mut self, kind: &str, body: Value) {
        self.seq += 1;
        let event =
            json!({"v":2,"id":self.id,"seq":self.seq,"run_id":self.run,"type":kind,"body":body});
        let _ = self.tx.send(event.to_string());
    }
    fn error(&mut self, error: String) {
        let (code, msg) = error
            .split_once(':')
            .unwrap_or(("UNKNOWN", "请重新查询本次作业"));
        let hint = match code {
            "SSH_AUTH" => "在系统 SSH 配置或密钥代理中启用目标集群已授权的公钥",
            "HOST_KEY" => "请通过可信渠道核实主机指纹，禁止跳过检查",
            "NETWORK" | "UNKNOWN" | "OWNER" | "SLURM" => {
                "保留原任务，恢复连接后按原运行标识查询，勿重复提交"
            }
            "STALE" | "HASH" => "核实输入、程序版本和配置，重新预检",
            _ => "检查任务详情与资源限制，不自动更换设备",
        };
        self.emit("error",json!({"code":code,"message":msg,"field":"remote","retryable":!matches!(code,"OWNER"|"HOST_KEY"|"UNSUPPORTED"),"hint":hint}));
    }
}
struct Channel {
    tx: mpsc::SyncSender<String>,
    rx: mpsc::Receiver<String>,
}
impl Port for Channel {
    fn send(&mut self, s: String) -> Res<()> {
        guard(s.len() < MIB as usize, LIMIT)?;
        self.tx
            .try_send(s)
            .map_err(|_| "BUSY:等待远程请求处理后再试".into())
    }
    fn poll(&mut self) -> Option<String> {
        self.rx.try_recv().ok()
    }
}
/// A single writer owns root/remote. Reopen the same root, then resume by UUID.
/// Opening alone never contacts a cluster, submits a job or cancels one.
pub fn open(root: PathBuf) -> Res<Box<dyn Port>> {
    fs::create_dir_all(root.join("remote")).map_err(io)?;
    let root = root.canonicalize().map_err(io)?;
    let dir = folder(&root, "remote")?;
    let lock_path = dir.join("port.lock");
    if lock_path.try_exists().map_err(io)? {
        guard(fs::symlink_metadata(&lock_path).map_err(io)?.is_file(), BAD)?
    }
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
        .map_err(io)?;
    lock.try_lock()
        .map_err(|_| "BUSY:本任务根已有远程管理进程")?;
    let (tx, requests) = mpsc::sync_channel::<String>(32);
    let (events, rx) = mpsc::channel();
    thread::Builder::new()
        .name("tube-remote".into())
        .spawn(move || {
            let _lock = lock;
            let mut manager = jobs::Manager::new(root);
            loop {
                match requests.recv_timeout(manager.wait()) {
                    Ok(s) => {
                        let req = parse(&s);
                        let mut reply = Response {
                            tx: events.clone(),
                            id: json!("invalid"),
                            run: Value::Null,
                            seq: 0,
                        };
                        match req {
                            Err(e) => {
                                if let Ok(v) = strict(s.as_bytes()) {
                                    if v["id"].as_str().is_some_and(ident) {
                                        reply.id = v["id"].clone()
                                    }
                                }
                                reply.error(e)
                            }
                            Ok(v) => {
                                reply.id = v["id"].clone();
                                reply.run = v["body"]["run_id"].clone();
                                if let Err(e) = manager.handle(&v, &mut reply) {
                                    reply.error(e)
                                }
                            }
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                manager.tick();
            }
        })
        .map_err(io)?;
    Ok(Box::new(Channel { tx, rx }))
}
#[cfg(test)]
mod tests;
