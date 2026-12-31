use crate::{api, project::*, viewport::Grid, Result};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};
pub const ENGINES: [&str; 4] = ["本机 CPU", "本机 GPU", "远程 CPU", "远程 GPU"];
pub fn targets() -> Value {
    serde_json::from_str(include_str!("../../spec/fixtures/targets.json")).unwrap()
}
pub struct Link {
    pub port: Box<dyn api::Port>,
    pub root: PathBuf,
    pub fixture: bool,
    pending: HashMap<String, Request>,
}
#[derive(Clone)]
pub struct Request {
    pub op: String,
    pub epoch: u64,
    pub body: Value,
    seq: u64,
}
impl Link {
    pub fn new(port: Box<dyn api::Port>, root: PathBuf, fixture: bool) -> Self {
        Self {
            port,
            root,
            fixture,
            pending: HashMap::new(),
        }
    }
    pub fn busy(&self, op: &str) -> bool {
        self.pending.values().any(|r| r.op == op)
    }
    pub fn send(&mut self, op: &str, epoch: u64, body: Value) -> Result<String> {
        if !matches!(op, "capabilities" | "query" | "cancel" | "resume") {
            check(!self.busy(op), "上次请求尚未完成，请等待回执")?;
        }
        let id = format!("req_{}", uuid());
        let s = json!({"v":api::WIRE_VERSION,"id":id,"op":op,"body":body}).to_string();
        check(s.len() < 1 << 20, "请求超过 1 MiB")?;
        self.port.send(s)?;
        self.pending.insert(
            id.clone(),
            Request {
                op: op.into(),
                epoch,
                body,
                seq: 0,
            },
        );
        Ok(id)
    }
    pub fn receive(&mut self) -> Result<Option<(Request, Value)>> {
        let Some(s) = self.port.poll() else {
            return Ok(None);
        };
        check(s.len() <= 1 << 20, "事件超过 1 MiB")?;
        let e = parse(s.as_bytes())?;
        let id = text(&e["id"])?;
        let mut r = self.pending.remove(id).ok_or("已拦截无对应请求的事件")?;
        check(
            e["v"] == api::WIRE_VERSION && e["seq"] == r.seq + 1 && e["body"].is_object(),
            "事件版本、次序或结构错误，已停止采用此请求",
        )?;
        check(
            self.fixture || !(e["fixture_only"] == true || e["body"]["fixture_only"] == true),
            "正式模式拒绝演示事件",
        )?;
        let ty = text(&e["type"])?;
        if let Some(run) = r.body["run_id"].as_str() {
            check(
                e["run_id"] == run || (ty == "error" && e["run_id"].is_null()),
                "回执与任务编号不匹配",
            )?;
        }
        let ok = match r.op.as_str() {
            "capabilities" => ty == "capabilities",
            "history" => ty == "history",
            "read" => ty == "verified",
            "import" => ty == "imported",
            "prepare" => ty == "prepared",
            "preflight" => matches!(ty, "prepared" | "checked"),
            "launch" | "resume" | "cancel" | "query" => matches!(
                ty,
                "progress"
                    | "verified"
                    | "cancel_requested"
                    | "cancelled"
                    | "forced_stop"
                    | "failed"
                    | "incomplete"
                    | "disconnected"
                    | "unknown"
            ),
            _ => false,
        };
        check(ok || matches!(ty, "error" | "state"), "回包类型与操作不符")?;
        let state = e["body"]["state"].as_str().unwrap_or(ty);
        let terminal = matches!(
            state,
            "cancelled" | "forced_stop" | "failed" | "incomplete" | "disconnected" | "unknown"
        ) || ty == "error";
        if !terminal
            && ((ty == "state" && r.op != "query")
                || ty == "progress"
                || ty == "cancel_requested"
                || (ty == "prepared" && r.op == "preflight"))
        {
            r.seq += 1;
            self.pending.insert(id.into(), r.clone());
        }
        Ok(Some((r, e)))
    }
    pub fn snapshot(&self, draft: &Draft) -> Result<String> {
        let dir = format!("drafts/{}", uuid());
        draft.write(&inside(&self.root, &dir)?, None)?;
        Ok(format!("{dir}/project.json"))
    }
}
pub fn reason(b: &Value) -> String {
    [
        b["code"].as_str(),
        b["field"].as_str(),
        b["message"].as_str(),
        b["hint"].as_str(),
    ]
    .into_iter()
    .flatten()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join(" · ")
}
pub fn phase(s: &str) -> &str {
    match s {
        "preparing" => "准备输入",
        "checked" => "预检通过",
        "transferring" => "传输中",
        "submitted" => "已提交",
        "queued" => "排队中",
        "running" => "求解中",
        "solver_exited" => "求解器已退出",
        "exporting" => "导出中",
        "exported" => "已导出，待核验",
        "verified" => "已核验",
        "cancel_requested" => "已请求取消",
        "cancelled" => "已取消",
        "forced_stop" => "强制结束",
        "failed" => "失败",
        "incomplete" => "结果不完整",
        "disconnected" => "连接中断",
        "unknown" => "状态待核",
        _ => s,
    }
}
pub struct Prepared {
    pub grid: Grid,
    pub meta: Value,
    pub(crate) assets_sha256: Value,
    pub project: String,
}
fn rel_file<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    let mut file = &v[key];
    for section in ["files", "indices", "arrays", "paths", "slices"] {
        if file.is_null() {
            file = &v[section][key];
        }
    }
    if file.is_object() {
        file = &file["file"];
    }
    text(file)
}
impl Prepared {
    pub fn load(root: &Path, scene: &Value, project: &str, b: &Value) -> Result<Self> {
        let p = inside(root, text(&b["preview"])?)?;
        let v = doc(&p)?;
        let g = &scene["physics"]["grid"];
        for key in ["shape", "pitch_nm", "origin_nm"] {
            let (a, c) = (objects(&v[key])?, objects(&g[key])?);
            check(
                a.len() == 3
                    && c.len() == 3
                    && a.iter().zip(c).all(|(x, y)| x.as_f64() == y.as_f64()),
                "网格与当前工程不一致",
            )?;
        }
        let shape: [usize; 3] =
            std::array::from_fn(|i| g["shape"][i].as_u64().unwrap_or(0) as usize);
        let count = shape
            .into_iter()
            .try_fold(1usize, usize::checked_mul)
            .ok_or("网格溢出")?;
        check((1..=2_000_000).contains(&count), "网格超出工作台预算")?;
        let materials = objects(&v["materials"])?
            .iter()
            .map(|m| text(if m.is_string() { m } else { &m["id"] }).map(String::from))
            .collect::<Result<Vec<_>>>()?;
        let eps: Vec<f32> = materials
            .iter()
            .map(|s| {
                objects(&scene["materials"])?
                    .iter()
                    .find(|m| m["id"] == *s)
                    .and_then(|m| m["eps_r"].as_f64())
                    .map(|x| x as f32)
                    .ok_or("网格中有未知材料".into())
            })
            .collect::<Result<_>>()?;
        let mut data: [Vec<u32>; 4] = Default::default();
        for (out, key) in data.iter_mut().zip(["center", "Ex", "Ey", "Ez"]) {
            let bytes = read(
                &asset_path(root, &p, rel_file(&v, key)?)?,
                (4 * count) as u64,
            )?;
            check(bytes.len() == 4 * count, "材料索引文件不完整")?;
            if let Some(digest) = v["sha256"][key].as_str() {
                check(sha(&bytes) == digest, "材料切片摘要不一致")?;
            }
            *out = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(u32::from_le_bytes)
                .collect();
            check(
                out.iter().all(|i| (*i as usize) < eps.len()),
                "材料索引越界",
            )?;
        }
        let dir = inside(root, text(&b["bundle"])?)?;
        let dir = if dir.is_file() {
            dir.parent().unwrap()
        } else {
            &dir
        };
        let mut input = parse(&file_hash(
            &inside(dir, "input.json")?,
            text(&b["input_sha256"])?,
        )?)?;
        let snapshot = file_hash(&inside(root, project)?, text(&input["scene_sha256"])?)?;
        crate::optics::check_snapshot(&input, &snapshot)?;
        let raw = file_hash(&inside(dir, "eps.bin")?, text(&b["eps_sha256"])?)?;
        check(
            input["eps"]["sha256"] == b["eps_sha256"] && raw.len() == 12 * count,
            "求解输入 ε 长度或摘要错误",
        )?;
        check(
            data[1..]
                .iter()
                .flatten()
                .zip(raw.as_chunks::<4>().0)
                .all(|(i, f)| eps[*i as usize].to_le_bytes() == *f),
            "预览的电边材料与 eps.bin 不一致，请重新生成",
        )?;
        Ok(Self {
            grid: Grid {
                shape,
                materials,
                data,
            },
            meta: b.clone(),
            // Retain the authenticated input map without copying it or
            // re-reading the bundle each time the desktop draws a frame.
            assets_sha256: input["assets_sha256"].take(),
            project: project.to_owned(),
        })
    }
}
