//! One isolated directory and one worker per request. The Port owns submission,
//! cancellation and presentation events. The original wire is retained here.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use tube_studio::parse_document as parse;

type Res<T> = Result<T, String>;
const MIB: u64 = 1 << 20;

fn check(ok: bool, msg: &str) -> Res<()> {
    if ok {
        Ok(())
    } else {
        Err(msg.into())
    }
}
fn io(e: std::io::Error) -> String {
    format!("INCOMPLETE:本机文件或进程访问失败，请核对安装、权限和空间（{e}）")
}
fn text(v: &Value) -> Res<&str> {
    v.as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "UNSUPPORTED:缺少文本字段".into())
}
fn hash(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
fn inside(root: &Path, rel: &str) -> Res<PathBuf> {
    let mut p = root.to_owned();
    for part in rel.split('/') {
        let base = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        check(
            !part.is_empty()
                && !part.ends_with(['.', ' '])
                && !part.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
                && !part.chars().any(char::is_control)
                && !matches!(base.as_str(), "AUX" | "CON" | "NUL" | "PRN")
                && !matches!(
                    base.as_bytes(),
                    [b'C', b'O', b'M', b'0'..=b'9'] | [b'L', b'P', b'T', b'0'..=b'9']
                ),
            "UNSUPPORTED:工程路径不合法",
        )?;
        p.push(part);
        match p.symlink_metadata() {
            Ok(m) => {
                check(!m.is_symlink(), "UNSUPPORTED:不接受链接")?;
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    check(
                        m.file_attributes() & 0x400 == 0,
                        "UNSUPPORTED:请使用本机普通文件",
                    )?;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io(e)),
        }
    }
    Ok(p)
}
fn read(base: &Path, rel: &str, limit: u64) -> Res<Vec<u8>> {
    let p = inside(base, rel)?;
    let f = File::open(&p).map_err(|_| format!("INCOMPLETE:找不到或无法读取 {rel}"))?;
    let m = f.metadata().map_err(io)?;
    check(m.is_file() && m.len() <= limit, "BUDGET:文件类型或大小超限")?;
    let mut data = Vec::with_capacity(m.len() as usize);
    f.take(limit + 1).read_to_end(&mut data).map_err(io)?;
    check(
        data.len() as u64 == m.len(),
        "INCOMPLETE:文件读取期间长度有变",
    )?;
    Ok(data)
}
fn save(base: &Path, rel: &str, data: &[u8]) -> Res<()> {
    let p = inside(base, rel)?;
    if !p.exists() {
        let dir = p.parent().ok_or("缺少任务父目录")?;
        fs::create_dir_all(dir).map_err(io)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
        tmp.write_all(data).map_err(io)?;
        tmp.as_file().sync_all().map_err(io)?;
        tmp.persist_noclobber(&p).map_err(|e| io(e.error))?;
    }
    check(
        read(base, rel, data.len() as u64)? == data,
        "HASH:目标快照与来源不符",
    )
}
fn record(base: &Path, rel: &str, value: &Value) -> Res<()> {
    save(base, rel, format!("{value}\n").as_bytes())
}

/// Copy referenced originals and optional display caches only, byte for byte.
/// No arbitrary directory traversal and no CAD files enter the wire bundle.
pub fn snapshot(src: &Path, dst: &Path) -> Res<()> {
    let bytes = read(src, "project.json", 8 * MIB)?;
    let scene = parse(&bytes)?;
    check(scene["schema"] == "tube-scene/2.0", "工程版本错误")?;
    let mut seen = std::collections::HashSet::new();
    for node in scene["nodes"]
        .as_array()
        .ok_or("缺少工程节点")?
        .iter()
        .filter(|n| n["kind"] == "mesh")
    {
        let mut g = node["geometry"].clone();
        let path = g
            .as_object_mut()
            .ok_or("缺少几何")?
            .remove("path")
            .ok_or("缺少几何路径")?;
        let rel = text(&path)?;
        check(
            rel.starts_with("assets/") || matches!(rel, "tube.obj" | "box.stl"),
            "模型原件须位于工程资产目录",
        )?;
        let key = hash(g.to_string().as_bytes());
        if !seen.insert((rel.to_owned(), key.clone())) {
            continue;
        }
        let data = read(src, rel, 64 * MIB)?;
        check(g["sha256"] == hash(&data), "HASH:模型原件有变，请重新导入")?;
        save(dst, rel, &data)?;
        let meta = format!("cache/{key}/object.json");
        if inside(src, &meta)?.is_file() {
            let descriptor = read(src, &meta, 8 * MIB)?;
            let mesh = format!("cache/{key}/mesh.obj");
            let raw = read(src, &mesh, 128 * MIB)?;
            check(
                parse(&descriptor)?["sha256"] == hash(&raw),
                "HASH:显示缓存已变化",
            )?;
            save(dst, &mesh, &raw)?;
            save(dst, &meta, &descriptor)?;
        }
    }
    save(dst, "project.json", &bytes)
}

fn stage(root: &Path, dir: &Path, req: &mut Value) -> Res<()> {
    let op = text(&req["op"])?.to_owned();
    let b = &mut req["body"];
    match op.as_str() {
        "import" => {
            let rel = text(&b["path"])?;
            let ext = rel
                .rsplit_once('.')
                .ok_or("缺少模型扩展名")?
                .1
                .to_ascii_lowercase();
            check(
                matches!(ext.as_str(), "step" | "stp" | "obj" | "stl"),
                "仅支持 STEP/STP、OBJ 和 STL",
            )?;
            let name = format!("model.{ext}");
            save(dir, &name, &read(root, rel, 64 * MIB)?)?;
            b["path"] = json!(name);
        }
        "prepare" => {
            let src = inside(root, text(&b["project"])?)?;
            check(src.ends_with("project.json"), "请指定工程的 project.json")?;
            snapshot(src.parent().ok_or("缺少原件目录")?, dir)?;
            b["project"] = json!("project.json");
        }
        "preflight" | "launch" => {
            let src = inside(root, text(&b["bundle"])?)?;
            check(src.ends_with("bundle"), "需指定工作台生成的数值包")?;
            let input = read(&src, "input.json", MIB)?;
            let eps = read(&src, "eps.bin", 128 * MIB)?;
            let payload = parse(&input)?;
            check(
                b["input_sha256"] == hash(&input) && payload["eps"]["sha256"] == hash(&eps),
                "HASH:冻结输入或电边材料已变化",
            )?;
            let project = src.parent().ok_or("缺少冻结工程")?;
            if op == "launch" {
                snapshot(project, dir)?;
            }
            check(
                payload["scene_sha256"]
                    == hash(&read(
                        if op == "launch" { dir } else { project },
                        "project.json",
                        8 * MIB,
                    )?),
                "HASH:工程与当前数值包不一致",
            )?;
            save(dir, "bundle/input.json", &input)?;
            save(dir, "bundle/eps.bin", &eps)?;
            b["bundle"] = json!("bundle");
        }
        "capabilities" => {}
        _ => return Err("UNSUPPORTED:本机未知请求".into()),
    }
    if !b["target"].is_null() {
        check(
            matches!(text(&b["target"]["engine"])?, "local.cpu" | "local.gpu"),
            "禁止经本机进程执行远程任务",
        )?;
    }
    Ok(())
}

/// Keep the direct worker stream separate from the Port's joined timeline.
fn checked_event(line: &[u8], req: &Value, seq: u64) -> Res<Value> {
    check(
        line.len() <= MIB as usize && line.ends_with(b"\n"),
        "本机回执不完整或过长",
    )?;
    let e = parse(line)?;
    check(
        e["id"] == req["id"]
            && e["run_id"] == req["body"]["run_id"]
            && e["seq"] == seq
            && e["v"] == 2
            && e["body"].is_object()
            && e.get("fixture_only").is_none()
            && e["body"].get("fixture_only").is_none(),
        "本机回执归属、版本或序号异常",
    )?;
    Ok(e)
}
fn translate(e: &mut Value, prefix: &str) -> Res<()> {
    for (field, names) in [
        ("manifest", &["import.json", "result.json"][..]),
        ("preview", &["preview.json"][..]),
        ("bundle", &["bundle"][..]),
    ] {
        if let Some(path) = e["body"][field].as_str() {
            check(names.contains(&path), "未知回执文件名")?;
            e["body"][field] = json!(format!("{prefix}/{path}"));
        }
    }
    Ok(())
}

fn stream(out: impl Read, tx: mpsc::SyncSender<Res<Vec<u8>>>) {
    let mut reader = BufReader::new(out);
    loop {
        let mut buf = Vec::new();
        match (&mut reader).take(MIB + 1).read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {
                if tx.send(Ok(buf)).is_err() {
                    break;
                }
            }
            Err(e) => {
                let _ = tx.send(Err(io(e)));
                break;
            }
        }
    }
}

// Keep the executable and its geometry checks together when upgrading in place.
// Historical results are verified from their own manifest, outside this path.
fn check_installation(worker: &Path) -> Res<()> {
    let metadata = worker.with_file_name("adapter.json");
    let manifest = include_bytes!("../../local/adapter.json");
    check(
        fs::read(metadata).map_err(io)?.as_slice() == manifest,
        "STALE:几何与计算组件版本不匹配，请从同一发行包恢复工作台及 local 目录",
    )
}

fn create_log(dir: &Path) -> Res<File> {
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1); // FILE_SHARE_READ only while collecting the stream.
    }
    options.open(dir.join("worker.jsonl")).map_err(io)
}

fn check_log(exit: &Value, events: &[u8]) -> Res<()> {
    let digest = hash(events);
    let size = events.len() as u64;
    // Previous releases only recorded the hash of the process output.
    check(
        exit["worker_log_sha256"] == digest
            && exit.get("worker_log_bytes").is_none_or(|n| n == size)
            && exit
                .get("after_sync")
                .is_none_or(|s| s["bytes"] == size && s["sha256"] == digest),
        "HASH:进程事件流与刷盘或重读结果不一致",
    )
}

pub fn execute(root: &Path, request: &Value, emit: &mut dyn FnMut(Value)) -> Res<()> {
    check_installation(&crate::worker())?;
    #[cfg(target_os = "macos")]
    check(
        fs::read(crate::worker()).map_err(io)? == include_bytes!("../../local/mac_worker.py"),
        "STALE:macOS 转换启动器与程序版本不一致",
    )?;
    let op = text(&request["op"])?;
    let launch = op == "launch";
    let uid = text(&request["id"])?;
    let run = &request["body"]["run_id"];
    let prefix = if launch {
        format!("runs/{}", text(run)?)
    } else {
        format!("work/{uid}")
    };
    let dir = inside(root, &prefix)?;
    if !launch {
        fs::create_dir_all(dir.parent().ok_or("未知任务目录")?).map_err(io)?;
        fs::create_dir(&dir).map_err(io)?;
    }
    let mut req = request.clone();
    stage(root, &dir, &mut req)?;
    let wire = format!("{req}\n");
    check(wire.len() <= MIB as usize, "请求超过 1 MiB")?;
    save(&dir, "request.json", wire.as_bytes())?;
    let mut log = create_log(&dir)?;
    let stderr = File::create_new(dir.join("stderr.log")).map_err(io)?;
    let mut cmd = Command::new(crate::python()?);
    // The sealed STEP adapter looks up TubeFDTD/cad-v2 below LOCALAPPDATA.
    // Restrict the override to the conversion process, never the GUI or SSH.
    if matches!(op, "import" | "prepare") {
        let installed = crate::base();
        if installed.join("TubeFDTD/cad-v2").is_dir() {
            cmd.env("LOCALAPPDATA", installed);
        } else if cfg!(target_os = "macos") {
            let data = tube_studio::application_data()?;
            cmd.env("LOCALAPPDATA", data.parent().ok_or("找不到应用数据目录")?);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let started = Instant::now();
    let mut child = cmd
        .args(["-I", "-B", "-X", "utf8"])
        .arg(crate::worker())
        .arg("--stdio")
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(stderr)
        .spawn()
        .map_err(io)?;
    let pid = child.id();
    let mut seq = 0;
    let mut last = Value::Null;
    let mut forced = false;
    let mut stop_since = None;
    let mut raw_hash = Sha256::new();
    let mut total_bytes = 0;
    let collect = (|| -> Res<()> {
        let stdout = child.stdout.take().ok_or("本机结果管道不可用")?;
        let (tx, rx) = mpsc::sync_channel(8);
        thread::spawn(move || stream(stdout, tx));
        child
            .stdin
            .take()
            .ok_or("本机请求管道不可用")?
            .write_all(wire.as_bytes())
            .map_err(io)?;
        let mut eof = false;
        loop {
            if launch && dir.join("cancel.request").exists() {
                stop_since.get_or_insert_with(Instant::now);
            }
            if started.elapsed().as_secs() >= (if launch { 330 } else { 145 })
                || stop_since.is_some_and(|t| t.elapsed().as_secs() >= 15)
            {
                if child.try_wait().map_err(io)?.is_none() {
                    child.kill().map_err(io)?;
                    forced = true;
                }
                break;
            }
            if eof {
                if child.try_wait().map_err(io)?.is_some() {
                    break;
                }
                thread::sleep(Duration::from_millis(15));
                continue;
            }
            let row = match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(r) => r?,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    eof = true;
                    continue;
                }
            };
            total_bytes += row.len() as u64;
            check(total_bytes <= 128 * MIB, "BUDGET:本机事件日志超出 128 MiB")?;
            log.write_all(&row).map_err(io)?;
            raw_hash.update(&row);
            seq += 1;
            let mut event = checked_event(&row, &req, seq)?;
            translate(&mut event, &prefix)?;
            check(last.is_null(), "检测到终态后的额外回执")?;
            match text(&event["type"])? {
                "state"
                    if matches!(
                        event["body"]["state"].as_str(),
                        Some("preparing" | "checked" | "running" | "solver_exited" | "exporting")
                    ) =>
                {
                    emit(event)
                }
                "progress" if launch => emit(event),
                "capabilities" if op == "capabilities" && req["body"]["target"].is_null() => {
                    emit(event)
                }
                _ => last = event,
            }
        }
        Ok(())
    })();
    if collect.is_err() && child.try_wait().map_err(io)?.is_none() {
        let _ = child.kill();
        forced = true;
    }
    let status = child.wait().map_err(io)?;
    log.sync_all().map_err(io)?;
    let synced = read(&dir, "worker.jsonl", 128 * MIB);
    drop(log);
    let exit = json!({"pid":pid,"code":status.code(),"success":status.success(),
        "forced_stop":forced,"elapsed_ms":started.elapsed().as_millis(),"request_sha256":hash(wire.as_bytes()),
        "worker_log_sha256":format!("{:x}",raw_hash.finalize()),"worker_log_bytes":total_bytes,
        "after_sync":synced.as_ref().ok().map(|data| json!({"bytes":data.len(),"sha256":hash(data)})),
        "run_id":run,"id":uid});
    drop(synced);
    record(&dir, "exit.json", &exit)?;
    collect?;
    check(
        exit["after_sync"]["bytes"] == total_bytes
            && exit["after_sync"]["sha256"] == exit["worker_log_sha256"],
        "HASH:进程事件流刷盘核对失败",
    )?;
    let make = |ty: &str, body: Value| json!({"v":2,"seq":seq+1,"id":uid,"run_id":run,"type":ty,"body":body});
    if forced && launch {
        emit(make("state", json!({"state":"forced_stop"})));
        return Ok(());
    }
    if last["type"] == "error" {
        emit(last);
        return Ok(());
    }
    check(
        !forced && status.success() && seq > 0,
        "INCOMPLETE:本机进程未正常返回，请检查依赖、资源及 stderr.log",
    )?;
    if !launch {
        let expected = match op {
            "import" => "imported",
            "prepare" => "prepared",
            "preflight" => "checked",
            "capabilities" if req["body"]["target"].is_null() => return Ok(()),
            _ => "capabilities",
        };
        check(last["type"] == expected, "本机回包与操作不符")?;
        emit(last);
        return Ok(());
    }
    check(last["type"] == "state", "本机启动未收到终态")?;
    if last["body"]["state"] == "cancelled" {
        check(!dir.join("result.json").exists(), "已取消任务出现冲突结果")?;
        emit(last);
        return Ok(());
    }
    check(last["body"]["state"] == "exported", "本机进程退出但未导出")?;
    emit(last);
    let verification = inspect(&dir, text(run)?)?;
    record(&dir, "verification.json", &verification)?;
    emit(make(
        "verified",
        json!({"state":"verified","manifest":format!("{prefix}/result.json"),
        "manifest_sha256":verification["manifest_sha256"],"physical_acceptance":"not_performed"}),
    ));
    Ok(())
}

// The owner records the original root-relative path and redacts the ticket.
// The worker request instead uses the staged bundle and an actual ticket.
fn check_owner(owner: &Value, req: &Value) -> Res<()> {
    check(
        owner["v"] == 2
            && owner["op"] == "launch"
            && owner["id"].is_string()
            && owner["id"] == req["id"]
            && owner["body"]["run_id"] == req["body"]["run_id"]
            && owner["body"]["target"] == req["body"]["target"]
            && owner["body"]["input_sha256"] == req["body"]["input_sha256"],
        "OWNER:任务登记与本机启动请求的编号、引擎或输入不一致",
    )
}

fn inspect(dir: &Path, run_id: &str) -> Res<Value> {
    let exit = parse(&read(dir, "exit.json", MIB)?)?;
    let req_data = read(dir, "request.json", MIB)?;
    let req = parse(&req_data)?;
    check_owner(&parse(&read(dir, "owner.json", MIB)?)?, &req)?;
    let b = &req["body"];
    let target = &b["target"];
    let lock = parse(&read(dir, "launch.lock", MIB)?)?;
    check(
        exit["success"] == true
            && exit["code"] == 0
            && exit["forced_stop"] == false
            && exit["request_sha256"] == hash(&req_data)
            && exit["run_id"] == run_id
            && exit["id"] == req["id"]
            && req["v"] == 2
            && req["op"] == "launch"
            && b["run_id"] == run_id
            && b["bundle"] == "bundle"
            && lock["run_id"] == run_id
            && lock["input_sha256"] == b["input_sha256"],
        "INCOMPLETE:请求、启动锁、退出或任务归属不一致",
    )?;
    let raw = read(dir, "result.json", MIB)?;
    let digest = hash(&raw);
    let result = parse(&raw)?;
    let input_raw = read(dir, "bundle/input.json", MIB)?;
    let input = parse(&input_raw)?;
    check(
        b["input_sha256"] == hash(&input_raw)
            && result["input_sha256"] == b["input_sha256"]
            && input["eps"]["sha256"] == hash(&read(dir, "bundle/eps.bin", 128 * MIB)?)
            && input["scene_sha256"] == hash(&read(dir, "project.json", 8 * MIB)?)
            && result["id"] == req["id"]
            && result["run_id"] == run_id
            && result["schema"] == "tube-result/2.0"
            && result.get("protocol").is_none()
            && result["physical_acceptance"] == "not_performed",
        "HASH:模型、材料或结果与本次请求不一致",
    )?;
    let versions = &result["versions"];
    for key in ["kernel_commit", "adapter_manifest_sha256", "worker_sha256"] {
        check(
            versions[key].is_string() && input[key] == versions[key],
            "STALE:求解器版本与冻结输入不符",
        )?;
    }
    let device = &result["device"];
    check(
        target["engine"] == result["engine"]
            && target["precision"] == result["precision"]
            && target["device_index"] == device["index"]
            && device["id"].is_string()
            && result["job_id"].is_null()
            && result["allocation"].is_null()
            && match text(&target["engine"])? {
                "local.cpu" => {
                    result["backend"] == "numpy"
                        && device["index"].is_null()
                        && device["threads"] == 1
                        && versions["cupy"].is_null()
                }
                "local.gpu" => {
                    result["backend"] == "cuda"
                        && target["precision"] == "fp32"
                        && versions["cupy"].is_string()
                        && device["index"].is_u64()
                        && result["resources"]["actual_cuda_index"] == device["index"]
                }
                _ => false,
            },
        "NO_DEVICE:实际后端、设备或精度不符",
    )?;
    let events = read(dir, "worker.jsonl", 128 * MIB)?;
    check_log(&exit, &events)?;
    let mut states = [
        "checked",
        "running",
        "solver_exited",
        "exporting",
        "exported",
    ]
    .into_iter();
    let mut running = false;
    let total = input["physics"]["steps"].as_u64().ok_or("缺少步数")?;
    let mut step = 0;
    for (i, row) in events.split_inclusive(|c| *c == b'\n').enumerate() {
        let e = checked_event(row, &req, i as u64 + 1)?;
        let body = &e["body"];
        if e["type"] == "progress" && running {
            step = (step + 8).min(total);
            check(
                body["step"] == step && body["total"] == total,
                "INCOMPLETE:进度与请求不一致",
            )?;
        } else {
            let phase = states.next().ok_or("终态后出现额外事件")?;
            check(
                e["type"] == "state" && body["state"] == phase,
                "INCOMPLETE:求解或导出证据缺失",
            )?;
            running = phase == "running";
            if phase == "exported" {
                check(
                    body["manifest"] == "result.json" && body["manifest_sha256"] == digest,
                    "HASH:结果清单与退出前报告不符",
                )?;
            }
        }
    }
    check(
        states.next().is_none() && step == total,
        "INCOMPLETE:求解或导出未完成",
    )?;
    // Read the same independently bounded bytes and dimensions as the viewer.
    // This rechecks monitor units/times, fields, spectra, finiteness and hashes.
    tube_studio::verify_result(&dir.join("result.json"), run_id)?;
    Ok(
        json!({"run_id":run_id,"state":"verified","input_sha256":result["input_sha256"],
        "eps_sha256":result["eps_sha256"],"target":target,"device":device,
        "manifest_sha256":digest,"exit_sha256":hash(&read(dir,"exit.json",MIB)?),
        "arrays":result["arrays"],"physical_acceptance":"not_performed"}),
    )
}

pub fn verify(dir: &Path, run_id: &str) -> Res<()> {
    check(
        parse(&read(dir, "verification.json", 2 * MIB)?)? == inspect(dir, run_id)?,
        "HASH:复验与首次通过记录不一致",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_rejects_zero_filled_intervals_and_conflicting_sync_receipts() -> Res<()> {
        let dir = tempfile::tempdir().map_err(io)?;
        let mut log = create_log(dir.path())?;
        let bytes = b"{\"state\":\"running\"}\n".repeat(640);
        for row in bytes.split_inclusive(|b| *b == b'\n') {
            log.write_all(row).map_err(io)?;
        }
        log.sync_all().map_err(io)?;
        assert_eq!(read(dir.path(), "worker.jsonl", MIB)?, bytes);
        #[cfg(windows)]
        assert!(File::options()
            .write(true)
            .open(dir.path().join("worker.jsonl"))
            .is_err());
        drop(log);
        let mut exit = json!({"worker_log_sha256":hash(&bytes)});
        check_log(&exit, &bytes)?;
        exit["after_sync"] = json!({"bytes":bytes.len(), "sha256":hash(&bytes)});
        let mut reopened = read(dir.path(), "worker.jsonl", MIB)?;
        check_log(&exit, &reopened)?;
        reopened[10599..11098].fill(0);
        assert!(check_log(&exit, &reopened)
            .unwrap_err()
            .starts_with("HASH:"));
        exit["after_sync"]["sha256"] = json!(hash(&reopened));
        assert!(check_log(&exit, &bytes).unwrap_err().starts_with("HASH:"));
        Ok(())
    }

    #[test]
    fn reject_mixed_installations_before_launch() {
        let dir = tempfile::tempdir().unwrap();
        let metadata = dir.path().join("adapter.json");
        let script = dir.path().join("worker.py");
        assert!(check_installation(&script).is_err());
        let mut bytes = include_bytes!("../../local/adapter.json").to_vec();
        fs::write(&metadata, &bytes).unwrap();
        check_installation(&script).unwrap();
        bytes[0] ^= 1;
        fs::write(metadata, bytes).unwrap();
        assert!(check_installation(&script)
            .unwrap_err()
            .starts_with("STALE:"));
    }

    #[test]
    fn only_private_files() {
        let d = tempfile::tempdir().unwrap();
        for name in [
            "",
            "/outside",
            "../outside",
            "D:/outside",
            "x\\y",
            "NUL.bin",
            "x:ads",
            "x/./y",
        ] {
            assert!(inside(d.path(), name).is_err());
        }
        assert!(inside(d.path(), "assets/模型.step").is_ok());
    }

    #[test]
    fn immutable_referenced_assets() -> Res<()> {
        let src = tempfile::tempdir().map_err(io)?;
        let dst = tempfile::tempdir().map_err(io)?;
        let root = src.path();
        let scene = json!({"schema":"tube-scene/2.0","nodes":[{"kind":"mesh",
            "geometry":{"path":"tube.obj","sha256":hash(b"mesh")}}]});
        record(root, "project.json", &scene)?;
        save(root, "tube.obj", b"mesh")?;
        save(root, "unrelated.log", b"private")?;
        snapshot(root, dst.path())?;
        snapshot(root, dst.path())?;
        assert_eq!(read(dst.path(), "tube.obj", MIB)?, b"mesh");
        assert!(!dst.path().join("unrelated.log").exists());
        fs::write(root.join("tube.obj"), b"altered").map_err(io)?;
        assert!(snapshot(root, dst.path()).is_err());
        assert_eq!(read(dst.path(), "tube.obj", MIB)?, b"mesh");
        Ok(())
    }

    #[test]
    fn reject_modified_owner() {
        let req = json!({"v":2,"op":"launch","id":"request","body":{
            "run_id":"job","bundle":"bundle","ticket":"test",
            "target":{"engine":"local.cpu","precision":"fp32","device_index":null},
            "input_sha256":hash(b"input")}});
        let mut owner = req.clone();
        owner["body"]["bundle"] = json!("work/prepared/bundle");
        owner["body"]["ticket"] = Value::Null;
        assert!(check_owner(&owner, &req).is_ok());
        for pointer in [
            "/id",
            "/body/run_id",
            "/body/input_sha256",
            "/body/target/engine",
            "/body/target/precision",
            "/body/target/device_index",
        ] {
            let mut changed = owner.clone();
            *changed.pointer_mut(pointer).unwrap() = json!("other");
            assert!(check_owner(&changed, &req).is_err());
        }
    }

    #[test]
    fn reject_cross_job_or_fixture_event() {
        let req = json!({"id":"req","body":{"run_id":"job"}});
        let mut e = json!({"id":"req","run_id":"job","v":2,"seq":1,
            "type":"state","body":{"state":"running"}});
        let test = |v: &Value| checked_event(format!("{v}\n").as_bytes(), &req, 1);
        assert!(test(&e).is_ok());
        e["run_id"] = json!("other");
        assert!(test(&e).is_err());
        e["run_id"] = json!("job");
        e["body"]["fixture_only"] = json!(true);
        assert!(test(&e).is_err());
    }
}
