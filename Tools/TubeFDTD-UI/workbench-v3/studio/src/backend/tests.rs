use super::*;
use tempfile::tempdir;

fn task() -> Value {
    json!({"task_id":uuid(),"backend_id":uuid(),"request_id":uuid(),"job_id":"17",
        "engine":"remote.gpu","precision":"fp32","slurm":"RUNNING","control":"none",
        "terminal":false,"step":13,"total":128,"revision":3,"evidence":"confirmed",
        "submit_time":"2026-12-30T00:00:01","start_time":"2026-12-30T00:00:04"})
}
#[test]
fn control_pins_the_selected_attachment_and_scheduler_revision() {
    let root = tempdir().unwrap();
    let task = task();
    let args = json!({"task_id":task["task_id"]});
    let answer = json!({"task":task});
    let mut backend = Backend {
        call: Some(|_, _, _, _| panic!("must reject before SSH")),
        ..Default::default()
    };
    backend
        .update("list", &json!({}), &json!({"tasks":[task]}))
        .unwrap();
    backend.select(task.clone());
    let cancel = cancel_args(&task).unwrap();
    assert!(backend
        .start(root.path(), "cancel", cancel.clone())
        .is_err());
    backend.update("attach", &args, &answer).unwrap();
    assert!(backend.follow);
    for (k, v) in [
        ("task_id", json!(uuid())),
        ("revision", json!(1)),
        ("job_id", json!("600")),
        ("submit_time", json!("bad")),
        ("start_time", json!("bad")),
    ] {
        let mut modified = cancel.clone();
        modified[k] = v;
        assert!(backend.start(root.path(), "cancel", modified).is_err());
        assert!(backend.flight.is_none());
    }
    for (k, v) in [
        ("terminal", json!(true)),
        ("control", json!("cancel_pending")),
        ("control", json!("cancel_requested")),
        ("evidence", json!("UNKNOWN")),
    ] {
        let mut modified = task.clone();
        modified[k] = v;
        assert!(cancel_args(&modified).is_err());
    }
    backend.update("detach", &args, &answer).unwrap();
    assert!(!backend.follow && backend.attached.is_none());
    assert_eq!(backend.selected["job_id"], "17");
    assert!(backend.start(root.path(), "cancel", cancel).is_err());
    backend.disconnect();
    assert!(backend.selected.is_null() && backend.tasks.is_empty() && backend.flight.is_none());
}
#[test]
fn cursor_does_not_skip_missing_events() {
    let mut stream = Stream::default();
    stream
        .append("events", 0, &json!({"events":[{"seq":1}],"more":true}))
        .unwrap();
    assert!(stream
        .append("events", 1, &json!({"events":[{"seq":2},{"seq":4}]}))
        .is_err());
    assert_eq!(stream.seq, 1);
    assert_eq!(stream.items.len(), 1);
    stream
        .append("events", 1, &json!({"events":[{"seq":2},{"seq":3}]}))
        .unwrap();
    assert_eq!(stream.seq, 3);
    stream
        .append("logs", 0, &json!({"events":[{"seq":1}]}))
        .unwrap();
    assert_eq!(stream.seq, 1);
    assert_eq!(stream.items.len(), 1);
}
#[test]
fn form_requires_inspected_identity_and_hides_credentials() {
    let mut backend = Backend {
        call: Some(|_, _, _, _| panic!("must reject before SSH")),
        ..Default::default()
    };
    let root = tempdir().unwrap();
    assert!(backend.start(root.path(), "pair", json!({})).is_err());
    let identity = json!({"owner":"example","host":"example.org","port":22,
        "backend_id":uuid(),"fingerprint":"SHA256:fixture","proof":"never-serialized"});
    backend.update("hello", &json!({}), &identity).unwrap();
    let mut args = pair_args(&identity);
    assert!(args.get("proof").is_none());
    assert!(!backend.trace().to_string().contains("never-serialized"));
    args["owner"] = json!("unexpected");
    assert!(backend.start(root.path(), "pair", args).is_err());
}
#[test]
fn request_id_replay_and_underlying_task_are_distinct() {
    let mut backend = Backend::default();
    let task = task();
    let args = json!({"request_id":task["request_id"],"task_id":uuid()});
    backend
        .update("pending", &json!({}), &json!({"requests":[args]}))
        .unwrap();
    assert!(backend
        .update(
            "clone",
            &json!({"request_id":uuid()}),
            &json!({"task":task})
        )
        .is_err());
    assert_eq!(backend.pending.len(), 1);
    backend
        .update("clone", &args, &json!({"task":task}))
        .unwrap();
    assert!(backend.pending.is_empty());
    assert_eq!(backend.selected["task_id"], task["task_id"]);
    assert_ne!(backend.selected["task_id"], args["task_id"]);
}
#[test]
fn offline_receipt_confined_to_its_verified_directory() {
    let root = tempdir().unwrap();
    let task = task();
    let mut receipt = json!({"task_id":task["task_id"],"backend_id":task["backend_id"], "manifest":"runs/tmp/result.json"});
    assert!(receipt_path(root.path(), &receipt).is_err());
    receipt["manifest"] = json!(format!(
        "backend-v1/{}/{}/verified/result.json",
        describe(&task["backend_id"]),
        describe(&task["task_id"])
    ));
    assert!(receipt_path(root.path(), &receipt).is_ok());
    receipt["backend_id"] = json!(uuid());
    assert!(receipt_path(root.path(), &receipt).is_err());
}

struct Idle;
/// Exercise the ordinary buttons and modal instead of the audit command inbox.
/// Only the transport is a fixture. It cannot submit a job or contact SSH.
#[test]
fn pointer_flow_requires_explicit_cancel_confirmation() {
    let root = tempdir().unwrap();
    let task = task();
    write_json(&root.path().join("task.json"), &task).unwrap();
    let mut app = Studio::new(
        Box::new(Idle),
        Options {
            root: root.path().into(),
            legacy: None,
        },
        false,
    );
    app.backend.call = Some(|base, _, op, args| {
        let mut t = doc(&base.join("task.json"))?;
        let mut identity = json!({"backend_id":t["backend_id"],"host":"example.org","port":22,
            "owner":"tester","fingerprint":"SHA256:fixture","v":1,"status":"inspected"});
        match op {
            "local" => Ok(json!({"status":"unpaired"})),
            "hello" => Ok(identity),
            "pair" => {
                assert_eq!(args, pair_args(&identity));
                identity["status"] = json!("active");
                identity["client_id"] = json!(uuid());
                Ok(identity)
            }
            "capabilities" => Ok(json!({"capabilities":{"available":true}})),
            "list" => Ok(json!({"tasks":[t]})),
            "pending" => Ok(json!({"requests":[]})),
            "attach" | "detach" => {
                assert_eq!(args["task_id"], t["task_id"]);
                Ok(json!({"task":t}))
            }
            "cancel" => {
                assert_eq!(args, cancel_args(&t)?);
                write_json(&base.join("cancel.json"), &args)?;
                t["control"] = json!("cancel_requested");
                Ok(json!({"task":t}))
            }
            _ => panic!("unexpected backend op {op}"),
        }
    });
    let ctx = Context::default();
    theme::init(&ctx);
    let frame = |app: &mut Studio, events| {
        let input = RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1366., 860.))),
            ..Default::default()
        };
        ctx.run(input, |ctx| app.draw(ctx))
    };
    let click = |app: &mut Studio, label: &str| {
        frame(app, vec![]);
        let drawing = frame(app, vec![]);
        let pos = drawing
            .shapes
            .iter()
            .rev()
            .find_map(|shape| match &shape.shape {
                Shape::Text(t) if t.galley.text() == label => Some(t.pos + 0.5 * t.galley.size()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("not displayed: {label} / {}", app.backend.err));
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(app, vec![Event::PointerMoved(pos), button(true)]);
        frame(app, vec![button(false)]);
        let deadline = Instant::now() + Duration::from_secs(4);
        while app.backend.flight.is_some() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
            app.poll_backend();
        }
        assert!(app.backend.err.is_empty(), "{}", app.backend.err);
    };
    click(&mut app, "远端后端与任务 →");
    click(&mut app, "核验身份");
    click(&mut app, "配对此后端");
    click(&mut app, "确认主机、账户与后端身份");
    assert!(app.backend.online);
    assert_eq!(app.backend.tasks.len(), 1);
    click(
        &mut app,
        &format!(
            "17  ·  GPU · FP32  ·  运行中  ·  {}",
            short(&task["task_id"])
        ),
    );
    click(&mut app, "接入任务");
    click(&mut app, "断开任务");
    assert!(app.backend.attached.is_none());
    click(&mut app, "接入任务");
    click(&mut app, "取消作业");
    click(&mut app, "返回");
    assert!(!root.path().join("cancel.json").exists());
    click(&mut app, "取消作业");
    click(&mut app, "确认取消当前 Slurm 作业");
    assert_eq!(
        doc(&root.path().join("cancel.json")).unwrap(),
        cancel_args(&task).unwrap()
    );
    assert_eq!(app.backend.selected["control"], "cancel_requested");
}
impl api::Port for Idle {
    fn send(&mut self, _: String) -> Result<()> {
        panic!("unexpected local action")
    }
    fn poll(&mut self) -> Option<String> {
        None
    }
}
#[test]
fn displays_detached_and_attached_tasks_at_minimum_width() {
    let root = tempdir().unwrap();
    let mut app = Studio::new(
        Box::new(Idle),
        Options {
            root: root.path().into(),
            legacy: None,
        },
        false,
    );
    app.backend.call = Some(|_, _, _, _| panic!("drawing must not write to server"));
    let ctx = Context::default();
    theme::init(&ctx);
    let t = task();
    app.backend.identity = json!({"host":"example.org","port":22,"v":1,"backend_id":t["backend_id"],
        "owner":"tester","client_id":uuid(),"fingerprint":"SHA256:fixture","status":"active"});
    app.backend
        .update("list", &json!({}), &json!({"tasks":[t]}))
        .unwrap();
    app.backend.select(t.clone());
    app.switch(Page::Backend);
    for (w, h) in [(780., 440.), (1366., 860.)] {
        for attached in [false, true] {
            if attached {
                app.backend
                    .update(
                        "attach",
                        &json!({"task_id":t["task_id"]}),
                        &json!({"task":t}),
                    )
                    .unwrap();
            }
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(w, h))),
                ..Default::default()
            };
            let output = ctx.run(input, |ctx| app.draw(ctx));
            assert!(!output.shapes.is_empty());
            assert!(app.backend.flight.is_none());
            app.backend
                .update(
                    "detach",
                    &json!({"task_id":t["task_id"]}),
                    &json!({"task":t}),
                )
                .unwrap();
        }
    }
}
