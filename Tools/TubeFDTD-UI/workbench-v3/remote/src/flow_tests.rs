//! Fault injection lives exclusively in cargo test. No SSH or Slurm subprocesses.
use super::*;
use std::cell::{Cell, RefCell};
const RID: &str = "2937bab8-aef6-453b-8161-daaaaaaabbbb";
fn profile() -> Profile {
    let mut data: Value =
        serde_json::from_slice(include_bytes!("../cluster-test.example.json")).unwrap();
    data["fingerprint"] = json!(format!("SHA256:{}", "0".repeat(43)));
    serde_json::from_value(data).unwrap()
}
#[test]
fn sample_requires_a_trusted_fingerprint_before_use() {
    let unconfigured: Profile =
        serde_json::from_slice(include_bytes!("../cluster-test.example.json")).unwrap();
    assert!(unconfigured
        .validate()
        .unwrap_err()
        .starts_with("HOST_KEY:"));
    profile().validate().unwrap();
}

#[test]
fn windows_profile_keeps_explicit_identity_and_does_not_reserve_a_cpu_card() {
    let mut data: Value =
        serde_json::from_slice(include_bytes!("../../backend/windows/windows.example.json"))
            .unwrap();
    let default: Profile = serde_json::from_value(data.clone()).unwrap();
    assert!(default.validate().unwrap_err().starts_with("HOST_KEY:"));
    data["fingerprint"] = json!(format!("SHA256:{}", "0".repeat(43)));
    data["user"] = json!("operator");
    let profile: Profile = serde_json::from_value(data).unwrap();
    profile.validate().unwrap();
    let opts = profile.options(&target_cpu());
    assert_eq!(opts["partition"], "windows-local");
    assert_eq!(opts["reserved_gpu"], false);
}

fn response() -> (Response, mpsc::Receiver<String>) {
    let (tx, rx) = mpsc::channel();
    (
        Response {
            tx,
            id: json!("fixture"),
            run: json!(RID),
            seq: 0,
        },
        rx,
    )
}
fn target_cpu() -> Value {
    strict(include_bytes!("../../spec/fixtures/targets.json")).unwrap()[2].clone()
}
struct Fake {
    fail: Cell<&'static str>,
    calls: RefCell<Vec<Value>>,
    reply: RefCell<Value>,
    files: RefCell<Pack>,
}
impl Fake {
    fn new(fail: &'static str) -> Self {
        Self {
            fail: Cell::new(fail),
            calls: RefCell::new(vec![]),
            reply: RefCell::new(json!({"state":"queued","job_id":"123","slurm":"PENDING"})),
            files: RefCell::new(Pack::new()),
        }
    }
    fn count(&self, op: &str) -> usize {
        self.calls
            .borrow()
            .iter()
            .filter(|x| x["action"] == op)
            .count()
    }
    fn finish(&self, job: &Job) {
        let gpu = job.data["target"]["engine"] == "remote.gpu";
        let exit = json!({"code":0,"token":job.data["token"],"job_id":"123","run_id":RID,
            "probe":true,"node":"fixture","state":"probed","device":{"id":"synthetic"},
            "partition":"gpu-example","cpus":1,"mem_mib":2048,"reserved_gpu":true,"gpu":gpu,
            "physical_acceptance":"not_performed"});
        self.files
            .borrow_mut()
            .insert("exit.json".into(), exit.to_string().into_bytes());
        self.files.borrow_mut().insert("stderr.log".into(), vec![]);
        self.inventory()
    }
    fn inventory(&self) {
        let names: BTreeMap<_, _> = self
            .files
            .borrow()
            .iter()
            .map(|(n, d)| (n.clone(), json!([d.len(), sha(d)])))
            .collect();
        self.reply.replace(json!({"state":"exported","job_id":"123","node":"fixture","slurm":"COMPLETED","exit":"0:0","files":names}));
    }
}
impl Link for Fake {
    fn rpc(&self, data: &Value) -> Res<Value> {
        self.calls.borrow_mut().push(data.clone());
        match string(&data["action"])? {
            "capacity" if self.fail.get() == "device_unavailable" => Err(reason_text("NO_DEVICE")),
            "capacity" => Ok(json!({"nodes":1,"active":0,"quota":4})),
            "stage" => Ok(json!({"state":"transferring"})),
            "submit" if self.fail.get() == "lost_ack" => Err("NETWORK:fixture".into()),
            "submit" => Ok(json!({"state":"submitted","job_id":"123"})),
            "status" if self.fail.get() == "network_lost" => Err("NETWORK:fixture".into()),
            "status" => Ok(self.reply.borrow().clone()),
            "cancel" if self.fail.get() == "wrong_owner" => Err(reason_text("OWNER")),
            "cancel" => {
                assert_eq!(data["job_id"], "123");
                Ok(json!({"state":"cancel_requested","job_id":"123"}))
            }
            _ => panic!(),
        }
    }
    fn files(&self, cwd: &Path, batch: &str) -> Res<()> {
        if batch.contains("put ") {
            guard(
                self.fail.get() != "no_permission",
                &reason_text("PERMISSION"),
            )?;
            assert!(
                !batch.contains("tube.obj")
                    && !batch.contains("box.stl")
                    && !batch.contains("cad.py")
            );
            let intent = strict(&read(&cwd.join("intent.json"), MIB)?)?;
            for (name, d) in intent["files"].as_object().unwrap() {
                assert_eq!(sha(&read(&cwd.join(name), 128 * MIB)?), *d);
                assert!(batch.contains(&format!("put {name} {name}\n")));
            }
        } else {
            for (n, b) in self.files.borrow().iter() {
                assert!(batch.contains(&format!("get {n} {n}\n")));
                let mut data = b.clone();
                if n == "exit.json" {
                    match self.fail.get() {
                        "partial_download" => data.truncate(3),
                        "bad_hash" => data[0] ^= 1,
                        _ => (),
                    }
                }
                fs::write(cwd.join(n), data).unwrap();
            }
        }
        Ok(())
    }
}
fn setup() -> (tempfile::TempDir, Manager, Value) {
    let d = tempfile::tempdir().unwrap();
    fs::create_dir(d.path().join("remote")).unwrap();
    let m = Manager::new(d.path().to_owned());
    (
        d,
        m,
        json!({"v":2,"op":"probe","id":"fixture","body":{"run_id":RID,"target":target_cpu()}}),
    )
}
#[test]
fn lost_ack_restart_duplicate_wrong_owner_and_cancel_ack() {
    let (d, mut m, req) = setup();
    let f = Fake::new("lost_ack");
    let (mut r, rx) = response();
    let p = profile();
    assert!(m
        .start(&req, &mut r, &p, &f, PathBuf::new())
        .unwrap_err()
        .starts_with("NETWORK:"));
    assert!(rx.try_iter().last().unwrap().contains("disconnected"));
    drop(m);
    let mut reopened = Manager::new(d.path().to_owned());
    assert!(reopened
        .start(&req, &mut r, &p, &f, PathBuf::new())
        .unwrap_err()
        .starts_with("DUPLICATE:"));
    let mut j = Job::load(d.path(), RID).unwrap();
    assert!(j.check(&p, &f, true, &mut r).is_err());
    assert_eq!(f.count("cancel"), 0);
    assert!(j.check(&p, &f, false, &mut r).unwrap());
    assert_eq!(j.data["job_id"], "123");
    f.fail.set("network_lost");
    assert!(j.check(&p, &f, false, &mut r).is_err());
    assert_eq!(j.data["state"], "disconnected");
    f.fail.set("wrong_owner");
    assert!(j.check(&p, &f, true, &mut r).is_err());
    assert_eq!(j.data["state"], "unknown");
    f.fail.set("");
    assert!(j.check(&p, &f, true, &mut r).unwrap());
    assert_eq!(j.data["state"], "cancel_requested");
    f.reply
        .replace(json!({"job_id":"123","state":"cancelled","files":{},"slurm":"CANCELLED"}));
    assert!(!j.check(&p, &f, false, &mut r).unwrap());
    assert_eq!(f.count("submit"), 1);
    assert_eq!(Job::load(d.path(), RID).unwrap().data["state"], "cancelled");
}
#[test]
fn partial_download_bad_hash_reconnect_no_partial_publication() {
    let (d, mut m, req) = setup();
    let f = Fake::new("");
    let (mut r, _) = response();
    let p = profile();
    m.start(&req, &mut r, &p, &f, PathBuf::new()).unwrap();
    let mut j = Job::load(d.path(), RID).unwrap();
    f.finish(&j);
    for failure in ["partial_download", "bad_hash"] {
        f.fail.set(failure);
        assert!(j.check(&p, &f, false, &mut r).is_err());
        assert_eq!(j.data["state"], "incomplete");
        assert!(!j.dir.join("probe").exists());
    }
    f.fail.set("");
    assert!(!j.check(&p, &f, false, &mut r).unwrap());
    assert!(j.dir.join("probe/exit.json").exists());
    assert_eq!(j.data["state"], "probed");
    j.verify_probe().unwrap();
    fs::write(j.dir.join("probe/exit.json"), b"{}").unwrap();
    assert!(j.verify_probe().is_err());
    assert!(!j.dir.join("verified").exists());
    assert_eq!(f.count("submit"), 1);
}
#[test]
fn permission_and_device_unavailable_stop_before_sbatch() {
    for (failure, code) in [
        ("no_permission", "PERMISSION:"),
        ("device_unavailable", "NO_DEVICE:"),
    ] {
        let (_d, mut m, req) = setup();
        let f = Fake::new(failure);
        let (mut r, _) = response();
        assert!(m
            .start(&req, &mut r, &profile(), &f, PathBuf::new())
            .unwrap_err()
            .starts_with(code));
        assert_eq!(f.count("submit"), 0);
    }
}
#[test]
fn nonzero_exit_cannot_be_published() {
    let (d, mut m, req) = setup();
    let f = Fake::new("");
    let (mut r, _) = response();
    let p = profile();
    m.start(&req, &mut r, &p, &f, PathBuf::new()).unwrap();
    let mut j = Job::load(d.path(), RID).unwrap();
    f.finish(&j);
    f.reply.borrow_mut()["exit"] = json!("1:0");
    assert!(j.check(&p, &f, false, &mut r).is_err());
    assert!(!j.dir.join("probe").exists());
}
#[test]
fn offline_staged_adapter_and_real_imported_bundle() {
    // Optional package from deploy.py, exercised in the dated integration harness.
    let Some(stage) = std::env::var_os("TUBE_TEST_STAGE") else {
        return;
    };
    let stage = PathBuf::from(stage);
    let src = stage.join("preparation1/bundle");
    let pkg = stage.join("package1");
    let digest = sha(&read(&src.join("input.json"), MIB).unwrap());
    for idx in [2, 3] {
        let (d, mut m, _) = setup();
        let f = Fake::new("");
        let (mut r, rx) = response();
        let p = profile();
        fs::create_dir(d.path().join("bundle")).unwrap();
        for name in ["input.json", "eps.bin"] {
            fs::copy(src.join(name), d.path().join("bundle").join(name)).unwrap();
        }
        let t = &strict(include_bytes!("../../spec/fixtures/targets.json")).unwrap()[idx];
        let mut req = json!({"v":2,"op":"preflight","id":"fixture","body":{"target":t,"bundle":"bundle","input_sha256":digest}});
        m.start(&req, &mut r, &p, &f, pkg.clone()).unwrap();
        let result = strict(rx.recv().unwrap().as_bytes()).unwrap();
        assert_eq!(result["type"], "checked");
        req["op"] = json!("launch");
        req["body"]["run_id"] = json!(RID);
        req["body"]["ticket"] = json!("stale");
        assert!(m
            .start(&req, &mut r, &p, &f, pkg.clone())
            .unwrap_err()
            .starts_with("STALE:"));
        req["body"]["ticket"] = result["body"]["ticket"].clone();
        m.start(&req, &mut r, &p, &f, pkg.clone()).unwrap();
        assert!(m.start(&req, &mut r, &p, &f, pkg.clone()).is_err());
        assert_eq!(f.count("submit"), 1);
        let mut job = Job::load(d.path(), RID).unwrap();
        f.reply.replace(json!({"state":"running","job_id":"123","slurm":"RUNNING","progress":{"step":8,"total":160,"elapsed_ms":4}}));
        assert!(job.check(&p, &f, false, &mut r).unwrap());
        assert_eq!(job.data["step"], 8);
        f.reply
            .replace(json!({"state":"exported","job_id":"123","slurm":"COMPLETED","files":{}}));
        assert!(job.check(&p, &f, false, &mut r).is_err());
        assert!(!job.dir.join("verified").exists());
        if idx == 2 {
            verify_full_recovery(d.path(), &mut job, &f, &p, &mut r)
        }
    }
}

#[test]
fn legacy_reader_is_local_and_leaves_history_untouched() {
    let (dir, mut manager, _) = setup();
    let root = dir.path();
    let (input, _) = verify::tests::inert_result();
    let bundle = input.path();
    let mut model = strict(&read(&bundle.join("input.json"), MIB).unwrap()).unwrap();
    let package = root.join("package");
    let local = package.join("local");
    fs::create_dir_all(local.join("src/tube_fdtd")).unwrap();
    let mut adapter = json!({"schema":"tube-adapter/2.0", "local_only":[],
        "kernel_commit":model["kernel_commit"], "files":{}});
    for name in SOURCES {
        fs::write(local.join(name), b"mock worker").unwrap();
        adapter["files"][name] = json!(sha(b"mock worker"));
    }
    let raw = adapter.to_string();
    fs::write(local.join("adapter.json"), &raw).unwrap();
    model["adapter_manifest_sha256"] = json!(sha(raw.as_bytes()));
    let raw = model.to_string();
    fs::create_dir(root.join("bundle")).unwrap();
    fs::write(root.join("bundle/input.json"), &raw).unwrap();
    fs::copy(bundle.join("eps.bin"), root.join("bundle/eps.bin")).unwrap();
    let fake = Fake::new("");
    let p = profile();
    let (mut r, rx) = response();
    let mut req = json!({"v":2,"op":"preflight","id":"fixture","body":{
        "target":target_cpu(),"bundle":"bundle","input_sha256":sha(raw.as_bytes())}});
    manager
        .start(&req, &mut r, &p, &fake, package.clone())
        .unwrap();
    let checked = strict(rx.recv().unwrap().as_bytes()).unwrap();
    req["op"] = json!("launch");
    req["body"]["run_id"] = json!(RID);
    req["body"]["ticket"] = checked["body"]["ticket"].clone();
    manager.start(&req, &mut r, &p, &fake, package).unwrap();
    let mut job = Job::load(root, RID).unwrap();
    assert!(crate::read_history(root, RID).is_err());
    assert!(crate::read_history(root, "../unrelated").is_err());
    verify_full_recovery(root, &mut job, &fake, &p, &mut r);
    assert!(!root.join("remote/port.lock").exists());
}

fn verify_full_recovery(root: &Path, job: &mut Job, f: &Fake, p: &Profile, r: &mut Response) {
    // Only transport and metadata are under test. The arrays are inert zeros.
    let (dir, mut m) = verify::tests::inert_result();
    let up = job.dir.join("upload");
    let input = read(&up.join("bundle/input.json"), MIB).unwrap();
    let data = strict(&input).unwrap();
    let adapter = strict(&read(&up.join("local/adapter.json"), MIB).unwrap()).unwrap();
    m["id"] = r.id.clone();
    m["input_sha256"] = json!(sha(&input));
    m["eps_sha256"] = data["eps"]["sha256"].clone();
    m["node"] = json!("fixture");
    m["allocation"]["job_partition"] = json!("gpu-example");
    for key in ["worker_sha256", "adapter_manifest_sha256"] {
        m["versions"][key] = data[key].clone();
    }
    for path in SOURCES.iter().filter(|s| s.starts_with("src/")) {
        m["versions"]["kernel_files"][path] = adapter["files"][path].clone();
    }
    f.finish(job);
    let mut exit = strict(&f.files.borrow()["exit.json"]).unwrap();
    exit["probe"] = json!(false);
    exit["device"] = m["device"].clone();
    exit["state"] = json!("exported");
    exit["launch_exit"] = json!(0);
    exit["preflight_exit"] = json!(0);
    exit["eps_sha256"] = m["eps_sha256"].clone();
    exit["input_sha256"] = m["input_sha256"].clone();
    let result = m.to_string().into_bytes();
    exit["result_sha256"] = json!(sha(&result));
    let mut log = String::new();
    for (i, name) in [
        "checked",
        "running",
        "progress",
        "solver_exited",
        "exporting",
        "exported",
    ]
    .iter()
    .enumerate()
    {
        let (mut kind, mut body) = ("state", json!({"state":name}));
        if *name == "progress" {
            kind = "progress";
            body = json!({"step":160,"total":160,"elapsed_ms":10});
        }
        if *name == "exported" {
            body["manifest_sha256"] = exit["result_sha256"].clone();
        }
        log.push_str(
            &json!({"v":2,"seq":i+1,"id":r.id,"run_id":RID,"type":kind,"body":body}).to_string(),
        );
        log.push('\n');
    }
    f.files
        .borrow_mut()
        .insert("exit.json".into(), exit.to_string().into_bytes());
    f.files
        .borrow_mut()
        .insert("worker.jsonl".into(), log.into_bytes());
    f.files.borrow_mut().insert("result.json".into(), result);
    for row in m["arrays"].as_array().unwrap() {
        let name = string(&row["file"]).unwrap();
        f.files
            .borrow_mut()
            .insert(name.into(), fs::read(dir.path().join(name)).unwrap());
    }
    f.inventory();
    assert!(!job.check(p, f, false, r).unwrap());
    assert_eq!(job.data["state"], "verified");
    let reloaded = Job::load(root, RID).unwrap();
    reloaded.existing(r).unwrap();
    let state = fs::read(job.dir.join("state.json")).unwrap();
    let log = fs::read(job.dir.join("events.jsonl")).unwrap();
    crate::read_history(root, RID).unwrap();
    assert_eq!(state, fs::read(job.dir.join("state.json")).unwrap());
    assert_eq!(log, fs::read(job.dir.join("events.jsonl")).unwrap());
    fs::write(job.dir.join("verified/e.bin"), [0; 20]).unwrap();
    assert!(reloaded.existing(r).is_err());
    assert!(crate::read_history(root, RID).is_err());
    assert_eq!(f.count("submit"), 1);
}
