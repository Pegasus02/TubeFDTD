//! Independent backend v1. Each operation uses short-lived system OpenSSH
//! connections. No process exit, local deletion or disconnection sends cancel.
//! All public operations block, so the desktop runs them off its UI thread.
use super::*;
use std::env;
mod catalog;
mod receive;
#[cfg(test)]
mod tests;

const RPC: &str = "TubeFDTD_Workbench_03/bin/tubectl rpc";
const BACKEND: &str = "TubeFDTD_Workbench_03";
const IDENTITY: &str = "IDENTITY:后端实例、用户、版本或主机已变更，停止写入。请独立核验后重新配对";
const PROTOCOL: &str = "PROTOCOL:远程服务未返回有效 v1 响应，请核验并升级后端";
const GAP: &str = "GAP:事件不连续，保留原游标，重新获取记录并核实任务状态";
const INVALID: &str = "UNSUPPORTED:检查后端 v1 操作、UUID、任务参数及相对路径";
const MISSING: &str = "UNPAIRED:请先核验主机与后端身份并配对";
const CONFLICT: &str = "CONFLICT:原请求已绑定其他输入或任务，请核实请求编号";
const ADAPTER: &str = "STALE:后端材料校验与当前工作台不同，请先部署同版后端，再提交或复制任务";

/// UUID v4 for one logical request. Retain until a definitive response arrives.
pub fn new_id() -> Res<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|_| "RUNTIME:系统随机源不可用")?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = format!("{:032x}", u128::from_be_bytes(b));
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}

fn code(c: &str) -> String {
    let problem = match c {
        "REVOKED" => "REVOKED:服务器已撤销此客户端，请联系管理员核验",
        "PENDING" => {
            "PENDING:尚未获准，请在 Slurm 登录节点或 Windows 工作站本机核验并批准客户端编号"
        }
        "CANCEL_NOT_SENT" => {
            "CANCEL_NOT_SENT:取消请求未发出。请先修复命令或写入问题，重新连接并核对作业后可手动重试"
        }
        "QUEUE_REVIEW" => "QUEUE_REVIEW:单槽队列的任务记录待核实，请在工作站检查进程和退出凭据",
        "IDENTITY" => IDENTITY,
        "PROTOCOL" => PROTOCOL,
        "STALE" => "STALE:任务修订、作业或启动信息已变化，请刷新任务",
        "GAP" => GAP,
        "CONFLICT" => CONFLICT,
        "UNSUPPORTED" => INVALID,
        "BUSY" => "BUSY:当前资源或状态不允许此操作，请刷新",
        "LIST_LIMIT" => catalog::LIMIT,
        "NO_QUOTA" | "NO_DEVICE" | "OWNER" | "HASH" | "INCOMPLETE" | "UNKNOWN" | "PERMISSION"
        | "BUDGET" | "RUNTIME" | "CONFIG" | "DUPLICATE" => return reason_text(c),
        _ if ident(c) => return format!("{c}:服务端拒绝操作，请核实任务与后端诊断"),
        _ => PROTOCOL,
    };
    problem.to_owned()
}

fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
}

fn pairing_home() -> Res<PathBuf> {
    let home = env::var_os("TUBEFDTD_PAIRINGS")
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("TubeFDTD/backend-v1"))
        })
        .or_else(|| {
            env::var_os("HOME")
                .map(|p| PathBuf::from(p).join("Library/Application Support/TubeFDTD/backend-v1"))
        })
        .ok_or(config::INVALID)?;
    guard(home.is_absolute(), config::INVALID)?;
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(&home).map_err(io)?;
    let meta = fs::symlink_metadata(&home).map_err(io)?;
    guard(meta.is_dir(), config::INVALID)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        guard(
            meta.permissions().mode() & 0o077 == 0,
            "PERMISSION:配对目录必须仅当前用户可读写（0700）",
        )?;
    }
    Ok(home)
}

fn child(root: &Path, name: &str) -> Res<PathBuf> {
    guard(ident(name), INVALID)?;
    match fs::create_dir(root.join(name)) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(io(e)),
    }
    folder(root, name)
}

fn lock(root: &Path, name: &str) -> Res<File> {
    let p = root.join(name);
    if p.try_exists().map_err(io)? {
        guard(fs::symlink_metadata(&p).map_err(io)?.is_file(), INVALID)?;
    }
    let f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(p)
        .map_err(io)?;
    f.try_lock().map_err(|_| "BUSY:当前客户端有操作尚未完成")?;
    Ok(f)
}

trait Transport {
    fn rpc(&self, request: &Value) -> Res<Value>;
    fn transfer(&self, cwd: &Path, batch: &str, resume: bool) -> Res<()>;
}

impl Transport for ssh::Ssh {
    fn rpc(&self, request: &Value) -> Res<Value> {
        let mut input = request.to_string();
        input.push('\n');
        let reply = self.exec(RPC, input.as_bytes()).map_err(|e| {
            if request["op"] == "list" && e.starts_with("BUDGET:") {
                catalog::LIMIT.to_owned()
            } else {
                e
            }
        })?;
        guard(
            request["op"] != "list" || reply.len() <= MIB as usize,
            catalog::LIMIT,
        )?;
        strict(&reply).map_err(|_| PROTOCOL.to_owned())
    }
    fn transfer(&self, cwd: &Path, batch: &str, resume: bool) -> Res<()> {
        if resume {
            self.resume(cwd, batch)
        } else {
            self.transfer(cwd, batch)
        }
    }
}

fn check_reply(v: &Value) -> Res<()> {
    guard(v["v"] == 1, PROTOCOL)?;
    if v["ok"] == false {
        if v["error"] == "MATERIAL_CONFLICT" {
            let detail: String = v["detail"]
                .as_str()
                .unwrap_or("光学工程含异材重叠")
                .chars()
                .filter(|c| !c.is_control())
                .take(450)
                .collect();
            return Err(format!("MATERIAL_CONFLICT:{detail}"));
        }
        return Err(code(v["error"].as_str().unwrap_or("PROTOCOL")));
    }
    guard(
        v["ok"] == true
            && v["backend_id"].as_str().is_some_and(uuid)
            && v["owner"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= 64),
        PROTOCOL,
    )
}

fn public(binding: &Value, status: &str) -> Value {
    json!({"ok":true,"v":1,"backend_id":binding["backend_id"],"owner":binding["owner"],
           "client_id":binding["client_id"],"host":binding["host"],"port":binding["port"],
           "fingerprint":binding["fingerprint"], "status":status})
}

fn bind_endpoint(ssh: &mut ssh::Ssh, b: &Value) -> Res<()> {
    guard(
        b["host"] == ssh.host
            && b["port"] == ssh.port
            && b["fingerprint"] == ssh.fingerprint
            && b["backend_id"].as_str().is_some_and(uuid)
            && ssh.user.as_ref().is_none_or(|s| b["owner"] == s.as_str()),
        IDENTITY,
    )?;
    // Pin the effective remote account, including for independent SFTP invocations.
    ssh.user = Some(string(&b["owner"])?.to_owned());
    ssh.validate()
}

fn load_binding(path: &Path) -> Res<Option<Value>> {
    if !path.try_exists().map_err(io)? {
        return Ok(None);
    }
    let b = strict(&read(path, 8192)?)?;
    guard(
        b["v"] == 1
            && b["client_id"].as_str().is_some_and(uuid)
            && b["proof"].as_str().is_some_and(digest),
        IDENTITY,
    )?;
    Ok(Some(b))
}

/// Operations take an object of parameters. First call hello, then confirm
/// backend_id, owner, host, port and fingerprint explicitly via pair. Local
/// pairing proof is never returned. Only forget removes the local binding.
pub fn call(root: &Path, profile: &str, op: &str, args: Value) -> Res<Value> {
    guard(
        ident(profile) && root.is_absolute() && args.is_object(),
        INVALID,
    )?;
    let home = pairing_home()?;
    let key = sha(profile.as_bytes());
    let _lock = lock(&home, &format!("{key}.lock"))?;
    let name = format!("{key}.json");
    let path = home.join(&name);
    if op == "forget" {
        guard(exact(&args, &[]), INVALID)?;
        if path.try_exists().map_err(io)? {
            guard(fs::symlink_metadata(&path).map_err(io)?.is_file(), INVALID)?;
            fs::remove_file(&path).map_err(io)?;
        }
        return Ok(json!({"ok":true,"v":1,"status":"unpaired"}));
    }
    let saved = load_binding(&path)?;
    if op == "local" {
        guard(exact(&args, &[]), INVALID)?;
        return Ok(saved
            .as_ref()
            .map(|b| public(b, "saved"))
            .unwrap_or_else(|| json!({"ok":true,"v":1,"status":"unpaired"})));
    }
    let mut ssh = Profile::load(&json!({"profile":profile}))?.ssh();
    if op == "hello" {
        guard(exact(&args, &[]), INVALID)?;
        let mut v = Transport::rpc(&ssh, &json!({"v":1,"op":"hello"}))?;
        check_reply(&v)?;
        v["host"] = json!(ssh.host);
        v["port"] = json!(ssh.port);
        v["fingerprint"] = json!(ssh.fingerprint);
        v["client_id"] = Value::Null;
        bind_endpoint(&mut ssh, &v)?;
        return Ok(public(&v, "inspected"));
    }
    let b = if op == "pair" {
        bind_endpoint(&mut ssh, &args)?;
        if let Some(b) = saved {
            guard(
                b["backend_id"] == args["backend_id"] && b["owner"] == args["owner"],
                IDENTITY,
            )?;
            b
        } else {
            let mut b = public(&args, "saved");
            b["client_id"] = json!(new_id()?);
            b["proof"] = json!(format!("{}{}", token()?, token()?));
            // Persist before the first write. A lost reply must reuse the same client.
            persist(&home, &name, &b)?;
            b
        }
    } else {
        saved.ok_or(MISSING)?
    };
    bind_endpoint(&mut ssh, &b)?;
    Session {
        root,
        link: &ssh,
        b: &b,
    }
    .dispatch(op, args)
}

struct Session<'a> {
    root: &'a Path,
    link: &'a dyn Transport,
    b: &'a Value,
}

impl Session<'_> {
    fn rpc(&self, op: &str, mut body: Value) -> Res<Value> {
        guard(body.is_object(), INVALID)?;
        for k in ["v", "backend_id", "owner", "client_id", "proof"] {
            body[k] = self.b[k].clone()
        }
        body["op"] = json!(op);
        let v = self.link.rpc(&body)?;
        guard(!v.to_string().contains(string(&self.b["proof"])?), PROTOCOL)?;
        check_reply(&v)?;
        guard(
            v["backend_id"] == self.b["backend_id"] && v["owner"] == self.b["owner"],
            IDENTITY,
        )?;
        Ok(v)
    }
    fn base(&self) -> Res<PathBuf> {
        fs::create_dir_all(self.root).map_err(io)?;
        let base = child(self.root, "backend-v1")?;
        child(&base, string(&self.b["backend_id"])?)
    }
    fn task(&self, task: &Value, id: Option<&str>) -> Res<()> {
        guard(
            task["backend_id"] == self.b["backend_id"]
                && task["owner"] == self.b["owner"]
                && task["task_id"].as_str().is_some_and(uuid)
                && task["request_id"].as_str().is_some_and(uuid)
                && id.is_none_or(|id| task["task_id"] == id)
                && task["input_sha256"].as_str().is_some_and(digest)
                && task["eps_sha256"].as_str().is_some_and(digest)
                && task["revision"].is_u64(),
            IDENTITY,
        )
    }
    fn dispatch(&self, op: &str, args: Value) -> Res<Value> {
        match op {
            "pair" => {
                let reply = self.rpc(op, json!({}))?;
                guard(reply["client_id"] == self.b["client_id"], IDENTITY)?;
                let status = string(&reply["status"])?;
                guard(matches!(status, "pending" | "active"), PROTOCOL)?;
                Ok(public(self.b, status))
            }
            "list" => self.catalog(args),
            "capabilities" | "revoke" | "pending" | "audit" | "clients" => {
                guard(exact(&args, &[]), INVALID)?;
                if op == "pending" {
                    return self.pending();
                }
                let v = self.rpc(op, args)?;
                if op == "revoke" {
                    guard(
                        v["client_id"] == self.b["client_id"] && v["status"] == "revoked",
                        IDENTITY,
                    )?;
                }
                Ok(v)
            }
            "submit" | "clone" => self.send(op, args),
            "status" | "attach" | "detach" | "fetch" | "cancel" | "events" | "logs" => {
                let id = string(&args["task_id"])?.to_owned();
                guard(uuid(&id), INVALID)?;
                let mut after = 0;
                match op {
                    "cancel" => guard(
                        exact(
                            &args,
                            &["task_id", "revision", "job_id", "submit_time", "start_time"],
                        ) && args["revision"].is_u64()
                            && args["job_id"].is_string()
                            && args["submit_time"].is_string()
                            && args["start_time"].is_string(),
                        INVALID,
                    )?,
                    "events" | "logs" => {
                        guard(exact(&args, &["task_id", "after"]), INVALID)?;
                        after = args["after"].as_u64().ok_or(INVALID)?;
                    }
                    _ => guard(exact(&args, &["task_id"]), INVALID)?,
                }
                let v = self.rpc(op, args)?;
                if matches!(op, "events" | "logs") {
                    for row in v["events"].as_array().ok_or(PROTOCOL)? {
                        after = after.checked_add(1).ok_or(GAP)?;
                        guard(row["seq"] == after, GAP)?;
                        if op == "events" {
                            self.task(&row["task"], Some(&id))?;
                        } else {
                            guard(
                                row["run_id"] == id && row["id"].as_str().is_some_and(uuid),
                                IDENTITY,
                            )?;
                        }
                    }
                    guard(v["more"].is_boolean(), PROTOCOL)?;
                    return Ok(v);
                }
                self.task(&v["task"], Some(&id))?;
                if op == "fetch" {
                    return self.receive(&id, v);
                }
                Ok(v)
            }
            _ => Err(INVALID.into()),
        }
    }
    fn pending(&self) -> Res<Value> {
        let base = child(&self.base()?, "requests")?;
        let mut requests = vec![];
        for row in fs::read_dir(&base).map_err(io)? {
            let name = row.map_err(io)?.file_name().to_string_lossy().into_owned();
            if !uuid(&name) {
                continue;
            }
            let d = folder(&base, &name)?;
            if !d.join("receipt.json").try_exists().map_err(io)? {
                let intent = strict(&read(&d.join("intent.json"), MIB)?)?;
                guard(intent["request_id"] == name, CONFLICT)?;
                requests.push(intent);
            }
        }
        let mut v = public(self.b, "saved");
        v["requests"] = json!(requests);
        Ok(v)
    }

    fn snapshot_input(&self, dir: &Path, args: &Value) -> Res<()> {
        let src = folder(self.root, string(&args["bundle"])?)?;
        for (file, limit) in [("input.json", MIB), ("eps.bin", 32 * MIB)] {
            let bytes = read(&src.join(file), limit)?;
            let mut f = File::create_new(dir.join(file)).map_err(io)?;
            f.write_all(&bytes).map_err(io)?;
            f.sync_all().map_err(io)?;
        }
        let input = verify::input(dir, string(&args["input_sha256"])?)?;
        verify::estimate(&input, args)?;
        Ok(())
    }

    // An older client may have submitted a snapshot that today's preflight
    // rejects. Only look up its authenticated receipt. Never reserve a stage.
    fn reconcile_pending(&self, id: &str, rejection: String) -> Res<Value> {
        let page = self.catalog(json!({}))?;
        let mut matches = page["tasks"]
            .as_array()
            .ok_or(PROTOCOL)?
            .iter()
            .filter(|t| t["request_id"] == id);
        let task = matches.next().ok_or(rejection)?;
        guard(matches.next().is_none() && task["parent"] == "", CONFLICT)?;
        // Return the same authenticated v1 envelope as stage/submit, without
        // disclosing unrelated catalog rows or pagination metadata.
        Ok(json!({
            "ok": page["ok"], "v": page["v"],
            "owner": page["owner"], "backend_id": page["backend_id"],
            "task": task
        }))
    }

    // Replay from the snapshot even after the editor has changed.
    fn send(&self, op: &str, args: Value) -> Res<Value> {
        let id = string(&args["request_id"])?;
        guard(uuid(id), INVALID)?;
        if op == "submit" {
            guard(
                exact(
                    &args,
                    &[
                        "request_id",
                        "input_sha256",
                        "bundle",
                        "engine",
                        "precision",
                    ],
                ) && args["input_sha256"].as_str().is_some_and(digest)
                    && args["bundle"].as_str().is_some_and(safe_path),
                INVALID,
            )?;
        } else {
            guard(
                exact(&args, &["request_id", "task_id"])
                    && args["task_id"].as_str().is_some_and(uuid),
                INVALID,
            )?;
        }
        let mut intent = args.clone();
        intent["op"] = json!(op);
        let base = child(&self.base()?, "requests")?;
        let _lock = lock(&base, &format!("{id}.lock"))?;
        let replay = base.join(id).try_exists().map_err(io)?;
        if !replay {
            let tmp = tempfile::Builder::new()
                .prefix("staging-")
                .tempdir_in(&base)
                .map_err(io)?;
            if op == "submit" {
                // Only a fresh input rejection precedes both intent and RPC.
                // The slash cannot occur in a service error code.
                self.snapshot_input(tmp.path(), &args)
                    .map_err(|e| format!("LOCAL_INPUT/{e}"))?;
            }
            persist(tmp.path(), "intent.json", &intent)?;
            fs::rename(tmp.path(), base.join(id)).map_err(io)?;
        }
        let dir = folder(&base, id)?;
        guard(
            strict(&read(&dir.join("intent.json"), MIB)?)? == intent,
            CONFLICT,
        )?;
        // Refuse an older, unpatched server even for a pending retry or clone.
        // Discovery, detach and read-only historical fetch stay available.
        let server = self.rpc("hello", json!({}))?;
        guard(
            server["adapter_sha256"] == sha(include_bytes!("../../local/adapter.json")),
            ADAPTER,
        )?;
        let v = if op == "submit" {
            let input = verify::input(&dir, string(&args["input_sha256"])?)?;
            let mut body = args.clone();
            body.as_object_mut().ok_or(INVALID)?.remove("bundle");
            body["eps_sha256"] = input["eps"]["sha256"].clone();
            let r = match verify::estimate(&input, &args) {
                Ok(_) => self.rpc("stage", body.clone())?,
                Err(reason) if replay => self.reconcile_pending(id, reason)?,
                Err(reason) => return Err(reason),
            };
            let result = if r["task"].is_object() {
                r
            } else {
                let path = string(&r["stage"])?;
                guard(
                    path.strip_prefix(&format!("{BACKEND}/uploads/"))
                        .is_some_and(uuid),
                    IDENTITY,
                )?;
                self.link.transfer(
                    &dir,
                    &format!("cd {path}\nput input.json\nput eps.bin\n"),
                    false,
                )?;
                body["stage"] = json!(path);
                self.rpc("submit", body)?
            };
            let t = &result["task"];
            guard(
                t["input_sha256"] == args["input_sha256"]
                    && t["eps_sha256"] == input["eps"]["sha256"]
                    && t["engine"] == args["engine"]
                    && t["precision"] == args["precision"],
                CONFLICT,
            )?;
            result
        } else {
            let result = self.rpc("clone", args.clone())?;
            guard(
                result["task"]["parent"] == args["task_id"]
                    && result["task"]["task_id"] != args["task_id"],
                CONFLICT,
            )?;
            result
        };
        self.task(&v["task"], None)?;
        guard(v["task"]["request_id"] == id, CONFLICT)?;
        if dir.join("receipt.json").try_exists().map_err(io)? {
            let old = strict(&read(&dir.join("receipt.json"), MIB)?)?;
            guard(old["task_id"] == v["task"]["task_id"], CONFLICT)?;
        } else {
            persist(&dir, "receipt.json", &v["task"])?;
        }
        Ok(v)
    }
}
