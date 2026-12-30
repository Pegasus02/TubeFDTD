use super::*;
use serde_json::json;
use std::fs;

#[test]
fn channel_disconnect_delivers_closed_only_once() {
    let (commands, _rx) = mpsc::sync_channel(1);
    let (tx, events) = mpsc::sync_channel(1);
    let mut port = Runner {
        commands,
        events,
        control: Arc::new(Control::default()),
        closed: false,
    };
    assert!(port.poll().is_none());
    drop(tx);
    assert!(matches!(port.poll(), Some(Event::Closed)));
    assert!(port.poll().is_none());
}

#[test]
fn inputs_and_paths() {
    let d = tempfile::tempdir().unwrap();
    let dir = dunce::canonicalize(d.path()).unwrap();
    assert!(directory(&dir, "../oops", true).is_err());
    for name in ["..", "a/..", "E:", "\\absolute", "a\\b", "a b", "a.py", ""] {
        assert!(!safe_id(name));
    }
    for name in ["a/../b", "../outside", "a:stream", "x\\y"] {
        assert_eq!(read_file(&dir, name, 100).unwrap_err().code, "PATH");
    }
    let c = sample();
    write_json(&dir, "config.json", &c).unwrap();
    assert!(write_json(&dir, "config.json", &c).is_err());
    let saved: Config = json(&dir, "config.json", 16384).unwrap();
    assert_eq!(saved, c);
    let data = serde_json::to_string(&c).unwrap();
    for value in [
        "32.0",
        "32e0",
        "true",
        "-0",
        "32,\"nx\":32",
        "\"32\"",
        "32,\"command\":\"echo 1\"",
    ] {
        assert!(
            serde_json::from_str::<Config>(&data.replacen(":32", &format!(":{value}"), 1)).is_err()
        );
    }
    assert!(Runner::new("relative".into(), "python".into()).is_err());
}

fn port_event(port: &mut Runner) -> Event {
    loop {
        let event = port.events.recv_timeout(Duration::from_secs(65)).unwrap();
        match event {
            Event::Log { id, text } => println!("{id:?} {text}"),
            Event::Status { ref run, .. } => {
                println!(
                    "{} {:?} steps={:?} code={:?} {:?}",
                    run.id, run.state, run.steps_done, run.exit_code, run.fault
                );
                return event;
            }
            e => return e,
        }
    }
}

#[cfg(windows)]
#[test]
fn rejected_preflights_never_queue_a_solver() {
    // Restrict all negative fixtures to disposable directories. In particular
    // no chmod, ACL changes or renames of a real venv or package are needed.
    for (case, expected, reason) in [
        ("blocked", "PATH", "desktop"),
        ("missing", "PATH", "python.exe"),
        ("venv", "ENVIRONMENT", "解释器"),
        ("worker", "IMPORT", "桥接脚本"),
        ("package", "IMPORT", "examples/plane_wave.py"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        let ui = root.join("Tools/TubeFDTD-UI");
        let python = if case == "venv" {
            root.join("Scripts/python.exe")
        } else {
            root.join("python.exe")
        };
        let paths = Paths {
            ui,
            python,
            sim: root.clone(),
            round: "negative".into(),
        };
        let mut parent = root.clone();
        for part in [&time_now().date().to_string()[..], "RustUI", &paths.round] {
            parent = directory(&parent, part, true).unwrap();
        }
        let lane = parent.join("desktop");
        if case == "blocked" {
            fs::write(&lane, b"TEST_ONLY").unwrap(); // cannot create output here
        }
        if case == "venv" {
            fs::create_dir(root.join("Scripts")).unwrap();
            fs::write(root.join("pyvenv.cfg"), b"invalid test venv").unwrap();
        }
        if case != "missing" {
            fs::write(&paths.python, b"TEST_ONLY").unwrap();
        }
        if matches!(case, "worker" | "package") {
            fs::create_dir_all(paths.ui.join("bridge")).unwrap();
            if case == "worker" {
                fs::write(paths.script(), b"TEST_ONLY").unwrap();
            } else {
                fs::write(paths.script(), include_bytes!("../../../bridge/worker.py")).unwrap();
                fs::create_dir_all(paths.source().join("examples")).unwrap();
                fs::write(paths.source().join("examples/plane_wave.py"), b"TEST_ONLY").unwrap();
            }
        }
        let mut port = Runner::start(paths).unwrap();
        port.send(Command::Preflight {
            ticket: 1,
            config: sample(),
        })
        .unwrap();
        let event = port_event(&mut port);
        let Event::Error {
            ticket: Some(1),
            id: None,
            fault,
        } = event
        else {
            panic!("{case}: {event:?}")
        };
        println!("preflight {case}: {fault:?}");
        assert_eq!(fault.code, expected, "{case}");
        assert!(fault.message.contains(reason), "{case}: {fault:?}");
        port.send(Command::Start {
            ticket: 2,
            token: "invalid".into(),
            config: sample(),
        })
        .unwrap();
        assert!(matches!(port_event(&mut port),
            Event::Error { ticket: Some(2), fault, .. } if fault.code == "STALE"));
        port.send(Command::Shutdown).unwrap();
        assert!(matches!(port_event(&mut port), Event::Closed));
        if case == "blocked" {
            assert_eq!(fs::read(&lane).unwrap(), b"TEST_ONLY");
        } else {
            assert!(fs::read_dir(lane).unwrap().next().is_none());
        }
    }
}

#[test]
fn restart_and_stale_id() {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let paths = Paths {
        ui: root.clone(),
        python: root.clone(),
        sim: root.clone(),
        round: "tests".into(),
    };
    let lock = paths.gate().unwrap();
    assert_eq!(paths.gate().unwrap_err().code, "BUSY");
    drop(lock);
    let lane = paths.lane().unwrap();
    for id in ["stale", "bad", "gone"] {
        let dir = directory(&lane, id, true).unwrap();
        write_json(&dir, "config.json", &sample()).unwrap();
        write_json(&dir,"status.json",&json!({"id":id,"created_at":stamp(),"state":if id=="bad"{"completed"}else{"running"},
            "pid":if id=="gone"{Some(std::process::id())}else{None},
            "process_birth":if id=="gone"{Some(1)}else{None},"steps_done":null,"exit_code":0,"fault":null})).unwrap();
        assert!(records::open(&paths, id).is_err());
    }
    assert!(records::open(&paths, "../bad").is_err());
    let mut port = Runner::start(paths).unwrap();
    port.send(Command::List).unwrap();
    let Event::History(items) = port_event(&mut port) else {
        panic!()
    };
    assert_eq!(items.len(), 3);
    for item in items {
        let state = match item.id.as_str() {
            "bad" => State::Failed,
            "gone" if cfg!(windows) => State::Interrupted,
            _ => State::Unknown,
        };
        assert_eq!(item.state, state);
    }
    assert_eq!(
        port.send(Command::Stop { id: "gone".into() })
            .unwrap_err()
            .code,
        "STALE"
    );
    port.send(Command::Start {
        ticket: 2,
        config: sample(),
        token: "old".into(),
    })
    .unwrap();
    assert!(
        matches!(port_event(&mut port),Event::Error{ticket:Some(2),fault:Fault{ref code,..},..} if code=="STALE")
    );
    port.send(Command::Shutdown).unwrap();
    assert!(matches!(port_event(&mut port), Event::Closed));
}

#[cfg(windows)]
fn regression_paths() -> Paths {
    let ui = dunce::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap();
    let python = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
        .join("TubeFDTD/venv/Scripts/python.exe");
    let mut paths = Paths::new(ui, python).unwrap();
    paths.round = std::env::var("TUBE_RUNNER_TEST_ROUND").unwrap_or_else(|_| "step4".into());
    assert!(
        matches!(
            paths.round.as_str(),
            "step4" | "step4r2" | "step4r3" | "step5" | "step6"
        ),
        "TUBE_RUNNER_TEST_ROUND must name a separate integration or review round"
    );
    paths
}

#[cfg(windows)]
#[test]
#[ignore = "explicit local CPU regression with permanent evidence"]
fn plane_wave_and_cancel() {
    let paths = regression_paths();
    let mut port = Runner::start(regression_paths()).unwrap();
    let mut completed = Vec::new();
    for (i, c) in [
        sample(),
        serde_json::from_str(include_str!("../../../contracts/v1/fixtures/plane-b.json")).unwrap(),
        sample(),
    ]
    .into_iter()
    .enumerate()
    {
        let cancel = i == 2;
        let ticket = (i * 2 + 1) as u64;
        port.send(Command::Preflight {
            ticket,
            config: c.clone(),
        })
        .unwrap();
        let checked = port_event(&mut port);
        let Event::Checked { check, .. } = checked else {
            panic!("{checked:?}")
        };
        println!("check {i}: {check:?}");
        let start = Command::Start {
            ticket: ticket + 1,
            config: c.clone(),
            token: check.token,
        };
        port.send(start.clone()).unwrap();
        assert_eq!(port.send(start.clone()).unwrap_err().code, "BUSY");
        let mut requested = false;
        let run = loop {
            let event = port_event(&mut port);
            let Event::Status { ticket: t, run } = event else {
                panic!("{event:?}")
            };
            assert_eq!(t, ticket + 1);
            if cancel && !requested && run.state == State::Starting {
                assert_eq!(
                    port.send(Command::Stop {
                        id: "not-ours".into()
                    })
                    .unwrap_err()
                    .code,
                    "STALE"
                );
                port.send(Command::Stop { id: run.id.clone() }).unwrap();
                requested = true;
            }
            if matches!(
                run.state,
                State::Completed
                    | State::Cancelled
                    | State::Failed
                    | State::Unknown
                    | State::Interrupted
            ) {
                break run;
            }
        };
        let dir = paths.lane().unwrap().join(&run.id);
        let status: serde_json::Value = json(&dir, "status.json", SMALL).unwrap();
        assert!(platform::gone(
            status["pid"].as_u64().unwrap() as u32,
            status["process_birth"].as_u64().unwrap()
        ));
        if cancel {
            assert_eq!(run.state, State::Cancelled);
            assert!(records::open(&paths, &run.id).is_err());
            assert!(!dir.join("result.json").exists());
        } else {
            assert_eq!(run.state, State::Completed);
            let data = records::open(&paths, &run.id).unwrap();
            assert_eq!(data.run.config, c);
            assert!(data.example_pass);
            assert_eq!(
                (data.dt_s, data.frequency_hz),
                (check.dt_s, check.frequency_hz)
            );
            println!(
                "case {i} {} dt_s={:.17e} frequency_hz={:.17e} error={:.17e} flux={:.17e}",
                run.id, data.dt_s, data.frequency_hz, data.max_error_v_m, data.flux_w_s2
            );
            if i == 0 {
                verify_tamper_on_copy(&dir, &run);
            }
            completed.push(data);
        }
        port.send(start).unwrap();
        assert!(
            matches!(port_event(&mut port),Event::Error{fault:Fault{ref code,..},..} if code=="STALE")
        );
    }
    port.send(Command::Shutdown).unwrap();
    assert!(matches!(port_event(&mut port), Event::Closed));
    let mut new = Runner::start(paths).unwrap();
    new.send(Command::List).unwrap();
    let Event::History(items) = port_event(&mut new) else {
        panic!()
    };
    for original in completed {
        assert!(items
            .iter()
            .any(|r| r.id == original.run.id && r.state == State::Completed));
        new.send(Command::Open {
            ticket: 17,
            id: original.run.id.clone(),
        })
        .unwrap();
        let Event::Loaded { ticket: 17, data } = port_event(&mut new) else {
            panic!()
        };
        assert_eq!(original.e, data.e);
        assert_eq!(original.z0h, data.z0h);
        assert_eq!(original.spectrum_e, data.spectrum_e);
        assert_eq!(original.spectrum_h, data.spectrum_h);
    }
    new.send(Command::Shutdown).unwrap();
    assert!(matches!(port_event(&mut new), Event::Closed));
}

#[cfg(windows)]
#[test]
#[ignore = "local run, exercise Shutdown after started"]
fn close_during_run() {
    let paths = regression_paths();
    let mut port = Runner::start(regression_paths()).unwrap();
    let config = Config {
        steps: 256,
        ..sample()
    };
    port.send(Command::Preflight {
        ticket: 1,
        config: config.clone(),
    })
    .unwrap();
    let Event::Checked { check, .. } = port_event(&mut port) else {
        panic!()
    };
    let wrong = Config {
        monitor_i: 7,
        ..config.clone()
    };
    port.send(Command::Start {
        ticket: 2,
        config: wrong,
        token: check.token,
    })
    .unwrap();
    assert!(
        matches!(port_event(&mut port),Event::Error{fault:Fault{ref code,..},..} if code=="STALE")
    );
    port.send(Command::Preflight {
        ticket: 3,
        config: config.clone(),
    })
    .unwrap();
    let Event::Checked { check, .. } = port_event(&mut port) else {
        panic!()
    };
    port.send(Command::Start {
        ticket: 4,
        config,
        token: check.token,
    })
    .unwrap();
    let mut requested = false;
    let mut finished = false;
    loop {
        match port_event(&mut port) {
            Event::Status { run, .. }
                if !requested && run.state == State::Running && run.steps_done.is_some() =>
            {
                port.send(Command::Shutdown).unwrap();
                requested = true;
            }
            Event::Status { run, .. } if run.state == State::Cancelled => {
                assert!(requested);
                let dir = paths.lane().unwrap().join(run.id);
                let status: serde_json::Value = json(&dir, "status.json", SMALL).unwrap();
                assert!(platform::gone(
                    status["pid"].as_u64().unwrap() as u32,
                    status["process_birth"].as_u64().unwrap()
                ));
                finished = true;
            }
            Event::Status { run, .. } => {
                assert!(!matches!(run.state, State::Failed | State::Completed))
            }
            Event::Closed => break,
            e => panic!("{e:?}"),
        }
    }
    assert!(finished);
}

#[cfg(windows)]
fn verify_tamper_on_copy(source: &Path, run: &Run) {
    let d = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(d.path()).unwrap();
    let paths = Paths {
        ui: root.clone(),
        python: root.clone(),
        sim: root,
        round: "copies".into(),
    };
    let dir = directory(&paths.lane().unwrap(), &run.id, true).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), dir.join(entry.file_name())).unwrap();
    }
    let (tx, _rx) = mpsc::sync_channel(16);
    let bus = Bus {
        control: Arc::new(Control::default()),
        tx,
    };
    records::open(&paths, &run.id).unwrap();
    for name in [
        "e.bin",
        "events.jsonl",
        "exit.json",
        "result.json",
        "config.json",
        "environment.json",
        "verification.json",
    ] {
        let copy = dir.join(name);
        let saved = fs::read(&copy).unwrap();
        let mut bad = saved.clone();
        bad[0] ^= 1;
        fs::write(&copy, bad).unwrap();
        assert!(records::open(&paths, &run.id).is_err(), "{name}");
        assert!(
            !records::list(&paths, &bus)
                .unwrap()
                .iter()
                .any(|r| r.state == State::Completed),
            "{name}"
        );
        fs::write(&copy, saved).unwrap();
    }
    let field = dir.join("spectrum_e.bin");
    let bytes = fs::read(&field).unwrap();
    let mut too_long = bytes.clone();
    too_long.push(0);
    for bad in [&bytes[1..], &too_long[..]] {
        fs::write(&field, bad).unwrap();
        assert_eq!(records::open(&paths, &run.id).unwrap_err().code, "CORRUPT");
        let history = records::list(&paths, &bus).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].state, State::Failed);
        println!(
            "history and open rejected {} bytes, expected {}",
            bad.len(),
            bytes.len()
        );
    }
    fs::write(&field, bytes).unwrap();
    let mut status: serde_json::Value = json(&dir, "status.json", SMALL).unwrap();
    status["id"] = json!("wrong-id");
    write_json(&dir, "status.json", &status).unwrap();
    assert_eq!(records::open(&paths, &run.id).unwrap_err().code, "CORRUPT");
    assert!(records::list(&paths, &bus).unwrap().is_empty());
    status["id"] = json!(&run.id);
    let created = status["created_at"].clone();
    status["created_at"] = json!("2024-01-01T00:00:00+08:00");
    write_json(&dir, "status.json", &status).unwrap();
    assert_eq!(records::open(&paths, &run.id).unwrap_err().code, "CORRUPT");
    status["created_at"] = created;
    write_json(&dir, "status.json", &status).unwrap();
    records::open(&paths, &run.id).unwrap();
    // Matching names on two dates must never silently select one snapshot.
    let mut duplicate = paths.sim.clone();
    for part in ["2000-01-01", "RustUI", "copies", "desktop", &run.id] {
        duplicate = directory(&duplicate, part, true).unwrap();
    }
    let err = records::open(&paths, &run.id).unwrap_err();
    assert_eq!(err.code, "CORRUPT");
    assert!(err.message.contains("重复编号"));
    println!("isolated copy: field, event, exit, manifest, input, environment, verification, wrong id and duplicate id rejected");
}
#[cfg(windows)]
#[path = "stopped_history.rs"]
mod stopped_history;

#[cfg(windows)]
#[test]
#[ignore = "local-only subprocess fault injection, no solver calls"]
fn child_faults() {
    let paths = regression_paths();
    let mut launch = preflight::Launch::inspect(&paths).unwrap();
    let (tx, _rx) = mpsc::sync_channel(512);
    let bus = Bus {
        tx,
        control: Arc::new(Control::default()),
    };
    let lane = directory(paths.lane().unwrap().parent().unwrap(), "fault-test", true).unwrap();
    let guard = std::process::Command::new(&launch.interpreter)
        .args(["-I", "-B", "-c", "import time;time.sleep(30)"])
        .spawn()
        .unwrap();
    let mut guard = guard;
    let birth = platform::birth(&guard).unwrap();
    assert!(!platform::gone(guard.id(), birth));
    assert!(platform::gone(guard.id(), birth - 1));
    println!(
        "live control PID {} birth {birth}, stale identity rejected",
        guard.id()
    );
    for (tag,script,expected) in [
        ("exit7","sys.exit(7)","PROCESS"),
        ("zero","sys.exit(0)","INCOMPLETE"),
        ("bad","print('{bad')","PROTOCOL"),
        ("over","print('x'*65536)","PROTOCOL"),
        ("wrong_id","r['run_id']='other';emit(1,'started',pid=os.getpid())","PROTOCOL"),
        ("wrong_pid","emit(1,'started',pid=os.getpid()+1)","PROTOCOL"),
        ("regress","emit(1,'started',pid=os.getpid());emit(2,'progress',steps_done=16);emit(3,'progress',steps_done=8)","PROTOCOL"),
        ("unsolicited","emit(1,'started',pid=os.getpid());emit(2,'cancelled',steps_done=0)","PROTOCOL"),
        ("finish_exit7","emit(1,'started',pid=os.getpid());emit(2,'progress',steps_done=96);emit(3,'finished',steps_done=96,manifest='result.json');sys.exit(7)","PROCESS"),
        ("stderr","sys.stderr.write('x'*98304);sys.exit(7)","PROCESS"),
        ("force","time.sleep(12)","forced_stop"),
        ("missing","emit(1,'started',pid=os.getpid());emit(2,'progress',steps_done=96);emit(3,'finished',steps_done=96,manifest='result.json')","INCOMPLETE"),
    ]{
        let id=format!("{tag}-{}",unique().unwrap());
        let dir=directory(&lane,&id,true).unwrap();
        launch.worker=dir.join("注入 测试.py");
        fs::write(&launch.worker,format!("import time,os,sys,json\nr=json.loads(input())\ndef emit(seq,event,**kw): print(json.dumps(dict(protocol=1,run_id=r['run_id'],seq=seq,event=event,**kw)))\nprint('fault-test only',file=sys.stderr)\n{script}\n")).unwrap();
        bus.control.stop.store(tag=="force",SeqCst);
        let c=sample();
        write_json(&dir,"config.json",&c).unwrap();
        let task=process::Task{id:&id,config:&c,dir:&dir,bus:&bus,launch:&launch,run:true};
        let mut identity=None;
        let out=task.execute(|pid,birth,_,_|{identity=Some((pid,birth.unwrap()));Ok(())}).unwrap();
        let (pid,birth)=identity.unwrap();
        assert!(platform::gone(pid,birth));
        assert!(guard.try_wait().unwrap().is_none());
        let stderr=fs::read(dir.join("stderr.log")).unwrap();
        assert!(stderr.starts_with(b"fault-test only"));
        if tag=="stderr"{
            assert!(stderr.ends_with(&vec![b'x';98304]));
        }
        let value=match out.end{
            Err(f)=>f.code,
            Ok(wire::End::Cancelled) if out.forced=>"forced_stop".into(),
            Ok(wire::End::Finished)=>{
                let r=Run{id:id.clone(),config:c,state:State::Validating,steps_done:Some(96),created_at:stamp(),exit_code:out.code,fault:None};
                results::load(&dir,r,1e-16,1e14).unwrap_err().code
            }
            other=>panic!("{other:?}"),
        };
        println!("{id} exited {:?}, {value}, pid {pid} gone; unrelated process alive",out.code);
        write_json(&dir,"injection.json",&json!({"test_only":true,"pid":pid,"code":out.code,"observed":value,"expected":expected,"gone":true,"unrelated_alive":true})).unwrap();
        assert_eq!(value,expected);
    }
    guard.kill().unwrap();
    guard.wait().unwrap();
    assert!(platform::gone(guard.id(), birth));
}
