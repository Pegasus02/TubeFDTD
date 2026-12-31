use super::*;
#[cfg(test)]
#[path = "flow_tests.rs"]
mod flow_tests;
use std::collections::BTreeSet;
#[path = "download.rs"]
mod download;
const DUP: &str = "DUPLICATE:该运行已存在或有待核作业，请查询原任务";
const ACTIVE: &[&str] = &[
    "submitted",
    "queued",
    "running",
    "cancel_requested",
    "disconnected",
    "unknown",
];
const SOURCES: &[&str] = &[
    "worker.py",
    "common.py",
    "engine.py",
    "devices.py",
    "src/tube_fdtd/__init__.py",
    "src/tube_fdtd/core.py",
    "src/tube_fdtd/cuda.py",
    "src/tube_fdtd/monitors.py",
    "src/tube_fdtd/pml.py",
    "src/tube_fdtd/probe.py",
    "src/tube_fdtd/yee.cu",
];
type Pack = BTreeMap<String, Vec<u8>>;
fn payload(package: &Path, bundle: &Path, input_sha: &str) -> Res<(Value, Pack)> {
    guard(package.is_absolute(), config::INVALID)?;
    let input = verify::input(bundle, input_sha)?;
    let mut out = Pack::new();
    for (name, digest) in [
        ("input.json", input_sha),
        ("eps.bin", string(&input["eps"]["sha256"])?),
    ] {
        let data = read(&bundle.join(name), 128 * MIB)?;
        guard(sha(&data) == digest, HASH)?;
        out.insert(format!("bundle/{name}"), data);
    }
    let local = folder(package, "local")?;
    let manifest = read(&local.join("adapter.json"), MIB)?;
    guard(sha(&manifest) == input["adapter_manifest_sha256"], STALE)?;
    let adapter = strict(&manifest)?;
    guard(
        adapter["schema"] == "tube-adapter/2.0"
            && adapter["kernel_commit"] == input["kernel_commit"]
            && adapter["files"]["worker.py"] == input["worker_sha256"],
        STALE,
    )?;
    let mut count = 0;
    for (path, _) in adapter["files"].as_object().ok_or(BAD)? {
        if !adapter["local_only"]
            .as_array()
            .ok_or(BAD)?
            .iter()
            .any(|x| x == path)
        {
            count += 1;
            guard(SOURCES.contains(&path.as_str()), STALE)?
        }
    }
    guard(count == SOURCES.len(), STALE)?;
    out.insert("local/adapter.json".into(), manifest);
    for name in SOURCES {
        let file = local.join(name);
        guard(
            file.canonicalize().map_err(io)? == local.canonicalize().map_err(io)?.join(name),
            BAD,
        )?;
        let data = read(&file, 4 * MIB)?;
        guard(sha(&data) == adapter["files"][name], HASH)?;
        out.insert(format!("local/{name}"), data);
    }
    Ok((input, out))
}
fn package() -> Res<PathBuf> {
    if let Some(p) = std::env::var_os("TUBEFDTD_REMOTE_PACKAGE") {
        return Ok(p.into());
    }
    Ok(std::env::current_exe()
        .map_err(io)?
        .parent()
        .ok_or(BAD)?
        .join("remote-package"))
}
fn make_ticket(binding: &str, b: &Value) -> Value {
    json!([binding, b["input_sha256"], b["target"], b["bundle"]])
}
fn number(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('0') && s.len() <= 16 && s.bytes().all(|x| x.is_ascii_digit())
}

pub(super) struct Manager {
    root: PathBuf,
    tickets: BTreeMap<String, (Instant, Value)>,
    watch: Option<(Instant, Response)>,
}
impl Manager {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            tickets: BTreeMap::new(),
            watch: None,
        }
    }
    pub fn wait(&self) -> Duration {
        self.watch
            .as_ref()
            .map(|(t, _)| t.saturating_duration_since(Instant::now()))
            .unwrap_or(Duration::from_secs(3600))
    }
    fn capabilities(&self, t: &Value, r: &mut Response) -> Res<()> {
        let gpu = t["engine"] == "remote.gpu";
        let result = Profile::load(t).and_then(|p| {
            p.ssh()
                .rpc(&json!({"action":"capacity","config":p.options(t)}))
        });
        let reason = match &result {
            Ok(_) => "可按配额申请，分配后核验实际设备与运行库".to_string(),
            Err(e) => e.clone(),
        };
        r.emit("capabilities",json!({"engine":t["engine"],"precision":if gpu{json!(["fp32"])}else{json!(["fp32","fp64"])},
            "available":result.is_ok(),"reason":reason,"devices":[],"allocation_pending":true,"capacity":result.as_ref().ok()}));
        // This is a complete capability response even on failure. Do not emit an
        // extra error for a request the desktop has already closed.
        Ok(())
    }
    fn ensure_idle(&self) -> Res<()> {
        guard(self.watch.is_none(), DUP)?;
        for item in fs::read_dir(self.root.join("remote")).map_err(io)? {
            let item = item.map_err(io)?;
            if uuid(&item.file_name().to_string_lossy())
                && item.file_type().map_err(io)?.is_dir()
                && item.path().join("state.json").exists()
            {
                let s = strict(&read(&item.path().join("state.json"), MIB)?)?;
                guard(!ACTIVE.contains(&string(&s["state"])?), DUP)?;
            }
        }
        Ok(())
    }
    fn schedule(&mut self, r: &Response) {
        self.watch = Some((
            Instant::now() + Duration::from_secs(3),
            Response {
                tx: r.tx.clone(),
                id: r.id.clone(),
                run: r.run.clone(),
                seq: r.seq,
            },
        ));
    }
    pub fn tick(&mut self) {
        if !self.wait().is_zero() {
            return;
        }
        let Some((_, mut r)) = self.watch.take() else {
            return;
        };
        if let Err(e) = self.follow("resume", &mut r) {
            r.error(e)
        }
    }
    fn follow(&mut self, op: &str, r: &mut Response) -> Res<()> {
        let mut job = Job::load(&self.root, string(&r.run)?)?;
        let state = string(&job.data["state"])?;
        if state == "verified" || op == "read" {
            guard(state == "verified", SHORT)?;
            return job.existing(r);
        }
        if state == "probed" {
            job.verify_probe()?;
        }
        if matches!(state, "cancelled" | "failed" | "probed") {
            r.emit("state", json!({"state":state,"job_id":job.data["job_id"]}));
            return Ok(());
        }
        guard(
            state != "transferring" && job.data["before_submit"] != true,
            "INCOMPLETE:上传尚未完成，未发送提交命令，请使用新标识重新预检",
        )?;
        let p = Profile::load(&job.data["target"])?;
        guard(p.binding(&job.data["target"]) == job.data["binding"], STALE)?;
        let link = p.ssh();
        let active = job.check(&p, &link, op == "cancel", r)?;
        if active && op != "query" {
            self.schedule(r)
        }
        if !active && self.watch.as_ref().is_some_and(|(_, w)| w.run == r.run) {
            self.watch = None
        }
        Ok(())
    }
    pub fn handle(&mut self, v: &Value, r: &mut Response) -> Res<()> {
        let op = string(&v["op"])?;
        let b = &v["body"];
        let t = &b["target"];
        if op == "capabilities" {
            if !t.is_null() {
                return self.capabilities(t, r);
            }
            for (engine, card) in [("remote.cpu", Value::Null), ("remote.gpu", json!(0))] {
                let _=self.capabilities(&json!({"engine":engine,"profile":"cluster-test","precision":"fp32","device_index":card}),r);
            }
            return Ok(());
        }
        if matches!(op, "cancel" | "resume" | "query" | "read") {
            return self.follow(op, r);
        }
        let profile = Profile::load(t)?;
        let link = profile.ssh();
        self.start(v, r, &profile, &link, package()?)
    }
    fn start(
        &mut self,
        v: &Value,
        r: &mut Response,
        p: &Profile,
        link: &dyn Link,
        package: PathBuf,
    ) -> Res<()> {
        let b = &v["body"];
        let t = &b["target"];
        let probe = v["op"] == "probe";
        let mut cfg = p.options(t);
        if probe {
            cfg["seconds"] = json!(cfg["seconds"].as_u64().ok_or(BAD)?.min(60))
        }
        let binding = p.binding(t);
        let mut pack = Pack::new();
        let mut steps = 0;
        if !probe {
            let rel = string(&b["bundle"])?;
            let bundle = folder(&self.root, rel.strip_suffix("/input.json").unwrap_or(rel))?;
            let (input, files) = payload(&package, &bundle, string(&b["input_sha256"])?)?;
            let (host, device, output) = verify::estimate(&input, t)?;
            steps = input["physics"]["steps"].as_u64().ok_or(BAD)?;
            guard(
                host < p.mem_mib * MIB
                    && device < 2048 * MIB
                    && output < 32 * MIB
                    && output + files.values().map(|b| b.len() as u64).sum::<u64>() + 2 * MIB
                        < 128 * MIB,
                LIMIT,
            )?;
            self.tickets
                .retain(|_, (when, _)| when.elapsed().as_secs() < 900);
            if v["op"] == "preflight" {
                let capacity = link.rpc(&json!({"action":"capacity","config":cfg}))?;
                let key = token()?;
                self.tickets
                    .insert(key.clone(), (Instant::now(), make_ticket(&binding, b)));
                r.emit("checked",json!({"ticket":key,"input_sha256":b["input_sha256"],"eps_sha256":input["eps"]["sha256"],
                "target":t,"estimated_host_bytes":host,"estimated_device_bytes":device,"capacity":capacity,
                "warnings":[if cfg["reserved_gpu"]==true && cfg["gpu"]==false{"此分区须预留一张卡，CPU 求解禁用 CUDA"}else{"实际资源在分配后再次检查"}]}));
                return Ok(());
            }
            guard(
                self.tickets
                    .get(string(&b["ticket"])?)
                    .is_some_and(|(_, v)| v == &make_ticket(&binding, b)),
                STALE,
            )?;
            pack = files;
        }
        self.ensure_idle()?;
        let rid = string(&b["run_id"])?;
        let dir = self.root.join("remote").join(rid);
        guard(!dir.try_exists().map_err(io)?, DUP)?;
        link.rpc(&json!({"action":"capacity","config":cfg}))?;
        fs::create_dir(&dir).map_err(io)?;
        let tag = token()?;
        if !probe {
            self.tickets.remove(string(&b["ticket"])?);
            let mut req = v.clone();
            req["body"]["bundle"] = json!("bundle");
            // No local ticket or SSH settings cross the wire; node.py preflights afresh.
            req["body"]["ticket"] = Value::Null;
            pack.insert("request.json".into(), format!("{req}\n").into_bytes());
        }
        pack.insert("node.py".into(), include_bytes!("../node.py").to_vec());
        pack.insert("job.sh".into(), p.script(cfg["gpu"] == true)?);
        let hashes: BTreeMap<_, _> = pack
            .iter()
            .map(|(name, data)| (name.clone(), sha(data)))
            .collect();
        let intent = json!({"name":format!("tw{tag}"),"run_id":rid,"token":tag,"files":hashes,
            "partition":cfg["partition"],"gpu":cfg["gpu"],"reserved_gpu":cfg["reserved_gpu"],"probe":probe});
        let bytes = format!("{intent}\n").into_bytes();
        let mut job = Job {
            dir,
            journal: Journal::default(),
            data: json!({"run_id":rid,"token":tag,"binding":binding,"target":t,
            "intent_sha":sha(&bytes),"state":"transferring","job_id":null,"step":0,"total":steps,"probe":probe,"seq":0}),
        };
        pack.insert("intent.json".into(), bytes);
        job.transition("transferring", r)?;
        let mut batch = format!("cd {}/{}.partial\n", p.workdir, rid);
        let up = job.dir.join("upload");
        fs::create_dir(&up).map_err(io)?;
        let mut parents = BTreeSet::new();
        for (name, bytes) in pack {
            let dst = up.join(&name);
            fs::create_dir_all(dst.parent().ok_or(BAD)?).map_err(io)?;
            fs::write(&dst, &bytes).map_err(io)?;
            guard(read(&dst, 128 * MIB)? == bytes, HASH)?;
            for (i, _) in name.match_indices('/') {
                if parents.insert(name[..i].to_string()) {
                    batch.push_str(&format!("mkdir {}\n", &name[..i]))
                }
            }
            batch.push_str(&format!("put {name} {name}\n"));
        }
        if let Err(e) = link
            .rpc(&job.rpc(p, "stage"))
            .and_then(|_| link.files(&up, &batch))
        {
            // No submit RPC was attempted. A new UUID may safely be prepared.
            job.data["before_submit"] = json!(true);
            job.transition("incomplete", r)?;
            return Err(e);
        }
        // Durably mark the ambiguity boundary BEFORE the one and only sbatch attempt.
        job.data["state"] = json!("unknown");
        job.save()?;
        let ack = link.rpc(&job.rpc(p, "submit"));
        match ack {
            Ok(value)
                if value["state"] == "submitted"
                    && value["job_id"].as_str().is_some_and(number) =>
            {
                job.data["job_id"] = value["job_id"].clone();
                job.transition("submitted", r)?;
                self.schedule(r);
                Ok(())
            }
            other => {
                let err = other.err().unwrap_or_else(|| reason_text("UNKNOWN"));
                let state = if err.starts_with("NETWORK:") {
                    "disconnected"
                } else if matches!(
                    err.split(':').next(),
                    Some("BUSY" | "NO_QUOTA" | "NO_DEVICE" | "HASH" | "PERMISSION" | "RUNTIME")
                ) {
                    "failed"
                } else {
                    "unknown"
                };
                job.transition(state, r)?;
                Err(err)
            }
        }
    }
}

/// Validate an already published B08 run locally. This never opens a Port,
/// reads a connection profile, writes an event or contacts the cluster.
pub fn read_history(root: &Path, run_id: &str) -> Res<()> {
    let job = Job::load(root, run_id)?;
    guard(
        job.data["state"] == "verified" && job.data["probe"] == false,
        SHORT,
    )?;
    job.verify_existing()
}

struct Job {
    dir: PathBuf,
    data: Value,
    journal: Journal,
}
impl Job {
    fn load(root: &Path, id: &str) -> Res<Self> {
        guard(uuid(id), BAD)?;
        let dir = folder(&folder(root, "remote")?, id)?;
        let data = strict(&read(&dir.join("state.json"), MIB)?)?;
        guard(
            data["run_id"] == id
                && (data["job_id"].is_null() || string(&data["job_id"]).is_ok_and(number)),
            STALE,
        )?;
        target(&data["target"])?;
        let job = Self {
            dir,
            data,
            journal: Journal::default(),
        };
        let raw = read(&folder(&job.dir, "upload")?.join("intent.json"), MIB)?;
        guard(
            sha(&raw) == job.data["intent_sha"] && strict(&raw)?["token"] == job.data["token"],
            HASH,
        )?;
        Ok(job)
    }
    fn save(&self) -> Res<()> {
        persist(&self.dir, "state.json", &self.data)
    }
    fn rpc(&self, p: &Profile, action: &str) -> Value {
        let d = &self.data;
        let mut config = p.options(&d["target"]);
        if d["probe"] == true {
            config["seconds"] = json!(config["seconds"].as_u64().unwrap_or(60).min(60))
        }
        json!({"action":action,"config":config,"run_id":d["run_id"],
          "token":d["token"],"intent_sha":d["intent_sha"],"job_id":d["job_id"]})
    }
    fn event(&mut self, kind: &str, body: Value, r: &mut Response) -> Res<()> {
        let seq = self.data["seq"]
            .as_u64()
            .ok_or(SHORT)?
            .checked_add(1)
            .ok_or(SHORT)?;
        let path = self.dir.join("events.jsonl");
        self.journal.open(&path)?;
        self.data["seq"] = seq.into();
        if let Err(e) = self.save() {
            self.data["seq"] = (seq - 1).into();
            return Err(e);
        }
        let event =
            json!({"v":2,"id":r.id,"run_id":self.data["run_id"],"type":kind,"seq":seq,"body":body});
        self.journal.append(&path, &event)?;
        r.emit(kind, body);
        Ok(())
    }
    fn transition(&mut self, state: &str, r: &mut Response) -> Res<()> {
        self.data["state"] = json!(state);
        self.event(
            "state",
            json!({"state":state,"job_id":self.data["job_id"]}),
            r,
        )
    }
    fn check(&mut self, p: &Profile, link: &dyn Link, cancel: bool, r: &mut Response) -> Res<bool> {
        if cancel {
            guard(!self.data["job_id"].is_null(), &reason_text("OWNER"))?
        }
        let reply = match link.rpc(&self.rpc(p, if cancel { "cancel" } else { "status" })) {
            Ok(v) => v,
            Err(e) => {
                self.transition(
                    if e.starts_with("NETWORK:") {
                        "disconnected"
                    } else {
                        "unknown"
                    },
                    r,
                )?;
                return Err(e);
            }
        };
        let id = string(&reply["job_id"])?;
        guard(
            number(id) && (self.data["job_id"].is_null() || self.data["job_id"] == id),
            &reason_text("OWNER"),
        )?;
        self.data["job_id"] = json!(id);
        let state = string(&reply["state"])?;
        guard(
            matches!(
                state,
                "queued"
                    | "running"
                    | "cancel_requested"
                    | "cancelled"
                    | "failed"
                    | "exported"
                    | "unknown"
            ),
            SHORT,
        )?;
        self.data["slurm"] = reply["slurm"].clone();
        self.data["exit"] = reply["exit"].clone();
        if state != "exported" {
            self.transition(state, r)?
        } else {
            self.save()?
        }
        if state != "exported" {
            if let Some(progress) = reply.get("progress") {
                self.progress(progress, r)?
            }
        }
        if matches!(state, "failed" | "cancelled" | "exported") {
            if let Err(e) = self.collect(&reply, p, link, r) {
                if state == "exported" {
                    self.transition(
                        if e.starts_with("NETWORK:") {
                            "disconnected"
                        } else {
                            "incomplete"
                        },
                        r,
                    )?
                }
                return Err(e);
            }
        }
        if state == "unknown" {
            return Err(reason_text("UNKNOWN"));
        }
        Ok(ACTIVE.contains(&state))
    }
    fn progress(&mut self, progress: &Value, r: &mut Response) -> Res<()> {
        let step = progress["step"].as_u64().ok_or(SHORT)?;
        guard(
            progress["total"] == self.data["total"]
                && step <= self.data["total"].as_u64().ok_or(SHORT)?
                && progress["elapsed_ms"].is_u64(),
            SHORT,
        )?;
        if step > self.data["step"].as_u64().ok_or(SHORT)? {
            self.data["step"] = step.into();
            self.event("progress", progress.clone(), r)?
        }
        Ok(())
    }
}
