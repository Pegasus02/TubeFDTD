//! Native studio. The host owns the worker process and routing to all four targets.
pub use eframe;
pub use project::{immutable as save_once, inside as relative_path, parse as parse_document};
pub use tube_api as api;
pub fn verify_result(path: &std::path::Path, id: &str) -> std::result::Result<(), String> {
    results::Results::default().open_run(path, id)
}
#[cfg(feature = "fixture")]
pub mod bench;
mod editor;
mod import;
mod optics;
#[cfg(feature = "optics-audit")]
pub use optics::optical_proof;
mod backend;
mod pages;
mod project;
mod results;
mod solve;
#[cfg(test)]
mod tests;
mod theme;
mod viewport;
mod wire;
pub use backend::BackendCall;

use eframe::egui::*;
use import::Import;
use project::*;
use serde_json::{json, Value};
use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
};
use theme::*;
use wire::{Link, Prepared};
type Result<T> = std::result::Result<T, String>;

pub fn application_data() -> Result<PathBuf> {
    let home = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("HOME").map(|p| PathBuf::from(p).join("Library/Application Support"))
    };
    Ok(home
        .filter(|p| p.is_absolute())
        .ok_or("找不到本机应用数据目录")?
        .join("TubeFDTD"))
}
fn resource_root(exe: &Path) -> Result<PathBuf> {
    let bin = exe.parent().ok_or("找不到可执行文件目录")?;
    let root = bin.parent().ok_or("找不到工作台安装目录")?;
    if bin.ends_with("MacOS") && root.ends_with("Contents") {
        return Ok(root.join("Resources"));
    }
    Ok(root.to_owned())
}
pub fn installation_root() -> Result<PathBuf> {
    resource_root(&std::env::current_exe().map_err(io)?)
}
fn bundled_python(root: &Path, windows: bool) -> Result<Option<PathBuf>> {
    let options = if windows {
        [("runtime", "python.exe"), ("venv", "Scripts/python.exe")]
    } else {
        [("runtime", "bin/python3"), ("venv", "bin/python3")]
    };
    for (folder, binary) in options {
        let local = root.join(folder);
        if local.is_dir() {
            let path = local.join(binary);
            check(
                path.is_file(),
                "发行包内 Python 运行环境不完整，请恢复同版安装目录",
            )?;
            return Ok(Some(path));
        }
    }
    Ok(None)
}
pub fn python_runtime() -> Result<PathBuf> {
    if let Some(p) = bundled_python(&installation_root()?, cfg!(windows))? {
        return Ok(p);
    }
    // In-place development worktrees keep the original per-user environment.
    Ok(application_data()?.join(if cfg!(windows) {
        "venv/Scripts/python.exe"
    } else {
        "venv/bin/python3"
    }))
}

pub struct Options {
    /// Same controlled root used by Port. All protocol paths are relative to it.
    pub root: PathBuf,
    /// Optional existing, read-only 0.1.0 history directory.
    pub legacy: Option<PathBuf>,
}
pub fn run(port: Box<dyn api::Port>) -> Result<()> {
    let root = std::env::var_os("TUBE_STUDIO_ROOT")
        .map(PathBuf::from)
        .unwrap_or(std::env::current_dir().map_err(io)?);
    let legacy = std::env::var_os("TUBE_LEGACY_ROOT").map(PathBuf::from);
    run_with(port, Options { root, legacy })
}
pub fn run_with(port: Box<dyn api::Port>, options: Options) -> Result<()> {
    native(port, options, false, None)
}
pub fn run_with_backend(
    port: Box<dyn api::Port>,
    options: Options,
    backend: BackendCall,
) -> Result<()> {
    native(port, options, false, Some(backend))
}
fn native(
    port: Box<dyn api::Port>,
    options: Options,
    fixture: bool,
    backend: Option<BackendCall>,
) -> Result<()> {
    std::fs::create_dir_all(&options.root).map_err(io)?;
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/TubeFDTD.png"))
        .map_err(io)?;
    let config = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_app_id("TubeFDTD.Studio.v3")
            .with_icon(icon)
            .with_inner_size([1366., 860.])
            .with_min_inner_size([780., 440.]),
        persist_window: false,
        ..Default::default()
    };
    let title = if fixture {
        "TubeFDTD 三维工作台 · 编辑器验证版"
    } else {
        "TubeFDTD 三维工作台 · 0.3.0"
    };
    eframe::run_native(
        title,
        config,
        Box::new(move |cc| {
            theme::init(&cc.egui_ctx);
            if let Some(scale) = std::env::var("TUBEFDTD_PPP")
                .ok()
                .and_then(|s| s.parse::<f32>().ok())
                .filter(|s| (1.0..=2.0).contains(s))
            {
                cc.egui_ctx.set_pixels_per_point(scale);
            }
            #[cfg(feature = "fixture")]
            if fixture {
                bench::configure(&cc.egui_ctx);
            }
            let mut app = Studio::new(port, options, fixture);
            app.backend.call = backend;
            if !fixture {
                if let Some(path) = std::env::args_os()
                    .nth(1)
                    .map(PathBuf::from)
                    .filter(|p| optics::extension(p) && p.is_file())
                {
                    app.ask(Intent::Open(path));
                }
            }
            #[cfg(feature = "backend-audit")]
            app.setup_audit()?;
            Ok(Box::new(app))
        }),
    )
    .map_err(io)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Model,
    Solve,
    Results,
    Backend,
}
#[derive(Clone)]
enum Intent {
    Demo,
    Blank,
    Open(PathBuf),
    Import(PathBuf),
    Close,
}
#[derive(Default)]
struct History {
    items: Vec<Value>,
    fetched: Vec<Value>,
    old: Vec<(PathBuf, String)>,
    reader: results::Results,
    id: String,
    manifest: PathBuf,
    err: String,
}
struct Studio {
    link: Link,
    backend: backend::Backend,
    page: Page,
    book: Book,
    has_draft: bool,
    view: viewport::View,
    editor: editor::Editor,
    prepared: Option<Prepared>,
    import: Option<Import>,
    optics: optics::Exchange,
    history: History,
    solve: solve::Solver,
    recents: Vec<PathBuf>,
    collapsed: HashSet<String>,
    tree: bool,
    drawer: bool,
    log_open: bool,
    help: bool,
    confirm: Option<Intent>,
    closing: bool,
    notice: String,
    error: String,
    logs: VecDeque<String>,
}
impl Studio {
    fn new(port: Box<dyn api::Port>, options: Options, fixture: bool) -> Self {
        let recents = doc(&options.root.join("recent.json"))
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let mut history = History::default();
        if let Some(root) = options.legacy {
            for e in std::fs::read_dir(root).into_iter().flatten().flatten() {
                if !e.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                let p = e.path().join("result.json");
                let Ok(v) = doc(&p) else { continue };
                if v["protocol"] != 1 || v["run_id"] != e.file_name().to_string_lossy().as_ref() {
                    continue;
                }
                let c = &v["config"];
                let name = match (
                    c["nx"].as_u64(),
                    c["steps"].as_u64(),
                    c["monitor_i"].as_u64(),
                ) {
                    (Some(32), Some(96), Some(8)) => "周期平面波 A".into(),
                    (Some(40), Some(64), Some(11)) => "周期平面波 B".into(),
                    _ => format!("平面波 · {} 步", c["steps"]),
                };
                let when = doc(&e.path().join("status.json"))
                    .ok()
                    .and_then(|v| v["created_at"].as_str()?.get(11..19).map(str::to_owned))
                    .unwrap_or_else(|| "时间未知".into());
                history.old.push((p, format!("{name}  ·  {when}")));
            }
            history.old.sort_by(|a, b| b.0.cmp(&a.0));
        }
        Self {
            link: Link::new(port, options.root, fixture),
            backend: Default::default(),
            page: Page::Home,
            book: Book::default(),
            has_draft: false,
            view: Default::default(),
            editor: Default::default(),
            prepared: None,
            import: None,
            optics: Default::default(),
            history,
            solve: Default::default(),
            recents,
            collapsed: Default::default(),
            tree: true,
            drawer: false,
            log_open: false,
            help: false,
            confirm: None,
            closing: false,
            notice: "新建工程，或从已有三维模型开始".into(),
            error: String::new(),
            logs: Default::default(),
        }
    }
    fn log(&mut self, s: impl Into<String>) {
        let s = s.into();
        self.notice = s.clone();
        self.logs.push_back(s);
        if self.logs.len() > 120 {
            self.logs.pop_front();
        }
    }
    fn fail(&mut self, s: impl Into<String>) {
        let s = s.into();
        self.error = s.clone();
        self.log(s);
    }
    fn invalidate(&mut self) {
        self.prepared = None;
        self.solve.ticket = None;
        self.error.clear();
        self.log("草稿已更改，求解前请重新检查网格");
    }
    fn edited(&mut self, old: Draft, r: Result<()>) {
        match self.book.commit(old, r) {
            Ok(true) => self.invalidate(),
            Ok(false) => (),
            Err(e) => self.fail(e),
        }
    }
    fn op(&mut self, op: &str) {
        let d = &mut self.book.draft;
        let old = d.clone();
        let r = editor::apply(&mut d.scene, &mut d.selected, op);
        self.edited(old, r);
    }
    fn travel(&mut self, redo: bool) {
        if self.book.travel(redo) {
            self.editor = Default::default();
            self.invalidate();
        }
    }
    fn remember(&mut self, p: PathBuf) {
        self.recents.retain(|q| q != &p);
        self.recents.insert(0, p);
        self.recents.truncate(6);
        if let Err(e) = write_json(&self.link.root.join("recent.json"), &json!(self.recents)) {
            self.fail(e);
        }
    }
    fn save(&mut self, copy: bool) -> bool {
        let single = optics::portable(&self.book.draft.scene);
        let saved_single = self
            .book
            .file
            .as_ref()
            .is_some_and(|(p, _)| optics::single_file(p) && p.is_file());
        let folder = if single && (copy || self.book.file.is_none() || saved_single) {
            return self.save_optical(copy);
        } else if copy || self.book.file.is_none() || saved_single {
            let Some(p) = rfd::FileDialog::new()
                .set_title("保存为新工程目录")
                .set_file_name(self.book.draft.scene["id"].as_str().unwrap_or("Tube"))
                .save_file()
            else {
                return false;
            };
            if p.exists() {
                self.fail("请输入一个全新的文件夹名称，已有工程不会被覆盖");
                return false;
            }
            Some(p)
        } else {
            None
        };
        match self.book.save(folder) {
            Ok(p) => {
                self.error.clear();
                self.log(format!("已保存  {}", p.display()));
                self.remember(p);
                true
            }
            Err(e) => {
                self.fail(e);
                false
            }
        }
    }
    fn ask(&mut self, i: Intent) {
        if self.book.dirty || matches!(i, Intent::Close) && self.solve.active.is_some() {
            self.confirm = Some(i)
        } else {
            self.execute(i)
        }
    }
    fn execute(&mut self, i: Intent) {
        match i {
            Intent::Close => {
                self.closing = true;
                return;
            }
            Intent::Demo => self.book.replace(Draft::new(demo()), None),
            Intent::Blank => self.book.replace(Draft::new(blank()), None),
            Intent::Open(p) => {
                match optics::inspect_if_needed(&p) {
                    Ok(Some(rx)) => {
                        self.optics.waiting = Some(rx);
                        self.error.clear();
                        self.log("正在校验光学工程和源对象，尚未更改草稿");
                        return;
                    }
                    Err(e) => {
                        self.fail(e);
                        return;
                    }
                    Ok(None) => {}
                }
                let result = self.book.open_using(&p, |source, msg| {
                    rfd::FileDialog::new()
                        .set_title(format!(
                            "{} · 请重新定位内容相同的原件",
                            source.file_name().unwrap_or_default().to_string_lossy()
                        ))
                        .pick_file()
                        .ok_or(msg)
                });
                if let Err(e) = result {
                    self.fail(e);
                    return;
                }
                if p.starts_with(&self.link.root) {
                    self.book.file = None;
                }
                self.remember(p);
            }
            Intent::Import(p) => {
                self.book.replace(Draft::new(blank()), None);
                self.import = Some(Import::begin(p, &self.book.draft.scene));
            }
        }
        self.optics = Default::default();
        self.show_draft();
    }
    fn show_draft(&mut self) {
        self.has_draft = true;
        self.view = Default::default();
        self.editor = Default::default();
        self.collapsed.clear();
        self.page = Page::Model;
        self.invalidate();
        self.log("草稿  ·  几何预览，尚未求解");
        if self.book.draft.assets.values().any(|a| a.obj.is_none()) {
            if let Err(e) = self.rebuild_cache() {
                self.fail(e)
            }
        }
    }
    fn pick_open(&mut self) {
        if let Some(p) = rfd::FileDialog::new()
            .set_title("打开 FDTD 导出件或 TubeFDTD 工程")
            .add_filter("光学工程与 FDTD 导出件", &["json", "tubeproj"])
            .pick_file()
        {
            self.ask(Intent::Open(p))
        }
    }
    fn pick_import(&mut self) {
        if let Some(p) = import::pick() {
            if self.page == Page::Home {
                self.ask(Intent::Import(p))
            } else {
                self.import = Some(Import::begin(p, &self.book.draft.scene));
            }
        }
    }
    fn switch(&mut self, page: Page) {
        self.drawer = false;
        self.page = page;
        if page == Page::Solve && self.solve.caps.iter().all(Value::is_null) {
            self.refresh_caps();
        }
        match page {
            Page::Results => {
                self.error.clear();
                self.log("只读历史  ·  查看结果不会更改草稿");
                self.refresh_history();
            }
            Page::Model => self.log(if self.prepared.is_some() {
                "草稿  ·  求解网格已核对"
            } else {
                "草稿  ·  几何预览"
            }),
            Page::Home => self.log("新建、打开或导入工程"),
            Page::Solve => self.log("选择引擎并检查当前工程的计算资源"),
            Page::Backend => {
                self.error.clear();
                self.log("远端任务由独立后端托管。断开或关闭窗口不会取消任务。");
                self.backend.enter(&self.link.root);
            }
        }
    }
    fn refresh_history(&mut self) {
        self.history.fetched = backend::receipts(&self.link.root);
        if !self.link.busy("history") {
            if let Err(e) = self.link.send("history", self.book.epoch, json!({})) {
                self.fail(e);
            }
        }
    }
    fn read_old(&mut self, p: PathBuf) {
        let Some(id) = p
            .parent()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
        else {
            return;
        };
        self.open_verified(&p, id);
    }
    fn open_verified(&mut self, p: &Path, id: &str) {
        self.page = Page::Results;
        self.drawer = false;
        self.history.id = id.to_owned();
        self.history.err.clear();
        self.history.manifest = p.to_owned();
        match self.history.reader.open_run(p, id) {
            Ok(()) => {
                self.error.clear();
                self.log(format!("只读快照  ·  {id}"))
            }
            Err(e) => {
                self.history.err = e.clone();
                self.fail(e)
            }
        }
    }
    fn copy_history(&mut self) -> Result<()> {
        check(
            self.history.reader.can_copy(),
            "数值快照不包含原工程，可在后端页从相同输入另开任务",
        )?;
        let snapshot = self.history.reader.snapshot().ok_or("请选择一份完整快照")?;
        let Some(dir) = rfd::FileDialog::new()
            .set_title("复制到全新的工程目录")
            .set_file_name("snapshot-copy")
            .save_file()
        else {
            return Ok(());
        };
        check(
            !dir.exists() && !protected(&dir),
            "请为副本选择历史目录外的新名称",
        )?;
        if self.history.reader.legacy() {
            write_json(&dir.join("config.json"), &snapshot)?;
            write_json(
                &dir.join("provenance.json"),
                &json!({"event":"legacy_plane_wave","run_id":self.history.id,"protocol":1}),
            )?;
            self.log("已另存原始平面波配置和来源，请在 0.1.0 打开 config.json");
        } else {
            let path = self
                .history
                .manifest
                .parent()
                .ok_or("找不到快照")?
                .join("project.json");
            let mut d = if path.exists() {
                Draft::load(&path)?
            } else {
                Draft::new(snapshot.clone())
            };
            check(d.scene == snapshot, "快照和项目配置已不一致")?;
            d.scene["id"] = json!(format!("copy-{}", uuid()));
            d.scene["revision"] = json!(1);
            d.write(&dir, None)?;
            self.remember(dir.join("project.json"));
            self.log("已复制到新工程，草稿仍保留。可从首页打开副本");
        }
        Ok(())
    }
}
impl eframe::App for Studio {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.poll_events();
        self.poll_backend();
        self.poll_optics();
        if ctx.input(|i| i.viewport().close_requested()) && !self.closing {
            self.ask(Intent::Close);
            if !self.closing {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            }
        }
        if self.closing {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }
        self.draw(ctx);
        // Optional local accessibility/diagnostic snapshot. No simulated input or worker.
        if std::env::var_os("TUBEFDTD_WINDOW_TRACE").is_some() {
            let d = &self.book.draft;
            let state = json!({"page":match self.page {Page::Home=>"home",Page::Model=>"model",Page::Solve=>"solve",Page::Results=>"results",Page::Backend=>"backend"},
                "backend":self.backend.trace(),
                "optics":self.optics.trace(&d.scene),
                "ppp":ctx.pixels_per_point(),"native_ppp":ctx.native_pixels_per_point(),"drawer":self.drawer,
                "logical":[ctx.content_rect().width(),ctx.content_rect().height()],"wall_nm":d.scene["nodes"][4]["geometry"]["wall_nm"],
                "revision":d.scene["revision"],"dirty":self.book.dirty,"history":self.history.id,"history_error":self.history.err,
                "verified_grid":self.prepared.is_some(),"ready":self.solve.ticket.is_some(),"selected":d.selected,
                "section":self.view.section_trace(),"job":self.solve.job,"state":self.solve.state,
                "imported":self.import.as_ref().is_some_and(|i|i.preview.is_some()),"import_unit":self.import.as_ref().map(|i| &i.unit),
                "target":self.solve.target,"caps":self.solve.caps.iter().map(|v|v["available"].clone()).collect::<Vec<_>>(),
                "active":self.solve.active,"error":self.error,"status":self.notice,"nodes":d.scene["nodes"].as_array().map(|a|a.iter().map(|n|json!([n["id"],n["kind"],n["material"]])).collect::<Vec<_>>())});
            let p = self.link.root.join("window.json");
            if doc(&p).ok().as_ref() != Some(&state) {
                let _ = write_json(&p, &state);
            }
        }
        #[cfg(feature = "fixture")]
        if self.link.fixture {
            bench::trace(self, ctx);
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(150));
    }
}
