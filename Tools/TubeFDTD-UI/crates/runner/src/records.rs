use super::*;
use preflight::Environment;
use serde::{Deserialize, Serialize};
use std::fs;
use wire::{End, Stream};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Status {
    id: String,
    created_at: String,
    state: State,
    pid: Option<u32>,
    process_birth: Option<u64>,
    steps_done: Option<u32>,
    exit_code: Option<i32>,
    fault: Option<Fault>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Exit {
    id: String,
    pid: Option<u32>,
    process_birth: Option<u64>,
    code: Option<i32>,
    reason: String,
    steps_done: Option<u32>,
    exited_at: String,
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Verification {
    id: String,
    complete: bool,
    example_pass: Option<bool>,
    config_sha256: String,
    environment_sha256: String,
    events_sha256: String,
    stderr_sha256: String,
    exit_sha256: String,
    manifest_sha256: Option<String>,
    export_at_verification: String,
    physical_acceptance: String,
}
fn seal(dir: &Path, id: &str, pass: Option<bool>) -> Result<Verification, Fault> {
    Ok(Verification {
        id: id.into(),
        complete: pass.is_some(),
        example_pass: pass,
        config_sha256: fingerprint(dir, "config.json", 16384)?,
        environment_sha256: fingerprint(dir, "environment.json", SMALL)?,
        exit_sha256: fingerprint(dir, "exit.json", SMALL)?,
        events_sha256: fingerprint(dir, "events.jsonl", EVENTS)?,
        stderr_sha256: fingerprint(dir, "stderr.log", 8 << 20)?,
        manifest_sha256: pass
            .map(|_| fingerprint(dir, "result.json", SMALL))
            .transpose()?,
        export_at_verification: "not_exported".into(),
        physical_acceptance: "not_performed".into(),
    })
}

struct Recording<'a> {
    bus: &'a Bus,
    dir: PathBuf,
    run: Run,
    ticket: u64,
    pid: Option<u32>,
    birth: Option<u64>,
}
impl Recording<'_> {
    fn set(&mut self, state: State, notify: bool) -> Result<(), Fault> {
        self.run.state = state;
        let r = &self.run;
        write_json(
            &self.dir,
            "status.json",
            &Status {
                id: r.id.clone(),
                created_at: r.created_at.clone(),
                state: r.state.clone(),
                steps_done: r.steps_done,
                exit_code: r.exit_code,
                fault: r.fault.clone(),
                pid: self.pid,
                process_birth: self.birth,
            },
        )?;
        if notify {
            self.bus.emit(Event::Status {
                ticket: self.ticket,
                run: r.clone(),
            });
        }
        Ok(())
    }
    fn drive(&mut self, env: &Environment) -> Result<State, Fault> {
        self.set(State::Queued, true)?;
        let id = self.run.id.clone();
        let config = self.run.config.clone();
        let dir = self.dir.clone();
        let task = process::Task {
            id: &id,
            config: &config,
            dir: &dir,
            bus: self.bus,
            launch: &env.launch,
            run: true,
        };
        let result = task.execute(|pid, birth, state, steps| {
            self.pid = Some(pid);
            self.birth = birth;
            self.run.steps_done = steps;
            // Every progress packet is already written to events.jsonl. Do not
            // block the stop channel on fsync for another identical state.
            if self.run.state == state {
                self.bus.emit(Event::Status {
                    ticket: self.ticket,
                    run: self.run.clone(),
                });
                Ok(())
            } else {
                self.set(state, true)
            }
        });
        let (code, reason, end) = match result {
            Ok(o) => {
                let why = match &o.end {
                    Ok(End::Cancelled) if o.forced => "forced_stop",
                    Ok(End::Cancelled) => "cancelled",
                    Ok(End::Finished) => "finished",
                    _ => "failed",
                };
                (o.code, why, o.end)
            }
            Err(e) => (None, "process_error", Err(e)),
        };
        self.run.exit_code = code;
        write_json(
            &dir,
            "exit.json",
            &Exit {
                id: id.clone(),
                pid: self.pid,
                process_birth: self.birth,
                code,
                reason: reason.into(),
                steps_done: self.run.steps_done,
                exited_at: stamp(),
            },
        )?;
        if self.pid.is_some() && reason != "process_error" {
            self.set(State::Exited, true)?;
        }
        match end? {
            End::Cancelled => {
                let saved: Config = json(&dir, "config.json", 16384)?;
                let metadata: Environment = json(&dir, "environment.json", SMALL)?;
                if saved != config || !metadata.matches(env) {
                    return Err(fault("STALE", "取消期间配置或环境快照发生变化"));
                }
                write_json(&dir, "verification.json", &seal(&dir, &id, None)?)?;
                if reason == "forced_stop" {
                    self.bus.emit(Event::Log {
                        id: Some(id),
                        text: "停止请求 2 秒未获确认，已强制结束本次进程并等待退出".into(),
                    });
                }
                Ok(State::Cancelled)
            }
            End::Finished => {
                self.set(State::Validating, true)?;
                let saved: Config = json(&dir, "config.json", 16384)?;
                let metadata: Environment = json(&dir, "environment.json", SMALL)?;
                if saved != config || !metadata.matches(env) {
                    return Err(fault("STALE", "运行期间配置或环境快照发生变化"));
                }
                metadata.validate(&saved)?;
                let data =
                    results::load(&dir, self.run.clone(), env.env.dt_s, env.env.frequency_hz)?;
                let verification = seal(&dir, &id, Some(data.example_pass))?;
                write_json(&dir, "verification.json", &verification)?;
                Ok(State::Completed)
            }
            _ => Err(fault("PROTOCOL", "运行终态不合法")),
        }
    }
}

pub fn launch(
    paths: &Paths,
    bus: &Bus,
    ticket: u64,
    config: Config,
    env: Environment,
) -> Result<Run, Fault> {
    let id = unique()?;
    let dir = paths.lane()?.join(&id);
    fs::create_dir(&dir).map_err(io)?;
    let dir = checked(&dir)?;
    write_json(&dir, "config.json", &config)?;
    write_json(&dir, "environment.json", &env)?;
    *bus.control.active.lock().unwrap() = Some(id.clone());
    let run = Run {
        id,
        config,
        created_at: stamp(),
        state: State::Queued,
        steps_done: None,
        exit_code: None,
        fault: None,
    };
    let mut recording = Recording {
        bus,
        dir,
        ticket,
        run,
        pid: None,
        birth: None,
    };
    let state = match recording.drive(&env) {
        Ok(state) => state,
        Err(e) => {
            recording.run.fault = Some(e);
            State::Failed
        }
    };
    if state == State::Failed {
        let dir = &recording.dir;
        if let Err(e) = seal(dir, &recording.run.id, None)
            .and_then(|s| write_json(dir, "verification.json", &s))
        {
            bus.emit(Event::Log {
                id: Some(recording.run.id.clone()),
                text: e.message,
            });
        }
    }
    // A live cancellation must meet the same standard as a restored one.
    recording.run.state = state;
    if recording.run.state == State::Cancelled {
        let result = inspect(
            &recording.dir,
            &recording.run,
            recording.pid,
            recording.birth,
        );
        if let Err(e) = result {
            recording.run.state = State::Failed;
            recording.run.fault = Some(e);
        }
    }
    if let Err(e) = recording.set(recording.run.state.clone(), false) {
        recording.run.state = State::Failed;
        recording.run.fault = Some(e);
    }
    Ok(recording.run)
}

fn locations(paths: &Paths) -> Result<Vec<(String, PathBuf)>, Fault> {
    let mut found = Vec::new();
    for entry in fs::read_dir(checked(&paths.sim)?).map_err(io)? {
        let path = entry.map_err(io)?.path();
        let Some(date) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if date.len() != 10
            || !date.bytes().enumerate().all(|(i, b)| {
                if i == 4 || i == 7 {
                    b == b'-'
                } else {
                    b.is_ascii_digit()
                }
            })
        {
            continue;
        }
        let lane = path.join("RustUI").join(&paths.round).join("desktop");
        if !lane.is_dir() {
            continue;
        }
        for item in fs::read_dir(checked(&lane)?).map_err(io)? {
            let path = item.map_err(io)?.path();
            if let Some(id) = path
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| safe_id(s))
            {
                if path.is_dir() {
                    found.push((id.into(), checked(&path)?))
                }
            }
        }
    }
    Ok(found)
}

fn read_status(dir: &Path, id: &str) -> Result<(Run, Status), Fault> {
    let config: Config = json(dir, "config.json", 16384)?;
    validate(&config)?;
    let s: Status = json(dir, "status.json", SMALL)?;
    if s.id != id || s.steps_done > Some(config.steps) {
        return Err(fault("CORRUPT", "任务编号或已记录步数不一致"));
    }
    let mut run = Run {
        id: s.id.clone(),
        config,
        state: s.state.clone(),
        steps_done: s.steps_done,
        created_at: s.created_at.clone(),
        exit_code: s.exit_code,
        fault: s.fault.clone(),
    };
    if !matches!(s.state, State::Completed | State::Failed | State::Cancelled) {
        let gone = s
            .pid
            .zip(s.process_birth)
            .is_some_and(|(pid, start)| platform::gone(pid, start));
        run.state = if gone {
            State::Interrupted
        } else {
            State::Unknown
        };
        run.fault = Some(fault(
            "PROCESS",
            if gone {
                "原进程已不存在，缺少完整终态"
            } else {
                "无法核实原进程与终态，未尝试接管或停止"
            },
        ));
    }
    Ok((run, s))
}

fn inspect(
    dir: &Path,
    run: &Run,
    pid: Option<u32>,
    birth: Option<u64>,
) -> Result<(Environment, Verification), Fault> {
    let exit: Exit = json(dir, "exit.json", SMALL)?;
    let v: Verification = json(dir, "verification.json", SMALL)?;
    let (pid, birth) = pid
        .zip(birth)
        .filter(|&(pid, birth)| pid != 0 && birth != 0)
        .ok_or_else(|| fault("INCOMPLETE", "缺少求解进程身份"))?;
    let completed = run.state == State::Completed;
    if exit.id != run.id
        || exit.pid != Some(pid)
        || exit.process_birth != Some(birth)
        || exit.steps_done != run.steps_done
        || exit.code != run.exit_code
        || run.fault.is_some() != (run.state == State::Failed)
        || v.complete != completed
        || v.example_pass.is_some() != completed
    {
        return Err(fault(
            "CORRUPT",
            "任务状态、进程身份、退出记录或验证结论冲突",
        ));
    }
    if v != seal(dir, &run.id, v.example_pass)? {
        return Err(fault("CORRUPT", "验证摘要与任务文件不匹配"));
    }
    let events = read_file(dir, "events.jsonl", EVENTS)?;
    let mut stream = Stream::new(&run.id, Some(run.config.steps), pid);
    for line in events.split_inclusive(|b| *b == b'\n') {
        if !line.ends_with(b"\n") {
            return Err(fault("INCOMPLETE", "事件末行截断"));
        }
        stream.push(line)?;
    }
    if stream.steps != run.steps_done {
        return Err(fault("CORRUPT", "事件进度与退出步数不一致"));
    }
    if run.state == State::Cancelled && dir.join("result.json").try_exists().map_err(io)? {
        return Err(fault("CORRUPT", "取消记录中存在结果清单"));
    }
    let env: Environment = json(dir, "environment.json", SMALL)?;
    let timestamp = |s: &str| {
        time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
            .ok()
            .filter(|t| t.offset().whole_seconds() == 8 * 3600)
            .map(|t| t.unix_timestamp_nanos())
            .ok_or_else(|| fault("CORRUPT", "任务时间格式或时区错误"))
    };
    let created = timestamp(&run.created_at)?;
    let allocated = run
        .id
        .split_once('-')
        .and_then(|(n, _)| n.parse::<i128>().ok())
        .ok_or_else(|| fault("CORRUPT", "任务编号缺少时间信息"))?;
    let exited = timestamp(&exit.exited_at)?;
    // Win32 GetProcessTimes returns 100 ns ticks since 1601-01-01 UTC.
    let started = (i128::from(birth) - 116_444_736_000_000_000) * 100;
    if !(timestamp(&env.checked_at)? <= allocated
        && allocated <= created
        && created <= started
        && started <= exited)
    {
        return Err(fault(
            "CORRUPT",
            "预检、编号、创建、进程出生和退出时间不一致",
        ));
    }
    if exit.reason == "forced_stop" && exited - started < 2_000_000_000 {
        return Err(fault("CORRUPT", "进程运行时间不足强停等待期"));
    }
    env.validate(&run.config)?;
    verify_terminal(dir, run, &exit, stream.end, &env)?;
    Ok((env, v))
}

fn verify_terminal(
    dir: &Path,
    run: &Run,
    exit: &Exit,
    end: Option<End>,
    env: &Environment,
) -> Result<(), Fault> {
    let observed = match (&run.state, exit.reason.as_str(), exit.code, end) {
        (State::Completed, "finished", Some(0), Some(End::Finished)) => return Ok(()),
        (State::Cancelled, "cancelled", Some(0), Some(End::Cancelled)) => return Ok(()),
        // The parent may have to kill before started, or after a receipt
        // from a worker that hangs instead of exiting.
        (State::Cancelled, "forced_stop", Some(code), None | Some(End::Cancelled)) if code != 0 => {
            return Ok(())
        }
        (State::Failed, "failed", Some(code), receipt) => {
            process::classify_exit(Some(code), receipt, false).err()
        }
        (State::Failed, "finished", Some(0), Some(End::Finished)) => {
            // Replay the original validation with the saved input. A newly
            // valid result or a different failure contradicts the record.
            let mut validating = run.clone();
            validating.state = State::Validating;
            validating.fault = None;
            results::load(dir, validating, env.env.dt_s, env.env.frequency_hz).err()
        }
        (State::Failed, "process_error", None, _) => {
            return Err(fault("INCOMPLETE", "未核实求解进程退出"))
        }
        _ => return Err(fault("CORRUPT", "任务状态与退出原因、退出码或终态回执不符")),
    };
    if observed.is_none() || observed != run.fault {
        return Err(fault("CORRUPT", "记录的失败原因与进程退出或结果验证不符"));
    }
    Ok(())
}

fn reopen(dir: &Path, run: &Run, s: &Status) -> Result<Snapshot, Fault> {
    if matches!(run.state, State::Interrupted | State::Unknown) {
        return Err(fault("INCOMPLETE", "未核实任务终态"));
    }
    let (env, v) = inspect(dir, run, s.pid, s.process_birth)?;
    if let Some(reason) = &run.fault {
        return Err(reason.clone());
    }
    if run.state != State::Completed {
        return Err(fault("INCOMPLETE", "该任务没有可重开的完整结果"));
    }
    let data = results::load(dir, run.clone(), env.env.dt_s, env.env.frequency_hz)?;
    if Some(data.example_pass) != v.example_pass {
        return Err(fault("CORRUPT", "示例判据与原验算不符"));
    }
    Ok(data)
}
pub fn list(paths: &Paths, bus: &Bus) -> Result<Vec<Run>, Fault> {
    let mut items = Vec::new();
    for (id, dir) in locations(paths)? {
        if bus.control.shutdown.load(SeqCst) {
            break;
        }
        match read_status(&dir, &id) {
            Ok((mut run, s)) => {
                if matches!(
                    run.state,
                    State::Completed | State::Cancelled | State::Failed
                ) {
                    // Completed runs use streaming digests here. A failed
                    // validation must reproduce the original diagnostic.
                    if let Err(e) =
                        inspect(&dir, &run, s.pid, s.process_birth).and_then(|(env, v)| {
                            if run.state != State::Completed {
                                return Ok(());
                            }
                            results::verify_history(
                                &dir,
                                &run,
                                env.env.dt_s,
                                env.env.frequency_hz,
                                v.example_pass,
                            )
                        })
                    {
                        run.state = if run.state != State::Completed && e.code == "INCOMPLETE" {
                            State::Unknown
                        } else {
                            State::Failed
                        };
                        run.fault = Some(e)
                    }
                }
                items.push(run)
            }
            Err(e) => bus.emit(Event::Log {
                id: Some(id),
                text: format!("无法恢复该记录，{}", e.message),
            }),
        }
    }
    items.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(items)
}
pub fn open(paths: &Paths, id: &str) -> Result<Snapshot, Fault> {
    if !safe_id(id) {
        return Err(fault("PATH", "任务编号无效"));
    }
    let mut dirs = locations(paths)?.into_iter().filter(|(name, _)| name == id);
    let (_, dir) = dirs.next().ok_or_else(|| fault("PATH", "找不到本机任务"))?;
    if dirs.next().is_some() {
        return Err(fault("CORRUPT", "存在重复编号，拒绝读取"));
    }
    let (run, s) = read_status(&dir, id)?;
    reopen(&dir, &run, &s)
}

/// Open an explicitly selected legacy run using the original history checks.
pub fn reopen_directory(dir: &Path) -> Result<Snapshot, Fault> {
    let id = dir
        .file_name()
        .and_then(|v| v.to_str())
        .filter(|s| safe_id(s))
        .ok_or_else(|| fault("PATH", "任务编号无效"))?;
    let (run, status) = read_status(dir, id)?;
    reopen(dir, &run, &status)
}
