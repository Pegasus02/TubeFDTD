use super::*;

#[cfg(windows)]
#[test]
#[ignore = "local TEST_ONLY worker, wait for forced stops and recheck history"]
fn stopped_history() {
    let mut paths = regression_paths();
    let (tx, _rx) = mpsc::sync_channel(512);
    let bus = Bus {
        tx,
        control: Arc::new(Control::default()),
    };
    let mut env = preflight::check(&paths, &sample(), &bus).unwrap();
    let lab = directory(paths.lane().unwrap().parent().unwrap(), "fault-test", true).unwrap();
    let lab = directory(&lab, &unique().unwrap(), true).unwrap();
    paths.sim = lab.clone();
    paths.round = "inject".into();
    let lane = paths.lane().unwrap();
    let mut cases = Vec::new();
    for (label, script, steps, reason) in [
        ("silent", "time.sleep(12)", None, "forced_stop"),
        ("progress", "emit(1,'started',pid=os.getpid());emit(2,'progress',steps_done=16);time.sleep(12)", Some(16), "forced_stop"),
        ("zero", "emit(1,'started',pid=os.getpid());input();emit(2,'cancelled',steps_done=0)", Some(0), "cancelled"),
        ("failed", "emit(1,'started',pid=os.getpid());emit(2,'failed',fault=dict(code='PROCESS',field=None,message='TEST_ONLY'));sys.exit(7)", None, "failed"),
        ("finish_exit7", "emit(1,'started',pid=os.getpid());emit(2,'progress',steps_done=96);emit(3,'finished',steps_done=96,manifest='result.json');sys.exit(7)", Some(96), "failed"),
        ("missing", "emit(1,'started',pid=os.getpid());emit(2,'progress',steps_done=96);emit(3,'finished',steps_done=96,manifest='result.json')", Some(96), "finished"),
        ("no_receipt", "emit(1,'started',pid=os.getpid())", None, "failed"),
    ] {
        let filename = format!("TEST_ONLY_{label}.py");
        env.launch.worker = lab.join(&filename);
        fs::write(&env.launch.worker,format!("import time,os,sys,json\nr=json.loads(input())\ndef emit(seq,event,**kw): print(json.dumps(dict(protocol=1,run_id=r['run_id'],seq=seq,event=event,**kw)))\nprint('TEST_ONLY {label}',file=sys.stderr)\n{script}\n")).unwrap();
        env.launch.worker_sha256 = fingerprint(&lab,&filename,SMALL).unwrap();
        let stopping = matches!(reason,"forced_stop" | "cancelled");
        bus.control.stop.store(stopping, SeqCst);
        let run = records::launch(&paths, &bus, 1, sample(), env.clone()).unwrap();
        let dir = lane.join(&run.id);
        let exit: serde_json::Value = json(&dir,"exit.json",SMALL).unwrap();
        let pid = u32::try_from(exit["pid"].as_u64().unwrap()).unwrap();
        assert!(platform::gone(pid,exit["process_birth"].as_u64().unwrap()));
        println!("TEST_ONLY {label} {} pid={pid} gone=true reason={reason} steps={steps:?} state={:?} code={:?} fault={:?}",run.id,run.state,run.exit_code,run.fault);
        assert_eq!(run.steps_done, steps);
        assert_eq!(exit["reason"],reason);
        assert_eq!(run.state, if stopping { State::Cancelled } else { State::Failed });
        assert_eq!(run.exit_code == Some(0), matches!(label,"zero" | "missing" | "no_receipt"));
        let err = records::open(&paths,&run.id).unwrap_err();
        if stopping {
            assert_eq!(err.code, "INCOMPLETE");
        } else {
            assert_eq!(run.fault.as_ref(), Some(&err));
            let (code, text) = match label {
                "missing" => ("INCOMPLETE","result.json"),
                "no_receipt" => ("INCOMPLETE","缺少终态事件"),
                "finish_exit7" => ("PROCESS","7"),
                _ => ("PROCESS","TEST_ONLY"),
            };
            assert_eq!(err.code, code);
            assert!(err.message.contains(text));
        }
        cases.push(run);
    }
    let mut port = Runner::start(paths).unwrap();
    port.send(Command::List).unwrap();
    let Event::History(rows) = port_event(&mut port) else {
        panic!()
    };
    assert_eq!(rows.len(), cases.len());
    for case in cases {
        let row = rows.iter().find(|row| row.id == case.id).unwrap();
        assert_eq!(
            (&row.state, &row.fault, row.exit_code),
            (&case.state, &case.fault, case.exit_code)
        );
        port.send(Command::Open {
            ticket: 1,
            id: case.id.clone(),
        })
        .unwrap();
        let Event::Error {
            id: Some(id),
            fault,
            ..
        } = port_event(&mut port)
        else {
            panic!("unexpected open")
        };
        assert_eq!(id, case.id);
        if let Some(reason) = case.fault {
            assert_eq!(reason, fault);
        } else {
            assert_eq!(fault.code, "INCOMPLETE");
        }
        println!("TEST_ONLY {} list={:?} open={fault:?}", case.id, row.state);
    }
    port.send(Command::Shutdown).unwrap();
    assert!(matches!(port_event(&mut port), Event::Closed));
}
