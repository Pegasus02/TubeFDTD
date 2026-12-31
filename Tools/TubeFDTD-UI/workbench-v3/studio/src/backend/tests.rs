use super::*;
use tempfile::tempdir;

fn task() -> Value {
    json!({"task_id":uuid(),"backend_id":uuid(),"request_id":uuid(),"job_id":"17",
        "engine":"remote.gpu","precision":"fp32","slurm":"RUNNING","control":"none",
        "terminal":false,"live":true,"step":13,"total":128,"revision":3,"evidence":"confirmed",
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
        .update("list", &json!({}), &json!({"tasks":[task]}), true)
        .unwrap();
    backend.select(task.clone());
    let cancel = cancel_args(&task).unwrap();
    assert!(backend
        .start(root.path(), "cancel", cancel.clone())
        .is_err());
    backend.update("attach", &args, &answer, true).unwrap();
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
        ("live", json!(false)),
        ("live", Value::Null),
        ("slurm", json!("COMPLETING")),
        ("slurm", json!("UNKNOWN")),
        ("control", json!("cancel_pending")),
        ("control", json!("cancel_requested")),
        ("evidence", json!("UNKNOWN")),
    ] {
        let mut modified = task.clone();
        modified[k] = v;
        assert!(cancel_args(&modified).is_err());
    }
    backend.update("detach", &args, &answer, true).unwrap();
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
    assert!(stream
        .append("events", 0, &json!({"events":[{"seq":2}]}))
        .is_err());
    assert_eq!(stream.kind, "logs");
    assert_eq!(stream.seq, 1);
    stream.seq = u64::MAX;
    assert!(stream
        .append("logs", u64::MAX, &json!({"events":[{}]}))
        .is_err());
    assert_eq!(stream.seq, u64::MAX);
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
    backend
        .update("hello", &json!({}), &identity, true)
        .unwrap();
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
        .update("pending", &json!({}), &json!({"requests":[args]}), true)
        .unwrap();
    assert!(backend
        .update(
            "clone",
            &json!({"request_id":uuid()}),
            &json!({"task":task}),
            true,
        )
        .is_err());
    assert_eq!(backend.pending.len(), 1);
    backend
        .update("clone", &args, &json!({"task":task}), true)
        .unwrap();
    assert!(backend.pending.is_empty());
    assert_eq!(backend.selected["task_id"], task["task_id"]);
    assert_ne!(backend.selected["task_id"], args["task_id"]);
}
#[test]
fn foreign_or_stale_tasks_never_replace_the_selection_or_acknowledge_a_request() {
    let t = task();
    let mut b = Backend {
        identity: json!({"backend_id":t["backend_id"]}),
        selected: t.clone(),
        tasks: vec![t.clone()],
        ..Default::default()
    };
    let mut older = t.clone();
    older["revision"] = json!(2);
    let mut foreign = t.clone();
    foreign["backend_id"] = json!(uuid());
    for list in [json!([older]), json!([foreign]), json!([t, t])] {
        assert!(b
            .update("list", &json!({}), &json!({"tasks":list}), true)
            .is_err());
        assert_eq!(b.tasks, vec![t.clone()]);
        assert_eq!(b.selected, t);
    }
    let retry = json!({"request_id":t["request_id"]});
    b.pending.push(retry.clone());
    assert!(b
        .update("submit", &retry, &json!({"task":foreign}), true)
        .is_err());
    assert_eq!(b.pending, vec![retry]);
}

#[test]
fn late_replies_refresh_history_without_reselecting_a_task() {
    let first = task();
    let mut selected = task();
    selected["backend_id"] = first["backend_id"].clone();
    let (tx, rx) = mpsc::channel();
    let mut b = Backend {
        identity: json!({"backend_id":first["backend_id"]}),
        selected: selected.clone(),
        flight: Some(Flight {
            op: "submit".into(),
            args: json!({"request_id":first["request_id"]}),
            rx,
            foreground: true,
        }),
        ..Default::default()
    };
    // Switch away and return before the outstanding remote request completes.
    assert!(b.receive(false).is_none());
    tx.send(Ok(json!({"task":first}))).unwrap();
    let (flight, result) = b.receive(true).unwrap();
    assert!(!flight.foreground);
    b.update(
        &flight.op,
        &flight.args,
        &result.unwrap(),
        flight.foreground,
    )
    .unwrap();
    assert_eq!(b.selected, selected);
    assert_eq!(b.tasks, vec![first]);
}

#[test]
fn canceled_requests_use_the_same_status_labels_in_both_panels() {
    for kind in ["cancel_pending", "cancel_requested"] {
        assert_eq!(state(&json!(kind)), state(&json!(kind.to_uppercase())));
    }
    for name in ["IDLE", "SUBMIT_FAILED", "UNKNOWN", "CANCEL_REQUESTED"] {
        assert_ne!(state(&json!(name)), name);
    }
}

#[test]
fn terminal_outcome_supersedes_cancel_history_in_task_details() {
    let root = tempdir().unwrap();
    let mut app = Studio::new(
        Box::new(Idle),
        Options {
            root: root.path().into(),
            legacy: None,
        },
        false,
    );
    let ctx = Context::default();
    theme::init(&ctx);
    let render = |app: &mut Studio| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1366., 860.))),
            ..Default::default()
        };
        let output = ctx.run(input, |ctx| {
            CentralPanel::default().show(ctx, |ui| app.backend_page(ui));
        });
        let mut text = String::new();
        for shape in output.shapes {
            if let Shape::Text(t) = shape.shape {
                text.push_str(t.galley.text());
                text.push('\n');
            }
        }
        text
    };
    for (control, outcome, label, integrity) in [
        ("cancel_requested", "CANCELLED", "已取消", "unavailable"),
        ("cancel_requested", "COMPLETED", "已完成", "verified"),
        ("cancel_pending", "FAILED", "失败", "unavailable"),
    ] {
        let mut t = task();
        t["control"] = json!(control);
        let args = json!({"task_id":t["task_id"]});
        app.backend
            .update("attach", &args, &json!({"task":t}), true)
            .unwrap();
        let active = render(&mut app);
        assert!(active.contains(&state(&t["control"])), "{active}");
        assert!(app.backend.follow);
        assert!(cancel_args(&t).is_err());

        t["revision"] = json!(4);
        t["slurm"] = json!(outcome);
        t["integrity"] = json!("pending");
        app.backend
            .update("status", &args, &json!({"task":t}), true)
            .unwrap();
        let waiting = render(&mut app);
        assert!(waiting.contains("调度 等待最终记账"), "{waiting}");
        assert!(waiting.contains("自动刷新") && waiting.contains(&state(&t["control"])));
        assert!(app.backend.follow && !can_fetch(&t) && cancel_args(&t).is_err());

        t["terminal"] = json!(true);
        t["live"] = json!(false);
        t["revision"] = json!(5);
        t["integrity"] = json!(integrity);
        if outcome == "CANCELLED" {
            t["error"] = json!("CANCELLED");
        }
        app.backend
            .update("status", &args, &json!({"task":t}), true)
            .unwrap();
        let ended = render(&mut app);
        assert!(ended.contains(&format!("调度 {label}")), "{ended}");
        assert!(!ended.contains("等待终态") && !ended.contains("取消回执待核实"));
        assert!(!ended.contains("自动刷新") && !ended.contains("等待最终记账"));
        assert!(!ended.contains("后端诊断  ·  CANCELLED"));
        assert_eq!(can_fetch(&t), outcome == "COMPLETED");
        assert!(!app.backend.follow);
        assert_eq!(app.backend.selected, t);
        assert_eq!(app.backend.tasks[0], t);
        assert!(cancel_args(&t).is_err());
    }
}

#[test]
fn automatic_refresh_waits_for_final_accounting_of_the_same_job() {
    let root = tempdir().unwrap();
    let mut app = Studio::new(
        Box::new(Idle),
        Options {
            root: root.path().into(),
            legacy: None,
        },
        false,
    );
    app.page = Page::Backend;
    app.backend.call = Some(|base, _, op, args| {
        assert_eq!(op, "status");
        let row = doc(&base.join("accounted.json"))?;
        assert_eq!(args["task_id"], row["task_id"]);
        Ok(json!({"task":row}))
    });
    let mut row = task();
    row["job_id"] = json!("42");
    let args = json!({"task_id":row["task_id"]});
    let cancel = cancel_args(&row).unwrap();
    app.backend
        .update("attach", &args, &json!({"task":row}), true)
        .unwrap();
    row["slurm"] = json!("COMPLETED");
    row["revision"] = json!(4);
    row["exit"] = json!("");
    row["integrity"] = json!("pending");
    app.backend
        .update("status", &args, &json!({"task":row}), true)
        .unwrap();
    assert!(app.backend.follow && app.backend.next.is_some());
    assert!(!finished(&row) && !can_fetch(&row) && cancel_args(&row).is_err());
    assert!(app.backend.start(root.path(), "cancel", cancel).is_err());
    assert!(app
        .backend
        .start(root.path(), "fetch", args.clone())
        .is_err());
    assert!(app.backend.flight.is_none());

    row["terminal"] = json!(true);
    row["live"] = json!(false);
    row["revision"] = json!(5);
    row["exit"] = json!("0:0");
    row["integrity"] = json!("verified");
    write_json(&root.path().join("accounted.json"), &row).unwrap();
    app.backend.next = Some(Instant::now());
    app.poll_backend();
    assert_eq!(app.backend.flight.as_ref().unwrap().op, "status");
    let deadline = Instant::now() + Duration::from_secs(4);
    while app.backend.flight.is_some() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
        app.poll_backend();
    }
    assert_eq!(app.backend.selected, row);
    assert!(!app.backend.follow && can_fetch(&row));
    app.backend.next = Some(Instant::now());
    app.poll_backend();
    assert!(app.backend.flight.is_none());
}

#[test]
fn provisional_status_respects_manual_pause_and_task_switch() {
    let mut b = Backend::default();
    let mut first = task();
    first["slurm"] = json!("COMPLETED");
    let args = json!({"task_id":first["task_id"]});
    b.update("attach", &args, &json!({"task":first}), true)
        .unwrap();
    assert!(b.follow);
    b.follow = false;
    b.update("status", &args, &json!({"task":first}), true)
        .unwrap();
    assert!(!b.follow);
    b.follow = true;
    let mut other = task();
    other["backend_id"] = first["backend_id"].clone();
    b.select(other.clone());
    assert!(!b.follow);
    b.update("status", &args, &json!({"task":first}), false)
        .unwrap();
    assert_eq!(b.selected, other);
    assert!(!b.follow);
}

#[test]
fn fetching_requires_a_verified_final_completion_even_on_the_reply() {
    let mut b = Backend::default();
    let mut row = task();
    let args = json!({"task_id":row["task_id"]});
    for (flag, slurm, integrity) in [
        (json!(false), "COMPLETED", "verified"),
        (Value::Null, "COMPLETED", "verified"),
        (json!("true"), "COMPLETED", "verified"),
        (json!(true), "COMPLETED", "pending"),
        (json!(true), "COMPLETED", "failed"),
        (json!(true), "CANCELLED", "verified"),
    ] {
        row["terminal"] = flag;
        row["slurm"] = json!(slurm);
        row["integrity"] = json!(integrity);
        assert!(!can_fetch(&row));
        assert!(b
            .update("fetch", &args, &json!({"task":row}), true)
            .is_err());
        assert!(b.tasks.is_empty());
    }
    row["slurm"] = json!("COMPLETED");
    row["terminal"] = json!(true);
    row["integrity"] = json!("verified");
    row["live"] = json!(false);
    b.update("fetch", &args, &json!({"task":row}), true)
        .unwrap();
    assert!(can_fetch(&b.selected));
    row.as_object_mut().unwrap().remove("terminal");
    assert!(can_fetch(&row));
}

#[test]
fn legacy_terminal_states_stop_tracking_without_a_terminal_flag() {
    for status in [
        "CANCELLED",
        "COMPLETED",
        "TIMEOUT",
        "FAILED",
        "NODE_FAIL",
        "OUT_OF_MEMORY",
        "PREEMPTED",
        "BOOT_FAIL",
        "DEADLINE",
        "REVOKED",
        "NOT_SUBMITTED",
    ] {
        let row = json!({"slurm":status,"control":"cancel_requested"});
        assert!(finished(&row));
        assert_ne!(state(&row["slurm"]), status);
    }
    for status in ["PENDING", "RUNNING", "COMPLETING", "UNKNOWN"] {
        let row = json!({"slurm":status,"control":"cancel_pending"});
        assert!(!finished(&row));
    }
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
            "attach" | "detach" | "status" => {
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
    #[cfg(windows)]
    {
        click(&mut app, "大规模求解");
        assert!(app.backend.large.selected);
        click(&mut app, "提交短轴整圆");
        assert!(!app.backend.large.confirming());
        click(&mut app, "普通工程");
        assert!(!app.backend.large.selected);
    }
    click(&mut app, "核验身份");
    click(&mut app, "配对此后端");
    click(&mut app, "确认主机、账户与后端身份");
    assert!(app.backend.online);
    assert_eq!(app.backend.tasks.len(), 1);
    app.backend.lookup = describe(&task["task_id"]);
    click(&mut app, "按编号查询");
    assert_eq!(app.backend.selected["task_id"], task["task_id"]);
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
    click(&mut app, "确认取消当前作业");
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
        .update("list", &json!({}), &json!({"tasks":[t]}), true)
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
                        true,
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
                    true,
                )
                .unwrap();
        }
    }
}

#[test]
fn submission_uses_scheduler_precision_and_remote_limits() {
    use capabilities::{Modes, Target::*};
    let caps = json!({"scheduler":"windows-local", "slurm_managed":false, "available":true,
        "cpu":["fp64"], "gpu":[], "reserved_gpu":false});
    assert_eq!(
        capabilities::queue_labels(&caps),
        ("Windows 单槽队列", "并发槽位")
    );
    assert_eq!(
        capabilities::queue_labels(&json!({"reserved_gpu":true,"partition":"example"})),
        ("Slurm 资源", "卡配额")
    );
    assert_eq!(Modes::read(&caps).select(None, false), Some(Cpu64));
    let mut model = demo()["physics"].clone();
    model["steps"] = json!(100_000);
    assert!(Cpu64.submission_ready(&caps, &model).is_ok());
    assert!(Cpu32.submission_ready(&caps, &model).is_err());
    assert!(Gpu32.submission_ready(&caps, &model).is_err());
    assert!(Cpu64.submission_ready(&Value::Null, &model).is_err());
    for n in [0, 100_001] {
        model["steps"] = json!(n);
        assert!(Cpu64.submission_ready(&caps, &model).is_err());
    }
    model["steps"] = json!(1);
    model["grid"]["shape"] = json!([1024, 1024, 1024]);
    assert!(Cpu64.submission_ready(&caps, &model).is_err());
    model["grid"]["shape"] = json!([u64::MAX, 2, 2]);
    assert!(Cpu64.submission_ready(&caps, &model).is_err());
}

#[test]
fn submission_and_clone_only_offer_supported_precisions() {
    use capabilities::{Modes, Target, Target::*};
    let mut caps = json!({"available":true,"cpu":["fp32","fp64"],"gpu":["fp64"]});
    let mut t = task();
    t["precision"] = json!("fp64");
    assert_eq!(capabilities::precisions(&caps, "gpu"), "不可用");
    assert_eq!(Modes::read(&caps).select(None, true), Some(Cpu64));
    assert_eq!(Modes::read(&caps).select(None, false), Some(Cpu32));
    assert!(!Target::can_clone(&caps, &t));
    t["engine"] = json!("remote.cpu");
    assert!(Target::can_clone(&caps, &t));
    caps["available"] = json!(false);
    assert!(!Target::can_clone(&caps, &t));
    let only_gpu = json!({"available":true, "gpu":["fp32"]});
    assert_eq!(Modes::read(&only_gpu).select(None, false), Some(Gpu32));
    assert_eq!(capabilities::precisions(&only_gpu, "cpu"), "待刷新");
    assert_eq!(capabilities::queue_labels(&only_gpu), ("后端资源", "配额"));
}

#[test]
fn resource_refresh_preserves_target_and_blocks_unavailable_combinations() {
    use capabilities::{Modes, Target::*};
    let model = &demo()["physics"];
    let all = json!({"available":true,"cpu":["fp32","fp64"],"gpu":["fp32"]});
    assert_eq!(Modes::read(&Value::Null).select(None, false), None);
    assert_eq!(Modes::read(&all).select(None, false), Some(Gpu32));
    for (chosen, changed) in [
        (Gpu32, json!({"available":true,"cpu":["fp32","fp64"]})),
        (Cpu32, json!({"available":true,"gpu":["fp32"]})),
        (Cpu64, json!({"available":true,"cpu":["fp32"]})),
        (Cpu32, json!({"available":true,"cpu":["fp64"]})),
    ] {
        let selected = Some(chosen);
        for (caps, ready) in [(&Value::Null, false), (&changed, false), (&all, true)] {
            assert_eq!(Modes::read(caps).select(selected, true), selected);
            assert_eq!(chosen.submission_ready(caps, model).is_ok(), ready);
        }
    }
}

#[test]
fn windows_queue_distinguishes_isolation_from_dispatch_pause() {
    use capabilities::queue_notice;
    assert_eq!(queue_notice(&json!({"scheduler":"slurm"})), None);
    let mut caps = json!({"scheduler":"windows-local","available":true,
        "damaged_count":42,"damaged":["old"],"blocked_count":0,"blocked":[]});
    let warning = queue_notice(&caps).unwrap();
    assert!(warning.contains("42 条") && warning.contains("old") && warning.contains("已结束"));
    caps["available"] = json!(false);
    caps["reason"] = json!("QUEUE_REVIEW review");
    caps["blocked"] = json!(["review"]);
    caps["blocked_count"] = json!(2);
    let warning = queue_notice(&caps).unwrap();
    assert!(warning.contains("2 条") && warning.contains("review") && warning.contains("暂停派发"));
}

#[test]
fn remote_preflight_rejects_local_only_monitor_names() {
    use capabilities::Target::Cpu32;
    let caps = json!({"available":true,"cpu":["fp32"]});
    let mut model = demo()["physics"].clone();
    for id in ["COM0", "LpT0", "com1", "LPT9", "Nul", "../out"] {
        model["monitors"][0]["id"] = json!(id);
        let error = Cpu32.submission_ready(&caps, &model).unwrap_err();
        assert!(error.contains("监视面 ID"));
    }
    model["monitors"][0]["id"] = json!("COM10");
    assert!(Cpu32.submission_ready(&caps, &model).is_ok());
    let mut alias = model["monitors"][0].clone();
    alias["id"] = json!("com10");
    model["monitors"].as_array_mut().unwrap().push(alias);
    assert!(Cpu32.submission_ready(&caps, &model).is_err());
}

#[test]
fn remote_confirmation_reserves_only_the_exact_fixture_marker() {
    use capabilities::Target::*;
    let caps = json!({"available":true,"cpu":["fp32","fp64"],"gpu":["fp32"]});
    let mut model = demo()["physics"].clone();
    let plane = model["monitors"][0].clone();
    model["monitors"] = json!([plane, plane]);
    model["monitors"][0]["id"] = json!("first");
    for name in ["sample", "fixture_only", "Fixture_only", "fixture_ok"] {
        let id = json!(name);
        // Existing projects and historical file names remain readable.
        assert!(crate::editor::valid_monitor_id(&id, false));
        assert!(crate::editor::valid_monitor_id(&id, true));
        model["monitors"][1]["id"] = id;
        for target in [Cpu32, Cpu64, Gpu32] {
            let ready = target.submission_ready(&caps, &model);
            if name == "fixture_only" {
                assert!(ready.unwrap_err().contains("fixture_only"));
            } else {
                ready.unwrap();
            }
        }
    }
}

#[test]
fn confirmation_uses_asset_keys_from_the_verified_prepared_input() {
    use capabilities::Target::*;
    let caps = json!({"available":true,"cpu":["fp32","fp64"],"gpu":["fp32"]});
    let mut physics = preview_physics();
    physics["grid"] = json!({"shape":[1,1,1],"pitch_nm":[50,50,50],"origin_nm":[0,0,0]});
    for (kind, name, blocked) in [
        ("mesh", "lower", false),
        ("mesh", "fixture_only", true),
        ("mesh", "Fixture_only", false),
        ("mesh", "fixture_ok", false),
        ("box", "fixture_only", false),
    ] {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let scene = json!({"physics":physics,"materials":[{"id":"air","eps_r":1.0}],
            "nodes":[{"kind":kind,"id":name}]});
        let snapshot = serde_json::to_vec(&scene).unwrap();
        immutable(&root.join("project.json"), &snapshot).unwrap();
        let mut preview = physics["grid"].clone();
        preview["materials"] = json!(["air"]);
        for key in ["center", "Ex", "Ey", "Ez"] {
            preview[key] = json!("air.bin");
        }
        immutable(&root.join("air.bin"), &0_u32.to_le_bytes()).unwrap();
        write_json(&root.join("preview.json"), &preview).unwrap();
        let eps = 1.0_f32.to_le_bytes().repeat(3);
        let mut assets = json!({});
        if kind == "mesh" {
            assets[name] = json!(sha(b"mesh"));
        }
        let input = json!({"physics":physics,"scene_sha256":sha(&snapshot),
            "eps":{"sha256":sha(&eps)},"assets_sha256":assets});
        let raw = serde_json::to_vec(&input).unwrap();
        immutable(&root.join("bundle/input.json"), &raw).unwrap();
        immutable(&root.join("bundle/eps.bin"), &eps).unwrap();
        let meta = json!({"preview":"preview.json","bundle":"bundle",
            "input_sha256":sha(&raw),"eps_sha256":sha(&eps)});
        let prepared = Prepared::load(root, &scene, "project.json", &meta).unwrap();
        assert_eq!(prepared.assets_sha256, assets);
        for target in [Cpu32, Cpu64, Gpu32] {
            let ready = target.prepared_submission_ready(&caps, &physics, &prepared.assets_sha256);
            if blocked {
                let reason = ready.unwrap_err();
                assert!(
                    reason.contains("CAD")
                        && reason.contains("fixture_only")
                        && reason.contains("改名")
                );
            } else {
                ready.unwrap();
            }
        }
    }
}

#[test]
fn submission_checks_both_source_kinds_before_confirmation() {
    use capabilities::Target::*;
    let caps = json!({"available":true,"cpu":["fp32","fp64"],"gpu":["fp32"]});
    let mut model = demo()["physics"].clone();
    let min = f32::MIN_POSITIVE as f64;
    let max = f32::MAX as f64;
    for (kind, field) in [
        ("soft_point", "amplitude_v_m"),
        ("electric_dipole", "moment_cm"),
    ] {
        model["source"] = json!({"kind":kind});
        for (magnitude, normal) in [
            (f64::from_bits(1), false),
            (1e-40, false),
            (min.next_down(), false),
            (min, true),
            (max, true),
            (max.next_up(), false),
            (f64::MAX, false),
        ] {
            for value in [magnitude, -magnitude] {
                model["source"][field] = json!(value);
                assert!(Cpu64.submission_ready(&caps, &model).is_ok());
                for target in [Cpu32, Gpu32] {
                    let ready = target.submission_ready(&caps, &model);
                    assert_eq!(ready.is_ok(), normal, "{target:?} {kind} {value:e}");
                    if !normal {
                        assert!(ready.unwrap_err().contains("FP32"));
                    }
                }
            }
        }
        for invalid in [json!(0), json!(-0.0), json!(true), json!("1"), Value::Null] {
            model["source"][field] = invalid;
            for target in [Cpu32, Cpu64, Gpu32] {
                assert!(target.submission_ready(&caps, &model).is_err());
            }
        }
    }
}

fn preview_physics() -> Value {
    json!({"steps":1,"grid":{"shape":[8,8,8]},
        "source":{"kind":"soft_point","amplitude_v_m":1.0},
        "monitors":[{"id":"out","region":[[0,1,1],[0,1,1],[0,1,1]],"frequencies_hz":[1.0]}]})
}

#[test]
fn cuda_launch_limits_apply_only_to_gpu_x_and_y() {
    use capabilities::Target::*;
    let caps = json!({"available":true,"cpu":["fp32","fp64"],"gpu":["fp32"]});
    let mut model = preview_physics();
    for (shape, ok) in [
        ([131_070, 3, 3], true),
        ([131_071, 3, 3], false),
        ([1, 262_140, 1], true),
        ([1, 262_141, 1], false),
        ([1, 1, 262_141], true),
    ] {
        model["grid"]["shape"] = json!(shape);
        let ready = Gpu32.submission_ready(&caps, &model);
        assert_eq!(ready.is_ok(), ok, "{shape:?}");
        if !ok {
            assert!(ready.unwrap_err().contains("CUDA"));
        }
        assert!(Cpu32.submission_ready(&caps, &model).is_ok());
    }
    // Keep the CPU FP64 check below its separate 31 MiB output limit.
    for shape in [[131_071, 1, 1], [1, 262_141, 1]] {
        model["grid"]["shape"] = json!(shape);
        assert!(Cpu64.submission_ready(&caps, &model).is_ok());
    }
}

#[test]
fn manifest_budget_warns_before_confirmation_and_rejects_only_certain_overflow() {
    use capabilities::Target::Cpu64;
    let caps = json!({"available":true,"cpu":["fp64"]});
    let mut p = preview_physics();
    let mut plane = p["monitors"][0].clone();
    let frequencies = |count| Value::Array(vec![json!(100_000_000_000_000_u64); count]);
    assert_eq!(Cpu64.submission_ready(&caps, &p).unwrap(), None);
    p["monitors"][0]["frequencies_hz"] = frequencies(50_000);
    assert!(Cpu64.submission_ready(&caps, &p).unwrap().is_some());
    // Python emits .0 on whole floats, unlike integer tokens.
    p["monitors"][0]["frequencies_hz"] = Value::Array(vec![json!(1.0e14); 50_000]);
    assert!(Cpu64.submission_ready(&caps, &p).is_err());
    // Include descriptors and kernel filenames, not just digest values.
    for (n, allowed) in [
        (52_000, true),
        (52_380, false),
        (52_381, false),
        (52_406, false),
    ] {
        p["monitors"][0]["frequencies_hz"] = frequencies(n);
        assert_eq!(Cpu64.submission_ready(&caps, &p).is_ok(), allowed);
    }
    p["monitors"][0]["frequencies_hz"] = frequencies(60_000);
    assert!(Cpu64
        .submission_ready(&caps, &p)
        .unwrap_err()
        .contains("1 MiB"));
    p["monitors"][0]["frequencies_hz"] = frequencies(30_000);
    plane["id"] = json!("second");
    plane["frequencies_hz"] = frequencies(30_000);
    p["monitors"].as_array_mut().unwrap().push(plane);
    assert!(Cpu64
        .submission_ready(&caps, &p)
        .unwrap_err()
        .contains("1 MiB"));
}

#[test]
fn multi_plane_manifest_counts_ids_and_distinguishes_uncertain_flux() {
    use capabilities::Target::Cpu64;
    let caps = json!({"available":true,"cpu":["fp64"]});
    let mut p = preview_physics();
    let plane = p["monitors"][0].clone();
    let mut assess = |n, width: usize| {
        let mut m = plane.clone();
        m["frequencies_hz"] = Value::Array(vec![json!(100_000_000_000_000_u64); n]);
        p["monitors"] = Value::Array(
            (0..64)
                .map(|i| {
                    m["id"] = json!(format!("m{:0digits$}", i, digits = width - 1));
                    m.clone()
                })
                .collect(),
        );
        Cpu64.submission_ready(&caps, &p)
    };
    assert_eq!(assess(198, 64).unwrap(), None);
    for width in [3, 64] {
        assert!(assess(396, width).unwrap().is_some());
    }
    assert!(assess(775, 3).unwrap().is_some());
    for (n, width) in [(775, 64), (780, 64), (790, 3)] {
        assert!(assess(n, width).unwrap_err().contains("1 MiB"));
    }
}

#[test]
fn preview_counts_complex_planes_and_rejects_oversize_outputs() {
    use capabilities::Target::Cpu32;
    let caps = json!({"available":true,"cpu":["fp32"]});
    let mut model = preview_physics();
    let plane = model["monitors"][0].clone();
    for count in [0, 1, 64, 65] {
        let mut items = vec![plane.clone(); count];
        for (i, item) in items.iter_mut().enumerate() {
            item["id"] = json!(format!("out{i}"));
        }
        model["monitors"] = Value::Array(items);
        assert_eq!(
            Cpu32.submission_ready(&caps, &model).is_ok(),
            matches!(count, 1 | 64)
        );
    }
    model["monitors"] = json!([plane]);
    // The two neighboring attainable sizes are 31 MiB minus 16 and plus 8.
    for (x, ok) in [(1_354_406, true), (1_354_407, false)] {
        model["grid"]["shape"] = json!([x, 1, 1]);
        assert_eq!(Cpu32.submission_ready(&caps, &model).is_ok(), ok);
    }
    model["grid"]["shape"] = json!([8, 8, 8]);
    for bad in [
        json!([0, 0, 1]),
        json!([0, 9, 1]),
        json!([0, 1, 0]),
        json!([1, 0, 1]),
    ] {
        model["monitors"][0]["region"][0] = bad;
        assert!(Cpu32.submission_ready(&caps, &model).is_err());
    }
}

#[test]
fn old_receipt_survives_refetch_and_task_ids_are_backend_scoped() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let mut t = task();
    let fetched = |t: &Value| {
        let file = format!(
            "backend-v1/{}/{}/verified/result.json",
            describe(&t["backend_id"]),
            describe(&t["task_id"])
        );
        immutable(&root.join(&file), b"{}").unwrap();
        json!({"task":t, "manifest":file,"files":{"result.json":[2,sha(b"{}")]}})
    };
    let mut r = fetched(&t);
    r["files"] = json!({"result.json":[2,sha(b"[]")]});
    assert!(make_receipt(root, &r).is_err());
    r["files"] = json!({"result.json":[3,sha(b"{}")]});
    assert!(make_receipt(root, &r).is_err());
    assert!(receipts(root).is_empty());
    r["files"] = json!({"result.json":[2,sha(b"{}")]});
    let mut old = json!({"manifest":r["manifest"],"manifest_sha256":sha(b"{}")});
    for k in [
        "backend_id",
        "task_id",
        "job_id",
        "engine",
        "precision",
        "input_sha256",
        "eps_sha256",
    ] {
        old[k] = t[k].clone();
    }
    let path = root.join(format!("backend-receipts/{}.json", describe(&t["task_id"])));
    immutable(&path, &serde_json::to_vec(&old).unwrap()).unwrap();
    t["accepted"] = json!(101);
    assert_eq!(make_receipt(root, &r).unwrap(), old);
    t["backend_id"] = json!(uuid());
    t["job_id"] = json!("win-example");
    make_receipt(root, &fetched(&t)).unwrap();
    assert_eq!(receipts(root).len(), 2);
    assert_eq!(receipts(root)[0]["job_id"], "win-example");
    assert_eq!(doc(&path).unwrap(), old);
}

#[test]
fn local_rejection_preserves_connection_but_ambiguous_submission_needs_reconciliation() {
    let root = tempdir().unwrap();
    let mut app = Studio::new(
        Box::new(Idle),
        Options {
            root: root.path().into(),
            legacy: None,
        },
        false,
    );
    let task = task();
    let pending = json!({"op":"submit","request_id":uuid()});
    let fresh = json!(uuid());
    app.page = Page::Backend;
    app.backend.call = Some(|_, _, _, _| Err("unexpected refresh".into()));
    app.backend.select(task.clone());
    app.backend.pending.push(pending.clone());
    for (reason, id, local) in [
        ("LOCAL_INPUT/BAD_GRID:fixture", &fresh, true),
        ("LOCAL_INPUT/HASH:fixture", &fresh, true),
        (
            "LOCAL_INPUT/BAD_GRID:fixture",
            &pending["request_id"],
            false,
        ),
        ("BAD_GRID:fixture", &fresh, false),
        ("BUDGET:fixture", &fresh, false),
        ("NETWORK:lost_ack", &fresh, false),
    ] {
        app.backend.online = true;
        app.backend.caps = json!({"available":true});
        app.backend.attached = Some(describe(&task["task_id"]));
        app.backend.follow = true;
        // A confirmation dialog can stay open beyond the previous poll deadline.
        app.backend.next = Some(Instant::now());
        let (tx, rx) = mpsc::channel();
        tx.send(Err(reason.into())).unwrap();
        app.backend.flight = Some(Flight {
            op: "submit".into(),
            args: json!({"request_id":id}),
            rx,
            foreground: true,
        });
        app.poll_backend();
        assert!(app.backend.flight.is_none());
        assert_eq!(
            app.backend.pending.as_slice(),
            std::slice::from_ref(&pending)
        );
        assert_eq!(app.backend.selected, task);
        if local {
            assert!(app.backend.online && app.backend.follow);
            assert!(app.backend.next.is_some_and(|t| t > Instant::now()));
            assert_eq!(app.backend.attached.as_deref(), task["task_id"].as_str());
            assert_eq!(app.backend.caps["available"], true);
            assert!(app.backend.status.contains("未发送新请求"));
            assert_eq!(
                app.backend.err,
                reason.strip_prefix("LOCAL_INPUT/").unwrap()
            );
        } else {
            assert!(!app.backend.online && !app.backend.follow);
            assert!(app.backend.caps.is_null() && app.backend.attached.is_none());
            assert!(app.backend.status.contains("重新连接并核对"));
            assert!(!app.backend.status.contains("未发送"));
        }
    }
}

#[test]
fn list_limit_preserves_connection_but_identity_failure_still_disconnects() {
    let root = tempdir().unwrap();
    let mut app = Studio::new(
        Box::new(Idle),
        Options {
            root: root.path().into(),
            legacy: None,
        },
        false,
    );
    let task = task();
    app.backend.online = true;
    app.backend.caps = json!({"available":true});
    app.backend.attached = Some(describe(&task["task_id"]));
    app.backend.select(task.clone());
    for reason in ["LIST_LIMIT:oversize", "IDENTITY:changed"] {
        let (tx, rx) = mpsc::channel();
        tx.send(Err(reason.into())).unwrap();
        app.backend.flight = Some(Flight {
            op: "list".into(),
            args: json!({}),
            rx,
            foreground: true,
        });
        app.backend.call = Some(|_, _, op, _| {
            assert_eq!(op, "pending");
            Ok(json!({"requests":[]}))
        });
        app.poll_backend();
        if reason.starts_with("LIST_LIMIT") {
            assert!(app.backend.list_limited && app.backend.online);
            assert_eq!(app.backend.caps["available"], true);
            assert_eq!(app.backend.attached.as_deref(), task["task_id"].as_str());
            assert_eq!(app.backend.flight.as_ref().unwrap().op, "pending");
        } else {
            assert!(!app.backend.online && app.backend.attached.is_none());
            assert!(app.backend.caps.is_null() && app.backend.flight.is_none());
        }
    }
}
