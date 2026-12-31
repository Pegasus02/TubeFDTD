//! Independent backend v1. A worker thread owns just one SSH request.
//! Closing the window drops a receiver. No destructor sends remote commands.
use super::*;
use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

#[cfg(feature = "backend-audit")]
mod audit;
pub(super) mod capabilities;
mod controls;
mod large;
#[cfg(test)]
mod tests;

pub type BackendCall = fn(&Path, &str, &str, Value) -> Result<Value>;

struct Flight {
    op: String,
    args: Value,
    rx: Receiver<Result<Value>>,
    foreground: bool,
}
#[derive(Default)]
struct Stream {
    kind: String,
    seq: u64,
    items: VecDeque<String>,
    more: bool,
}
impl Stream {
    fn append(&mut self, kind: &str, after: u64, response: &Value) -> Result<()> {
        let page = objects(&response["events"])?;
        check(
            after == 0 || (self.kind == kind && self.seq == after),
            "游标已变更，请从头重读",
        )?;
        // Validate the entire page before clearing the old stream or advancing.
        for (i, row) in page.iter().enumerate() {
            let expected = after.checked_add(i as u64 + 1).ok_or("日志序号溢出")?;
            check(
                row["seq"].as_u64() == Some(expected),
                "事件或日志缺号。未跳过缺口，请从头重读并核对后端账本。",
            )?;
        }
        if after == 0 {
            *self = Self {
                kind: kind.into(),
                ..Default::default()
            };
        }
        for row in page {
            self.items.push_back(row.to_string());
            if self.items.len() > 250 {
                self.items.pop_front();
            }
            self.seq += 1;
        }
        self.more = response["more"] == true;
        Ok(())
    }
}
#[derive(Default)]
pub(super) struct Backend {
    pub(super) call: Option<BackendCall>,
    large: large::Panel,
    profile: String,
    identity: Value,
    caps: Value,
    tasks: Vec<Value>,
    lookup: String,
    list_limited: bool,
    damaged: Vec<Value>,
    pending: Vec<Value>,
    review: Option<(String, Vec<Value>)>,
    selected: Value,
    attached: Option<String>,
    stream: Stream,
    flight: Option<Flight>,
    confirm: Option<(String, Value)>,
    status: String,
    err: String,
    online: bool,
    target: Option<capabilities::Target>,
    follow: bool,
    next: Option<Instant>,
    #[cfg(feature = "backend-audit")]
    audit: Option<audit::Audit>,
}
fn cancel_args(task: &Value) -> Result<Value> {
    let mut args = json!({});
    for field in ["task_id", "job_id", "submit_time", "start_time", "revision"] {
        args[field] = task[field].clone();
    }
    check(
        args["job_id"].as_str().is_some_and(|s| !s.is_empty())
            && args["submit_time"].as_str().is_some_and(|s| !s.is_empty())
            && args["start_time"].is_string()
            && args["revision"].is_u64()
            && args["task_id"].is_string()
            && task["evidence"] == "confirmed"
            && task["live"] == true
            && matches!(task["slurm"].as_str(), Some("PENDING" | "RUNNING"))
            && task.get("terminal").is_none_or(Value::is_boolean)
            && !finished(task)
            && task["control"] == "none",
        "当前记录不具备控制条件。请刷新任务核实作业与启动信息。",
    )?;
    Ok(args)
}
fn pair_args(identity: &Value) -> Value {
    json!({"backend_id":identity["backend_id"],"owner":identity["owner"],
        "host":identity["host"],"port":identity["port"],"fingerprint":identity["fingerprint"]})
}
fn describe(v: &Value) -> String {
    match v {
        Value::Null => "—".into(),
        Value::String(s) => s.clone(),
        _ => v.to_string(),
    }
}
fn state(v: &Value) -> String {
    let value = describe(v);
    match value.as_str() {
        "IDLE" => "尚未提交",
        "SUBMITTING" => "正在提交，待核实",
        "SUBMIT_FAILED" => "提交失败",
        "PENDING" => "排队中",
        "RUNNING" => "运行中",
        "COMPLETING" => "收尾中",
        "COMPLETED" => "已完成",
        "CANCELLED" => "已取消",
        "OUT_OF_MEMORY" => "内存不足",
        "NODE_FAIL" => "节点故障",
        "BOOT_FAIL" => "节点启动失败",
        "DEADLINE" => "已过截止时间",
        "REVOKED" => "已撤销",
        "PREEMPTED" => "已被抢占",
        "TIMEOUT" => "已超时",
        "FAILED" => "失败",
        "UNKNOWN" => "待核实",
        "NOT_SUBMITTED" => "未提交",
        "SUBMITTED" => "已提交",
        "unavailable" => "无结果",
        "verified" => "已核验",
        "failed" => "未通过",
        "pending" => "待核验",
        "cancel_requested" | "CANCEL_REQUESTED" => "已请求取消，等待终态",
        "cancel_pending" | "CANCEL_PENDING" => "取消回执待核实",
        "none" => "无",
        _ => &value,
    }
    .into()
}

impl Backend {
    pub(super) fn prefer_fp64(&mut self) {
        if self.target == Some(capabilities::Target::Cpu32)
            && capabilities::Modes::read(&self.caps).cpu64
        {
            self.target = Some(capabilities::Target::Cpu64);
        }
    }
    pub(super) fn confirming(&self) -> bool {
        self.confirm.is_some() || self.large.confirming()
    }
    fn scripted(&self) -> bool {
        #[cfg(feature = "backend-audit")]
        {
            self.audit.is_some()
        }
        #[cfg(not(feature = "backend-audit"))]
        {
            false
        }
    }
    pub(super) fn trace(&self) -> Value {
        json!({"profile":self.profile,"paired":self.identity["status"],"online":self.online,
            "busy":self.flight.as_ref().map(|q|&q.op),"task_id":self.selected["task_id"],
            "job_id":self.selected["job_id"],"step":self.selected["step"],"attached":self.attached,
            "tasks":self.tasks.len(),"error":self.err,"status":self.status})
    }
    pub(super) fn enter(&mut self, root: &Path) {
        if self.profile.is_empty() {
            self.profile = "cluster-test".into();
        }
        if !self.scripted() && self.identity.is_null() && self.flight.is_none() {
            self.send(root, "local", json!({}));
        }
    }
    fn disconnect(&mut self) {
        // Drop only the receiver. An outstanding remote job remains independent.
        self.flight = None;
        self.online = false;
        self.attached = None;
        self.next = None;
        self.follow = false;
        self.confirm = None;
        self.caps = Value::Null;
        self.tasks.clear();
        self.lookup.clear();
        self.list_limited = false;
        self.damaged.clear();
        self.pending.clear();
        self.review = None;
        self.select(Value::Null);
    }
    fn select(&mut self, task: Value) {
        if task["task_id"] != self.selected["task_id"]
            || task["backend_id"] != self.selected["backend_id"]
        {
            if let Some(flight) = &mut self.flight {
                flight.foreground = false;
            }
            self.stream = Stream::default();
            self.follow = false;
        }
        if finished(&task) {
            self.follow = false;
        }
        self.selected = task;
    }
    fn is_pending(&self, args: &Value) -> bool {
        self.pending
            .iter()
            .any(|p| p["request_id"] == args["request_id"])
    }
    fn schedule_refresh(&mut self) {
        self.next = Some(Instant::now() + Duration::from_secs(5));
    }
    fn send(&mut self, root: &Path, op: &str, args: Value) {
        if let Err(e) = self.start(root, op, args) {
            self.err = e;
        }
    }
    fn start(&mut self, root: &Path, op: &str, mut args: Value) -> Result<()> {
        let call = self.call.ok_or("本程序未连接远端模块")?;
        check(self.flight.is_none(), "已有请求正在处理")?;
        match op {
            "pair" => {
                let trusted = pair_args(&self.identity);
                check(
                    trusted["backend_id"].is_string()
                        && trusted["fingerprint"].is_string()
                        && (args == json!({}) || args == trusted),
                    "请先读取并核对主机和后端身份",
                )?;
                args = trusted;
            }
            "cancel" => {
                check(
                    self.online
                        && self.attached.is_some()
                        && self.attached.as_deref() == args["task_id"].as_str()
                        && args == cancel_args(&self.selected)?,
                    "请重新接入并核对当前任务修订、作业号和启动信息",
                )?;
            }
            "fetch" => {
                let id = text(&args["task_id"])?;
                let task = std::iter::once(&self.selected)
                    .chain(&self.tasks)
                    .find(|t| t["task_id"] == id);
                check(
                    task.is_some_and(can_fetch),
                    "请先查询任务，确认已完成且结果已核验。",
                )?;
            }
            "local" | "hello" | "forget" | "revoke" | "list" | "capabilities" | "status"
            | "audit" | "clients" | "attach" | "detach" | "submit" | "clone" | "pending"
            | "events" | "logs" => {}
            _ => return Err("未知后端操作".into()),
        }
        let (tx, rx) = mpsc::channel();
        let profile = self.profile.clone();
        let path = root.to_owned();
        let action = op.to_owned();
        let payload = args.clone();
        std::thread::Builder::new()
            .name(format!("backend-{op}"))
            .spawn(move || {
                let _ = tx.send(call(&path, &profile, &action, payload));
            })
            .map_err(io)?;
        self.flight = Some(Flight {
            op: op.into(),
            args,
            rx,
            foreground: true,
        });
        self.err.clear();
        Ok(())
    }
    fn receive(&mut self, visible: bool) -> Option<(Flight, Result<Value>)> {
        if !visible {
            self.confirm = None;
        }
        let f = self.flight.as_mut()?;
        // Once hidden, this request cannot take focus even if the user returns.
        f.foreground &= visible;
        let answer = match f.rx.try_recv() {
            Ok(v) => v,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                Err("请求中断，提交或控制状态待核实。请查询原请求。".into())
            }
        };
        Some((self.flight.take()?, answer))
    }
    fn verify_task<'a>(&self, task: &'a Value) -> Result<&'a str> {
        let id = text(&task["task_id"])?;
        let backend = text(&task["backend_id"])?;
        check(
            !id.is_empty()
                && !backend.is_empty()
                && (self.identity["backend_id"].is_null()
                    || self.identity["backend_id"] == backend),
            "后端身份已变，请重新核验",
        )?;
        let revision = task["revision"]
            .as_u64()
            .ok_or("任务修订缺失，请刷新任务")?;
        if task["task_id"] == self.selected["task_id"]
            && task["backend_id"] == self.selected["backend_id"]
        {
            check(
                revision >= self.selected["revision"].as_u64().unwrap_or(0),
                "任务修订已经过期，请刷新任务",
            )?;
        }
        Ok(id)
    }
    fn update(&mut self, op: &str, args: &Value, r: &Value, foreground: bool) -> Result<()> {
        self.status = match op {
            "local" | "pair" | "hello" => {
                self.disconnect();
                self.identity = r.clone();
                self.online = op == "pair" && r["status"] == "active";
                if self.online {
                    "已核验配对身份"
                } else if op == "hello" {
                    "主机指纹已通过 SSH 验证。请再次核对账户、实例和协议。"
                } else if r["status"] == "pending" {
                    "等待服务器端批准，批准后重新连接。"
                } else {
                    "已读取本机配置"
                }
            }
            "forget" | "revoke" => {
                self.disconnect();
                self.identity = Value::Null;
                if op == "forget" {
                    "已移除本机配对，服务端授权仍保留"
                } else {
                    "服务器已撤销此客户端的访问权。可读取本机记录并移除配对。"
                }
            }
            "capabilities" => {
                self.caps = r["capabilities"].clone();
                self.online = true;
                "已更新队列与资源"
            }
            "list" => {
                let tasks = objects(&r["tasks"])?;
                let mut ids = HashSet::new();
                for task in tasks {
                    check(
                        ids.insert(self.verify_task(task)?),
                        "任务编号重复，请核实后端账本",
                    )?;
                }
                self.tasks = tasks.to_vec();
                self.list_limited = false;
                self.damaged = r["damaged"].as_array().cloned().unwrap_or_default();
                self.online = true;
                let active = &self.selected["task_id"];
                if let Some(task) = self.tasks.iter().find(|t| &t["task_id"] == active) {
                    self.select(task.clone());
                } else {
                    self.attached = None;
                    self.select(Value::Null);
                }
                "已按远端账户读取任务"
            }
            "pending" => {
                self.pending = objects(&r["requests"])?.to_vec();
                "已核对未收回执的本机请求"
            }
            "audit" | "clients" => {
                self.review = Some((op.into(), objects(&r[op])?.to_vec()));
                "已读取后端访问记录"
            }
            "events" | "logs" => {
                check(
                    args["task_id"] == self.selected["task_id"],
                    "返回的事件与选中任务不符",
                )?;
                self.stream
                    .append(op, args["after"].as_u64().unwrap_or(0), r)?;
                "已核对事件或日志序号"
            }
            "submit" | "clone" | "status" | "attach" | "detach" | "cancel" | "fetch" => {
                let task = &r["task"];
                let id = self.verify_task(task)?;
                if op == "fetch" {
                    check(can_fetch(task), "收取回执未确认任务已完成且结果已核验。")?;
                }
                if matches!(op, "submit" | "clone") {
                    check(
                        task["request_id"] == args["request_id"],
                        "返回的请求号不符，请核实原请求",
                    )?;
                    self.pending
                        .retain(|item| item["request_id"] != args["request_id"]);
                } else {
                    check(args["task_id"] == id, "返回的任务编号不符")?;
                }
                self.online = true;
                if let Some(prev) = self.tasks.iter_mut().find(|t| t["task_id"] == id) {
                    *prev = task.clone();
                } else {
                    self.tasks.insert(0, task.clone());
                }
                let current = self.selected["task_id"] == id;
                if foreground || current {
                    self.select(task.clone());
                }
                match op {
                    "attach" | "detach" | "cancel" if !foreground && !current => {
                        "已更新原任务记录，请核对当前选择"
                    }
                    "attach" => {
                        self.attached = Some(id.into());
                        self.follow = !finished(task);
                        "已接入当前作业"
                    }
                    "detach" => {
                        self.attached = None;
                        self.follow = false;
                        "已断开，任务仍由后端管理"
                    }
                    "submit" | "clone" => "后端已接收不可变输入。请核对调度状态。",
                    "cancel" if finished(task) => "任务已结束，请查看调度结果。",
                    "cancel" => {
                        self.follow = true;
                        "已提交取消请求，请以调度器最终状态为准"
                    }
                    "fetch" => "已收取并核对结果",
                    _ => "已读取远端任务状态",
                }
            }
            _ => return Err("未知回执".into()),
        }
        .into();
        self.schedule_refresh();
        Ok(())
    }
}
fn finished(task: &Value) -> bool {
    // scontrol may report COMPLETED before sacct confirms the exit. Only
    // older records without a terminal flag rely on the scheduler label.
    match task.get("terminal") {
        Some(flag) => flag.as_bool() == Some(true),
        None => terminal_state(task),
    }
}
fn terminal_state(task: &Value) -> bool {
    matches!(
        task["slurm"].as_str(),
        Some(
            "CANCELLED"
                | "COMPLETED"
                | "FAILED"
                | "TIMEOUT"
                | "OUT_OF_MEMORY"
                | "NODE_FAIL"
                | "BOOT_FAIL"
                | "DEADLINE"
                | "REVOKED"
                | "NOT_SUBMITTED"
                | "PREEMPTED"
        )
    )
}
fn can_fetch(task: &Value) -> bool {
    finished(task) && task["slurm"] == "COMPLETED" && task["integrity"] == "verified"
}
impl Studio {
    pub(super) fn poll_backend(&mut self) {
        self.backend.large.poll(self.page == Page::Backend);
        let visible = self.page == Page::Backend && !self.backend.large.selected;
        if let Some((flight, answer)) = self.backend.receive(visible) {
            let Flight {
                op,
                args,
                foreground,
                ..
            } = flight;
            let result = answer.and_then(|r| {
                self.backend.update(&op, &args, &r, foreground)?;
                if op == "fetch" {
                    let receipt = make_receipt(&self.link.root, &r)?;
                    // A late reply may populate history, but must not steal focus.
                    if foreground {
                        self.open_fetched(&receipt)?;
                    }
                    self.refresh_history();
                }
                Ok(r)
            });
            let limited = op == "list"
                && self.backend.online
                && result.as_ref().is_err_and(|e| e.starts_with("LIST_LIMIT:"));
            if let Err(reason) = &result {
                // BAD_GRID, BUDGET or HASH alone cannot tell us whether a
                // request reached the backend. Never clear a pending retry.
                let local = reason.strip_prefix("LOCAL_INPUT/").filter(|_| {
                    op == "submit"
                        && args["request_id"].is_string()
                        && !self.backend.is_pending(&args)
                });
                self.backend.err = local.unwrap_or(reason).into();
                if local.is_some() {
                    // An overdue status poll would erase the error before the first paint.
                    self.backend.schedule_refresh();
                    self.backend.status =
                        "本机输入检查未通过，未发送新请求。请检查工程并重新准备。".into();
                } else if limited {
                    // An oversized list says nothing about an attached task.
                    self.backend.list_limited = true;
                    self.backend.status = "列表未更新，可按任务 UUID 查询。".into();
                } else {
                    self.backend.follow = false;
                    self.backend.online = false;
                    self.backend.attached = None;
                    self.backend.caps = Value::Null;
                    self.backend.status =
                        "未取得可核验的回执。请重新连接并核对，勿重复提交。".into();
                }
                self.log(format!("后端 {op} · {reason}"));
            } else if op != "status" {
                self.log(self.backend.status.clone());
            }
            #[cfg(feature = "backend-audit")]
            if let Some(audit) = &mut self.backend.audit {
                audit.reply(&op, &result);
            }
            if (result.is_ok() || limited) && !self.backend.scripted() {
                let root = &self.link.root;
                match op.as_str() {
                    "pair" if self.backend.online => {
                        self.backend.send(root, "capabilities", json!({}))
                    }
                    "capabilities" => self.backend.send(root, "list", json!({})),
                    "list" => self.backend.send(root, "pending", json!({})),
                    _ => {}
                }
            }
        }
        #[cfg(feature = "backend-audit")]
        if self.backend.scripted() {
            self.poll_audit();
            return;
        }
        let b = &mut self.backend;
        if self.page == Page::Backend
            && !b.large.selected
            && b.flight.is_none()
            && b.confirm.is_none()
            && b.follow
            && !finished(&b.selected)
            && b.next.is_some_and(|t| Instant::now() >= t)
            && b.attached.as_deref() == b.selected["task_id"].as_str()
            && b.attached.is_some()
        {
            b.send(
                &self.link.root,
                "status",
                json!({"task_id":b.selected["task_id"]}),
            );
        }
    }
    pub(super) fn open_fetched(&mut self, receipt: &Value) -> Result<()> {
        self.history.reader = Default::default();
        self.history.id.clear();
        self.history.manifest.clear();
        let path = receipt_path(&self.link.root, receipt)?;
        let id = text(&receipt["task_id"])?;
        self.drawer = false;
        self.page = Page::Results;
        self.history.id = id.into();
        self.history.manifest = path.clone();
        self.history.err.clear();
        if let Err(e) = self.history.reader.open_fetched(&path, receipt) {
            self.history.err = e.clone();
            return Err(e);
        }
        self.error.clear();
        self.log(format!(
            "只读数值快照  ·  作业 {}",
            describe(&receipt["job_id"])
        ));
        Ok(())
    }
}

fn receipt_path(root: &Path, receipt: &Value) -> Result<PathBuf> {
    let backend = text(&receipt["backend_id"])?;
    let id = text(&receipt["task_id"])?;
    let file = text(&receipt["manifest"])?;
    check(
        [backend, id]
            .iter()
            .all(|k| k.len() == 36 && k.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-'))
            && file == format!("backend-v1/{backend}/{id}/verified/result.json"),
        "已收取的结果路径异常",
    )?;
    inside(root, file)
}
fn make_receipt(root: &Path, response: &Value) -> Result<Value> {
    let task = &response["task"];
    let mut receipt = json!({"manifest":response["manifest"]});
    for field in [
        "backend_id",
        "task_id",
        "job_id",
        "engine",
        "precision",
        "input_sha256",
        "eps_sha256",
    ] {
        receipt[field] = task[field].clone();
    }
    let path = receipt_path(root, &receipt)?;
    let bytes = read(&path, 1 << 20)?;
    receipt["manifest_sha256"] = json!(sha(&bytes));
    let expected = &response["files"]["result.json"];
    check(
        expected[0].as_u64() == Some(bytes.len() as u64)
            && expected[1] == receipt["manifest_sha256"],
        "收取结果与核验清单不符，请重新收取",
    )?;
    let id = text(&task["task_id"])?;
    let backend = text(&task["backend_id"])?;
    // Old receipts used just the task ID and were written without a timestamp.
    // Verify them byte-for-byte and leave them in place on repeated fetch.
    let old = inside(root, &format!("backend-receipts/{id}.json"))?;
    if old.try_exists().map_err(io)? && doc(&old)?["backend_id"] == backend {
        immutable(&old, &serde_json::to_vec(&receipt).map_err(io)?)?;
        return Ok(receipt);
    }
    if let Some(accepted) = task["accepted"].as_u64() {
        receipt["accepted"] = json!(accepted);
    }
    let key = format!("backend-receipts/{backend}-{id}.json");
    immutable(
        &inside(root, &key)?,
        &serde_json::to_vec(&receipt).map_err(io)?,
    )?;
    Ok(receipt)
}
pub(super) fn receipts(root: &Path) -> Vec<Value> {
    let dir = match inside(root, "backend-receipts") {
        Ok(p) => p,
        Err(_) => return vec![],
    };
    let mut items = Vec::new();
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        if !e.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        if let Ok(v) = read(&e.path(), 4096).and_then(|data| parse(&data)) {
            if receipt_path(root, &v).is_ok() {
                items.push(v);
            }
        }
    }
    items.sort_by_cached_key(|v| {
        std::cmp::Reverse((
            v["accepted"].as_u64(),
            describe(&v["backend_id"]),
            describe(&v["task_id"]),
        ))
    });
    items
}
