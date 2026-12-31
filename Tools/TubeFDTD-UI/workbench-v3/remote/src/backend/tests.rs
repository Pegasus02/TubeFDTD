//! Fault injection uses inert arrays from the existing v2 decoder tests. All
//! directories are temporary. These tests never start a solver or an SSH session.
use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;

#[test]
fn cancellation_feedback_distinguishes_no_delivery_from_a_lost_reply() {
    let message = |code: &str| check_reply(&json!({"v":1, "ok":false, "error":code})).unwrap_err();
    let unsent = message("CANCEL_NOT_SENT");
    assert!(unsent.starts_with("CANCEL_NOT_SENT:") && unsent.contains("手动重试"));
    for code in ["UNKNOWN", "QUEUE_REVIEW", "STALE"] {
        assert!(!message(code).contains("手动重试"));
    }
    assert!(message("PENDING").contains("Windows"));
}

struct Mock {
    queue: RefCell<VecDeque<(&'static str, Res<Value>)>>,
    records: RefCell<Vec<String>>,
    cursors: RefCell<Vec<Value>>,
    remote: tempfile::TempDir,
    fail_next: std::cell::Cell<bool>,
}
impl Mock {
    fn new() -> Self {
        Self {
            queue: RefCell::new(VecDeque::new()),
            records: RefCell::new(vec![]),
            cursors: RefCell::new(vec![]),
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
        if op == "list" {
            self.cursors.borrow_mut().push(request["after"].clone());
        }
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
fn list_reconnects_from_start_and_validates_every_page() {
    let home = tempfile::tempdir().unwrap();
    let link = Mock::new();
    let b = binding();
    let sess = Session {
        root: home.path(),
        link: &link,
        b: &b,
    };
    let mut old = task(&json!({"input_sha256":sha(b"x"),"eps_sha256":sha(b"y")}));
    old["accepted"] = json!(1);
    let mut new = old.clone();
    new["task_id"] = json!(REQUEST);
    new["accepted"] = json!(2);
    let first = json!({"tasks":[old],"damaged":[],"next":TASK});
    link.push("list", first.clone());
    link.queue
        .borrow_mut()
        .push_back(("list", Err("NETWORK".into())));
    assert_eq!(sess.dispatch("list", json!({})).unwrap_err(), "NETWORK");
    link.push("list", first.clone());
    link.push("list", json!({"tasks":[new],"damaged":["xyz"],"next":null}));
    let response = sess.dispatch("list", json!({})).unwrap();
    assert_eq!(response["tasks"], json!([new, old]));
    assert_eq!(response["damaged"], json!(["xyz"]));
    assert_eq!(
        *link.cursors.borrow(),
        vec![Value::Null, json!(TASK), Value::Null, json!(TASK)]
    );
    link.push("list", first.clone());
    link.push("list", first.clone());
    assert_eq!(sess.dispatch("list", json!({})).unwrap_err(), PROTOCOL);
    new["owner"] = json!("someone_else");
    link.push("list", first);
    link.push("list", json!({"tasks":[new],"damaged":[],"next":null}));
    assert_eq!(sess.dispatch("list", json!({})).unwrap_err(), IDENTITY);
    link.check();
}

#[test]
fn legacy_list_and_explicit_pages_keep_status_independent() {
    let home = tempfile::tempdir().unwrap();
    let link = Mock::new();
    let b = binding();
    let sess = Session {
        root: home.path(),
        link: &link,
        b: &b,
    };
    let row = task(&json!({"input_sha256":sha(b"x"),"eps_sha256":sha(b"y")}));
    let list = |args| sess.dispatch("list", args);
    link.push("list", json!({"tasks":[row],"damaged":[]}));
    assert_eq!(list(json!({})).unwrap()["tasks"][0], row);
    assert!(list(json!({"page_size":513})).is_err());
    assert!(list(json!({"page_size":2,"after":"../x"})).is_err());
    link.push("list", json!({"tasks":[],"damaged":["bad"],"next":"bad"}));
    assert_eq!(list(json!({"page_size":1})).unwrap()["next"], "bad");
    link.push("list", json!({"tasks":[],"damaged":[],"next":null}));
    assert!(list(json!({"page_size":1,"after":"bad"})).is_ok());
    assert_eq!(link.cursors.borrow().last(), Some(&json!("bad")));
    link.push("status", json!({"task":row}));
    let got = sess.dispatch("status", json!({"task_id":TASK})).unwrap();
    assert_eq!(got["task"], row);
    link.check();
}

#[test]
fn clone_needs_matching_material_checks_and_reports_both_objects() {
    let home = tempfile::tempdir().unwrap();
    let link = Mock::new();
    let b = binding();
    let sess = Session {
        root: home.path(),
        link: &link,
        b: &b,
    };
    let request = json!({"task_id":TASK,"request_id":REQUEST});
    link.push("hello", json!({"adapter_sha256":sha(b"previous adapter")}));
    assert_eq!(
        sess.dispatch("clone", request.clone()).unwrap_err(),
        ADAPTER
    );
    link.push(
        "hello",
        json!({"adapter_sha256":sha(include_bytes!("../../../local/adapter.json"))}),
    );
    link.queue.borrow_mut().push_back((
        "clone",
        Ok(json!({
            "v":1,"ok":false,"error":"MATERIAL_CONFLICT","detail":"o2 glass 与 o5 inset 异材重叠"
        })),
    ));
    let reason = sess.dispatch("clone", request).unwrap_err();
    assert!(reason.starts_with("MATERIAL_CONFLICT:"));
    assert!(reason.contains("o2 glass") && reason.contains("o5 inset"));
    assert!(link.records.borrow().is_empty());
    link.check();
}

#[test]
fn input_rejection_is_local_only_before_the_first_intent() {
    let home = tempfile::tempdir().unwrap();
    let link = Mock::new();
    let b = binding();
    let sess = Session {
        root: home.path(),
        link: &link,
        b: &b,
    };
    let (fixture, _) = verify::tests::inert_result();
    let bundle = child(home.path(), "bundle").unwrap();
    let mut input = strict(&fs::read(fixture.path().join("input.json")).unwrap()).unwrap();
    input["physics"]["source"]["amplitude_v_m"] = json!(1e-40);
    let bytes = serde_json::to_vec(&input).unwrap();
    fs::write(bundle.join("input.json"), &bytes).unwrap();
    fs::copy(fixture.path().join("eps.bin"), bundle.join("eps.bin")).unwrap();
    let args = json!({"bundle":"bundle","input_sha256":sha(&bytes),
        "request_id":REQUEST,"precision":"fp32","engine":"remote.cpu"});
    // Mock has no expected RPC, including hello.
    let reason = sess.dispatch("submit", args.clone()).unwrap_err();
    assert!(reason.starts_with("LOCAL_INPUT/BAD_GRID:"));
    assert_eq!(sess.pending().unwrap()["requests"], json!([]));
    assert!(link.records.borrow().is_empty());
    for code in ["LOCAL_INPUT", "LOCAL_INPUT/BAD_GRID", "BAD_GRID"] {
        let error = check_reply(&json!({"v":1,"ok":false,"error":code})).unwrap_err();
        assert!(!error.starts_with("LOCAL_INPUT/"));
    }

    // The same bytes in a pending snapshot could already have been submitted.
    let requests = child(&sess.base().unwrap(), "requests").unwrap();
    let dir = child(&requests, REQUEST).unwrap();
    let mut intent = args.clone();
    intent["op"] = json!("submit");
    persist(&dir, "intent.json", &intent).unwrap();
    for file in ["input.json", "eps.bin"] {
        fs::copy(bundle.join(file), dir.join(file)).unwrap();
    }
    link.push(
        "hello",
        json!({"adapter_sha256":sha(include_bytes!("../../../local/adapter.json"))}),
    );
    link.push("list", json!({"tasks":[],"damaged":[]}));
    let replay = sess.dispatch("submit", args).unwrap_err();
    assert!(replay.starts_with("BAD_GRID:"));
    assert_eq!(sess.pending().unwrap()["requests"], json!([intent]));
    assert!(link.records.borrow().is_empty());
    link.check();
}

#[test]
fn legacy_pending_input_rejection_recovers_only_the_matching_remote_task() {
    let home = tempfile::tempdir().unwrap();
    let link = Mock::new();
    let b = binding();
    let sess = Session {
        root: home.path(),
        link: &link,
        b: &b,
    };
    let (fixture, mut manifest) = verify::tests::inert_result();
    let mut input = strict(&fs::read(fixture.path().join("input.json")).unwrap()).unwrap();
    input["physics"]["monitors"][0]["id"] = json!("fixture_only");
    let bytes = serde_json::to_vec(&input).unwrap();
    manifest["input_sha256"] = json!(sha(&bytes));
    let args = json!({"bundle":"bundle","input_sha256":sha(&bytes),
        "request_id":REQUEST,"precision":"fp32","engine":"remote.cpu"});
    let requests = child(&sess.base().unwrap(), "requests").unwrap();
    let dir = child(&requests, REQUEST).unwrap();
    let mut intent = args.clone();
    intent["op"] = json!("submit");
    persist(&dir, "intent.json", &intent).unwrap();
    fs::write(dir.join("input.json"), bytes).unwrap();
    fs::copy(fixture.path().join("eps.bin"), dir.join("eps.bin")).unwrap();
    let mut matching = task(&manifest);
    matching["parent"] = json!("");
    let replay = |tasks: Value| {
        link.push(
            "hello",
            json!({"adapter_sha256":sha(include_bytes!("../../../local/adapter.json"))}),
        );
        link.push("list", json!({"tasks":tasks,"damaged":[]}));
        sess.dispatch("submit", args.clone())
    };
    let mut wrong = matching.clone();
    wrong["eps_sha256"] = json!(sha(b"other"));
    assert_eq!(replay(json!([wrong])).unwrap_err(), CONFLICT);
    let mut duplicate = matching.clone();
    duplicate["task_id"] = json!(CLIENT);
    assert_eq!(replay(json!([matching, duplicate])).unwrap_err(), CONFLICT);
    wrong = matching.clone();
    wrong["parent"] = json!(CLIENT);
    assert_eq!(replay(json!([wrong])).unwrap_err(), CONFLICT);
    assert!(!dir.join("receipt.json").exists());
    let recovered = replay(json!([matching])).unwrap();
    check_reply(&recovered).unwrap();
    assert_eq!(
        recovered,
        json!({"ok":true,"v":1,"owner":"alice","backend_id":INSTANCE,"task":matching})
    );
    assert_eq!(
        strict(&fs::read(dir.join("receipt.json")).unwrap()).unwrap(),
        matching
    );
    assert_eq!(sess.pending().unwrap()["requests"], json!([]));
    assert!(link.records.borrow().is_empty());
    link.check();
}

#[test]
fn reserved_cad_asset_stops_before_intent_but_preserves_legacy_reconciliation() {
    let home = tempfile::tempdir().unwrap();
    let link = Mock::new();
    let b = binding();
    let sess = Session {
        root: home.path(),
        link: &link,
        b: &b,
    };
    let (fixture, mut manifest) = verify::tests::inert_result();
    let bundle = child(home.path(), "bundle").unwrap();
    let mut input = strict(&fs::read(fixture.path().join("input.json")).unwrap()).unwrap();
    input["assets_sha256"] = json!({"fixture_only":sha(b"mesh")});
    let bytes = serde_json::to_vec(&input).unwrap();
    manifest["input_sha256"] = json!(sha(&bytes));
    fs::write(bundle.join("input.json"), bytes).unwrap();
    fs::copy(fixture.path().join("eps.bin"), bundle.join("eps.bin")).unwrap();
    let requests = child(&sess.base().unwrap(), "requests").unwrap();
    let dir = requests.join(REQUEST);
    let args = json!({"bundle":"bundle","input_sha256":manifest["input_sha256"],
        "request_id":REQUEST,"precision":"fp32","engine":"remote.cpu"});
    // No RPC is queued. Even a hello or a stage request would fail the test.
    for (engine, precision) in [
        ("remote.cpu", "fp32"),
        ("remote.cpu", "fp64"),
        ("remote.gpu", "fp32"),
    ] {
        let mut fresh = args.clone();
        fresh["engine"] = json!(engine);
        fresh["precision"] = json!(precision);
        for _ in 0..2 {
            let reason = sess.dispatch("submit", fresh.clone()).unwrap_err();
            assert!(
                reason.starts_with("LOCAL_INPUT/UNSUPPORTED:") && reason.contains("fixture_only")
            );
            assert!(!dir.exists());
        }
    }
    assert_eq!(sess.pending().unwrap()["requests"], json!([]));

    // Simulate a prior client's pending request with the exact same bytes.
    fs::create_dir(&dir).unwrap();
    let mut intent = args.clone();
    intent["op"] = json!("submit");
    persist(&dir, "intent.json", &intent).unwrap();
    for file in ["input.json", "eps.bin"] {
        fs::copy(bundle.join(file), dir.join(file)).unwrap();
    }
    let mut matching = task(&manifest);
    matching["parent"] = json!("");
    let replay = |tasks: Value| {
        link.push(
            "hello",
            json!({"adapter_sha256":sha(include_bytes!("../../../local/adapter.json"))}),
        );
        link.push("list", json!({"tasks":tasks,"damaged":[],"next":null}));
        sess.dispatch("submit", args.clone())
    };
    assert!(replay(json!([])).unwrap_err().starts_with("UNSUPPORTED:"));
    assert_eq!(sess.pending().unwrap()["requests"], json!([intent]));
    let recovered = replay(json!([matching])).unwrap();
    assert_eq!(
        recovered,
        json!({"ok":true,"v":1,"owner":"alice","backend_id":INSTANCE,"task":matching})
    );
    assert_eq!(sess.pending().unwrap()["requests"], json!([]));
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
