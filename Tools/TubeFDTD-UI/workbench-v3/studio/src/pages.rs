use super::*;

impl Studio {
    fn shortcuts(&mut self, ctx: &Context) {
        if self.confirm.is_some()
            || self.backend.confirming()
            || self.help
            || self.optics.busy()
            || self.import.is_some()
            || self.drawer
            || ctx.wants_keyboard_input()
        {
            return;
        }
        let hit = |k| {
            ctx.input_mut(|i| {
                i.consume_key(Modifiers::COMMAND, k) || i.consume_key(Modifiers::CTRL, k)
            })
        };
        if hit(Key::N) {
            self.ask(Intent::Demo)
        }
        if hit(Key::O) {
            self.pick_open()
        }
        if self.has_draft {
            if hit(Key::Num1) {
                self.switch(Page::Model)
            }
            if hit(Key::Num2) {
                self.switch(Page::Solve)
            }
        }
        if hit(Key::Num3) {
            self.switch(Page::Results)
        }
        if hit(Key::Num4) && self.backend.call.is_some() {
            self.switch(Page::Backend)
        }
        if self.page == Page::Model {
            if hit(Key::S) {
                self.save(false);
            }
            if hit(Key::Z) {
                self.travel(false)
            }
            if hit(Key::Y) {
                self.travel(true)
            }
            if hit(Key::D) {
                self.op("duplicate")
            }
            if hit(Key::I) {
                self.pick_import()
            }
            if hit(Key::G) {
                self.prepare()
            }
            if hit(Key::X) {
                self.view.section("XZ")
            }
            if ctx.input(|i| i.key_pressed(Key::Delete)) {
                self.op("delete")
            }
            if ctx.input(|i| i.key_pressed(Key::Home)) {
                self.view.reset()
            }
        }
    }
    pub(super) fn draw(&mut self, ctx: &Context) {
        self.drop_project(ctx);
        self.shortcuts(ctx);
        let wide = ctx.content_rect().width() > 960.;
        TopBottomPanel::top("nav").frame(line()).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.set_height(41.);
                brand(ui);
                if self.page == Page::Home {
                    ui.separator();
                    ui.label(note("三维仿真工作台"));
                    if self.backend.call.is_some()
                        && ui
                            .link("远端后端与任务 →")
                            .on_hover_text("Ctrl+4")
                            .clicked()
                    {
                        self.switch(Page::Backend);
                    }
                } else {
                    if ui.add(Button::new("首页").frame(false)).clicked() {
                        self.switch(Page::Home);
                    }
                    if wide {
                        ui.separator();
                        if self.page == Page::Results {
                            ui.colored_label(FADE, "只读快照");
                        } else if self.page == Page::Backend {
                            ui.colored_label(FADE, "远端任务");
                        } else {
                            let name = self
                                .book
                                .file
                                .as_ref()
                                .and_then(|(p, _)| p.file_name())
                                .and_then(|v| v.to_str())
                                .unwrap_or(if self.book.draft.scene["id"] == "micro-demo" {
                                    "空心微管与平面波导"
                                } else {
                                    "三维工程"
                                });
                            ui.add_sized(
                                [155., 28.],
                                Label::new(note(format!(
                                    "{name}{}",
                                    if self.book.dirty { " *" } else { "" }
                                )))
                                .truncate(),
                            )
                            .on_hover_text(name);
                        }
                    }
                    let dx =
                        (ui.ctx().content_rect().center().x - ui.next_widget_position().x - 137.)
                            .max(0.);
                    ui.add_space(dx);
                    for (page, name, tip) in [
                        (Page::Model, "建模", "Ctrl+1"),
                        (Page::Solve, "求解", "Ctrl+2"),
                        (Page::Results, "结果", "Ctrl+3"),
                        (Page::Backend, "后端", "Ctrl+4"),
                    ] {
                        if page == Page::Backend && self.backend.call.is_none() {
                            continue;
                        }
                        let on = self.page == page;
                        let r = ui
                            .add_enabled(
                                self.has_draft || matches!(page, Page::Results | Page::Backend),
                                Button::new(RichText::new(name).size(17.).strong().color(if on {
                                    BLUE
                                } else {
                                    INK
                                }))
                                .min_size(vec2(64., 36.))
                                .frame(false),
                            )
                            .on_hover_text(tip)
                            .on_disabled_hover_text("请先新建或打开工程");
                        if on {
                            let mut line = r.rect.translate(vec2(0., 7.));
                            line.min.y = line.max.y - 3.;
                            ui.painter().rect_filled(line, 1., BLUE);
                        }
                        if r.clicked() {
                            self.switch(page)
                        }
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(Button::new(RichText::new("操作指引").color(BLUE)).frame(false))
                        .clicked()
                    {
                        self.help = true;
                    }
                    if self.link.fixture && (wide || self.page == Page::Home) {
                        ui.label(
                            RichText::new(" 编辑器验证版 ")
                                .size(13.)
                                .color(AMBER)
                                .background_color(Color32::from_rgb(255, 239, 215)),
                        );
                    }
                });
            });
        });
        TopBottomPanel::bottom("status")
            .frame(line())
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let w = ui.available_width();
                    let grid_warning = self.notice.starts_with("网格提示");
                    let color = if !self.error.is_empty() {
                        BAD
                    } else if grid_warning {
                        AMBER
                    } else {
                        OK
                    };
                    let (dot, _) = ui.allocate_exact_size(vec2(10., 10.), Sense::hover());
                    ui.painter().circle_filled(dot.center(), 4.4, color);
                    let s = if self.error.is_empty() {
                        &self.notice
                    } else {
                        &self.error
                    };
                    ui.allocate_ui_with_layout(
                        vec2(w - 198., 23.),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.add(
                                Label::new(
                                    RichText::new(s)
                                        .color(if self.error.is_empty() && !grid_warning {
                                            FADE
                                        } else {
                                            color
                                        })
                                        .size(13.),
                                )
                                .truncate(),
                            )
                            .on_hover_text(s);
                        },
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                Button::new(note(if self.log_open {
                                    "收起任务与日志"
                                } else {
                                    "任务与日志"
                                }))
                                .frame(false),
                            )
                            .clicked()
                        {
                            self.log_open = !self.log_open;
                        }
                        if !self.error.is_empty() && ui.small_button("清除").clicked() {
                            self.error.clear();
                            self.notice = "请检查输入或重新预检".into();
                        }
                    });
                });
            });
        if self.log_open {
            TopBottomPanel::bottom("log")
                .resizable(true)
                .default_height(128.)
                .max_height(ctx.content_rect().height() * 0.4)
                .frame(line())
                .show(ctx, |ui| {
                    ScrollArea::vertical().stick_to_bottom(true).show(ui, |ui| {
                        for s in &self.logs {
                            ui.label(note(s));
                        }
                    });
                });
        }
        if self.page == Page::Model {
            TopBottomPanel::top("actions")
                .frame(line())
                .show(ctx, |ui| {
                    self.toolbar(ui, wide);
                });
            if self.book.draft.scene.get("optics").is_some() {
                TopBottomPanel::top("exchange access")
                    .frame(line())
                    .show(ctx, |ui| {
                        self.optics_status(ui);
                    });
            }
            if wide && self.tree {
                SidePanel::left("scene")
                    .exact_width((ctx.content_rect().width() * 0.18).clamp(194., 252.))
                    .resizable(false)
                    .frame(
                        Frame::new()
                            .inner_margin(13)
                            .fill(WHITE)
                            .stroke(Stroke::new(1_f32, LINE)),
                    )
                    .show(ctx, |ui| self.tree_contents(ui));
            }
            let width = (ctx.content_rect().width() * 0.23).clamp(286., 342.);
            SidePanel::right("inspector")
                .exact_width(width)
                .resizable(false)
                .frame(
                    Frame::new()
                        .inner_margin(14)
                        .fill(WHITE)
                        .stroke(Stroke::new(1_f32, LINE)),
                )
                .show(ctx, |ui| {
                    ScrollArea::vertical()
                        .id_salt(("props", &self.book.draft.selected))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let d = &mut self.book.draft;
                            let old = d.clone();
                            let r = ui
                                .push_id(&old.selected, |ui| {
                                    self.editor.properties(ui, &mut d.scene, &mut d.selected)
                                })
                                .inner;
                            self.edited(old, r);
                        });
                });
        }
        if self.page == Page::Results {
            TopBottomPanel::top("history actions")
                .frame(line())
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        if !wide && ui.button("历史任务").clicked() {
                            self.drawer = true
                        }
                        if ui
                            .button(if self.has_draft {
                                "← 回到草稿"
                            } else {
                                "← 首页"
                            })
                            .clicked()
                        {
                            self.switch(if self.has_draft {
                                Page::Model
                            } else {
                                Page::Home
                            })
                        }
                        if ui
                            .add_enabled(
                                self.history.reader.can_copy(),
                                Button::new("复制为新工程"),
                            )
                            .on_disabled_hover_text("请先打开完整的只读快照")
                            .clicked()
                        {
                            if let Err(e) = self.copy_history() {
                                self.fail(e)
                            }
                        }
                        if wide {
                            ui.label(note("查看和导出不会更改草稿"));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("刷新历史").clicked() {
                                self.refresh_history();
                            }
                        });
                    });
                });
            if wide {
                SidePanel::left("history")
                    .exact_width(225.)
                    .resizable(false)
                    .frame(
                        Frame::new()
                            .fill(WHITE)
                            .inner_margin(14)
                            .stroke(Stroke::new(1_f32, LINE)),
                    )
                    .show(ctx, |ui| self.history_tree(ui));
            }
        }
        CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(BG)
                    .inner_margin(if self.page == Page::Model { 0 } else { 14 }),
            )
            .show(ctx, |ui| match self.page {
                Page::Home => self.home(ui),
                Page::Model => {
                    let d = &self.book.draft;
                    match self.view.show(
                        ui,
                        &d.scene,
                        &d.selected,
                        &d.meshes(),
                        self.prepared.as_ref().map(|p| &p.grid),
                    ) {
                        Some(viewport::Action::Select(id)) => {
                            self.select(&id);
                        }
                        Some(viewport::Action::Place(ijk)) => {
                            let d = &mut self.book.draft;
                            let old = d.clone();
                            let r = editor::place(&mut d.scene, &d.selected, ijk);
                            self.edited(old, r);
                        }
                        None => (),
                    }
                }
                Page::Solve => self.solve_page(ui),
                Page::Backend => self.backend_page(ui),
                Page::Results => {
                    if !self.history.err.is_empty() {
                        ui.colored_label(BAD, &self.history.err);
                    } else if self.history.reader.snapshot().is_none() {
                        ui.vertical_centered(|ui| {
                            ui.add_space(ui.available_height() * 0.29);
                            ui.label(h("打开一份结果快照", 22.));
                            ui.label("选择已核验的历史任务，查看当次配置与场图。");
                            if !wide && ui.add(primary("查看历史任务")).clicked() {
                                self.drawer = true;
                            }
                        });
                    } else if let Err(e) = self.history.reader.show(ui) {
                        self.fail(e);
                    }
                }
            });
        self.dialogs(ctx);
    }
    fn toolbar(&mut self, ui: &mut Ui, wide: bool) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = if wide { 8. } else { 4. };
            if ui
                .button(if wide && self.tree {
                    "收起树"
                } else {
                    "模型树"
                })
                .clicked()
            {
                if wide {
                    self.tree = !self.tree
                } else {
                    self.drawer = true;
                }
            }
            ui.menu_button("工程", |ui| {
                for (t, cmd) in [
                    ("新建空白工程", 0),
                    ("新建微管示例   Ctrl+N", 1),
                    ("打开工程   Ctrl+O", 2),
                    ("保存   Ctrl+S", 3),
                    ("另存为…", 4),
                ] {
                    if ui.button(t).clicked() {
                        ui.close();
                        match cmd {
                            0 => self.ask(Intent::Blank),
                            1 => self.ask(Intent::Demo),
                            2 => self.pick_open(),
                            _ => {
                                self.save(cmd == 4);
                            }
                        }
                    }
                }
            });
            if wide && ui.button("保存").on_hover_text("Ctrl+S").clicked() {
                self.save(false);
            }
            ui.menu_button("＋ 创建", |ui| {
                for (t, op) in [
                    ("长方体", "box"),
                    ("圆柱", "cylinder"),
                    ("空心管", "hollow_tube"),
                    ("多层平面波导", "waveguide"),
                    ("对象组", "group"),
                    ("频谱监视面", "monitor"),
                ] {
                    if ui.button(t).clicked() {
                        ui.close();
                        self.op(op)
                    }
                }
            });
            if ui
                .button("导入")
                .on_hover_text("STEP / STP / STL / OBJ  ·  Ctrl+I")
                .clicked()
            {
                self.pick_import()
            }
            ui.menu_button("编辑", |ui| {
                for (t, op) in [
                    ("复制   Ctrl+D", "duplicate"),
                    ("隐藏 / 显示", "hide"),
                    ("删除   Delete", "delete"),
                ] {
                    if ui
                        .add_enabled(
                            !self.book.draft.selected.starts_with('@')
                                || op == "delete"
                                    && self.book.draft.selected.starts_with("@monitor"),
                            Button::new(t),
                        )
                        .on_disabled_hover_text("请选择几何对象")
                        .clicked()
                    {
                        ui.close();
                        self.op(op)
                    }
                }
                let nodes = self.book.draft.scene["nodes"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let id = self.book.draft.selected.clone();
                if nodes.iter().any(|n| n["id"] == id && n["kind"] != "group") {
                    for (label, op) in [
                        ("并集", "union"),
                        ("差集 · 减去", "difference"),
                        ("交集", "intersection"),
                    ] {
                        ui.menu_button(label, |ui| {
                            for n in nodes
                                .iter()
                                .filter(|n| n["id"] != id && n["kind"] != "group")
                            {
                                if ui.button(editor::label(n)).clicked() {
                                    ui.close();
                                    self.op(&format!("{op}:{}", n["id"].as_str().unwrap()))
                                }
                            }
                        });
                    }
                } else {
                    ui.label(note("选实体后可执行布尔运算"));
                }
            });
            for (label, redo, ok) in [
                ("撤销", false, !self.book.undo.is_empty()),
                ("重做", true, !self.book.redo.is_empty()),
            ] {
                if ui
                    .add_enabled(ok, Button::new(label).frame(false))
                    .on_disabled_hover_text(format!("没有可以{label}的变更"))
                    .clicked()
                {
                    self.travel(redo);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.prepared.is_some() {
                    if ui.add(primary("选择引擎 →")).clicked() {
                        self.switch(Page::Solve)
                    }
                    if wide && ui.button("重新检查").clicked() {
                        self.prepare();
                    }
                } else if ui
                    .add_enabled(
                        !self.link.busy("prepare"),
                        primary(if self.link.busy("prepare") {
                            "生成中…"
                        } else {
                            "检查网格 →"
                        }),
                    )
                    .on_hover_text("生成并读取实际电边材料  ·  Ctrl+G")
                    .clicked()
                {
                    self.prepare();
                }
                if ui
                    .button("核对剖面")
                    .on_hover_text("XZ  ·  Ctrl+X")
                    .clicked()
                {
                    self.view.section("XZ");
                }
            });
        });
    }
    fn home(&mut self, ui: &mut Ui) {
        let height = ui.available_height();
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                centered(ui, 1020., |ui| {
                    let width = ui.available_width();
                    let compact = width < 890. || height < 550.;
                    let page_height = (height * 0.50).clamp(224., 355.);
                    ui.add_space(((height - page_height - 210.) * 0.33).clamp(4., 72.));
                    let left = if width < 890. {
                        width * 0.52
                    } else {
                        width * 0.49
                    };
                    ui.horizontal(|ui| {
                        ui.allocate_ui_with_layout(
                            vec2(left, page_height),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.add_space((page_height * 0.5 - 96.).max(0.));
                                ui.label(
                                    RichText::new("TubeFDTD    /    工作台")
                                        .size(16.)
                                        .color(BLUE)
                                        .strong(),
                                );
                                ui.add_space(6.);
                                ui.label(h("开始建模", if compact { 30. } else { 36. }));
                                ui.label(
                                    RichText::new("可拖入 FDTD 导出件或 .tubeproj 工程。")
                                        .color(FADE)
                                        .size(if compact { 15. } else { 17. }),
                                );
                                ui.add_space(if compact { 8. } else { 20. });
                                ui.horizontal(|ui| {
                                    let w = (left - 32.) / 3.;
                                    if ui
                                        .add_sized([w - 6., 44.], primary("＋ 新建工程"))
                                        .on_hover_text("打开可编辑的微管与波导示例  ·  Ctrl+N")
                                        .clicked()
                                    {
                                        self.ask(Intent::Demo)
                                    }
                                    if ui
                                        .add_sized(
                                            [w - 12., 44.],
                                            Button::new(h("打开工程", 15.)).corner_radius(7.),
                                        )
                                        .clicked()
                                    {
                                        self.pick_open()
                                    }
                                    if ui
                                        .add_sized(
                                            [w + 18., 44.],
                                            Button::new(h("导入三维模型", 15.)).corner_radius(7.),
                                        )
                                        .on_hover_text("STEP / STP / STL / OBJ")
                                        .clicked()
                                    {
                                        self.pick_import()
                                    }
                                });
                                ui.horizontal_wrapped(|ui| {
                                    if ui
                                        .link("导入 FDTD 光学工程 →")
                                        .on_hover_text("选择导出的 JSON 文件")
                                        .clicked()
                                    {
                                        self.pick_open()
                                    }
                                    ui.separator();
                                    if ui.link("从空白工程开始").clicked() {
                                        self.ask(Intent::Blank)
                                    }
                                });
                            },
                        );
                        let w = ui.available_width() - 4.;
                        let r = ui
                            .allocate_ui_with_layout(
                                vec2(w, page_height),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    card()
                                        .fill(Color32::from_rgb(236, 245, 255))
                                        .show(ui, |ui| {
                                            ui.set_width(w - 34.);
                                            ui.label(note("可编辑示例  ·  尺寸与材料均为假设"));
                                            ui.allocate_ui_with_layout(
                                                vec2(ui.available_width(), page_height - 100.),
                                                Layout::top_down(Align::Min),
                                                |ui| viewport::hero(ui, &demo()),
                                            );
                                            ui.horizontal(|ui| {
                                                ui.label(h("空心微管与平面波导", 17.));
                                                ui.with_layout(
                                                    Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        ui.colored_label(BLUE, "→");
                                                    },
                                                );
                                            });
                                        })
                                },
                            )
                            .inner
                            .response
                            .interact(Sense::click())
                            .on_hover_cursor(CursorIcon::PointingHand);
                        if r.clicked() {
                            self.ask(Intent::Demo)
                        }
                    });
                    ui.add_space(if compact { 10. } else { 30. });
                    ui.horizontal(|ui| {
                        ui.label(h("最近项目", 18.));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.link("查看历史结果  →").clicked() {
                                self.switch(Page::Results)
                            }
                        })
                    });
                    if self.has_draft
                        && row(
                            ui,
                            if self.book.dirty {
                                "继续编辑当前草稿  ·  未保存"
                            } else {
                                "继续编辑当前草稿"
                            },
                            true,
                        )
                        .clicked()
                    {
                        self.switch(Page::Model)
                    }
                    for p in self.recents.clone().iter().take(3) {
                        let folder = p.parent().unwrap_or(p);
                        let title = folder.file_name().unwrap_or_default().to_string_lossy();
                        let parent = folder
                            .parent()
                            .and_then(Path::file_name)
                            .unwrap_or_default()
                            .to_string_lossy();
                        let filename = p.file_name().unwrap_or_default().to_string_lossy();
                        let summary = format!("{title}    ·    {parent} / {filename}");
                        if row(ui, &summary, false)
                            .on_hover_text(p.display().to_string())
                            .clicked()
                        {
                            self.ask(Intent::Open(p.clone()))
                        }
                    }
                    if self.recents.is_empty() && !self.has_draft {
                        ui.label(note("保存工程后可在这里快速打开。"));
                    }
                });
            });
    }
    fn select(&mut self, id: &str) {
        self.book.draft.selected = id.to_owned();
        self.drawer = false;
        let nodes = self.book.draft.scene["nodes"].as_array().unwrap();
        let mut parent = id;
        for _ in 0..nodes.len() {
            let Some(p) = nodes
                .iter()
                .find(|n| n["id"] == parent)
                .and_then(|n| n["parent"].as_str())
            else {
                break;
            };
            self.collapsed.remove(p);
            parent = p;
        }
    }
    fn tree_contents(&mut self, ui: &mut Ui) {
        ui.label(h("模型树", 18.));
        ui.separator();
        ScrollArea::vertical()
            .id_salt("tree")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 3.;
                ui.label(note("几何体"));
                let d = &self.book.draft;
                let mut id = d.selected.clone();
                let nodes = d.scene["nodes"].as_array().unwrap();
                draw_branch(ui, nodes, None, &mut self.collapsed, &mut id, 0);
                ui.add_space(8.);
                ui.separator();
                ui.label(note("仿真设置"));
                for (key, t) in [
                    ("@assembly", "示例参数"),
                    ("@materials", "材料与单位"),
                    ("@grid", "计算域与网格"),
                    ("@boundary", "边界条件"),
                    (
                        "@source",
                        if optics::dipole(&d.scene) {
                            "电偶极"
                        } else {
                            "点激励"
                        },
                    ),
                ] {
                    if key == "@assembly" && d.scene["assembly"].is_null() {
                        continue;
                    }
                    if row(ui, t, id == key).clicked() {
                        id = key.into();
                    }
                }
                for (j, m) in d.scene["physics"]["monitors"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    let k = format!("@monitor:{j}");
                    if row(
                        ui,
                        &format!("监视面  {}", m["id"].as_str().unwrap_or("")),
                        k == id,
                    )
                    .clicked()
                    {
                        id = k;
                    }
                }
                if id != d.selected {
                    self.select(&id);
                }
            });
    }
    fn history_tree(&mut self, ui: &mut Ui) {
        ui.label(h("历史任务", 18.));
        ui.separator();
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for item in self.history.items.clone() {
                    let Some(id) = item["run_id"].as_str().or_else(|| item.as_str()) else {
                        continue;
                    };
                    let label = item["name"]
                        .as_str()
                        .or_else(|| item["engine"].as_str())
                        .unwrap_or("三维任务");
                    if row(
                        ui,
                        &format!("{label}  ·  {}", id.chars().take(8).collect::<String>()),
                        self.history.id == id,
                    )
                    .clicked()
                    {
                        self.drawer = false;
                        if item["engine"].as_str().is_some_and(|e|e.starts_with("remote.")) && item["state"] != "verified" {
                            self.fail("旧版远端记录仅供本地回读，当前缺少完整已核验快照。请在原版中核对历史。");
                        } else if matches!(
                            item["state"].as_str(),
                            Some(
                                "unknown"
                                    | "disconnected"
                                    | "running"
                                    | "queued"
                                    | "submitted"
                                    | "transferring"
                                    | "cancel_requested"
                            )
                        ) {
                            self.reconnect(id);
                        } else if let Err(e) =
                            self.link
                                .send("read", self.book.epoch, json!({"run_id":id}))
                        {
                            self.fail(e)
                        }
                    }
                }
                if !self.history.fetched.is_empty() {
                    ui.label(note("独立后端  ·  已收取"));
                }
                for item in self.history.fetched.clone() {
                    let label = format!("作业 {}  ·  {} / {}", item["job_id"].as_str().unwrap_or("—"),
                        short(&item["backend_id"]), short(&item["task_id"]));
                    let selected = item["task_id"] == self.history.id && item["manifest"].as_str()
                        .is_some_and(|p| self.history.manifest == self.link.root.join(p));
                    if row(ui, &label, selected).clicked() {
                        if let Err(e) = self.open_fetched(&item) {
                            self.fail(e);
                        }
                    }
                }
                if !self.history.old.is_empty() {
                    ui.label(note("0.1.0  ·  原始平面波"));
                }
                for (p, name) in self.history.old.clone() {
                    let id = p.parent().unwrap().file_name().unwrap().to_string_lossy();
                    ui.push_id(id.as_ref(), |ui| {
                        if row(ui, &name, self.history.id == id)
                            .on_hover_text(id.as_ref())
                            .clicked()
                        {
                            self.read_old(p.clone())
                        }
                    });
                }
                if self.history.old.is_empty() && self.history.items.is_empty() && self.history.fetched.is_empty() {
                    ui.label(note("尚未读到可用记录"));
                }
            });
    }
    fn dialogs(&mut self, ctx: &Context) {
        if let Some(next) = self.confirm.clone() {
            let r = Modal::new("dirty".into()).show(ctx, |ui| {
                ui.set_width(395.);
                ui.label(h("离开前确认", 19.));
                if self.book.dirty {
                    ui.label("当前工程有未保存的更改。");
                }
                if self.solve.active.is_some() {
                    ui.colored_label(
                        AMBER,
                        "已有任务，请核实任务状态。关闭窗口不会确认任务已停止。",
                    );
                }
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        self.confirm = None;
                    }
                    if ui
                        .button(if self.book.dirty {
                            "放弃更改"
                        } else {
                            "关闭窗口"
                        })
                        .clicked()
                    {
                        self.confirm = None;
                        self.execute(next.clone());
                    }
                    if self.book.dirty
                        && ui.add(primary("保存并继续")).clicked()
                        && self.save(false)
                    {
                        self.confirm = None;
                        self.execute(next.clone());
                    }
                });
            });
            if r.should_close() {
                self.confirm = None;
            }
        } else if self.optics.busy() {
            self.optics_dialog(ctx);
        } else if let Some(imp) = &mut self.import {
            let mut act = 0;
            let r = Modal::new(Id::new(("cad", imp.preview.is_some())))
                .frame(card())
                .show(ctx, |ui| {
                    ui.set_width((ctx.content_rect().width() - 94.).min(830.));
                    let height = if imp.preview.is_some() {
                        (ctx.content_rect().height() - 78.).min(594.)
                    } else if imp.error.is_empty() {
                        142.
                    } else {
                        214.
                    };
                    ui.set_height(height);
                    ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .max_height(height)
                        .show(ui, |ui| {
                            act = imp.show(
                                ui,
                                &mut self.link,
                                self.book.epoch,
                                &self.book.draft.scene,
                            );
                        });
                });
            if act > 0 {
                let old = self.book.draft.clone();
                let res = if act == 2 {
                    imp.replace_sample(&mut self.book.draft)
                } else {
                    imp.add(&mut self.book.draft)
                };
                self.import = None;
                self.edited(old, res);
                self.view.reset();
            } else if act == -1 || r.should_close() {
                self.import = None;
            }
        } else if self.drawer {
            let r = Modal::new("drawer".into()).frame(card()).show(ctx, |ui| {
                ui.set_width(290.);
                ui.set_max_height(ctx.content_rect().height() - 80.);
                if self.page == Page::Results {
                    self.history_tree(ui)
                } else {
                    self.tree_contents(ui)
                }
            });
            if r.should_close() {
                self.drawer = false;
            }
        } else if self.help {
            let r=Modal::new("help".into()).frame(card()).show(ctx,|ui|{
                ui.set_width(500.);
                ui.label(h("工作台操作",20.));
                ui.label("在 FDTD 源端运行随附导出脚本。将导出的 JSON 拖入窗口或用「打开工程」选择，逐项查看近似。保存为 .tubeproj 可离线重开，含 CAD 原件时请复制整个工程目录。");
                ui.label("从微管示例开始，或用「创建」添加几何。在模型树或视图中点选对象后，右侧可改尺寸、材料与变换。隐藏仅影响显示，停用才会排除计算。");
                ui.label("拖动旋转，Shift 拖动平移，滚轮缩放。Home 复位，Ctrl+X 看 XZ 剖面。选中点激励或监视面，点击剖面即可放置。");
                ui.label("Ctrl+G 检查网格。格心供观察，Ex、Ey、Ez 为实际电边。进入求解页选择设备，预检后才能启动。");
                ui.label("后端页可配对、查询和接入远端任务。关闭窗口只离开。已接收的输入不可改，重新提交会另开任务。");
                ui.label("Ctrl+1 建模     Ctrl+2 求解     Ctrl+3 结果     Ctrl+4 后端\nCtrl+I 导入     Ctrl+S 保存     Ctrl+Z / Y 撤销或重做");
                if ui.add(primary("知道了")).clicked(){self.help=false;}
            });
            if r.should_close() {
                self.help = false;
            }
        }
    }
}
fn draw_branch(
    ui: &mut Ui,
    nodes: &[Value],
    parent: Option<&str>,
    collapsed: &mut HashSet<String>,
    id: &mut String,
    depth: usize,
) {
    if depth > 64 {
        return;
    }
    for n in nodes
        .iter()
        .rev()
        .filter(|n| n["parent"].as_str() == parent)
    {
        let k = n["id"].as_str().unwrap();
        let group = n["kind"] == "group";
        ui.push_id(k, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.;
                if depth > 0 {
                    ui.add_space((depth as f32 * 12.).min(48.));
                }
                if group
                    && ui
                        .add(
                            Button::new(if collapsed.contains(k) { "▶" } else { "▼" }).frame(false),
                        )
                        .clicked()
                    && !collapsed.remove(k)
                {
                    collapsed.insert(k.into());
                }
                let suffix = if n["enabled"] == false {
                    " · 停用"
                } else if n["visible"] == false {
                    " · 隐藏"
                } else if !group && n["material"].is_null() {
                    " · 待赋材"
                } else {
                    ""
                };
                if row(ui, &format!("{}{suffix}", editor::label(n)), id == k).clicked() {
                    *id = k.into();
                }
            });
            if group && !collapsed.contains(k) {
                draw_branch(ui, nodes, Some(k), collapsed, id, depth + 1);
            }
        });
    }
}
