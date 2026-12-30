//! Fault injection uses inert arrays from the existing v2 decoder tests. All
//! directories are temporary. These tests never start a solver or an SSH session.
use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;

struct Mock {
    queue: RefCell<VecDeque<(&'static str, Res<Value>)>>,
    records: RefCell<Vec<String>>,
    remote: tempfile::TempDir,
    fail_next: std::cell::Cell<bool>,
}
impl Mock {
    fn new() -> Self {
        Self {
            queue: RefCell::new(VecDeque::new()),
            records: RefCell::new(vec![]),
            remote: tempfile::tempdir().unwrap(),
            fail_next: std::cell::Cell::new(false),
        }
    }
    fn push(&self, op: &'static str, mut answer: Value) {
        answer["owner"] = json!("alice");
        answer["v"] = json!(1);
        answer["ok"] = json!(true);
        answer["backend_id"] = json!(INSTANCE);
        self.queue.borrow_mut().push_back((op, Ok(answer)))
    }
    fn check(&self) {
        assert!(self.queue.borrow().is_empty());
    }
}
const INSTANCE: &str = "f8f25166-c03e-48ae-978f-bc1c180aa0d6";
const REQUEST: &str = "cf275405-3352-4040-a3cd-e551ce3d2dba";
const TASK: &str = "2937bab8-aef6-453b-8161-daaaaaaabbbb";
const CLIENT: &str = "b305c262-73e2-4f60-8eca-45710ce26499";
fn binding() -> Value {
    json!({"owner":"alice","v":1,"backend_id":INSTANCE,"client_id":CLIENT,
        "host":"test.invalid","port":22,"fingerprint":format!("SHA256:{}","0".repeat(43)),
        "proof":sha(b"mock-only")})
}
impl Transport for Mock {
    fn rpc(&self, request: &Value) -> Res<Value> {
        let (op, response) = self.queue.borrow_mut().pop_front().expect("unexpected RPC");
        assert_eq!(request["op"], op);
        assert_eq!(request["proof"], binding()["proof"]);
        if matches!(op, "stage" | "submit") {
            assert_eq!(request["request_id"], REQUEST);
            assert!(request.get("bundle").is_none());
        }
        response
    }
    fn transfer(&self, cwd: &Path, batch: &str, resume: bool) -> Res<()> {
        self.records.borrow_mut().push(batch.to_owned());
        let fail = self.fail_next.replace(false);
        for line in batch.lines().skip(1) {
            let words: Vec<_> = line.split(' ').collect();
            match words[0] {
                "put" => {
                    assert!(!resume && matches!(words[1], "input.json" | "eps.bin"));
                    if fail {
                        return Err("NETWORK".into());
                    }
                }
                "get" | "reget" => {
                    assert!(resume);
                    let bytes = fs::read(self.remote.path().join(words[1])).unwrap();
                    let p = cwd.join(words[2]);
                    if fail && words[1] == "e.bin" {
                        fs::write(p, &bytes[..32768]).unwrap();
                        return Err("NETWORK".into());
                    }
                    if words[0] == "get" {
                        assert!(!p.exists());
                        fs::write(p, bytes).unwrap();
                    } else {
                        let mut f = OpenOptions::new().append(true).open(p).unwrap();
                        let offset = f.metadata().unwrap().len() as usize;
                        f.write_all(&bytes[offset..]).unwrap();
                    }
                }
                _ => panic!(),
            }
        }
        Ok(())
    }
}

fn task(manifest: &Value) -> Value {
    json!({"task_id":TASK,"request_id":REQUEST,"backend_id":INSTANCE,"owner":"alice","revision":8,
    "job_id":"123","slurm":"COMPLETED","solver_exit":0,"integrity":"verified","step":160,"total":160,
    "input_sha256":manifest["input_sha256"],"eps_sha256":manifest["eps_sha256"],
    "engine":"remote.cpu","precision":"fp32"})
}

#[test]
fn proof_is_private_and_pairing_pins_login_host_version_and_instance() {
    let home = tempfile::tempdir().unwrap();
    let link = Mock::new();
    let b = binding();
    let sess = Session {
        root: home.path(),
        link: &link,
        b: &b,
    };
    let mut ssh = ssh::Ssh {
        host: "test.invalid".into(),
        port: 22,
        user: None,
        fingerprint: b["fingerprint"].as_str().unwrap().to_owned(),
    };
    bind_endpoint(&mut ssh, &b).unwrap();
    assert_eq!(ssh.user.as_deref(), Some("alice"));
    for k in ["owner", "host", "port", "fingerprint"] {
        let mut change = b.clone();
        change[k] = json!("changed");
        assert!(bind_endpoint(&mut ssh, &change).is_err())
    }
    for status in ["pending", "active"] {
        link.push("pair", json!({"status":status,"client_id":CLIENT}));
        let v = sess.dispatch("pair", json!({})).unwrap();
        assert_eq!(v["client_id"], CLIENT);
        assert_eq!(v["status"], status);
        assert!(!v.to_string().contains(string(&b["proof"]).unwrap()));
        assert!(v.get("proof").is_none());
    }
    for (k, val) in [
        ("owner", json!("bob")),
        ("backend_id", json!(new_id().unwrap())),
        ("v", json!(3)),
    ] {
        let mut bad = public(&b, "active");
        bad[k] = val;
        link.queue.borrow_mut().push_back(("list", Ok(bad)));
        assert!(sess.dispatch("list", json!({})).is_err())
    }
    link.queue
        .borrow_mut()
        .push_back(("list", Ok(json!({"v":1,"ok":false,"error":"REVOKED"}))));
    assert!(sess
        .dispatch("list", json!({}))
        .unwrap_err()
        .starts_with("REVOKED:"));
    link.check();
}

#[test]
fn gap_and_cancel_identity_never_advance_by_guessing() {
    let home = tempfile::tempdir().unwrap();
    let link = Mock::new();
    let b = binding();
    let sess = Session {
        root: home.path(),
        link: &link,
        b: &b,
    };
    let task_obj = task(&json!({"input_sha256":sha(b"x"),"eps_sha256":sha(b"y")}));
    for op in ["events", "logs"] {
        let row = |seq: u64| {
            if op == "events" {
                json!({"seq":seq,"task":task_obj})
            } else {
                json!({"seq":seq,"run_id":TASK,"id":REQUEST})
            }
        };
        link.push(op, json!({"events":[row(2),row(4)],"more":false}));
        assert_eq!(
            sess.dispatch(op, json!({"task_id":TASK,"after":1}))
                .unwrap_err(),
            GAP
        );
        link.push(op, json!({"events":[row(2),row(3),row(4)],"more":false}));
        assert!(sess.dispatch(op, json!({"task_id":TASK,"after":1})).is_ok());
    }
    assert!(sess
        .dispatch("cancel", json!({"task_id":TASK,"job_id":"123"}))
        .is_err());
    let mut foreign = task(&json!({"input_sha256":sha(b"x"),"eps_sha256":sha(b"y")}));
    foreign["owner"] = json!("bob");
    link.push("list", json!({"tasks":[foreign]}));
    assert_eq!(sess.dispatch("list", json!({})).unwrap_err(), IDENTITY);
    assert!(sess
        .dispatch("fetch", json!({"task_id":"../other"}))
        .is_err());
    link.check();
}

#[test]
fn clone_needs_matching_material_checks_and_reports_both_objects() {
    let home = tempfile::tempdir().unwrap();
    let link = Mock::new();
    let b = binding();
    let sess = Session { root: home.path(), link: &link, b: &b };
    let request = json!({"task_id":TASK,"request_id":REQUEST});
    link.push("hello", json!({"adapter_sha256":sha(b"previous adapter")}));
    assert_eq!(sess.dispatch("clone", request.clone()).unwrap_err(), ADAPTER);
    link.push("hello", json!({"adapter_sha256":sha(include_bytes!("../../../local/adapter.json"))}));
    link.queue.borrow_mut().push_back(("clone",Ok(json!({
        "v":1,"ok":false,"error":"MATERIAL_CONFLICT","detail":"o2 glass 与 o5 inset 异材重叠"
    }))));
    let reason = sess.dispatch("clone", request).unwrap_err();
    assert!(reason.starts_with("MATERIAL_CONFLICT:"));
    assert!(reason.contains("o2 glass") && reason.contains("o5 inset"));
    assert!(link.records.borrow().is_empty());
    link.check();
}

#[test]
fn upload_interruption_and_lost_ack_reuse_exact_snapshot() {
    let home = tempfile::tempdir().unwrap();
    let link = Mock::new();
    let b = binding();
    let sess = Session {
        root: home.path(),
        link: &link,
        b: &b,
    };
    let (fixture, m) = verify::tests::inert_result();
    let bundle = child(home.path(), "bundle").unwrap();
    for f in ["input.json", "eps.bin"] {
        fs::copy(fixture.path().join(f), bundle.join(f)).unwrap();
    }
    let args = json!({"bundle":"bundle","input_sha256":m["input_sha256"],
                "request_id":REQUEST,"precision":"fp32","engine":"remote.cpu"});
    let stage = || json!({"stage":format!("{BACKEND}/uploads/{}",new_id().unwrap())});
    let hello = || json!({"adapter_sha256":sha(include_bytes!("../../../local/adapter.json"))});
    link.push("hello", json!({}));
    assert_eq!(sess.dispatch("submit", args.clone()).unwrap_err(), ADAPTER);
    assert!(link.records.borrow().is_empty());
    link.push("hello", hello());
    link.push("stage", stage());
    link.fail_next.set(true);
    assert_eq!(
        sess.dispatch("submit", args.clone()).unwrap_err(),
        "NETWORK"
    );
    fs::write(bundle.join("input.json"), b"changed").unwrap();
    link.push("hello", hello());
    link.push("stage", stage());
    link.queue
        .borrow_mut()
        .push_back(("submit", Err("LOST_ACK".into())));
    assert_eq!(
        sess.dispatch("submit", args.clone()).unwrap_err(),
        "LOST_ACK"
    );
    let pending = sess.dispatch("pending", json!({})).unwrap();
    assert_eq!(pending["requests"][0]["request_id"], REQUEST);
    assert!(!pending.to_string().contains("proof"));
    let mut bad = args.clone();
    bad["precision"] = json!("fp64");
    assert_eq!(sess.dispatch("submit", bad).unwrap_err(), CONFLICT);
    link.push("hello", hello());
    link.push("stage", json!({"task":task(&m)}));
    let got = sess.dispatch("submit", args).unwrap();
    assert_eq!(got["task"]["task_id"], TASK);
    assert_eq!(sess.pending().unwrap()["requests"], json!([]));
    assert_eq!(link.records.borrow().len(), 2);
    assert_ne!(link.records.borrow()[0], link.records.borrow()[1]);
    link.check();
}

fn results(link: &mut Mock) -> Value {
    let (fixture, mut m) = verify::tests::inert_result();
    link.remote = fixture;
    m["id"] = json!(REQUEST);
    let mut task = task(&m);
    let dir = link.remote.path();
    let bundle = child(dir, "bundle").unwrap();
    fs::copy(dir.join("input.json"), bundle.join("input.json")).unwrap();
    let req = json!({"id":REQUEST,"v":2,"op":"launch","body":{"run_id":TASK,"bundle":"bundle",
        "input_sha256":m["input_sha256"],"target":{"engine":"remote.cpu","precision":"fp32"}}});
    let digest = sha(m.to_string().as_bytes());
    let exit = json!({"job_id":"123","run_id":TASK,"code":0,"launch_exit":0,"preflight_exit":0,
        "state":"exported","input_sha256":task["input_sha256"],"eps_sha256":task["eps_sha256"],
        "result_sha256":digest,"device":m["device"],"partition":"synthetic","node":"synthetic"});
    fs::write(dir.join("exit.json"), exit.to_string()).unwrap();
    fs::write(dir.join("result.json"), m.to_string()).unwrap();
    fs::write(dir.join("request.json"), req.to_string()).unwrap();
    fs::write(dir.join("stderr.log"), b"").unwrap();
    let a = json!({"id":REQUEST,"run_id":TASK,"v":2,"type":"progress","seq":1,"body":{"step":160,"total":160}});
    let b = json!({"id":REQUEST,"run_id":TASK,"v":2,"type":"state","seq":2,
                "body":{"state":"exported","manifest_sha256":digest}});
    fs::write(dir.join("worker.jsonl"), format!("{a}\n{b}\n")).unwrap();
    let mut files = json!({});
    for name in [
        "bundle/input.json",
        "e.bin",
        "z0h.bin",
        "out.e.bin",
        "out.h.bin",
        "result.json",
        "request.json",
        "exit.json",
        "stderr.log",
        "worker.jsonl",
    ] {
        let data = fs::read(dir.join(name)).unwrap();
        files[name] = json!([data.len(), sha(&data)]);
    }
    let sorted: BTreeMap<String, Value> = serde_json::from_value(files.clone()).unwrap();
    task["inventory_sha256"] = json!(sha(format!(
        "{}\n",
        serde_json::to_string(&sorted).unwrap()
    )
    .as_bytes()));
    json!({"task":task,"files":files,"dir":format!("{BACKEND}/tasks/{TASK}")})
}

#[test]
fn clean_fetch_resumes_by_byte_and_quarantines_corruption() {
    let home = tempfile::tempdir().unwrap();
    let mut link = Mock::new();
    let response = results(&mut link);
    let b = binding();
    let sess = Session {
        root: home.path(),
        link: &link,
        b: &b,
    };
    let fetch = || {
        link.push("fetch", response.clone());
        sess.dispatch("fetch", json!({"task_id":TASK}))
    };
    let base = home.path().join("backend-v1").join(INSTANCE).join(TASK);
    let verified = base.join("verified");
    let mut bad = response.clone();
    bad["files"]["../x"] = json!([0, sha(&[])]);
    link.push("fetch", bad);
    assert!(sess.dispatch("fetch", json!({"task_id":TASK})).is_err());
    let mut mismatch = response.clone();
    mismatch["files"]["e.bin"][1] = json!(sha(b"replaced"));
    link.push("fetch", mismatch);
    assert_eq!(
        sess.dispatch("fetch", json!({"task_id":TASK})).unwrap_err(),
        HASH
    );
    assert!(link.records.borrow().is_empty());
    link.fail_next.set(true);
    assert_eq!(fetch().unwrap_err(), "NETWORK");
    assert!(!verified.exists());
    assert_eq!(
        fs::metadata(base.join("partial/e.bin")).unwrap().len(),
        32768
    );
    let got = fetch().unwrap();
    assert_eq!(got["resumed_files"], 1);
    assert_eq!(got["reused_files"], 1);
    assert!(link.records.borrow()[1].contains("reget e.bin e.bin\n"));
    assert!(home
        .path()
        .join(string(&got["manifest"]).unwrap())
        .is_file());
    fetch().unwrap();
    assert_eq!(link.records.borrow().len(), 2);
    fs::write(verified.join("e.bin"), b"corrupt").unwrap();
    assert!(fetch().unwrap_err().contains("隔离"));
    assert!(!verified.exists());
    assert!(base
        .read_dir()
        .unwrap()
        .flatten()
        .any(|f| f.file_name().to_string_lossy().starts_with("quarantine-")));
    fetch().unwrap();
    assert_eq!(link.records.borrow().len(), 3);
    link.check();
}
