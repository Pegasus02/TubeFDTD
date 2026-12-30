//! Nonblocking v1 task port. Only the supervisor owns process and file handles.
#[rustfmt::skip]
#[path = "../../../contracts/v1/api.rs"]
pub mod api;
mod paths;
mod platform;
mod preflight;
mod process;
mod records;
pub use records::reopen_directory;
mod results;
#[cfg(test)]
mod tests;
mod wire;

use api::*;
use paths::*;
use preflight::validate;
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};
fn fault(code: &str, message: impl Into<String>) -> Fault {
    Fault {
        code: code.into(),
        field: None,
        message: message.into(),
    }
}
fn busy() -> Fault {
    fault("BUSY", "已有预检或求解在进行，请勿重复提交")
}

#[derive(Default)]
struct Control {
    busy: AtomicBool,
    shutdown: AtomicBool,
    stop: AtomicBool,
    active: Mutex<Option<String>>,
}
#[derive(Clone)]
struct Bus {
    control: Arc<Control>,
    tx: SyncSender<Event>,
}
impl Bus {
    fn emit(&self, event: Event) {
        let _ = self.tx.send(event);
    }
    fn err(&self, ticket: Option<u64>, id: Option<String>, fault: Fault) {
        self.emit(Event::Error { ticket, id, fault })
    }
    fn stopped(&self) -> bool {
        self.control.stop.load(SeqCst) || self.control.shutdown.load(SeqCst)
    }
    fn release(&self) {
        *self.control.active.lock().unwrap() = None;
        self.control.stop.store(false, SeqCst);
        self.control.busy.store(false, SeqCst);
    }
}

pub struct Runner {
    control: Arc<Control>,
    commands: SyncSender<Command>,
    events: Receiver<Event>,
    closed: bool,
}
impl Runner {
    pub fn new(ui_root: PathBuf, python: PathBuf) -> Result<Self, Fault> {
        Self::start(Paths::new(ui_root, python)?)
    }
    fn start(paths: Paths) -> Result<Self, Fault> {
        let (commands, rx) = mpsc::sync_channel(16);
        let (tx, events) = mpsc::sync_channel(512);
        let control = Arc::new(Control::default());
        let bus = Bus {
            control: control.clone(),
            tx,
        };
        thread::Builder::new()
            .name("tube-runner".into())
            .spawn(move || supervise(paths, rx, bus))
            .map_err(|e| fault("SPAWN", format!("无法启动任务线程，{e}")))?;
        Ok(Self {
            control,
            commands,
            events,
            closed: false,
        })
    }
}
impl TaskPort for Runner {
    fn send(&mut self, command: Command) -> Result<(), Fault> {
        let ctl = &self.control;
        if matches!(command, Command::Shutdown) {
            ctl.shutdown.store(true, SeqCst);
            return Ok(());
        }
        if ctl.shutdown.load(SeqCst) {
            return Err(fault("PROCESS", "任务管理器正在关闭"));
        }
        if let Command::Stop { id } = command {
            let active = ctl.active.lock().unwrap();
            if active.as_deref() != Some(&id) {
                return Err(fault("STALE", "该任务不属于当前活动进程"));
            }
            ctl.stop.store(true, SeqCst);
            return Ok(());
        }
        let reserve = matches!(command, Command::Start { .. } | Command::Preflight { .. });
        if reserve && ctl.busy.swap(true, SeqCst) {
            return Err(busy());
        }
        self.commands.try_send(command).map_err(|e| {
            if reserve {
                ctl.busy.store(false, SeqCst)
            }
            match e {
                mpsc::TrySendError::Full(_) => busy(),
                mpsc::TrySendError::Disconnected(_) => fault("PROCESS", "任务管理线程已退出"),
            }
        })
    }
    fn poll(&mut self) -> Option<Event> {
        if self.closed {
            return None;
        }
        match self.events.try_recv() {
            Ok(Event::Closed) | Err(mpsc::TryRecvError::Disconnected) => {
                self.closed = true;
                Some(Event::Closed)
            }
            Ok(event) => Some(event),
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }
}
impl Drop for Runner {
    fn drop(&mut self) {
        self.control.shutdown.store(true, SeqCst);
    }
}

struct Token {
    token: String,
    config: Config,
    env: preflight::Environment,
}
fn supervise(paths: Paths, rx: Receiver<Command>, bus: Bus) {
    let mut ready: Option<Token> = None;
    while !bus.control.shutdown.load(SeqCst) {
        let cmd = match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(cmd) => cmd,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => break,
        };
        match cmd {
            Command::Preflight { ticket, config } => {
                ready = None;
                let result =
                    preflight::check(&paths, &config, &bus).and_then(|env| Ok((unique()?, env)));
                bus.release();
                match result {
                    Ok((token, env)) => {
                        let e = &env.env;
                        let check=Check{token:token.clone(),config:config.clone(),dt_s:e.dt_s,frequency_hz:e.frequency_hz,output_bytes:env.output_bytes,
                            environment:format!("Python {} · NumPy {} FP64 · TubeFDTD {} · 可用内存 {} MiB，磁盘 {} MiB",e.python_version,e.numpy_version,e.package_version,env.ram_bytes>>20,env.disk_bytes>>20)};
                        ready = Some(Token { token, config, env });
                        bus.emit(Event::Checked { ticket, check });
                    }
                    Err(e) => bus.err(Some(ticket), None, e),
                }
            }
            Command::Start {
                ticket,
                config,
                token,
            } => {
                let started = (|| {
                    let stale = || fault("STALE", "预检已失效，请重新预检");
                    let prior = ready
                        .take()
                        .filter(|t| t.token == token && t.config == config)
                        .ok_or_else(stale)?;
                    let _gate = paths.gate()?;
                    let env = preflight::check(&paths, &config, &bus)?;
                    if !prior.env.matches(&env) || bus.stopped() {
                        return Err(stale());
                    }
                    records::launch(&paths, &bus, ticket, config, env)
                })();
                bus.release();
                match started {
                    Ok(run) => bus.emit(Event::Status { ticket, run }),
                    Err(e) => bus.err(Some(ticket), None, e),
                }
            }
            Command::List => match records::list(&paths, &bus) {
                Ok(r) => bus.emit(Event::History(r)),
                Err(e) => bus.err(None, None, e),
            },
            Command::Open { ticket, id } => match records::open(&paths, &id) {
                Ok(data) => bus.emit(Event::Loaded {
                    ticket,
                    data: Arc::new(data),
                }),
                Err(e) => bus.err(Some(ticket), Some(id), e),
            },
            Command::Stop { .. } | Command::Shutdown => unreachable!(),
        }
    }
    bus.emit(Event::Closed)
}
#[cfg(test)]
fn sample() -> Config {
    serde_json::from_str(include_str!("../../../contracts/v1/fixtures/plane-a.json")).unwrap()
}
