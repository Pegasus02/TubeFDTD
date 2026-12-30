//! TubeFDTD desktop v1 • review contract only. No runtime implementation.
//! Both consumers enable serde derive. See protocol.md for wire and validation rules.
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub schema: String,
    pub example: String,
    pub nx: u32,
    pub ny: u32,
    pub nz: u32,
    pub d_nm: u32,
    pub steps: u32,
    pub monitor_i: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Checking,
    Ready,
    Queued,
    Starting,
    Running,
    Stopping,
    Exited,
    Validating,
    Completed,
    Cancelled,
    Failed,
    Interrupted,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fault {
    pub code: String,
    pub field: Option<String>,
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct Check {
    pub token: String,
    pub config: Config,
    pub dt_s: f64,
    pub frequency_hz: f64,
    pub output_bytes: u64,
    pub environment: String,
}

#[derive(Clone, Debug)]
pub struct Run {
    pub id: String,
    pub config: Config,
    pub state: State,
    pub steps_done: Option<u32>,
    pub created_at: String,
    pub exit_code: Option<i32>,
    pub fault: Option<Fault>,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub run: Run,
    pub dt_s: f64,
    pub frequency_hz: f64,
    pub flux_w_s2: f64,
    pub max_error_v_m: f64,
    pub example_pass: bool,
    pub e: Arc<[f64]>,
    pub z0h: Arc<[f64]>,
    pub spectrum_e: Arc<[[f64; 2]]>,
    pub spectrum_h: Arc<[[f64; 2]]>,
}

#[derive(Clone, Debug)]
pub enum Command {
    Preflight { ticket: u64, config: Config },
    Start { ticket: u64, config: Config, token: String },
    Stop { id: String },
    List,
    Open { ticket: u64, id: String },
    Shutdown,
}

#[derive(Clone, Debug)]
pub enum Event {
    Checked { ticket: u64, check: Check },
    Status { ticket: u64, run: Run },
    Log { id: Option<String>, text: String },
    History(Vec<Run>),
    Loaded { ticket: u64, data: Arc<Snapshot> },
    Error { ticket: Option<u64>, id: Option<String>, fault: Fault },
    Closed,
}

pub trait TaskPort: Send {
    fn send(&mut self, command: Command) -> Result<(), Fault>;
    fn poll(&mut self) -> Option<Event>;
}
