//! Lumerical exchange. Only invoke the installed TubeFDTD reader. The selected
//! file is a data argument, never a program, working directory or import path.
use super::*;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};

pub(super) const PRECISION_HINT: &str =
    "电偶极优先用 CPU FP64。FP32 在弱场抵消点可能超差，仅供诊断。";

pub(super) fn dipole(scene: &Value) -> bool {
    scene["physics"]["source"]["kind"] == "electric_dipole"
}

#[cfg(any(test, feature = "optics-audit"))]
mod proof;
#[cfg(test)]
mod tests;
#[cfg(feature = "optics-audit")]
pub use proof::optical_proof;

pub(super) fn single_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("tubeproj"))
}

pub(super) fn extension(path: &Path) -> bool {
    single_file(path)
        || path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("json"))
}

fn meshless(scene: &Value) -> bool {
    scene["nodes"]
        .as_array()
        .is_some_and(|nodes| nodes.iter().all(|n| n["kind"] != "mesh"))
}

pub(super) fn portable(scene: &Value) -> bool {
    scene.get("optics").is_some() && meshless(scene)
}

// Structural check only. Python regenerates every diagnostic on open and
// preparation, independently of the information supplied inside the project.
pub(crate) fn validate(o: &Value) -> Result<()> {
    let raw = text(&o["raw"])?;
    check(
        !raw.is_empty() && o["sha256"] == sha(raw.as_bytes()),
        "交换源文件的 SHA-256 不符",
    )?;
    let mut ids = HashSet::new();
    let mut choices = HashSet::new();
    for row in objects(&o["report"])? {
        let id = text(&row["id"])?;
        check(
            !id.is_empty()
                && ids.insert(id)
                && row["message"].is_string()
                && row["object"].is_string(),
            "兼容报告缺少对象或诊断编号重复",
        )?;
        match text(&row["level"])? {
            "approx" => {
                choices.insert(id);
            }
            "info" => (),
            _ => return Err("工程保留阻断项，不能载入为可计算模型".into()),
        }
    }
    for id in objects(&o["accepted"])? {
        check(choices.remove(text(id)?), "重复或无效的近似确认")?;
    }
    Ok(())
}

pub(super) fn pending(scene: &Value) -> usize {
    let o = &scene["optics"];
    let agreed = o["accepted"].as_array().map_or(0, Vec::len);
    o["report"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["level"] == "approx")
        .count()
        .saturating_sub(agreed)
}

pub(crate) fn check_snapshot(input: &Value, snapshot: &[u8]) -> Result<()> {
    let scene = parse(snapshot)?;
    match (input.get("optical_scene"), scene.get("optics")) {
        (None, None) => Ok(()),
        (Some(value), Some(o)) => {
            validate(o)?;
            check(
                text(value)?.as_bytes() == snapshot
                    && pending(&scene) == 0
                    && scene["physics"] == input["physics"],
                "冻结输入与光学工程或确认记录不一致",
            )
        }
        _ => Err("数值包未与光学工程一同冻结".into()),
    }
}

// A returned numerical history may contain a portable, fully editable project.
// Never substitute absent CAD assets with a meshless representation.
pub(crate) fn recovered(input: &Value) -> Result<Option<Value>> {
    let Some(value) = input.get("optical_scene") else {
        return Ok(None);
    };
    let bytes = text(value)?.as_bytes();
    check(sha(bytes) == input["scene_sha256"], "远端光学快照摘要不同")?;
    check_snapshot(input, bytes)?;
    let scene = parse(bytes)?;
    editor::validate(&scene)?;
    Ok(portable(&scene).then_some(scene))
}

struct Incoming {
    path: PathBuf,
    draft: Draft,
    save_to: Option<(PathBuf, String)>,
}
pub(super) struct Review {
    source: String,
    incoming: Option<Incoming>,
    blocked: bool,
    items: Vec<Value>,
    catalog: Vec<Value>,
    accepted: Vec<Value>,
    browse: bool,
    search: String,
}
#[derive(Default)]
pub(super) struct Exchange {
    pub(super) waiting: Option<Receiver<Result<Review>>>,
    review: Option<Review>,
    catalog: Vec<Value>,
}
impl Exchange {
    pub(super) fn busy(&self) -> bool {
        self.waiting.is_some() || self.review.is_some()
    }
    pub(super) fn trace(&self, scene: &Value) -> Value {
        let inspected = self
            .review
            .as_ref()
            .and_then(|r| r.incoming.as_ref())
            .map_or(scene, |v| &v.draft.scene);
        let blocked = self.review.as_ref().is_some_and(|r| r.blocked);
        json!({
            "inspecting": self.waiting.is_some(),
            "report": self.review.is_some(),
            "blocked":blocked,
            "objects": self.review.as_ref().map_or(self.catalog.len(), |r| r.catalog.len()),
            "chosen":self.review.as_ref().map(|r| r.accepted.len()),
            "sha256":(!blocked).then_some(&inspected["optics"]["sha256"]),
            "pending":(!blocked).then_some(pending(inspected)),
            "source":(!blocked).then_some(&inspected["physics"]["source"]["kind"])
        })
    }
}

fn display(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        s.to_owned()
    } else if v.is_null() {
        "—".into()
    } else {
        v.to_string()
    }
}

impl Review {
    fn show(&mut self, ctx: &Context) -> Option<bool> {
        let mut action = None;
        let total = self.items.iter().filter(|v| v["level"] == "approx").count();
        let blocks = self.items.iter().filter(|v| v["level"] == "block").count();
        let dialog = Modal::new(Id::new(("optics report",&self.source))).frame(card()).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width()-80.).clamp(340.,820.));
            ui.horizontal(|ui| {
                ui.label(h("FDTD 兼容报告", 21.));
                ui.separator();
                ui.add(Label::new(note(&self.source)).truncate()).on_hover_text(&self.source);
            });
            if self.blocked {
                ui.colored_label(BAD, format!("已阻断  ·  {blocks} 个关键问题。请在源端处理后重新导出。保留当前草稿。"));
            } else {
                ui.label(note("请逐项选择可接受的近似。未全部确认时可编辑、保存，暂不能求解。"));
            }
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.browse,false,format!("转换诊断  {}",self.items.len()));
                ui.selectable_value(&mut self.browse,true,format!("源对象  {}",self.catalog.len()));
                ui.with_layout(Layout::right_to_left(Align::Center),|ui| {
                    ui.add(TextEdit::singleline(&mut self.search).hint_text("搜索名称或参数").desired_width(200.).char_limit(100));
                });
            });
            ui.separator();
            let filter = self.search.trim().to_lowercase();
            let matches = |v: &Value| filter.is_empty() || v.to_string().to_lowercase().contains(&filter);
            let height = (ctx.content_rect().height()-258.).clamp(105.,465.);
            ScrollArea::vertical()
                .max_height(height).auto_shrink([false,false])
                .id_salt(("exchange rows", self.browse, &filter))
                .show(ui,|ui| {
                    ui.set_width((ui.available_width()-14.).max(1.));
                    let mut shown = false;
                    if self.browse {
                        ui.label(note("原始导出值，保留源端单位。编辑后的数值请查看模型树的属性。"));
                        for (i,row) in self.catalog.iter().enumerate().filter(|(_,v)| matches(v)) {
                            shown = true;
                            let title = format!("{}   {}  ·  {}",display(&row["id"]),display(&row["name"]),display(&row["type"]));
                            CollapsingHeader::new(title).id_salt(i).show(ui, |ui| {
                                ui.monospace(serde_json::to_string_pretty(row).unwrap_or_default());
                            });
                        }
                    } else {
                        for (level,title,color) in [("block","阻断",BAD),("approx","近似",AMBER),("info","说明",FADE)] {
                            for (i,row) in self.items.iter().enumerate().filter(|(_,v)| v["level"]==level && matches(v)) {
                                shown = true;
                                ui.push_id(i,|ui| {
                                    ui.horizontal(|ui| {
                                        ui.colored_label(color,title);
                                        ui.add(Label::new(RichText::new(display(&row["object"])).strong()).truncate()).on_hover_text(display(&row["object"]));
                                        ui.with_layout(Layout::right_to_left(Align::Center),|ui| {
                                            if level == "approx" && !self.blocked {
                                                let mut yes = self.accepted.contains(&row["id"]);
                                                if ui.checkbox(&mut yes,"接受此近似").changed() {
                                                    if yes { self.accepted.push(row["id"].clone()); }
                                                    else { self.accepted.retain(|id| id != &row["id"]); }
                                                }
                                            }
                                            ui.add(Label::new(note(display(&row["id"]))).truncate());
                                        });
                                    });
                                    // The Windows fallback font lacks the superscript minus.
                                    ui.label(display(&row["message"]).replace("10⁻⁹","1e-9")
                                        .replace("，同序按源树后者覆盖。", "。异材重叠须先消除，不能按顺序推断。"));
                                    ui.separator();
                                });
                            }
                        }
                    }
                    if !shown { ui.label(note("没有符合条件的记录")); }
                });
            ui.separator();
            ui.horizontal(|ui| {
                if !self.blocked {
                    let count = self.accepted.len();
                    ui.colored_label(if count == total { OK } else { AMBER },format!("近似确认  {count} / {total}"));
                }
                ui.with_layout(Layout::right_to_left(Align::Center),|ui| {
                    if !self.blocked {
                        let caption = if self.incoming.is_some() { "打开草稿 →" } else { "应用选择" };
                        if ui.add(primary(caption)).clicked() { action = Some(true); }
                    }
                    if ui.button(if self.blocked { "关闭报告" } else { "取消" }).clicked() { action = Some(false); }
                });
            });
        });
        action.or_else(|| dialog.should_close().then_some(false))
    }
}

impl Studio {
    pub(super) fn optics_dialog(&mut self, ctx: &Context) {
        if let Some(r) = self.optics.review.as_mut() {
            if let Some(apply) = r.show(ctx) {
                let review = self.optics.review.take().unwrap();
                if apply {
                    if let Err(e) = self.accept_review(review) {
                        self.fail(e);
                    }
                } else if !review.blocked {
                    self.log("已关闭兼容报告，当前草稿未更改");
                }
            }
        } else if self.optics.waiting.is_some() {
            let response = Modal::new("optics wait".into())
                .frame(card())
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("正在离线核验源对象、物理参数与兼容性");
                        if ui.button("返回").clicked() {
                            self.optics.waiting = None;
                        }
                    });
                });
            if response.should_close() {
                self.optics.waiting = None;
            }
            if self.optics.waiting.is_none() {
                self.log("已放弃本次导入，当前草稿保留");
            }
        }
    }
}

fn installed_reader() -> Result<PathBuf> {
    verified_reader(&installation_root()?.join("local"))
}

fn verified_reader(folder: &Path) -> Result<PathBuf> {
    let manifest = include_bytes!("../../local/adapter.json");
    let reader = inside(folder, "optics.py")?;
    let components = parse(manifest)?;
    check(
        read(&inside(folder, "adapter.json")?, 1 << 20)? == manifest,
        "导入器与当前工作台版本不符，请恢复同一版 local 组件",
    )?;
    for file in ["optics.py", "optics_fields.json", "common.py"] {
        check(
            components["files"][file] == sha(&read(&inside(folder, file)?, 2 << 20)?),
            "导入器文件与工作台校验值不符，请恢复同一版 local 组件",
        )?;
    }
    Ok(reader)
}

fn inspect(reader: &Path, path: &Path) -> Result<Value> {
    let mut cmd = Command::new(python_runtime()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let result = cmd
        .args(["-I", "-B", "-X", "utf8"])
        .arg(reader)
        .arg("inspect")
        .arg(path)
        .current_dir(reader.parent().ok_or("缺少导入器目录")?)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("无法启动本机导入器，请检查安装。{e}"))?;
    if !result.status.success() {
        let msg = String::from_utf8_lossy(&result.stderr);
        return Err(format!(
            "光学工程未打开。{}",
            msg.trim().chars().take(700).collect::<String>()
        ));
    }
    check(result.stdout.len() <= 24 << 20, "导入清单过大，请拆分工程")?;
    parse(&result.stdout)
}

fn decode(path: PathBuf, before: Vec<u8>, mut packet: Value) -> Result<Review> {
    check(
        read(&path, 8 << 20)? == before,
        "检查期间原件有变，请重新打开",
    )?;
    let mut r = Review {
        source: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        incoming: None,
        blocked: packet.get("scene").ok_or("导入器未返回工程状态")?.is_null(),
        items: objects(&packet["report"])?.to_vec(),
        catalog: objects(&packet["objects"])?.to_vec(),
        accepted: vec![],
        browse: false,
        search: String::new(),
    };
    for row in &r.items {
        check(
            matches!(text(&row["level"])?, "block" | "info" | "approx")
                && row["message"].is_string(),
            "无法识别的转换诊断",
        )?;
    }
    if r.blocked || r.items.iter().any(|row| row["level"] == "block") {
        r.blocked = true;
        return Ok(r);
    }
    let scene = packet["scene"].take();
    editor::validate(&scene)?;
    let o = &scene["optics"];
    check(o["report"] == packet["report"], "工程与兼容报告不一致")?;
    r.accepted = objects(&o["accepted"])?.to_vec();
    let root = path.parent().ok_or("缺少工程目录")?;
    let doc = parse(&before)?;
    let native = doc["schema"] == tube_api::SCENE_SCHEMA;
    let (draft, save_to) = if native {
        check(scene == doc, "重开时工程与导入器读回值不一致")?;
        let draft = Draft::load(&path)?;
        check(scene == draft.scene, "重开时工程已更改")?;
        let save_to = if protected(root) {
            None
        } else if single_file(&path) && portable(&scene) {
            Some((path.clone(), sha(&before)))
        } else if path.file_name().is_some_and(|s| s == "project.json") {
            Some((root.into(), sha(&before)))
        } else {
            None
        };
        (draft, save_to)
    } else {
        check(
            portable(&scene) && parse(text(&o["raw"])?.as_bytes())? == doc,
            "交换内容不符或导出件包含未打包的 CAD 引用",
        )?;
        (Draft::new(scene), None)
    };
    r.incoming = Some(Incoming {
        path,
        draft,
        save_to,
    });
    Ok(r)
}

/// Native no-optics projects keep their original offline entry point.
pub(super) fn inspect_if_needed(path: &Path) -> Result<Option<Receiver<Result<Review>>>> {
    check(
        extension(path),
        "请选择 .json 导出件或 .tubeproj 工程，.fsp 请先在 FDTD 中导出",
    )?;
    let before = read(path, 8 << 20)?;
    let doc = parse(&before)?;
    if doc["schema"] == tube_api::SCENE_SCHEMA && doc.get("optics").is_none() {
        check(
            !single_file(path),
            ".tubeproj 缺少光学来源与确认记录，原生工程请打开 project.json",
        )?;
        return Ok(None);
    }
    let path = std::path::absolute(path).map_err(io)?;
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("optical-inspect".into())
        .spawn(move || {
            let result = installed_reader()
                .and_then(|reader| inspect(&reader, &path))
                .and_then(|packet| decode(path, before, packet));
            let _ = tx.send(result);
        })
        .map_err(io)?;
    Ok(Some(rx))
}

impl Book {
    fn write_single(&mut self, path: &Path, overwrite: Option<&str>) -> Result<()> {
        let root = path.parent().ok_or("缺少工程父目录")?;
        check(
            single_file(path) && portable(&self.draft.scene),
            "外部 CAD 请保留完整工程目录",
        )?;
        check(!protected(root), "任务目录只读，请另选位置")?;
        if let Some(h) = overwrite {
            check(
                !path.symlink_metadata().map_err(io)?.is_symlink(),
                "不能写入文件链接",
            )?;
            file_hash(path, h)?;
        } else {
            check(!path.exists(), "已有文件保留，请选择新名称")?;
        }
        editor::validate(&self.draft.scene)?;
        let bytes = serde_json::to_vec(&self.draft.scene).map_err(io)?;
        check(
            bytes.len() <= 8 << 20 && parse(&bytes)? == self.draft.scene,
            "光学工程过大或无法回读",
        )?;
        let mut f = tempfile::NamedTempFile::new_in(root).map_err(io)?;
        use std::io::Write;
        f.write_all(&bytes).map_err(io)?;
        f.as_file().sync_all().map_err(io)?;
        check(read(f.path(), 8 << 20)? == bytes, "工程写入校验失败")?;
        if let Some(h) = overwrite {
            file_hash(path, h)?;
            f.persist(path).map_err(io)?;
        } else {
            f.persist_noclobber(path).map_err(io)?;
        }
        self.file = Some((path.into(), sha(&bytes)));
        self.dirty = false;
        Ok(())
    }
}

impl Studio {
    pub(super) fn save_optical(&mut self, copy: bool) -> bool {
        let (path, digest) = if let Some((p, h)) = self.book.file.as_ref().filter(|_| !copy) {
            (p.clone(), Some(h.clone()))
        } else {
            let Some(mut p) = rfd::FileDialog::new()
                .set_title("保存可移机的光学工程")
                .add_filter("TubeFDTD 光学工程", &["tubeproj"])
                .set_file_name(format!(
                    "{}.tubeproj",
                    self.book.draft.scene["id"].as_str().unwrap_or("optics")
                ))
                .save_file()
            else {
                return false;
            };
            if !single_file(&p) {
                p.set_extension("tubeproj");
            }
            (p, None)
        };
        match self.book.write_single(&path, digest.as_deref()) {
            Ok(()) => {
                self.error.clear();
                self.log(format!("已保存可移机的光学工程  {}", path.display()));
                self.remember(path);
                true
            }
            Err(e) => {
                self.fail(e);
                false
            }
        }
    }
    pub(super) fn drop_project(&mut self, ctx: &Context) {
        if self.confirm.is_some()
            || self.help
            || self.import.is_some()
            || self.drawer
            || self.backend.confirming()
            || self.optics.busy()
        {
            return;
        }
        let paths = ctx.input(|i| i.raw.dropped_files.clone());
        if paths.is_empty() {
            return;
        }
        if paths.len() != 1 || paths[0].path.is_none() {
            self.fail("一次拖入一份 .json 或 .tubeproj 光学工程");
            return;
        }
        let p = paths[0].path.clone().unwrap();
        if extension(&p) {
            self.ask(Intent::Open(p));
        } else {
            self.fail("请拖入导出 JSON 或 .tubeproj，.fsp 请先在 FDTD 中导出。几何文件请用「导入三维模型」。");
        }
    }
    pub(super) fn poll_optics(&mut self) {
        let Some(rx) = &self.optics.waiting else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("导入任务已退出，未更改草稿".into()),
        };
        self.optics.waiting = None;
        match result {
            Ok(review) => {
                if review.blocked {
                    self.fail("该工程含不支持的设置，当前草稿保持不变");
                } else {
                    self.log("已校验交换包。请核对原始参数及转换近似");
                }
                self.optics.review = Some(review);
            }
            Err(e) => self.fail(e),
        }
    }
    pub(super) fn review_optics(&mut self) {
        let o = &self.book.draft.scene["optics"];
        self.optics.review = Some(Review {
            source: format!("导出摘要  {}…", short(&o["sha256"])),
            incoming: None,
            blocked: false,
            items: o["report"].as_array().cloned().unwrap_or_default(),
            accepted: o["accepted"].as_array().cloned().unwrap_or_default(),
            catalog: self.optics.catalog.clone(),
            browse: false,
            search: String::new(),
        });
    }
    fn accept_review(&mut self, mut review: Review) -> Result<()> {
        check(!review.blocked, "含阻断项的工程只能查看")?;
        let accepted = json!(review.accepted);
        if let Some(mut incoming) = review.incoming.take() {
            if incoming.path.starts_with(&self.link.root) {
                incoming.save_to = None;
            }
            let changed = incoming.draft.scene["optics"]["accepted"] != accepted;
            if changed {
                incoming.draft.scene["optics"]["accepted"] = accepted;
                let revision = incoming.draft.scene["revision"]
                    .as_u64()
                    .unwrap_or_default();
                incoming.draft.scene["revision"] = json!(revision.saturating_add(1));
            }
            editor::validate(&incoming.draft.scene)?;
            self.book.replace(incoming.draft, incoming.save_to);
            if dipole(&self.book.draft.scene) {
                self.backend.prefer_fp64();
                if self.solve.active.is_none()
                    && self.solve.target["engine"]
                        .as_str()
                        .is_some_and(|e| e.ends_with(".cpu"))
                {
                    self.solve.target["precision"] = json!("fp64");
                }
            }
            self.book.dirty = changed;
            self.optics.catalog = review.catalog;
            self.show_draft();
            self.remember(incoming.path);
        } else {
            let old = self.book.draft.clone();
            self.book.draft.scene["optics"]["accepted"] = accepted;
            if self.book.commit(old, Ok(()))? {
                self.invalidate();
            }
        }
        self.error.clear();
        self.log(if pending(&self.book.draft.scene) == 0 {
            "光学草稿可编辑，检查网格后再求解"
        } else {
            "尚有近似未确认。可编辑或另存，确认前不能求解"
        });
        Ok(())
    }
    pub(super) fn optics_status(&mut self, ui: &mut Ui) {
        let n = pending(&self.book.draft.scene);
        ui.horizontal(|ui| {
            if ui.button("兼容报告").clicked() {
                self.review_optics();
            }
            if n != 0 {
                ui.colored_label(AMBER, format!("{n} 项近似待确认，当前仅可编辑"));
            } else {
                ui.colored_label(OK, "转换近似已核对");
            }
            if ui.available_width() > 365. {
                ui.label(note("报告保留源参数，求解使用当前编辑值"));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(note(format!("{} 个源对象", self.optics.catalog.len())));
                ui.label(note("FDTD 导入"));
            });
        });
    }
}
