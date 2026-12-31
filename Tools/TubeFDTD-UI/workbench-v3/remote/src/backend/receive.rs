//! Resumable downloads into a private staging tree. Never display a partial
//! manifest and never trust a remote path, transfer offset or digest by itself.
use super::*;
use std::collections::BTreeSet;

// Two time-domain fields and six files shared by every backend. Each monitor
// adds exactly one E/H pair, irrespective of the number of frequencies.
const REQUIRED: [&str; 8] = [
    "e.bin",
    "z0h.bin",
    "worker.jsonl",
    "stderr.log",
    "exit.json",
    "result.json",
    "request.json",
    "bundle/input.json",
];
const RESULT_BUDGET: u64 = 32 * MIB;
const INVENTORY_BUDGET: u64 = 44 * MIB;

fn allowed(name: &str) -> bool {
    if REQUIRED.contains(&name) {
        return true;
    }
    let Some(id) = name
        .strip_suffix(".e.bin")
        .or_else(|| name.strip_suffix(".h.bin"))
    else {
        return false;
    };
    ident(id)
        && safe_path(name)
        && id.as_bytes()[0].is_ascii_alphabetic()
        && !matches!(
            id.to_ascii_uppercase().as_bytes(),
            [b'C', b'O', b'M', b'0'..=b'9'] | [b'L', b'P', b'T', b'0'..=b'9']
        )
}

fn inventory(v: &Value) -> Res<BTreeMap<String, (u64, String)>> {
    let items = v.as_object().ok_or(SHORT)?;
    guard(
        (REQUIRED.len() + 2..=REQUIRED.len() + 2 * 64).contains(&items.len()),
        SHORT,
    )?;
    guard(REQUIRED.iter().all(|name| items.contains_key(*name)), SHORT)?;
    let mut files = BTreeMap::new();
    let mut aliases = BTreeSet::new();
    let mut left = INVENTORY_BUDGET;
    let mut result_left = RESULT_BUDGET;
    for (name, spec) in items {
        guard(
            allowed(name) && aliases.insert(name.to_ascii_lowercase()),
            INVALID,
        )?;
        let size = spec[0].as_u64().ok_or(SHORT)?;
        let sum = string(&spec[1])?;
        // Reject incomplete pairs and oversized output before requesting bytes.
        // The independent layout and digest checks still run after download.
        if name.ends_with(".bin") || name == "result.json" {
            result_left = result_left.checked_sub(size).ok_or(LIMIT)?;
            if let Some(id) = name.strip_suffix(".e.bin") {
                guard(items.contains_key(&format!("{id}.h.bin")), SHORT)?;
            } else if let Some(id) = name.strip_suffix(".h.bin") {
                guard(items.contains_key(&format!("{id}.e.bin")), SHORT)?;
            }
        }
        let limit = match name.as_str() {
            "worker.jsonl" | "stderr.log" => 4 * MIB,
            n if n.ends_with(".bin") => RESULT_BUDGET,
            _ => MIB,
        };
        guard(size <= limit && size <= left, LIMIT)?;
        guard(
            spec.as_array().is_some_and(|v| v.len() == 2) && digest(sum),
            HASH,
        )?;
        left -= size;
        files.insert(name.clone(), (size, sum.to_owned()));
    }
    Ok(files)
}

fn isolate(file: &Path, base: &Path) -> Res<()> {
    fs::rename(file, base.join(format!("quarantine-{}", token()?))).map_err(io)
}

fn matches_file(path: &Path, size: u64, sum: &str) -> Res<()> {
    let bytes = read(path, size)?;
    guard(bytes.len() as u64 == size, SHORT)?;
    guard(sha(&bytes) == sum, HASH)
}

fn action(base: &Path, dir: &Path, name: &str, size: u64, sum: &str) -> Res<Option<String>> {
    let p = dir.join(name);
    if p.try_exists().map_err(io)? {
        let meta = fs::symlink_metadata(&p).map_err(io)?;
        guard(meta.is_file(), INVALID)?;
        if meta.len() == size && matches_file(&p, size, sum).is_ok() {
            return Ok(None);
        }
        if meta.len() > 0 && meta.len() < size {
            // Recreate the prefix on a private inode before letting sftp write to it.
            // A stale download must never be a hard link to another local file.
            let prefix = read(&p, size)?;
            let mut tmp =
                tempfile::NamedTempFile::new_in(p.parent().ok_or(INVALID)?).map_err(io)?;
            tmp.write_all(&prefix).map_err(io)?;
            tmp.as_file().sync_all().map_err(io)?;
            tmp.persist(&p).map_err(|e| io(e.error))?;
            return Ok(Some(format!("reget {name} {name}\n")));
        }
        isolate(&p, base)?;
    }
    Ok(Some(format!("get {name} {name}\n")))
}

fn same_job(task: &Value, exit: &Value) -> bool {
    task["job_id"].as_str().is_some_and(|id| !id.trim().is_empty() && !id.contains(char::is_control))
        && exit["job_id"] == task["job_id"]
        && exit["run_id"] == task["task_id"]
        // Older receipts lack some scheduler attributes. A supplied value
        // must agree with the actual launch, even when a job ID was reused.
        && ["submit_time", "start_time"].iter().all(|&k| task.get(k).is_none_or(|value| value == &exit[k]))
        && ["engine", "precision"].iter().all(|&k| exit.get(k).is_none_or(|value| value == &task[k]))
        && task.get("node").is_none_or(|node| node.as_str().and_then(|n| n.split('.').next()) == exit["node"].as_str())
}

fn validate(
    dir: &Path,
    r: &Value,
    files: &BTreeMap<String, (u64, String)>,
    quarantine: Option<&Path>,
) -> Res<()> {
    let bundle = folder(dir, "bundle")?;
    for (name, (size, sum)) in files {
        let p = dir.join(name);
        if let Err(error) = matches_file(&p, *size, sum) {
            // Only isolate complete corrupt staging files. Partial files can
            // be resumed, and the caller handles verified copies as a unit.
            if let Some(base) = quarantine {
                if fs::symlink_metadata(&p).is_ok_and(|m| m.is_file() && m.len() >= *size) {
                    isolate(&p, base)?;
                }
            }
            return Err(error);
        }
    }
    let task = &r["task"];
    let req = strict(&read(&dir.join("request.json"), MIB)?)?;
    let body = &req["body"];
    let exit = strict(&read(&dir.join("exit.json"), MIB)?)?;
    let input = verify::input_metadata(&bundle, string(&task["input_sha256"])?)?;
    guard(
        input["eps"]["sha256"] == task["eps_sha256"]
            && req["v"] == 2
            && req["op"] == "launch"
            && req["id"] == task["request_id"]
            && body["run_id"] == task["task_id"]
            && body["input_sha256"] == task["input_sha256"]
            && body["bundle"] == "bundle"
            && body["target"]["engine"] == task["engine"]
            && body["target"]["precision"] == task["precision"]
            && task["total"] == input["physics"]["steps"]
            && task["step"] == task["total"],
        STALE,
    )?;
    guard(
        exit["code"] == 0
            && exit["launch_exit"] == 0
            && exit["preflight_exit"] == 0
            && exit["state"] == "exported"
            && same_job(task, &exit)
            && exit["input_sha256"] == task["input_sha256"]
            && exit["eps_sha256"] == task["eps_sha256"]
            && exit["result_sha256"] == files["result.json"].1,
        SHORT,
    )?;
    let result = verify::result(dir, &input, &req, string(&task["job_id"])?)?;
    guard(
        result["device"]["id"] == exit["device"]["id"]
            && result["allocation"]["job_partition"] == exit["partition"]
            && string(&result["node"])?.split('.').next() == exit["node"].as_str(),
        STALE,
    )?;
    let arrays = result["arrays"].as_array().ok_or(SHORT)?;
    guard(
        arrays.len() + 6 == files.len()
            && arrays
                .iter()
                .all(|a| a["file"].as_str().is_some_and(|p| files.contains_key(p))),
        SHORT,
    )?;
    let raw = read(&dir.join("worker.jsonl"), 4 * MIB)?;
    guard(raw.ends_with(b"\n"), GAP)?;
    let mut step = 0;
    let mut exported = false;
    for (i, line) in raw[..raw.len() - 1].split(|b| *b == b'\n').enumerate() {
        let row = strict(line)?;
        guard(
            !exported
                && row["seq"] == i + 1
                && row["v"] == 2
                && row["id"] == req["id"]
                && row["run_id"] == body["run_id"],
            GAP,
        )?;
        let detail = &row["body"];
        match string(&row["type"])? {
            "progress" => {
                let next = detail["step"].as_u64().ok_or(GAP)?;
                guard(next > step && detail["total"] == task["total"], GAP)?;
                step = next;
            }
            "state" if detail["state"] == "exported" => {
                guard(detail["manifest_sha256"] == exit["result_sha256"], HASH)?;
                exported = true;
            }
            "state" => (),
            _ => return Err(GAP.into()),
        }
    }
    guard(exported && task["total"] == step, GAP)
}

impl Session<'_> {
    pub(super) fn receive(&self, id: &str, mut r: Value) -> Res<Value> {
        let task = &r["task"];
        guard(
            r["dir"] == format!("{BACKEND}/tasks/{id}")
                && task["slurm"] == "COMPLETED"
                && task["integrity"] == "verified"
                && task["solver_exit"] == 0,
            SHORT,
        )?;
        let files = inventory(&r["files"])?;
        // The server hashes canonical sorted, compact ASCII JSON plus LF.
        // All accepted names and SHA-256 digests have a strict ASCII alphabet.
        let mut canonical = serde_json::to_vec(&files).map_err(|_| PROTOCOL)?;
        canonical.push(b'\n');
        guard(task["inventory_sha256"] == sha(&canonical), HASH)?;
        let base = child(&self.base()?, id)?;
        let _lock = lock(&base, "pull.lock")?;
        let target = base.join("verified");
        if target.try_exists().map_err(io)? {
            let existing = folder(&base, "verified")?;
            if let Err(error) = validate(&existing, &r, &files, None) {
                isolate(&existing, &base)?;
                return Err(format!("{error}，已隔离旧副本，请再次取回"));
            }
        } else {
            let stage = child(&base, "partial")?;
            child(&stage, "bundle")?;
            let preamble = format!("cd {BACKEND}/tasks/{id}\n");
            let mut batch = preamble.clone();
            let mut total = 0;
            let mut resumed = 0;
            let mut skipped = 0;
            for (name, (size, sum)) in &files {
                let Some(cmd) = action(&base, &stage, name, *size, sum)? else {
                    skipped += 1;
                    continue;
                };
                if total + size > 32 * MIB {
                    self.link.transfer(&stage, &batch, true)?;
                    total = 0;
                    batch = preamble.clone();
                }
                if cmd.starts_with("reget ") {
                    resumed += 1
                }
                batch.push_str(&cmd);
                total += size;
            }
            if batch != preamble {
                self.link.transfer(&stage, &batch, true)?
            }
            validate(&stage, &r, &files, Some(&base))?;
            persist(&stage, "verification.json", &r)?;
            fs::rename(&stage, &target).map_err(io)?;
            r["resumed_files"] = json!(resumed);
            r["reused_files"] = json!(skipped);
        }
        r["manifest"] = json!(format!(
            "backend-v1/{}/{id}/verified/result.json",
            string(&self.b["backend_id"])?
        ));
        Ok(r)
    }
}

#[test]
#[ignore = "requires a private copy of a completed optical fetch and receipt"]
fn verified_optical_exchange() {
    let base = std::path::PathBuf::from(std::env::var_os("TUBE_OPTICAL_REPLAY").unwrap());
    for tag in ["glass", "weak"] {
        let dir = base.join(tag);
        let receipt =
            strict(&std::fs::read(base.join(format!("receipt_{tag}.json"))).unwrap()).unwrap();
        let files = inventory(&receipt["files"]).unwrap();
        validate(&dir, &receipt, &files, None).unwrap();
        let sha = receipt["task"]["input_sha256"].as_str().unwrap();
        let input = verify::input(&dir.join("bundle"), sha).unwrap();
        let model = strict(input["optical_scene"].as_str().unwrap().as_bytes()).unwrap();
        assert_eq!(model["physics"]["source"]["kind"], "electric_dipole");
        assert_eq!(model["optics"]["accepted"].as_array().unwrap().len(), 8);
        verify::estimate(&input, &receipt["task"]).unwrap();
        assert_eq!(input["physics"], model["physics"]);
    }
}

#[test]
#[ignore = "run backend/windows/test_winqueue.py with TUBE_WINDOWS_FIXTURE first"]
fn verified_windows_fetch() {
    let root = PathBuf::from(std::env::var_os("TUBE_WINDOWS_FIXTURE").unwrap());
    let receipt = strict(&read(&root.join("fetch.json"), MIB).unwrap()).unwrap();
    let task = &receipt["task"];
    let id = string(&task["task_id"]).unwrap();
    let backend = string(&task["backend_id"]).unwrap();
    assert!(uuid(id) && uuid(backend));
    assert!(string(&task["job_id"]).unwrap().starts_with("win-"));
    let dir = root
        .join("backend-v1")
        .join(backend)
        .join(id)
        .join("verified");
    let files = inventory(&receipt["files"]).unwrap();
    validate(&dir, &receipt, &files, None).unwrap();
    let mut stale = receipt.clone();
    stale["task"]["job_id"] = json!("win-wrong");
    assert!(validate(&dir, &stale, &files, None).is_err());
}

#[test]
fn inventory_rejects_partial_monitors_and_oversize_before_transfer() {
    let mut files = json!({});
    for name in REQUIRED.into_iter().chain(["out.e.bin", "out.h.bin"]) {
        files[name] = json!([1, sha(b"x")]);
    }
    files["e.bin"][0] = json!(RESULT_BUDGET - 4);
    assert!(inventory(&files).is_ok());
    files["result.json"][0] = json!(2);
    assert_eq!(inventory(&files).unwrap_err(), LIMIT);
    files["result.json"][0] = json!(1);
    files["worker.jsonl"][0] = json!(4 * MIB + 1);
    assert_eq!(inventory(&files).unwrap_err(), LIMIT);
    files["worker.jsonl"][0] = json!(1);
    files["other.h.bin"] = files["out.h.bin"].clone();
    files.as_object_mut().unwrap().remove("out.h.bin");
    assert_eq!(inventory(&files).unwrap_err(), SHORT);
}

#[test]
fn job_identity_binds_supplied_scheduler_fields_to_exit() {
    let task = json!({"task_id":"run","job_id":"win-a","node":"host.example",
        "submit_time":"a","start_time":"b","engine":"remote.cpu","precision":"fp32"});
    let exit = json!({"run_id":"run","job_id":"win-a","node":"host",
        "submit_time":"a","start_time":"b","engine":"remote.cpu","precision":"fp32"});
    assert!(same_job(&task, &exit));
    for key in [
        "job_id",
        "node",
        "submit_time",
        "start_time",
        "engine",
        "precision",
    ] {
        let mut stale = task.clone();
        stale[key] = json!("stale");
        assert!(!same_job(&stale, &exit), "accepted {key}");
    }
    let legacy = json!({"task_id":"run","job_id":"123"});
    let mut old_exit = json!({"run_id":"run","job_id":"123"});
    assert!(same_job(&legacy, &old_exit));
    old_exit["job_id"] = json!(123);
    assert!(!same_job(&legacy, &old_exit));
}
