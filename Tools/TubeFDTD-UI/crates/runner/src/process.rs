use super::*;
use preflight::Launch;
use serde_json::json;
use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    process::{ChildStdin, Command as Exec, Stdio},
    time::Instant,
};
use wire::{End, Stream, LINE};

pub struct Task<'a> {
    pub bus: &'a Bus,
    pub launch: &'a Launch,
    pub dir: &'a Path,
    pub id: &'a str,
    pub config: &'a Config,
    pub run: bool,
}
pub struct Outcome {
    pub code: Option<i32>,
    pub forced: bool,
    pub end: Result<End, Fault>,
}
fn proc_error(e: impl std::fmt::Display) -> Fault {
    fault("PROCESS", format!("子进程异常，{e}"))
}

// A finished packet can arrive before a failing exit. Keep the order of
// checks identical for a live child and for replay of its recorded exit.
pub(super) fn classify_exit(
    code: Option<i32>,
    end: Option<End>,
    stop_requested: bool,
) -> Result<End, Fault> {
    match end {
        Some(End::Failed(e)) => Err(e),
        _ if code != Some(0) => Err(proc_error(format!("退出码 {code:?}，请查看 stderr.log"))),
        Some(End::Cancelled) if !stop_requested => {
            Err(fault("PROTOCOL", "未请求停止却收到取消回执"))
        }
        None => Err(fault("INCOMPLETE", "进程已退出，缺少终态事件")),
        Some(end) => Ok(end),
    }
}

fn send(stdin: &mut ChildStdin, msg: serde_json::Value) -> Result<(), Fault> {
    writeln!(stdin, "{msg}")
        .and_then(|_| stdin.flush())
        .map_err(proc_error)
}

fn receive(stdout: impl Read, sink: SyncSender<Result<Vec<u8>, Fault>>) {
    let mut reader = BufReader::new(stdout);
    loop {
        let mut line = Vec::new();
        let r = reader
            .by_ref()
            .take((LINE + 1) as u64)
            .read_until(b'\n', &mut line);
        match r {
            Ok(0) => break,
            Ok(n) if n <= LINE && line.ends_with(b"\n") => {
                if sink.send(Ok(line)).is_err() {
                    break;
                }
            }
            Ok(_) => {
                let _ = sink.send(Err(fault("PROTOCOL", "事件过长或缺少换行")));
                break;
            }
            Err(e) => {
                let _ = sink.send(Err(proc_error(e)));
                break;
            }
        }
    }
}

fn stderr(
    mut pipe: impl Read,
    mut log: Option<File>,
    bus: Bus,
    id: Option<String>,
) -> Result<(), Fault> {
    let mut buf = [0; 2048];
    let mut count = 0;
    let mut error = None;
    loop {
        let n = pipe.read(&mut buf).map_err(proc_error)?;
        if n == 0 {
            break;
        }
        count += n;
        if let Some(f) = &mut log {
            if count > 8 << 20 {
                error = Some(fault("BUDGET", "标准错误日志超过 8 MiB"));
                log = None;
            } else if let Err(e) = f.write_all(&buf[..n]) {
                error = Some(io(e));
                log = None;
            }
        }
        // Keep draining the pipe even when the window cannot keep up.
        if count <= 64 << 10 && !buf[..n].iter().all(u8::is_ascii_whitespace) {
            let _ = bus.tx.try_send(Event::Log {
                id: id.clone(),
                text: String::from_utf8_lossy(&buf[..n]).trim_end().to_owned(),
            });
        }
    }
    if let Some(f) = log {
        f.sync_all().map_err(io)?
    }
    error.map_or(Ok(()), Err)
}

impl Task<'_> {
    pub fn execute(
        &self,
        mut status: impl FnMut(u32, Option<u64>, State, Option<u32>) -> Result<(), Fault>,
    ) -> Result<Outcome, Fault> {
        checked(self.dir)?;
        let mut events = if self.run {
            Some(File::create_new(self.dir.join("events.jsonl")).map_err(io)?)
        } else {
            None
        };
        let log = if self.run {
            Some(File::create_new(self.dir.join("stderr.log")).map_err(io)?)
        } else {
            None
        };
        let mut cmd = Exec::new(&self.launch.interpreter);
        cmd.args(["-I", "-B", "-X", "utf8", "-u"])
            .arg(&self.launch.worker)
            .env_remove("__PYVENV_LAUNCHER__")
            .env("OPENBLAS_NUM_THREADS", "1")
            .env("OMP_NUM_THREADS", "1")
            .current_dir(self.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if self.launch.interpreter != self.launch.venv {
            cmd.env("__PYVENV_LAUNCHER__", &self.launch.venv);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| fault("SPAWN", format!("无法启动本机 Python，{e}")))?;
        let job = match platform::Job::new(&child) {
            Ok(job) => job,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        let pid = child.id();
        let birth = platform::birth(&child);
        let mut input = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let err = child.stderr.take().unwrap();
        let (tx, rx) = mpsc::sync_channel(16);
        let reader = thread::spawn(move || receive(stdout, tx));
        let bus = self.bus.clone();
        let id = self.run.then(|| self.id.to_owned());
        let logger = thread::spawn(move || stderr(err, log, bus, id));
        let start = Instant::now();
        let mut stream = Stream::new(self.id, self.run.then_some(self.config.steps), pid);
        let mut forced = false;
        let mut stopping = None;
        let mut total = 0;
        let outcome = (|| {
            status(pid, birth, State::Starting, None)?;
            let op = if self.run { "run" } else { "check" };
            send(
                &mut input,
                json!({"protocol":1,"run_id":self.id,"op":op,"config":self.config}),
            )?;
            let mut eof = false;
            loop {
                if !eof {
                    match rx.recv_timeout(Duration::from_millis(8)) {
                        Ok(line) => {
                            let line = line?;
                            total += line.len() as u64;
                            if total > EVENTS {
                                return Err(fault("PROTOCOL", "事件总量超过限制"));
                            }
                            if let Some(f) = &mut events {
                                f.write_all(&line).map_err(io)?;
                            }
                            stream.push(&line)?;
                            if matches!(stream.end, Some(End::Cancelled)) && stopping.is_some() {
                                status(pid, birth, State::Stopping, stream.steps)?;
                            }
                            if stream.started && stream.end.is_none() {
                                let state = if stopping.is_some() {
                                    State::Stopping
                                } else {
                                    State::Running
                                };
                                status(pid, birth, state, stream.steps)?;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => eof = true,
                    }
                } else {
                    thread::sleep(Duration::from_millis(8));
                }
                let exited = child.try_wait().map_err(proc_error)?.is_some();
                if exited && eof {
                    break;
                }
                if !exited
                    && matches!(stream.end, None | Some(End::Cancelled))
                    && self.bus.stopped()
                {
                    if !self.run {
                        return Err(proc_error("关闭时已停止预检"));
                    }
                    if stopping.is_none() {
                        // A peer may finish between the stop click and the write.
                        // Its terminal event and wait status still take precedence.
                        let _ = send(
                            &mut input,
                            json!({"protocol":1,"op":"cancel","run_id":self.id}),
                        );
                        stopping = Some(Instant::now());
                        status(pid, birth, State::Stopping, stream.steps)?;
                    } else if stopping.is_some_and(|s| s.elapsed() >= Duration::from_secs(2)) {
                        child.kill().map_err(proc_error)?;
                        forced = true;
                        break;
                    }
                }
                if start.elapsed() > Duration::from_secs(60) {
                    return Err(proc_error("本机小算例超时，已停止"));
                }
            }
            if let Some(f) = &events {
                f.sync_all().map_err(io)?;
            }
            Ok(())
        })();
        drop(rx);
        drop(input);
        if outcome.is_err() {
            let _ = child.kill();
        }
        let waited = child.wait();
        drop(job);
        let read = reader.join().map_err(|_| proc_error("事件读取线程异常"));
        let logged = logger.join().map_err(|_| proc_error("日志读取线程异常"));
        let code = waited.map_err(proc_error)?.code();
        let end = (|| {
            outcome?;
            read?;
            logged??;
            if forced {
                return Ok(End::Cancelled);
            }
            classify_exit(code, stream.end, stopping.is_some())
        })();
        Ok(Outcome { code, forced, end })
    }
}
