use super::backend::capabilities::manifest;
use super::*;
use wire::{phase, reason, Request, ENGINES};

pub(super) struct Solver {
    pub target: Value,
    pub caps: [Value; 4],
    pub ticket: Option<Value>,
    pub active: Option<String>,
    pub(super) job: Option<String>,
    pub(super) state: String,
    progress: Option<(u64, u64)>,
}
impl Default for Solver {
    fn default() -> Self {
        Self {
            target: wire::targets()[0].clone(),
            caps: Default::default(),
            ticket: None,
            active: None,
            job: None,
            state: String::new(),
            progress: None,
        }
    }
}
fn engine(t: &Value) -> usize {
    wire::targets()
        .as_array()
        .unwrap()
        .iter()
        .position(|x| x["engine"] == t["engine"])
        .unwrap_or(0)
}
impl Studio {
    pub(super) fn refresh_caps(&mut self) {
        if self.link.busy("capabilities") {
            return;
        }
        self.solve.ticket = None;
        self.solve.caps = Default::default();
        for (index, mut target) in wire::targets()
            .as_array()
            .unwrap()
            .clone()
            .into_iter()
            .enumerate()
        {
            if index >= 2 && self.backend.call.is_some() {
                continue;
            }
            if index >= 2 && engine(&self.solve.target) >= 2 {
                target["profile"] = self.solve.target["profile"].clone();
            }
            if let Err(e) =
                self.link
                    .send("capabilities", self.book.epoch, json!({"target":target}))
            {
                self.solve.caps[index] = json!({"available":false,"reason":e});
            }
        }
    }
    pub(super) fn prepare(&mut self) {
        if self.link.busy("prepare") {
            return;
        }
        self.prepared = None;
        self.solve.ticket = None;
        self.error.clear();
        if crate::optics::pending(&self.book.draft.scene) > 0 {
            self.review_optics();
            self.fail("请在兼容报告中逐项确认近似，确认后再检查网格");
            return;
        }
        let r = self.link.snapshot(&self.book.draft).and_then(|project| {
            self.link
                .send("prepare", self.book.epoch, json!({"project":project}))
        });
        match r {
            Ok(_) => self.log("准备求解输入，正在检查四个材料截面"),
            Err(e) => self.fail(e),
        }
    }
    pub(super) fn rebuild_cache(&mut self) -> Result<()> {
        let d = &self.book.draft;
        for n in objects(&d.scene["nodes"])? {
            if n["kind"] != "mesh" {
                continue;
            }
            let g = &n["geometry"];
            let a = &d.assets[&geometry_key(g)];
            if a.obj.is_some() {
                continue;
            }
            let ext = a
                .source
                .extension()
                .and_then(|s| s.to_str())
                .ok_or("缺少文件扩展名")?;
            check(
                matches!(ext, "obj" | "stl" | "stp" | "step"),
                "无法恢复此模型，请重新导入",
            )?;
            let path = format!("incoming/{}/model.{ext}", uuid());
            let b = file_hash(&a.source, text(&g["sha256"])?)?;
            immutable(&inside(&self.link.root, &path)?, &b)?;
            let chord = g["chord_nm"].as_f64().unwrap_or_else(|| {
                objects(&d.scene["physics"]["grid"]["pitch_nm"])
                    .unwrap()
                    .iter()
                    .filter_map(Value::as_f64)
                    .fold(1e9, f64::min)
                    / 8.
            });
            self.link.send("import",self.book.epoch,json!({"path":path,"unit":g["unit"],"up":g["up"],"chord_nm":chord,"handedness":g["handedness"]}))?;
            self.log("正在按原件恢复显示网格");
            break;
        }
        Ok(())
    }
    fn restored(&mut self, r: &Request, b: &Value) -> Result<()> {
        let root = &self.link.root;
        let manifest = inside(root, text(&b["manifest"])?)?;
        let m = doc(&manifest)?;
        let mut done = false;
        for n in objects(&self.book.draft.scene["nodes"])? {
            let g = &n["geometry"];
            if n["kind"] != "mesh"
                || g["sha256"] != m["source_sha256"]
                || g["unit"] != r.body["unit"]
                || g["up"] != r.body["up"]
                || g["handedness"] != r.body["handedness"]
            {
                continue;
            }
            let item = &m["objects"][g["object_index"].as_u64().unwrap() as usize];
            let (p, meta) = import::display_mesh(root, &manifest, item)?;
            let a = self
                .book
                .draft
                .assets
                .get_mut(&geometry_key(g))
                .ok_or("缺少原件")?;
            a.obj = Some(p);
            a.meta = meta;
            done = true;
        }
        check(done, "转换与待恢复的资源不一致")?;
        self.log("已按原件恢复显示网格");
        self.rebuild_cache()
    }
    pub(super) fn preflight(&mut self) -> Result<()> {
        check(
            engine(&self.solve.target) < 2 || self.backend.call.is_none(),
            "远程任务请使用后端页",
        )?;
        let p = self.prepared.as_ref().ok_or("请先检查求解网格")?;
        check(
            self.solve.caps[engine(&self.solve.target)]["available"] == true,
            "此引擎尚不可用",
        )?;
        self.solve.ticket = None;
        self.error.clear();
        manifest::preflight(&self.book.draft.scene["physics"])?;
        self.link.send(
            "preflight",
            self.book.epoch,
            json!({"project":p.project,"target":self.solve.target}),
        )?;
        self.log("正在核对当前引擎、网格和资源");
        Ok(())
    }
    pub(super) fn launch(&mut self) -> Result<()> {
        check(
            engine(&self.solve.target) < 2 || self.backend.call.is_none(),
            "远程任务请使用后端页",
        )?;
        check(self.solve.active.is_none(), "已有活动任务，请勿重复提交")?;
        check(!self.link.fixture, "编辑器验证版未接入求解调度")?;
        manifest::preflight(&self.book.draft.scene["physics"])?;
        let ticket = self.solve.ticket.take().ok_or("请先预检")?;
        let p = self.prepared.as_ref().ok_or("请重新生成网格")?;
        check(
            ticket["target"] == self.solve.target
                && ticket["input_sha256"] == p.meta["input_sha256"]
                && ticket["eps_sha256"] == p.meta["eps_sha256"],
            "输入或设备发生变化，请重新预检",
        )?;
        let id = uuid();
        self.link.send("launch",self.book.epoch,json!({"run_id":id,"ticket":ticket["ticket"],"bundle":ticket.get("bundle").unwrap_or(&p.meta["bundle"]),"input_sha256":ticket["input_sha256"],"target":self.solve.target}))?;
        self.solve.active = Some(id.clone());
        self.solve.job = None;
        self.solve.state = "preparing".into();
        self.solve.progress = None;
        self.log(format!("已请求启动  ·  {id}"));
        Ok(())
    }
    pub(super) fn reconnect(&mut self, id: &str) {
        if self.solve.active.as_deref().is_some_and(|x| x != id) {
            self.fail("请先核实当前任务的状态");
            return;
        }
        if self.solve.active.is_none() {
            if let Some(item) = self
                .history
                .items
                .iter()
                .find(|v| v["run_id"] == id && v["target"].is_object())
            {
                self.solve.target = item["target"].clone();
                self.solve.ticket = None;
                self.solve.progress = None;
            }
        }
        match self
            .link
            .send("resume", self.book.epoch, json!({"run_id":id}))
        {
            Ok(_) => {
                self.solve.active = Some(id.into());
                self.solve.job = None;
                self.solve.state = "unknown".into();
                self.switch(Page::Solve);
            }
            Err(e) => self.fail(e),
        }
    }
    fn event(&mut self, r: Request, e: Value) -> Result<()> {
        let b = &e["body"];
        let ty = text(&e["type"])?;
        if matches!(r.op.as_str(), "prepare" | "import" | "preflight") && self.book.epoch != r.epoch
        {
            self.log("草稿已改变，忽略旧请求");
            return Ok(());
        }
        let index = engine(&r.body["target"]);
        if r.op == "capabilities" {
            if ty == "error" {
                self.solve.caps[index] = json!({"available":false,"reason":reason(b)});
                return Ok(());
            }
            if ty == "capabilities" {
                check(
                    b["engine"] == r.body["target"]["engine"],
                    "设备回包与目标不匹配",
                )?;
                self.solve.caps[index] = b.clone();
                return Ok(());
            }
        }
        if r.op == "import" && ty != "state" {
            if let Some(i) = self.import.as_mut().filter(|i| i.request == e["id"]) {
                let x = if ty == "error" {
                    Err(reason(b))
                } else {
                    i.receive(&self.link.root, &r.body, b, &self.book.draft.scene)
                };
                if let Err(msg) = x {
                    i.error = msg.clone();
                    return Err(msg);
                }
                self.log("导入预览已就绪，请核对尺寸与轴向");
                return Ok(());
            } else if !self.book.draft.assets.values().any(|x| x.obj.is_none()) {
                return Ok(());
            }
        }
        if ty == "error" {
            if r.op == "read" {
                self.history.err = reason(b);
                self.history.reader = Default::default();
            }
            if matches!(r.op.as_str(), "launch" | "cancel" | "resume" | "query")
                && self.solve.active == r.body["run_id"].as_str().map(str::to_string)
            {
                if b["terminal"] == true {
                    self.solve.active = None;
                    self.solve.state = "failed".into();
                    self.refresh_history();
                } else {
                    self.solve.state = "unknown".into();
                }
            }
            return Err(reason(b));
        }
        let run = e["run_id"].as_str();
        if run.is_some() && run == self.solve.active.as_deref() && b["job_id"].is_string() {
            self.solve.job = b["job_id"].as_str().map(str::to_owned);
        }
        if matches!(r.op.as_str(), "launch" | "cancel" | "resume" | "query")
            && run != self.solve.active.as_deref()
        {
            return Ok(());
        }
        match ty {
            "imported" => self.restored(&r, b)?,
            "history" => self.history.items = objects(&b["items"])?.to_vec(),
            "prepared" => {
                let p = Prepared::load(
                    &self.link.root,
                    &self.book.draft.scene,
                    text(&r.body["project"])?,
                    b,
                )?;
                let diag = import::diagnostics(b);
                let verified = format!(
                    "电边材料与求解输入一致  ·  ε {}",
                    short(&p.meta["eps_sha256"])
                );
                let msg = if diag.is_empty() {
                    verified
                } else {
                    format!("网格提示  ·  {diag}  ·  {verified}")
                };
                self.prepared = Some(p);
                self.view.section("XZ");
                self.log(msg);
            }
            "checked" => {
                let p = self.prepared.as_ref().ok_or("网格已失效")?;
                check(
                    r.body["target"] == self.solve.target && b["target"] == self.solve.target,
                    "选择的目标已变化，请重新预检",
                )?;
                check(
                    b["eps_sha256"] == p.meta["eps_sha256"]
                        && b["input_sha256"] == p.meta["input_sha256"]
                        && !b["ticket"].is_null(),
                    "预检与当前输入摘要不一致，请重新检查网格",
                )?;
                self.solve.ticket = Some(b.clone());
                self.log("预检通过，等待手动启动");
            }
            "verified" => {
                let id = run.ok_or("缺少运行编号")?;
                let path = inside(&self.link.root, text(&b["manifest"])?)?;
                if self.solve.active.as_deref() == Some(id) {
                    self.solve.active = None;
                    self.solve.state = "verified".into();
                }
                self.open_verified(&path, id);
                self.refresh_history();
            }
            "progress" => {
                let total = b["total"].as_u64().ok_or("缺少总步数")?;
                let step = b["step"].as_u64().ok_or("缺少步数")?;
                check(total > 0 && step <= total, "步数异常")?;
                self.solve.progress = Some((step, total));
                self.solve.state = "running".into();
            }
            _ => {
                let state = b["state"].as_str().unwrap_or(ty);
                if run.is_some() && run == self.solve.active.as_deref() {
                    self.solve.state = state.into();
                    if matches!(state, "cancelled" | "forced_stop" | "failed" | "incomplete") {
                        self.solve.active = None;
                        self.refresh_history();
                    }
                    if state == "verified" && ty != "verified" {
                        self.solve.state = "等待清单校验".into();
                    }
                }
                let msg = if state == "verified" {
                    "等待清单校验"
                } else {
                    phase(state)
                };
                self.log(format!("{}  ·  {msg}", r.op));
            }
        }
        Ok(())
    }
    pub(super) fn poll_events(&mut self) {
        for _ in 0..64 {
            match self.link.receive() {
                Ok(None) => break,
                Ok(Some((r, e))) => {
                    let log_error = e["body"]["log_error"].as_str().map(str::to_owned);
                    if let Err(msg) = self.event(r, e) {
                        self.fail(msg)
                    }
                    if let Some(err) = log_error {
                        self.fail(format!("事件日志不完整，保留任务号并核对原始记录。{err}"));
                    }
                }
                Err(e) => self.fail(e),
            }
        }
    }
    pub(super) fn solve_page(&mut self, ui: &mut Ui) {
        let small = ui.available_height() < 532.;
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                centered(ui, 1010., |ui| {
                    ui.horizontal(|ui| {
                        ui.label(h("选择计算引擎", if small { 20. } else { 24. }));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    !self.link.busy("capabilities"),
                                    Button::new("重新检测"),
                                )
                                .clicked()
                            {
                                self.refresh_caps();
                            }
                        });
                    });
                    if !small {
                        ui.label(note(if self.link.fixture {
                            "独立验证版只开放本机能力、预检和几何转换。不会启动计算或连接集群。"
                        } else {
                            "按设备独立预检，提交后跟踪同一任务。不会自动切换引擎。"
                        }));
                        ui.add_space(8.);
                    }
                    let previous = self.solve.target.clone();
                    let dipole = optics::dipole(&self.book.draft.scene);
                    if dipole {
                        ui.colored_label(AMBER, optics::PRECISION_HINT);
                    }
                    ui.columns(2, |cols| {
                        let ui = &mut cols[0];
                        for (i, name) in ENGINES.iter().enumerate() {
                            if i >= 2 && self.backend.call.is_some() {
                                continue;
                            }
                            let data = &self.solve.caps[i];
                            let selected = engine(&self.solve.target) == i;
                            let available = data["available"] == true;
                            let label = if data.is_null() {
                                "检测中"
                            } else if available {
                                "可预检"
                            } else {
                                "不可用"
                            };
                            let r = card()
                                .stroke(Stroke::new(
                                    if selected { 2_f32 } else { 1. },
                                    if selected { BLUE } else { LINE },
                                ))
                                .inner_margin(if small { 9 } else { 14 })
                                .fill(if selected {
                                    Color32::from_rgb(246, 250, 255)
                                } else {
                                    WHITE
                                })
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(*name)
                                                .size(17.)
                                                .strong()
                                                .color(if selected { BLUE } else { INK }),
                                        );
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                ui.colored_label(
                                                    if available { OK } else { AMBER },
                                                    label,
                                                );
                                            },
                                        );
                                    });
                                    let text = data["reason"]
                                        .as_str()
                                        .or_else(|| data["devices"][0]["name"].as_str())
                                        .unwrap_or(if data.is_null() {
                                            "等待设备回执"
                                        } else {
                                            "请在此引擎下预检资源"
                                        });
                                    ui.add(Label::new(note(text)).truncate())
                                        .on_hover_text(text);
                                })
                                .response
                                .interact(Sense::click())
                                .on_hover_cursor(CursorIcon::PointingHand);
                            if r.clicked() && !selected && self.solve.active.is_none() {
                                self.solve.target = wire::targets()[i].clone();
                                if dipole && i % 2 == 0 {
                                    self.solve.target["precision"] = json!("fp64");
                                }
                                self.solve.ticket = None;
                            }
                        }
                        if self.backend.call.is_some() {
                            card().show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(h("远程 CPU / GPU", 17.));
                                ui.label(note("按后端配对，可从另一台电脑接入。"));
                                if ui.add(primary("后端与任务 →")).clicked() {
                                    self.switch(Page::Backend);
                                }
                            });
                        }
                        if ui.link("← 返回建模").clicked() {
                            self.switch(Page::Model)
                        }
                        let ui = &mut cols[1];
                        card()
                            .inner_margin(if small { 10 } else { 17 })
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                let i = engine(&self.solve.target);
                                let data = self.solve.caps[i].clone();
                                let ph = &self.book.draft.scene["physics"];
                                let n = &ph["grid"]["shape"];
                                ui.label(h(format!("{}  ·  提交前检查", ENGINES[i]), 18.));
                                ui.separator();
                                ui.label(format!(
                                    "{} × {} × {} 格    ·    {} 步",
                                    n[0], n[1], n[2], ph["steps"]
                                ));
                                ui.horizontal_wrapped(|ui| {
                                    ui.label("精度");
                                    for s in ["fp32", "fp64"] {
                                        if s == "fp64" && i % 2 == 1 {
                                            continue;
                                        }
                                        ui.selectable_value(
                                            &mut self.solve.target["precision"],
                                            json!(s),
                                            s.to_uppercase(),
                                        );
                                    }
                                    if i == 1 {
                                        let chosen = self.solve.target["device_index"].clone();
                                        ComboBox::from_id_salt("device")
                                            .width(76.)
                                            .selected_text(format!("GPU {chosen}"))
                                            .show_ui(ui, |ui| {
                                                for d in
                                                    data["devices"].as_array().into_iter().flatten()
                                                {
                                                    ui.selectable_value(
                                                        &mut self.solve.target["device_index"],
                                                        d["index"].clone(),
                                                        format!(
                                                            "{}  {}",
                                                            d["index"],
                                                            d["name"].as_str().unwrap_or("")
                                                        ),
                                                    );
                                                }
                                            });
                                    }
                                });
                                if i >= 2 && self.backend.call.is_none() {
                                    ui.horizontal(|ui| {
                                        ui.label("配置名");
                                        let mut name = self.solve.target["profile"]
                                            .as_str()
                                            .unwrap_or_default()
                                            .to_owned();
                                        if ui
                                            .add(
                                                TextEdit::singleline(&mut name)
                                                    .desired_width(148.)
                                                    .char_limit(64),
                                            )
                                            .changed()
                                        {
                                            self.solve.target["profile"] = json!(name);
                                        }
                                    });
                                }
                                if previous != self.solve.target {
                                    self.solve.ticket = None;
                                }
                                if let Some(p) = &self.prepared {
                                    ui.label(note(format!(
                                        "输入 {}  ·  ε {}",
                                        short(&p.meta["input_sha256"]),
                                        short(&p.meta["eps_sha256"])
                                    )));
                                }
                                if let Some(v) = data["reason"].as_str().filter(|s| !s.is_empty()) {
                                    ui.colored_label(AMBER, v);
                                }
                                if let Some(ticket) = &self.solve.ticket {
                                    ui.colored_label(OK, "预检通过");
                                    for (key, name) in [
                                        ("estimated_host_bytes", "内存"),
                                        ("estimated_device_bytes", "显存"),
                                    ] {
                                        if let Some(n) = ticket[key].as_u64() {
                                            ui.label(note(format!(
                                                "预计{name} {:.1} MiB",
                                                n as f64 / 1048576.
                                            )));
                                        }
                                    }
                                    if let Some(a) = ticket["warnings"].as_array() {
                                        for w in a {
                                            ui.colored_label(
                                                AMBER,
                                                w.as_str().unwrap_or("请核对任务日志"),
                                            );
                                        }
                                    }
                                }
                                if self.prepared.is_none() && self.solve.active.is_none() {
                                    if ui
                                        .add_enabled(
                                            !self.link.busy("prepare"),
                                            primary("检查求解网格"),
                                        )
                                        .clicked()
                                    {
                                        self.prepare();
                                    }
                                } else if self.prepared.is_some() {
                                    let budget = manifest::preflight(ph);
                                    if let Ok(Some(message)) | Err(message) = budget {
                                        ui.colored_label(AMBER, message);
                                    }
                                    ui.horizontal_wrapped(|ui| {
                                        let can = budget.is_ok()
                                            && data["available"] == true
                                            && !self.link.busy("preflight")
                                            && self.solve.active.is_none();
                                        if ui
                                            .add_enabled(can, primary("预检"))
                                            .on_disabled_hover_text(
                                                "请先解决上方设备限制或等待当前请求完成",
                                            )
                                            .clicked()
                                        {
                                            if let Err(e) = self.preflight() {
                                                self.fail(e)
                                            }
                                        }
                                        if ui
                                            .add_enabled(
                                                budget.is_ok()
                                                    && self.solve.ticket.is_some()
                                                    && !self.link.fixture
                                                    && self.solve.active.is_none(),
                                                primary("启动求解"),
                                            )
                                            .on_disabled_hover_text(if self.link.fixture {
                                                "此验证程序不提交计算"
                                            } else {
                                                "需要有效预检且无活动任务"
                                            })
                                            .clicked()
                                        {
                                            if let Err(e) = self.launch() {
                                                self.fail(e)
                                            }
                                        }
                                    });
                                }
                                if self.solve.active.is_none() {
                                    if let Some(p) = &self.prepared {
                                        let warnings = import::diagnostics(&p.meta);
                                        if !warnings.is_empty() {
                                            ui.add_space(6.);
                                            ui.colored_label(AMBER, "网格提示");
                                            ui.label(note(warnings));
                                        }
                                    }
                                }
                                if let Some(id) = self.solve.active.clone() {
                                    ui.separator();
                                    ui.label(format!(
                                        "{}  ·  {}",
                                        phase(&self.solve.state),
                                        id.chars().take(12).collect::<String>()
                                    ));
                                    if let Some(job) = &self.solve.job {
                                        ui.label(format!("Slurm 作业 {job}"));
                                    }
                                    if let Some((a, b)) = self.solve.progress {
                                        ui.add(
                                            ProgressBar::new(a as f32 / b as f32)
                                                .text(format!("{a} / {b} 步")),
                                        );
                                    }
                                    ui.horizontal(|ui| {
                                        if ui.button("查询").clicked() {
                                            if let Err(e) = self.link.send(
                                                "query",
                                                self.book.epoch,
                                                json!({"run_id":id}),
                                            ) {
                                                self.fail(e);
                                            }
                                        }
                                        if ui.button("恢复追踪").clicked() {
                                            self.reconnect(&id)
                                        }
                                        if ui
                                            .add_enabled(
                                                self.solve.state != "cancel_requested",
                                                Button::new("请求停止"),
                                            )
                                            .clicked()
                                        {
                                            match self.link.send(
                                                "cancel",
                                                self.book.epoch,
                                                json!({"run_id":id}),
                                            ) {
                                                Ok(_) => {
                                                    self.solve.state = "cancel_requested".into()
                                                }
                                                Err(e) => self.fail(e),
                                            }
                                        }
                                    });
                                }
                                if !self.error.is_empty() {
                                    ui.colored_label(BAD, &self.error);
                                }
                            });
                    });
                })
            });
    }
}
