use super::*;
use serde::{de::DeserializeOwned, Serialize};
use std::{
    fs::{self, File},
    io::{Read, Write},
};
use time::{format_description::well_known::Rfc3339, OffsetDateTime, UtcOffset};

pub const SMALL: u64 = 65536;
pub const EVENTS: u64 = 1024 * 1024;

pub fn io(e: impl std::fmt::Display) -> Fault {
    fault("PATH", format!("读写任务文件失败，{e}"))
}
pub fn time_now() -> OffsetDateTime {
    OffsetDateTime::now_utc().to_offset(UtcOffset::from_hms(8, 0, 0).unwrap())
}
pub fn stamp() -> String {
    time_now().format(&Rfc3339).unwrap()
}
pub fn unique() -> Result<String, Fault> {
    let n = getrandom::u64().map_err(|e| fault("ENVIRONMENT", format!("无法获取随机编号，{e}")))?;
    Ok(format!("{}-{n:016x}", time_now().unix_timestamp_nanos()))
}
pub fn safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
pub fn checked(p: &Path) -> Result<PathBuf, Fault> {
    let actual = dunce::canonicalize(p).map_err(|e| io(format!("{}，{e}", p.display())))?;
    if actual != dunce::simplified(p) || p.symlink_metadata().map_err(io)?.is_symlink() {
        return Err(fault("PATH", format!("拒绝路径重定向，{}", p.display())));
    }
    Ok(actual)
}
pub fn directory(root: &Path, part: &str, create: bool) -> Result<PathBuf, Fault> {
    if !safe_id(part) {
        return Err(fault("PATH", "目录名无效"));
    }
    let dir = checked(root)?.join(part);
    if create {
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io(e)),
        }
    }
    if !dir.is_dir() {
        return Err(fault("PATH", format!("找不到目录 {}", dir.display())));
    }
    checked(&dir)
}

pub fn read_file(dir: &Path, name: &str, limit: u64) -> Result<Vec<u8>, Fault> {
    if !matches!(
        Path::new(name).components().collect::<Vec<_>>().as_slice(),
        [std::path::Component::Normal(_)]
    ) || name.contains([':', '/', '\\'])
    {
        return Err(fault("PATH", "文件名无效"));
    }
    let p = dir.join(name);
    if !p.try_exists().map_err(io)? {
        return Err(fault("INCOMPLETE", format!("缺少 {name}")));
    }
    let p = checked(&p)?;
    if !p.is_file() {
        return Err(fault("PATH", format!("需要普通文件 {name}")));
    }
    let file = File::open(&p).map_err(io)?;
    let len = file.metadata().map_err(io)?.len();
    let too_large = || fault("CORRUPT", format!("{name} 超过上限或在读取期间发生变化"));
    if len > limit {
        return Err(too_large());
    }
    let mut data = Vec::with_capacity(len as usize);
    file.take(limit + 1).read_to_end(&mut data).map_err(io)?;
    if data.len() as u64 != len {
        return Err(too_large());
    }
    Ok(data)
}
pub fn json<T: DeserializeOwned>(dir: &Path, name: &str, limit: u64) -> Result<T, Fault> {
    let bytes = read_file(dir, name, limit)?;
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(fault("CORRUPT", format!("{name} 必须是 JSON 对象")));
    }
    serde_json::from_slice(&bytes).map_err(|e| fault("CORRUPT", format!("{name} 格式错误，{e}")))
}
pub fn write_json(dir: &Path, name: &str, data: &impl Serialize) -> Result<(), Fault> {
    checked(dir)?;
    let mut f = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
    serde_json::to_writer_pretty(&mut f, data).map_err(io)?;
    f.write_all(b"\n").map_err(io)?;
    f.as_file().sync_all().map_err(io)?;
    if name == "status.json" {
        f.persist(dir.join(name)).map_err(io)?;
    } else {
        f.persist_noclobber(dir.join(name)).map_err(io)?;
    }
    Ok(())
}
pub fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}
pub fn fingerprint(dir: &Path, name: &str, limit: u64) -> Result<String, Fault> {
    Ok(digest(&read_file(dir, name, limit)?))
}

pub struct Paths {
    pub ui: PathBuf,
    pub python: PathBuf,
    pub sim: PathBuf,
    pub round: String,
}
impl Paths {
    pub fn new(ui: PathBuf, python: PathBuf) -> Result<Self, Fault> {
        if !ui.is_absolute()
            || !python.is_absolute()
            || ui.file_name() != Some("TubeFDTD-UI".as_ref())
            || ui.parent().and_then(Path::file_name) != Some("Tools".as_ref())
        {
            return Err(fault(
                "PATH",
                "需要绝对路径 Tools/TubeFDTD-UI 和本机 Python",
            ));
        }
        #[cfg(windows)]
        for path in [&ui, &python] {
            use std::path::{Component, Prefix};
            if !matches!(dunce::simplified(path).components().next(), Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)))
            {
                return Err(fault("PATH", "只支持本机盘符路径"));
            }
        }
        let ui = checked(&ui)?;
        let lab = ui
            .parent()
            .unwrap()
            .parent()
            .ok_or_else(|| fault("PATH", "缺少项目根目录"))?;
        let sim = directory(&directory(lab, "Simulation", false)?, "TubeFDTD", true)?;
        Ok(Self {
            ui,
            python,
            sim,
            round: "v1".into(),
        })
    }
    pub fn source(&self) -> PathBuf {
        self.ui.with_file_name("TubeFDTD-rc1")
    }
    pub fn script(&self) -> PathBuf {
        self.ui.join("bridge/worker.py")
    }
    pub fn lane(&self) -> Result<PathBuf, Fault> {
        let date = time_now().date().to_string();
        let mut root = self.sim.clone();
        for part in [&date[..], "RustUI", &self.round, "desktop"] {
            root = directory(&root, part, true)?;
        }
        Ok(root)
    }
    pub fn gate(&self) -> Result<File, Fault> {
        let lock = checked(&self.sim)?.join(".rust-ui-v1.lock");
        if lock.try_exists().map_err(io)? {
            checked(&lock)?;
        }
        let f = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock)
            .map_err(io)?;
        f.try_lock()
            .map_err(|_| fault("BUSY", "另一个窗口正在执行本地任务"))?;
        Ok(f)
    }
}
