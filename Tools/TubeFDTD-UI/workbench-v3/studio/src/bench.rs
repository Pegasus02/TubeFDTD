//! Standalone editor acceptance harness only. It has no launch or SSH route.
use super::*;
use std::{
    io::Write,
    process::{Command, Stdio},
    sync::mpsc,
};
pub fn start() -> Result<()> {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(4)
        .ok_or("源代码目录无效")?;
    let root = application_data()?.join("EditorTest");
    std::fs::create_dir_all(&root).map_err(io)?;
    let legacy = None;
    let port = Local::open(workspace, &root);
    native(Box::new(port), Options { root, legacy }, true, None)
}
pub(super) fn configure(ctx: &Context) {
    if let Some(ppp) = std::env::var("STUDIO_TEST_PPP")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|f| (1.0..=1.5).contains(f))
    {
        ctx.set_pixels_per_point(ppp);
    }
}

pub(super) fn trace(studio: &Studio, ctx: &Context) {
    let Ok(folder) = std::env::var("STUDIO_WINDOW_TRACE") else {
        return;
    };
    if folder.is_empty() || !folder.chars().all(|c| c.is_ascii_alphanumeric()) {
        return;
    }
    let Some(dir) = studio.link.root.parent() else {
        return;
    };
    let p = dir.join("Evidence").join(folder).join("window.json");
    let d = &studio.book.draft;
    let state = json!({"page":match studio.page {Page::Home=>"home",Page::Model=>"model",Page::Solve=>"solve",Page::Results=>"results",Page::Backend=>"backend"},
        "ppp":ctx.pixels_per_point(),"native_ppp":ctx.native_pixels_per_point(),"drawer":studio.drawer,
        "pointer":ctx.input(|i|i.pointer.latest_pos().map(|p|[p.x,p.y])),
        "logical":[ctx.content_rect().width(),ctx.content_rect().height()],"wall_nm":d.scene["nodes"][4]["geometry"]["wall_nm"],
        "revision":d.scene["revision"],"dirty":studio.book.dirty,"history":studio.history.id,
        "verified_grid":studio.prepared.is_some(),"ready":studio.solve.ticket.is_some(),"selected":d.selected,
        "imported":studio.import.as_ref().is_some_and(|i|i.preview.is_some()),"error":studio.error});
    if doc(&p).ok().as_ref() != Some(&state) {
        let _ = write_json(&p, &state);
    }
}
pub(super) struct Local {
    tx: mpsc::Sender<String>,
    rx: mpsc::Receiver<String>,
    worker: PathBuf,
    root: PathBuf,
}
impl Local {
    pub(super) fn open(ws: &Path, root: &Path) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            root: root.into(),
            worker: ws.join("Tools/TubeFDTD-UI/workbench-v3/local/worker.py"),
        }
    }
}
fn process(worker: &Path, root: &Path, r: &mut Value) -> Result<Vec<Value>> {
    let op = text(&r["op"])?.to_owned();
    let b = &mut r["body"];
    if op == "history" {
        return Ok(vec![json!({"type":"history","body":{"items":[]}})]);
    }
    if b["target"]["engine"]
        .as_str()
        .is_some_and(|s| s.starts_with("remote."))
    {
        return Err("验证程序未加载远程调度模块，未连接集群".into());
    }
    check(
        matches!(
            op.as_str(),
            "capabilities" | "import" | "prepare" | "preflight"
        ),
        "验证程序不提交计算",
    )?;
    let (cwd, prefix) = match op.as_str() {
        "import" | "prepare" | "preflight" => {
            let key = if op == "import" { "path" } else { "project" };
            let rel = text(&b[key])?.to_owned();
            let (dir, name) = rel.rsplit_once('/').ok_or("请求缺少独立目录")?;
            let cwd = inside(root, dir)?;
            if op == "preflight" {
                let digest = sha(&read(&cwd.join("bundle/input.json"), 1 << 20)?);
                *b = json!({"bundle":"bundle","input_sha256":digest,"target":b["target"]});
            } else {
                b[key] = json!(name);
            }
            (cwd, dir.to_owned())
        }
        _ => (root.to_owned(), String::new()),
    };
    let py = python_runtime()?;
    let mut cmd = Command::new(py);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .args(["-I", "-B", "-X", "utf8"])
        .arg(worker)
        .arg("--stdio")
        .current_dir(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(io)?;
    writeln!(child.stdin.take().unwrap(), "{}", r).map_err(io)?;
    let output = child.wait_with_output().map_err(io)?;
    let mut events = vec![];
    for line in output
        .stdout
        .split(|c| *c == b'\n')
        .filter(|l| !l.is_empty())
    {
        let mut e = parse(line)?;
        check(
            e["id"] == r["id"] && e["v"] == 2 && e["seq"] == events.len() + 1,
            "本机回执格式错误",
        )?;
        for field in ["manifest", "bundle", "preview"] {
            if let Some(path) = e["body"][field].as_str() {
                e["body"][field] = json!(format!("{prefix}/{path}"));
            }
        }
        events.push(e);
    }
    check(
        events
            .last()
            .is_some_and(|e| output.status.success() || e["type"] == "error"),
        "本机适配进程未正常返回，检查本机依赖和 adapter.json",
    )?;
    Ok(events)
}
impl api::Port for Local {
    fn send(&mut self, request: String) -> Result<()> {
        let mut r = parse(request.as_bytes())?;
        let (tx, worker, root) = (self.tx.clone(), self.worker.clone(), self.root.clone());
        std::thread::spawn(move || {
            let resp = process(&worker, &root, &mut r).unwrap_or_else(|message| {
                vec![json!({"type":"error","body":{"code":"UNAVAILABLE","message":message}})]
            });
            for (index, mut event) in resp.into_iter().enumerate() {
                event["v"] = json!(2);
                event["id"] = r["id"].clone();
                event["seq"] = json!(index + 1);
                event["fixture_only"] = json!(true);
                event["run_id"] = Value::Null;
                let _ = tx.send(event.to_string());
            }
        });
        Ok(())
    }
    fn poll(&mut self) -> Option<String> {
        self.rx.try_recv().ok()
    }
}
