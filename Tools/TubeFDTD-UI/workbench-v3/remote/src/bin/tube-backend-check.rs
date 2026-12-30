//! Exercise the same backend client as the desktop. Pass a single arguments
//! object over standard input. No free-form SSH commands or private key paths.
use serde_json::{json, Value};
use std::{
    env,
    io::{self, Read},
    path::PathBuf,
};
fn run() -> Result<Value, String> {
    let mut args = env::args_os().skip(1);
    let usage = "USAGE: tube-backend-check ROOT PROFILE OP < arguments.json";
    let root = PathBuf::from(args.next().ok_or(usage)?);
    let profile = args.next().ok_or(usage)?;
    let op = args.next().ok_or(usage)?;
    if args.next().is_some() {
        return Err(usage.into());
    }
    let mut data = Vec::new();
    io::stdin()
        .take(1_048_577)
        .read_to_end(&mut data)
        .map_err(|_| usage)?;
    if data.len() > 1_048_576 {
        return Err(usage.into());
    }
    let body = if data.iter().all(|b| b.is_ascii_whitespace()) {
        json!({})
    } else {
        serde_json::from_slice(&data).map_err(|_| usage)?
    };
    tube_remote::backend::call(
        &root,
        profile.to_str().ok_or(usage)?,
        op.to_str().ok_or(usage)?,
        body,
    )
}
fn main() {
    match run() {
        Ok(value) => println!("{value}"),
        Err(e) => {
            println!("{}", json!({"ok":false,"error":e}));
            std::process::exit(1)
        }
    }
}
