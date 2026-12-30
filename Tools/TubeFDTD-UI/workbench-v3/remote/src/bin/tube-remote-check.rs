//! Small diagnostic client for exactly the same Port as the desktop workbench.
//! No key import, free-form shell, local command or FDTD launch.
use serde_json::{json, Value};
use std::{
    env,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
fn main() {
    if let Err(e) = check() {
        eprintln!("{e}");
        std::process::exit(1)
    }
}
fn check() -> Result<(), String> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    let usage="tube-remote-check ROOT [capabilities|probe|resume|query] [cpu|gpu|UUID] [profile]。默认只检查连接和资源。probe 会申请一个最小环境检查作业。";
    if args.is_empty() || args.len() > 4 {
        return Err(usage.into());
    }
    let op = args.get(1).map(String::as_str).unwrap_or("capabilities");
    let device = args.get(2).map(String::as_str).unwrap_or("gpu");
    let profile = args.get(3).map(String::as_str).unwrap_or("cluster-test");
    let mut body = json!({});
    if matches!(op, "resume" | "query") {
        body["run_id"] = json!(device)
    } else {
        if !matches!(op, "probe" | "capabilities") || !matches!(device, "cpu" | "gpu") {
            return Err(usage.into());
        }
        body["target"] = json!({"engine":format!("remote.{device}"),"device_index":if device=="gpu"{json!(0)}else{Value::Null},
          "profile":profile,"precision":"fp32"});
        if op == "probe" {
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes).map_err(|_| "系统随机源不可用")?;
            bytes[6] = 0x40 | (bytes[6] & 15);
            bytes[8] = 0x80 | (bytes[8] & 63);
            let s = format!("{:032x}", u128::from_be_bytes(bytes));
            body["run_id"] = json!(format!(
                "{}-{}-{}-{}-{}",
                &s[0..8],
                &s[8..12],
                &s[12..16],
                &s[16..20],
                &s[20..]
            ));
        }
    }
    let mut port = tube_remote::open(PathBuf::from(&args[0]))?;
    port.send(json!({"v":2,"id":"check","op":op,"body":body}).to_string())?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(380) {
        if let Some(line) = port.poll() {
            println!("{line}");
            let v: Value = serde_json::from_str(&line).map_err(|_| "无效事件")?;
            if v["type"] == "error" || v["body"]["state"] == "failed" {
                return Err("操作未完成，请按事件提示检查。".into());
            }
            if v["type"] == "capabilities" && v["body"]["available"] == true
                || v["type"] == "verified"
                || op == "query" && v["type"] == "state"
                || v["body"]["state"] == "probed"
            {
                return Ok(());
            }
        } else {
            thread::sleep(Duration::from_millis(25))
        }
    }
    Err("检查窗口已结束，任务状态待核，请按原 UUID 恢复。".into())
}
