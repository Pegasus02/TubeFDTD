use crate::local;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::mpsc::{self, Sender},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tube_api::Port;
use tube_remote::Journal;
use tube_studio::{parse_document as parse, relative_path as inside, save_once};
type R<T> = Result<T, String>;
fn io(e: std::io::Error) -> String {
    format!("IO:本机文件操作失败（{}）", e.raw_os_error().unwrap_or(0))
}
fn guard(ok: bool, why: &str) -> R<()> {
    if ok {
        Ok(())
    } else {
        Err(why.into())
    }
}
fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn is_uuid(v: &str) -> bool {
    v.len() == 36
        && v.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit() && !c.is_ascii_uppercase()
            }
        })
}
fn bytes(p: &Path, limit: u64) -> R<Vec<u8>> {
    let m = fs::symlink_metadata(p).map_err(io)?;
    guard(
        m.is_file() && m.len() <= limit,
        "INCOMPLETE:文件缺失或超过限制",
    )?;
    fs::read(p).map_err(io)
}
fn read(p: &Path) -> R<Value> {
    parse(&bytes(p, 1 << 20)?)
}
fn digest(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn validate(raw: &str) -> R<Value> {
    let bad = "UNSUPPORTED:工作台请求格式或版本错误";
    guard(raw.len() < 1 << 20 && !raw.contains(['\n', '\r']), bad)?;
    let q = parse(raw.as_bytes())?;
    let b = &q["body"];
    let id = s(&q["id"]);
    guard(
        q["v"] == 2
            && q.as_object().is_some_and(|v| v.len() == 4)
            && b.is_object()
            && b.get("fixture_only").is_none()
            && id.starts_with("req_")
            && is_uuid(&id[4..]),
        bad,
    )?;
    let op = s(&q["op"]);
    if matches!(op, "read" | "resume" | "cancel" | "launch" | "query") {
        guard(is_uuid(s(&b["run_id"])), bad)?;
    }
    if matches!(op, "preflight" | "launch" | "capabilities") {
        guard(!remote(&q), "OWNER:远端提交和控制只开放独立后端 v1 接口")?;
        guard(
            matches!(s(&b["target"]["engine"]), "local.cpu" | "local.gpu"),
            bad,
        )?;
    }
    guard(
        matches!(
            op,
            "import"
                | "prepare"
                | "preflight"
                | "capabilities"
                | "launch"
                | "history"
                | "cancel"
                | "query"
                | "resume"
                | "read"
        ),
        bad,
    )?;
    Ok(q)
}
struct Channel {
    tx: mpsc::SyncSender<Value>,
    rx: mpsc::Receiver<String>,
}
impl Port for Channel {
    fn send(&mut self, raw: String) -> R<()> {
        self.tx
            .try_send(validate(&raw)?)
            .map_err(|_| "工作台正忙，请稍后重试".into())
    }
    fn poll(&mut self) -> Option<String> {
        self.rx.try_recv().ok()
    }
}
struct Hub {
    root: PathBuf,
    bus: Sender<String>,
    events: Sender<Value>,
    frozen: HashMap<String, Value>,
    pending: HashMap<String, Value>,
    seq: HashMap<String, u64>,
    run_seq: HashMap<String, u64>,
    journal: HashMap<String, Journal>,
    activity: Journal,
    ticket: Option<Value>,
    local_live: HashSet<String>,
}
pub fn open(root: PathBuf) -> R<Box<dyn Port>> {
    for folder in ["runs", "work", "drafts", "incoming"] {
        fs::create_dir_all(inside(&root, folder)?).map_err(io)?;
    }
    let (tx, inq) = mpsc::sync_channel::<Value>(32);
    let (bus, rx) = mpsc::channel();
    let (events, localq) = mpsc::channel();
    let mut h = Hub {
        root,
        events,
        bus,
        frozen: HashMap::new(),
        pending: HashMap::new(),
        seq: HashMap::new(),
        run_seq: HashMap::new(),
        journal: HashMap::new(),
        activity: Journal::default(),
        ticket: None,
        local_live: HashSet::new(),
    };
    thread::Builder::new()
        .name("studio-router".into())
        .spawn(move || loop {
            while let Ok(e) = localq.try_recv() {
                h.event(e)
            }
            match inq.recv_timeout(Duration::from_millis(18)) {
                Ok(q) => {
                    let id = s(&q["id"]).to_owned();
                    h.pending.insert(id.clone(), q.clone());
                    if let Err(msg) = h.dispatch(q) {
                        h.event(failure(&id, &msg))
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                _ => {}
            }
        })
        .map_err(io)?;
    Ok(Box::new(Channel { tx, rx }))
}
fn failure(id: &str, msg: &str) -> Value {
    let (code, reason) = msg
        .split_once(':')
        .filter(|(c, _)| c.chars().all(|x| x.is_ascii_uppercase() || x == '_'))
        .unwrap_or(("INCOMPLETE", msg));
    json!({"id":id,"type":"error","body":{"code":code,"message":reason,"retryable":true,"hint":"核对当前任务与输入后重试"}})
}
fn run_dir(root: &Path, rid: &str) -> R<PathBuf> {
    guard(is_uuid(rid), "OWNER:无效任务号")?;
    inside(root, &format!("runs/{rid}"))
}
fn owner(root: &Path, rid: &str) -> R<Value> {
    let q = read(&inside(&run_dir(root, rid)?, "owner.json")?)
        .map_err(|_| "OWNER:本机没有该任务的登记，已拒绝操作")?;
    guard(
        q["body"]["run_id"] == rid && q["op"] == "launch",
        "OWNER:运行记录与目录不符",
    )?;
    Ok(q)
}
fn remote(q: &Value) -> bool {
    s(&q["body"]["target"]["engine"]).starts_with("remote.")
}
fn check_input(root: &Path, b: &Value) -> R<()> {
    let path = inside(root, s(&b["bundle"]))?;
    let data = bytes(&inside(&path, "input.json")?, 1 << 20)?;
    let v = parse(&data)?;
    let scene = bytes(
        &inside(path.parent().ok_or("无工程目录")?, "project.json")?,
        8 << 20,
    )?;
    let source = parse(&scene)?;
    guard(
        digest(&data) == b["input_sha256"]
            && match v.get("optical_scene") {
                Some(value) => {
                    source.get("optics").is_some()
                        && value.as_str().is_some_and(|s| s.as_bytes() == scene)
                }
                None => source.get("optics").is_none(),
            }
            && digest(&scene) == v["scene_sha256"]
            && digest(&bytes(&inside(&path, "eps.bin")?, 128 << 20)?) == v["eps"]["sha256"],
        "HASH:工程或材料包已改变，请重新检查网格",
    )
}
fn remote_snapshot(root: &Path, rid: &str, path: &str) -> R<()> {
    let owner = owner(root, rid)?;
    guard(
        remote(&owner) && path == format!("remote/{rid}/verified/result.json"),
        "OWNER:回传路径与任务不符",
    )?;
    let manifest = inside(root, path)?;
    let dir = manifest.parent().ok_or("缺少结果目录")?;
    let m = read(&manifest)?;
    let b = &owner["body"];
    guard(
        m["engine"] == b["target"]["engine"]
            && m["precision"] == b["target"]["precision"]
            && m["input_sha256"] == b["input_sha256"],
        "HASH:目标设备或输入不符",
    )?;
    // Read only a complete B08 cache. Never reconstruct missing files in place,
    // open its manager, attach to old jobs or send legacy SSH requests.
    tube_remote::read_history(root, rid)?;
    for name in ["input.json", "eps.bin"] {
        let raw = bytes(&inside(dir, &format!("bundle/{name}"))?, 128 << 20)?;
        guard(
            digest(&raw)
                == m[if name == "input.json" {
                    "input_sha256"
                } else {
                    "eps_sha256"
                }],
            "HASH:上传的数值包和回传摘要不同",
        )?;
    }
    tube_studio::verify_result(&manifest, rid)
}
fn receipt(root: &Path, rid: &str) -> Value {
    inside(root, &format!("remote/{rid}/state.json"))
        .and_then(|p| read(&p))
        .unwrap_or_default()
}
fn state(root: &Path, rid: &str, q: &Value) -> String {
    if remote(q) {
        let v = receipt(root, rid);
        return match s(&v["state"]) {
            "failed" | "cancelled" | "verified" => s(&v["state"]).into(),
            "" => "failed".into(),
            "transferring" | "incomplete" if v["before_submit"] == true => "incomplete".into(),
            "queued" | "submitted" | "running" | "cancel_requested" => s(&v["state"]).into(),
            _ => "unknown".into(),
        };
    }
    let Ok(d) = run_dir(root, rid) else {
        return "incomplete".into();
    };
    if d.join("verification.json").is_file() && d.join("result.json").is_file() {
        return "verified".into();
    }
    if let Ok(data) = bytes(&d.join("events.jsonl"), 16 << 20) {
        for row in data.split(|&x| x == 10).rev() {
            if let Ok(v) = parse(row) {
                if matches!(
                    s(&v["body"]["state"]),
                    "cancelled" | "forced_stop" | "failed"
                ) {
                    return s(&v["body"]["state"]).into();
                }
            }
        }
    }
    "incomplete".into()
}
fn history(root: &Path, live: &HashSet<String>) -> R<Value> {
    let mut items = vec![];
    for entry in fs::read_dir(root.join("runs")).map_err(io)?.flatten() {
        let rid = entry.file_name().to_string_lossy().into_owned();
        if !is_uuid(&rid) {
            continue;
        }
        let q = owner(root, &rid).unwrap_or_default();
        let engine = s(&q["body"]["target"]["engine"]);
        let title = match engine {
            "remote.cpu" => "B08 远程 CPU",
            "remote.gpu" => "B08 远程 GPU",
            "local.cpu" => "本机 CPU",
            "local.gpu" => "本机 GPU",
            _ => "登记不完整",
        };
        let status = if live.contains(&rid) {
            "running".into()
        } else {
            state(root, &rid, &q)
        };
        let suffix = match status.as_str() {
            "verified" => "已核验",
            "incomplete" => "缺件",
            "cancelled" => "已停止",
            "failed" => "失败",
            "forced_stop" => "强停",
            _ => "追踪",
        };
        items.push(json!({"run_id":rid,"engine":engine,"target":q["body"]["target"],"name":format!("{title} {suffix}"),"state":status,"created":q["created"]}));
    }
    items.sort_by_key(|x| std::cmp::Reverse(x["created"].as_u64().unwrap_or_default()));
    Ok(json!({"items":items}))
}

impl Hub {
    fn dispatch(&mut self, mut q: Value) -> R<()> {
        let op = s(&q["op"]).to_string();
        let id = s(&q["id"]).to_string();
        let rid = s(&q["body"]["run_id"]).to_string();
        let b = &mut q["body"];
        match op.as_str() {
            "history" => {
                let body = history(&self.root, &self.local_live)?;
                self.event(json!({"id":id,"type":"history","body":body}));
                return Ok(());
            }
            "preflight" => {
                self.ticket = None;
                let f = self
                    .frozen
                    .get(s(&b["project"]))
                    .ok_or("STALE:请重新检查求解网格")?;
                *b = json!({"target":b["target"],"input_sha256":f["input_sha256"],"bundle":f["bundle"]});
                check_input(&self.root, b)?;
                self.pending.insert(id.clone(), q.clone());
            }
            "launch" => {
                let d = run_dir(&self.root, &rid)?;
                guard(
                    !d.exists() && !self.root.join("remote").join(&rid).exists(),
                    "DUPLICATE:任务已登记，禁止重发",
                )?;
                let t = self.ticket.take().ok_or("STALE:预检已使用，请重新预检")?;
                guard(
                    ["target", "ticket", "bundle", "input_sha256"]
                        .iter()
                        .all(|&k| b[k] == t[k]),
                    "STALE:启动目标与预检不一致",
                )?;
                check_input(&self.root, b)?;
                fs::create_dir(&d).map_err(io)?;
                let mut own = q.clone();
                own["created"] = json!(now());
                own["body"]["ticket"] = Value::Null;
                save_once(&d.join("owner.json"), own.to_string().as_bytes())?;
                self.local_live.insert(rid.clone());
            }
            "cancel" | "resume" | "read" | "query" => {
                let own = owner(&self.root, &rid)?;
                if remote(&own) {
                    guard(op == "read", "OWNER:B08 仅可本地回读，不能由新版远程控制")?;
                    let path = format!("remote/{rid}/verified/result.json");
                    remote_snapshot(&self.root, &rid, &path)?;
                    self.event(json!({"id":id,"type":"verified","body":{"manifest":path}}));
                    return Ok(());
                }
                let d = run_dir(&self.root, &rid)?;
                let running = self.local_live.contains(&rid);
                let (kind, body) = if op == "cancel" {
                    guard(
                        running && !d.join("exit.json").exists(),
                        "OWNER:没有可停止的本机进程",
                    )?;
                    save_once(&inside(&d, "cancel.request")?, rid.as_bytes())?;
                    ("state", json!({"state":"cancel_requested"}))
                } else if running {
                    ("state", json!({"state":"running"}))
                } else if matches!(
                    state(&self.root, &rid, &own).as_str(),
                    "cancelled" | "forced_stop" | "failed"
                ) && op != "read"
                {
                    ("state", json!({"state":state(&self.root,&rid,&own)}))
                } else {
                    local::verify(&d, &rid)?;
                    (
                        "verified",
                        json!({"manifest":format!("runs/{rid}/result.json")}),
                    )
                };
                self.event(json!({"id":id,"type":kind,"body":body}));
                return Ok(());
            }
            _ => {}
        }
        let sink = self.events.clone();
        let root = self.root.clone();
        thread::Builder::new()
            .name(format!("local-{op}"))
            .spawn(move || {
                let result = local::execute(&root, &q, &mut |v| {
                    let _ = sink.send(v);
                });
                if let Err(e) = result {
                    let _ = sink.send(failure(&id, &e));
                }
            })
            .map_err(io)?;
        Ok(())
    }
    fn event(&mut self, mut e: Value) {
        let id = s(&e["id"]).to_string();
        let Some(q) = self.pending.get(&id).cloned() else {
            return;
        };
        let op = s(&q["op"]);
        let rid = s(&q["body"]["run_id"]);
        if e["type"] == "prepared" {
            self.frozen
                .insert(s(&q["body"]["project"]).into(), e["body"].clone());
        }
        if e["type"] == "checked" {
            e["body"]["bundle"] = q["body"]["bundle"].clone();
            self.ticket = Some(e["body"].clone());
        }
        let phase = s(&e["body"]["state"]).to_owned();
        let terminal = !matches!(s(&e["type"]), "progress" | "state")
            || matches!(
                phase.as_str(),
                "cancelled" | "forced_stop" | "failed" | "incomplete" | "unknown" | "disconnected"
            )
            || op == "query"
            || op == "cancel"
                && phase == "cancel_requested"
                && !remote(&owner(&self.root, rid).unwrap_or_default());
        if terminal && op == "launch" {
            self.local_live.remove(rid);
        }
        if e["type"] == "error" && !rid.is_empty() {
            let v = receipt(&self.root, rid);
            e["body"]["terminal"] = json!(
                !self.local_live.contains(rid)
                    && (v.is_null()
                        || v["before_submit"] == true
                        || matches!(s(&v["state"]), "failed" | "verified" | "cancelled"))
            );
        }
        let seq = self.seq.entry(id.clone()).or_default();
        *seq += 1;
        e["seq"] = json!(*seq);
        e["v"] = json!(2);
        e["run_id"] = q["body"]["run_id"].clone();
        if terminal {
            self.pending.remove(&id);
            self.seq.remove(&id);
        }
        if !rid.is_empty() && op != "read" && e["body"]["code"] != "OWNER" {
            let recorded = run_dir(&self.root, rid).and_then(|d| {
                guard(d.join("owner.json").is_file(), "OWNER:本机没有该任务登记")?;
                let log = d.join("events.jsonl");
                let mut record = e.clone();
                record["request_seq"] = record["seq"].clone();
                let next = self.run_seq.entry(rid.into()).or_insert_with(|| {
                    fs::read(&log)
                        .unwrap_or_default()
                        .iter()
                        .filter(|&&ch| ch == 10)
                        .count() as u64
                });
                record["seq"] = json!(*next + 1);
                record["at_ms"] = json!(now());
                self.journal
                    .entry(rid.into())
                    .or_default()
                    .append(&log, &record)?;
                *next += 1;
                Ok(())
            });
            if let Err(err) = recorded {
                e["body"]["log_error"] = json!(err);
            }
        }
        if terminal && op != "read" {
            self.journal.remove(rid);
        }
        let mut audit = e.clone();
        if audit["body"].get("ticket").is_some() {
            audit["body"]["ticket"] = Value::Null;
        }
        audit["op"] = json!(op);
        audit["at_ms"] = json!(now());
        if !matches!(op, "history" | "read") {
            if let Err(err) = self
                .activity
                .append(&self.root.join("activity.jsonl"), &audit)
            {
                e["body"]["log_error"] = json!(err);
            }
        }
        let _ = self.bus.send(e.to_string());
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "1b241369-bba4-4aa2-9501-76caab8ebe23";
    #[cfg(windows)]
    #[test]
    fn transient_sharing_lock_keeps_every_event() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("events.jsonl");
        let lock = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .share_mode(0)
            .open(&p)
            .unwrap();
        let holder = thread::spawn(move || {
            thread::sleep(Duration::from_millis(110));
            drop(lock);
        });
        let mut journal = Journal::default();
        for i in 1..=50 {
            journal.append(&p, &json!({"seq":i})).unwrap();
        }
        holder.join().unwrap();
        let text = fs::read_to_string(&p).unwrap();
        assert_eq!(text.lines().count(), 50);
        for (i, line) in text.lines().enumerate() {
            assert_eq!(parse(line.as_bytes()).unwrap()["seq"], i + 1);
        }
    }
    #[test]
    fn refuses_invalid_envelopes() {
        let mut q = json!({"v":2,"id":format!("req_{ID}"),"op":"cancel","body":{"run_id":ID}});
        assert!(validate(&q.to_string()).is_ok());
        assert!(validate(&q.to_string().replace("\"v\":2", "\"v\":2,\"v\":2")).is_err());
        q["body"]["run_id"] = json!("../outside");
        assert!(validate(&q.to_string()).is_err());
        q["body"]["run_id"] = json!(ID);
        q["body"]["fixture_only"] = json!(true);
        assert!(validate(&q.to_string()).is_err())
    }
    #[test]
    fn legacy_remote_interface_is_read_only() {
        for op in ["launch", "capabilities", "preflight"] {
            let mut q = json!({"v":2,"id":format!("req_{ID}"),"op":op,
                "body":{"target":{"engine":"remote.gpu"},"run_id":ID}});
            assert!(validate(&q.to_string()).is_err());
            q["body"]["target"]["engine"] = json!("local.gpu");
            assert!(validate(&q.to_string()).is_ok());
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let mut hub = open(root.to_owned()).unwrap();
        assert!(!root.join("remote").exists());
        let d = run_dir(root, ID).unwrap();
        fs::create_dir(&d).unwrap();
        let owner = json!({"op":"launch","body":{"run_id":ID,"target":{"engine":"remote.cpu"}}});
        fs::write(d.join("owner.json"), owner.to_string()).unwrap();
        for op in ["query", "cancel", "resume", "read"] {
            let q = json!({"v":2,"id":format!("req_{ID}"),"op":op,"body":{"run_id":ID}});
            hub.send(q.to_string()).unwrap();
            let mut result = None;
            for _ in 0..100 {
                if let Some(event) = hub.poll() {
                    result = Some(parse(event.as_bytes()).unwrap());
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            let result = result.unwrap();
            assert_eq!(result["type"], "error");
            if op != "read" {
                assert_eq!(result["body"]["code"], "OWNER");
            }
        }
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1);
        assert!(!root.join("remote").exists());
    }
    #[test]
    fn b08_four_engines_offline_when_requested() {
        let Some(base) = std::env::var_os("TUBE_B08_REPLAY") else {
            return;
        };
        let base = PathBuf::from(base).canonicalize().unwrap();
        let records = history(&base, &HashSet::new()).unwrap();
        let mut engines = HashSet::new();
        for item in records["items"].as_array().unwrap() {
            let id = s(&item["run_id"]);
            let engine = s(&item["engine"]);
            assert_eq!(item["state"], "verified");
            if engine.starts_with("remote.") {
                let manifest = format!("remote/{id}/verified/result.json");
                remote_snapshot(&base, id, &manifest).unwrap();
            } else {
                local::verify(&run_dir(&base, id).unwrap(), id).unwrap();
            }
            engines.insert(engine);
            eprintln!("B08 verified offline {engine} {id}");
        }
        assert_eq!(
            engines,
            HashSet::from(["local.cpu", "local.gpu", "remote.cpu", "remote.gpu"])
        );
    }
    #[test]
    fn owner_must_match() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        assert!(owner(root, ID).is_err());
        let p = run_dir(root, ID).unwrap();
        fs::create_dir_all(&p).unwrap();
        fs::write(
            p.join("owner.json"),
            br#"{"op":"launch","body":{"run_id":"other"}}"#,
        )
        .unwrap();
        assert!(owner(root, ID).is_err());
        assert!(!p.join("cancel.request").exists());
    }
}
