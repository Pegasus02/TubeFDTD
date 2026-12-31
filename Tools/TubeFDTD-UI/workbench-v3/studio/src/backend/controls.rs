use super::capabilities::{precisions, queue_labels, queue_notice, reservation, Modes, Target};
use super::*;

fn summary(ui: &mut Ui, title: &str, value: &Value) {
    ui.horizontal(|ui| {
        ui.label(note(title));
        let s = describe(value);
        ui.add(Label::new(&s).truncate()).on_hover_text(&s);
    });
}
fn engine_label(task: &Value) -> String {
    format!(
        "{} · {}",
        match task["engine"].as_str() {
            Some("remote.cpu") => "CPU",
            Some("remote.gpu") => "GPU",
            _ => "—",
        },
        describe(&task["precision"]).to_uppercase()
    )
}

fn scheduler_label(task: &Value) -> String {
    if !finished(task) && terminal_state(task) {
        format!("等待最终记账（{}）", describe(&task["slurm"]))
    } else {
        state(&task["slurm"])
    }
}

fn why(op: &str) -> &'static str {
    match op {
        "pair" => "确认主机、账户与后端身份",
        "submit" => "提交新任务",
        "clone" => "从相同输入另开任务",
        "cancel" => "取消当前作业",
        "forget" => "仅移除本机配对",
        "revoke" => "在服务器撤销本机权限",
        _ => "核对后端操作",
    }
}

impl Studio {
    pub(crate) fn backend_page(&mut self, ui: &mut Ui) {
        let root = &self.link.root;
        let b = &mut self.backend;
        if cfg!(windows) {
            centered(ui, 1190., |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut b.large.selected, false, "普通工程");
                    ui.selectable_value(&mut b.large.selected, true, "大规模求解");
                    if b.large.selected {
                        ui.label(note("固定整圆对照  ·  仅收取摘要"));
                    }
                });
                ui.separator();
            });
            if b.large.selected {
                b.large.show(ui);
                return;
            }
        }
        let busy = b.flight.is_some();
        let dipole = self.has_draft && optics::dipole(&self.book.draft.scene);
        let mut prepare = false;
        ScrollArea::vertical().id_salt("backend:main").auto_shrink([false,false]).show(ui, |ui| {
            centered(ui, 1190., |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(h("独立后端", 23.));
                    let (color, status) = if b.online {(OK,"已核验")} else if b.identity["status"] == "pending" {(AMBER,"待批准")} else {(FADE,"未连接")};
                    ui.colored_label(color, status);
                    if let Some(f) = &b.flight {
                        ui.spinner();
                        ui.label(note(format!("请求中  ·  {}", f.op)));
                    } else {
                        ui.label(note(&b.status));
                    }
                });
                ui.label(note("关闭工作台或断开只会离开任务。后端保留输入和结果，只有明确取消才会请求停止。"));
                if dipole { ui.colored_label(AMBER, optics::PRECISION_HINT); }
                if !b.err.is_empty() {
                    ui.colored_label(BAD, &b.err);
                }
                ui.add_space(4.);
                ui.add_enabled_ui(!busy, |ui| {
                    ui.columns(2, |cols| {
                        let ui = &mut cols[0];
                        b.connection(ui, root);
                        if b.online || !b.caps.is_null() {
                            b.resources(ui);
                        }
                        if b.online {
                            prepare = b.submission(ui, self.has_draft, self.prepared.as_ref(), self.link.busy("prepare"), dipole, &self.book.draft.scene["physics"]);
                        }
                        let ui = &mut cols[1];
                        if !b.pending.is_empty() {
                            b.unanswered(ui);
                        }
                        b.jobs(ui, root);
                        if b.selected["task_id"].is_string() {
                            b.details(ui, root);
                        }
                    });
                });
                if let Some((heading, rows)) = &b.review {
                    card().show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(h(if heading == "clients" {"配对客户端"} else {"近期审计记录"}, 17.));
                        ScrollArea::both().id_salt("backend:review").max_height(215.).show(ui, |ui| {
                            for item in rows.iter().rev() { ui.monospace(item.to_string()); }
                        });
                    });
                }
            });
        });
        b.modal(ui.ctx(), root);
        if prepare {
            self.prepare();
        }
    }
}
impl Backend {
    fn connection(&mut self, ui: &mut Ui, root: &Path) {
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(h("连接管理", 18.));
            ui.horizontal_wrapped(|ui| {
                ui.label("配置名");
                if ui.add(TextEdit::singleline(&mut self.profile).char_limit(64).desired_width(118.)).changed() {
                    self.disconnect();
                    self.identity = Value::Null;
                    self.err.clear();
                    self.status.clear();
                }
                if ui.button("读取本机").clicked() {
                    self.send(root,"local",json!({}));
                }
                if ui.button("核验身份").clicked() {
                    self.send(root,"hello",json!({}));
                }
            });
            let identity = &self.identity;
            if !identity["backend_id"].is_string() {
                ui.label(note("使用系统 OpenSSH 和已核验的主机指纹。填入本机 SSH 配置对应的后端配置名后，先核验身份。"));
                return;
            }
            let id = identity["client_id"].as_str().map(str::to_owned);
            let saved = id.is_some();
            let endpoint = format!("{}@{}:{}  ·  v{}", describe(&identity["owner"]),describe(&identity["host"]),describe(&identity["port"]),describe(&identity["v"]));
            ui.label(endpoint);
            summary(ui,"实例",&identity["backend_id"]);
            summary(ui,"指纹",&identity["fingerprint"]);
            if saved {
                summary(ui, "客户端", &identity["client_id"]);
            }
            if identity["status"] == "pending" {
                ui.colored_label(AMBER,"请独立核对后端和客户端编号，按实际平台批准后点击连接。");
                if let Some(client) = &id {
                    ui.label("Slurm 登录节点 · 已核验的独立 SSH 终端");
                    ui.monospace(format!("tubectl approve {client}"));
                    ui.label("Windows 工作站 · 后端发行目录");
                    ui.monospace(format!("python -I -B -X utf8 tubectl.py approve {client}"));
                }
            }
            ui.horizontal_wrapped(|ui| {
                if self.online {
                    if ui.add(primary("刷新资源和任务")).clicked() { self.send(root,"capabilities",json!({})); }
                    if ui.button("离开后端").clicked() {
                        self.disconnect();
                        self.status = "已断开。未向调度器发送取消。".into();
                    }
                } else if saved {
                    if ui.add(primary("连接")).clicked() {
                        self.send(root,"pair",json!({}));
                    }
                } else if ui.add(primary("配对此后端")).clicked() {
                    self.confirm = Some(("pair".into(),pair_args(&self.identity)));
                }
                if saved && ui.button("移除本机配对").clicked() {
                    self.confirm = Some(("forget".into(),json!({})));
                }
            });
            if saved {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("客户端").clicked() { self.send(root,"clients",json!({})); }
                    if ui.button("审计").clicked() { self.send(root,"audit",json!({})); }
                    if ui.button("服务器撤权").clicked() {
                        self.confirm = Some(("revoke".into(),json!({})));
                    }
                });
            }
        });
    }
    fn resources(&self, ui: &mut Ui) {
        let c = &self.caps;
        if c.is_null() {
            return;
        }
        let (queue_title, quota_label) = queue_labels(c);
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(h(queue_title, 17.));
                ui.label(describe(&c["partition"]));
                if c["available"] == true && Modes::read(c).any() {
                    ui.colored_label(OK, "可申请");
                } else if c["available"] == true {
                    ui.colored_label(AMBER, "没有可用精度，请刷新资源");
                } else if c["reason"]
                    .as_str()
                    .is_some_and(|r| r.split_whitespace().next() == Some("QUEUE_REVIEW"))
                {
                    ui.colored_label(AMBER, "队列待核查");
                } else {
                    ui.colored_label(AMBER, format!("暂不可用  {}", describe(&c["reason"])));
                }
            });
            if let Some(message) = queue_notice(c) {
                ui.colored_label(AMBER, message);
            }
            ui.label(format!(
                "GPU {}  ·  {} {}，占用 {}，可用 {}",
                describe(&c["gpu_type"]),
                quota_label,
                describe(&c["quota"]),
                describe(&c["active"]),
                describe(&c["remaining"])
            ));
            ui.label(format!(
                "候选节点 {}  ·  本账户队列 {}  ·  {} MiB / {} 秒",
                describe(&c["nodes"]),
                describe(&c["queue_size"]),
                describe(&c["mem_mib"]),
                describe(&c["seconds"])
            ));
            ui.label(note(format!(
                "CPU {}  ·  GPU {}  ·  {}",
                precisions(c, "cpu"),
                precisions(c, "gpu"),
                reservation(c)
            )));
            ui.collapsing("节点、队列与能力明细", |ui| {
                ScrollArea::vertical()
                    .id_salt("backend:caps")
                    .max_height(180.)
                    .show(ui, |ui| {
                        ui.monospace(serde_json::to_string_pretty(c).unwrap_or_default());
                    });
            });
        });
    }
    fn submission(
        &mut self,
        ui: &mut Ui,
        has_draft: bool,
        prepared: Option<&Prepared>,
        checking: bool,
        dipole: bool,
        physics: &Value,
    ) -> bool {
        let mut prepare = false;
        card().show(ui,|ui| {
            ui.set_min_width(ui.available_width());
            ui.label(h("新建远端任务",17.));
            if !has_draft {
                ui.label(note("先在首页打开工程。接管已有任务无需本机工程。"));
                return;
            }
            let Some(p) = prepared else {
                if ui.add_enabled(!checking, primary(if checking {"检查中…"} else {"检查当前网格"})).clicked() {
                    prepare = true;
                }
                return;
            };
            ui.label(note(format!("输入 {}  ·  ε {}", short(&p.meta["input_sha256"]), short(&p.meta["eps_sha256"]))));
            ui.horizontal_wrapped(|ui| {
                let modes = Modes::read(&self.caps);
                self.target = modes.select(self.target, dipole);
                let Some(target) = self.target.as_mut() else {
                    ui.colored_label(AMBER, "请刷新资源，核对可用引擎和精度。");
                    return;
                };
                ui.add_enabled_ui(modes.gpu, |ui| {
                    ui.selectable_value(target, Target::Gpu32, "GPU");
                });
                ui.add_enabled_ui(modes.cpu32 || modes.cpu64, |ui| {
                    if ui.selectable_label(*target != Target::Gpu32, "CPU").clicked()
                        && *target == Target::Gpu32
                    {
                        *target = modes.cpu(dipole);
                    }
                });
                ui.separator();
                if *target == Target::Gpu32 {
                    ui.add_enabled_ui(modes.gpu, |ui| {
                        ui.selectable_value(target, Target::Gpu32, "FP32");
                    });
                } else {
                    ui.add_enabled_ui(modes.cpu32, |ui| {
                        ui.selectable_value(target, Target::Cpu32, "FP32");
                    });
                    ui.add_enabled_ui(modes.cpu64, |ui| {
                        ui.selectable_value(target, Target::Cpu64, "FP64");
                    });
                }
                let ready = target.prepared_submission_ready(&self.caps, physics, &p.assets_sha256);
                if ui.add_enabled(ready.is_ok(), primary("提交新任务")).clicked() {
                    self.confirm = Some(("submit".into(),json!({
                        "request_id":uuid(),"bundle":p.meta["bundle"],"input_sha256":p.meta["input_sha256"],
                        "engine":target.engine(), "precision":target.precision()
                    })));
                }
                if let Err(reason) = ready {
                    ui.colored_label(AMBER, reason);
                } else if let Ok(Some(warning)) = ready {
                    ui.colored_label(AMBER, warning);
                }
            });
            ui.label(note("发送数值输入和电边介质。FDTD 导入工程还会发送交换 JSON、兼容选择和修改后的参数。请仅提交已授权的脱敏模型。"));
        });
        prepare
    }
    fn unanswered(&mut self, ui: &mut Ui) {
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.colored_label(AMBER, "待核实请求");
            ui.label(note("请复用原请求编号，提交新任务会分配新的作业。"));
            for pending in &self.pending {
                ui.horizontal_wrapped(|ui| {
                    ui.label(short(&pending["request_id"]))
                        .on_hover_text(pending.to_string());
                    if ui.button("原请求重试").clicked() {
                        let mut args = pending.clone();
                        let op = args.as_object_mut().and_then(|o| o.remove("op"));
                        if let Some(name @ ("submit" | "clone")) =
                            op.as_ref().and_then(Value::as_str)
                        {
                            self.confirm = Some((name.into(), args));
                        }
                    }
                });
            }
        });
    }
    fn jobs(&mut self, ui: &mut Ui, root: &Path) {
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(h(format!("账户任务  ·  {}", self.tasks.len()), 18.));
                if ui
                    .add_enabled(
                        self.identity["client_id"].is_string(),
                        Button::new("刷新任务"),
                    )
                    .clicked()
                {
                    self.send(root, "list", json!({}));
                }
            });
            if self.list_limited {
                ui.colored_label(AMBER, "列表超出读取限制。请按任务 UUID 查询或升级后端。");
            }
            if self.identity["client_id"].is_string() {
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        TextEdit::singleline(&mut self.lookup)
                            .hint_text("任务 UUID")
                            .desired_width(240.),
                    );
                    let id = self.lookup.trim().to_ascii_lowercase();
                    let valid = id.len() == 36
                        && id.bytes().enumerate().all(|(i, c)| match i {
                            8 | 13 | 18 | 23 => c == b'-',
                            _ => c.is_ascii_hexdigit(),
                        });
                    if ui
                        .add_enabled(valid, Button::new("按编号查询"))
                        .on_disabled_hover_text("填写完整的任务 UUID")
                        .clicked()
                    {
                        self.send(root, "status", json!({"task_id":id}));
                    }
                });
            }
            if !self.damaged.is_empty() {
                ui.colored_label(
                    AMBER,
                    format!(
                        "{} 条记录未列入任务列表，请在终端核查。",
                        self.damaged.len()
                    ),
                )
                .on_hover_text(json!(&self.damaged).to_string());
            }
            if self.tasks.is_empty() && !self.list_limited {
                ui.label(note(if self.online {
                    "还没有后端任务。"
                } else {
                    "连接已配对的后端后，在此发现终端和其他前端提交的任务。"
                }));
                return;
            }
            ScrollArea::vertical()
                .max_height(150.)
                .id_salt("backend:jobs")
                .show(ui, |ui| {
                    let mut pick = None;
                    for task in &self.tasks {
                        let label = format!(
                            "{}  ·  {}  ·  {}  ·  {}",
                            describe(&task["job_id"]),
                            engine_label(task),
                            scheduler_label(task),
                            short(&task["task_id"])
                        );
                        if row(ui, &label, self.selected["task_id"] == task["task_id"])
                            .on_hover_text(describe(&task["task_id"]))
                            .clicked()
                        {
                            pick = Some(task.clone());
                        }
                    }
                    if let Some(task) = pick {
                        self.select(task);
                    }
                });
        });
    }
    fn details(&mut self, ui: &mut Ui, root: &Path) {
        let t = self.selected.clone();
        let done = finished(&t);
        let has_control = t["control"]
            .as_str()
            .is_some_and(|c| !matches!(c, "" | "none"));
        let attached = self.attached.is_some() && self.attached.as_deref() == t["task_id"].as_str();
        let args = json!({"task_id":t["task_id"]});
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(h(format!("作业 {}", describe(&t["job_id"])), 18.));
                ui.colored_label(
                    if attached { OK } else { FADE },
                    if attached { "已接入" } else { "未接入" },
                );
                ui.label(engine_label(&t));
                ui.label(note(format!("修订 {}", describe(&t["revision"]))));
            });
            summary(ui, "任务", &t["task_id"]);
            ui.label(format!(
                "调度 {}  ·  求解退出码 {}  ·  结果 {}",
                scheduler_label(&t),
                describe(&t["solver_exit"]),
                state(&t["integrity"])
            ));
            // A cancel request can race with successful completion. Once
            // terminal, keep it in history without overriding the outcome.
            if has_control && !done {
                ui.colored_label(AMBER, state(&t["control"]));
            }
            if t["evidence"] != "confirmed" {
                ui.colored_label(AMBER, format!("调度核验  ·  {}", describe(&t["evidence"])));
            }
            if t["error"].as_str().is_some_and(|s| !s.is_empty())
                && !(t["slurm"] == "CANCELLED" && t["error"] == "CANCELLED")
            {
                ui.colored_label(BAD, format!("后端诊断  ·  {}", describe(&t["error"])));
            }
            if let (Some(step), Some(total)) = (t["step"].as_u64(), t["total"].as_u64()) {
                ui.add(
                    ProgressBar::new(step as f32 / total.max(1) as f32)
                        .text(format!("{step} / {total} 步")),
                );
            }
            ui.horizontal_wrapped(|ui| {
                if attached {
                    if ui.button("断开任务").clicked() {
                        self.send(root, "detach", args.clone());
                    }
                    if !done {
                        ui.checkbox(&mut self.follow, "自动刷新");
                    }
                } else if ui.add(primary("接入任务")).clicked() {
                    self.send(root, "attach", args.clone());
                }
                if ui.button("查询").clicked() {
                    self.send(root, "status", args.clone());
                }
                if ui
                    .add_enabled(can_fetch(&t), Button::new("收取并查看"))
                    .on_disabled_hover_text(if done {
                        "任务已结束，没有可收取的已核验结果"
                    } else {
                        "等待远端退出并完成核验"
                    })
                    .clicked()
                {
                    self.send(root, "fetch", args.clone());
                }
                let can_clone = self.online && Target::can_clone(&self.caps, &t);
                if ui
                    .add_enabled(can_clone, Button::new("另开任务"))
                    .on_disabled_hover_text("请刷新资源，确认原引擎和精度可用")
                    .clicked()
                {
                    self.confirm = Some((
                        "clone".into(),
                        json!({"request_id":uuid(),"task_id":t["task_id"]}),
                    ));
                }
                if ui
                    .add_enabled(
                        attached && cancel_args(&t).is_ok(),
                        Button::new(RichText::new("取消作业").color(BAD)),
                    )
                    .on_disabled_hover_text(if done {
                        "任务已结束，无需取消"
                    } else if terminal_state(&t) {
                        "等待最终记账，当前无法取消"
                    } else {
                        "需先接入可控制的在途任务"
                    })
                    .clicked()
                {
                    if let Ok(payload) = cancel_args(&t) {
                        self.confirm = Some(("cancel".into(), payload));
                    }
                }
            });
            ui.collapsing("请求、时间与输入摘要", |ui| {
                if has_control {
                    summary(ui, "控制记录", &t["control"]);
                }
                for (label, k) in [
                    ("请求", "request_id"),
                    ("提交", "submit_time"),
                    ("启动", "start_time"),
                    ("输入", "input_sha256"),
                    ("介质", "eps_sha256"),
                ] {
                    summary(ui, label, &t[k]);
                }
            });
            ui.horizontal_wrapped(|ui| {
                for (op, label) in [("events", "读取事件"), ("logs", "查看日志")] {
                    if ui.button(label).clicked() {
                        self.send(root, op, json!({"task_id":t["task_id"],"after":0}));
                    }
                }
                if !self.stream.kind.is_empty() {
                    if ui
                        .button(if self.stream.more {
                            "继续读取"
                        } else {
                            "读取增量"
                        })
                        .clicked()
                    {
                        self.send(
                            root,
                            &self.stream.kind.clone(),
                            json!({"task_id":t["task_id"],"after":self.stream.seq}),
                        );
                    }
                    ui.label(note(format!("已核对至 {}", self.stream.seq)));
                }
            });
            if !self.stream.kind.is_empty() {
                ScrollArea::both()
                    .stick_to_bottom(true)
                    .max_height(160.)
                    .id_salt("backend:logs")
                    .show(ui, |ui| {
                        if self.stream.items.is_empty() {
                            ui.label(note("暂无记录"));
                        }
                        for line in &self.stream.items {
                            ui.monospace(line);
                        }
                    });
            }
        });
    }
    fn modal(&mut self, ctx: &Context, root: &Path) {
        let Some((op, args)) = self.confirm.clone() else {
            return;
        };
        let mut confirmed = false;
        let modal = Modal::new("backend confirmation".into())
            .frame(card())
            .show(ctx, |ui| {
                ui.set_width(470.);
                ui.label(h(why(&op), 20.));
                let i = &self.identity;
                ui.label(format!(
                    "{}@{}  ·  {}",
                    describe(&i["owner"]),
                    describe(&i["host"]),
                    describe(&i["backend_id"])
                ));
                match op.as_str() {
                    "pair" => {
                        ui.label("请与独立可信来源核对指纹及后端实例。");
                        ui.monospace(describe(&i["fingerprint"]));
                    }
                    "forget" => {
                        ui.label("仅移除本机记录。若还要撤销服务端授权，请先选择服务器撤权。");
                    }
                    "revoke" => {
                        ui.label("此客户端将不能再控制任务。SSH 账户和已有作业不受影响。");
                    }
                    "cancel" => {
                        ui.colored_label(
                            BAD,
                            format!(
                                "将向后端请求停止作业 {}，不支持原地恢复。",
                                describe(&args["job_id"])
                            ),
                        );
                        ui.label(format!(
                            "任务 {}  ·  修订 {}",
                            describe(&args["task_id"]),
                            describe(&args["revision"])
                        ));
                        ui.label(format!(
                            "提交 {}  ·  启动 {}",
                            describe(&args["submit_time"]),
                            describe(&args["start_time"])
                        ));
                    }
                    _ => {
                        if self.is_pending(&args) {
                            ui.label("沿用原请求与不可变输入，后端将先检查是否已受理。");
                        } else {
                            ui.label("将使用已授权的后端资源，创建独立的新作业。");
                        }
                        if op == "submit" {
                            ui.colored_label(AMBER, "导入工程将附带原始交换 JSON 和兼容选择，不含 .fsp。请确认已获授权并完成脱敏。");
                            ui.label(engine_label(&args));
                            ui.label(format!("输入 {}", describe(&args["input_sha256"])));
                        } else {
                            ui.label(format!("输入来自任务 {}", describe(&args["task_id"])));
                        }
                        ui.label(format!("请求 {}", describe(&args["request_id"])));
                    }
                }
                ui.horizontal(|ui| {
                    if ui.button("返回").clicked() {
                        self.confirm = None;
                    }
                    if ui
                        .add(primary(format!(
                            "确认{}",
                            why(&op).trim_start_matches("确认")
                        )))
                        .clicked()
                    {
                        confirmed = true;
                    }
                });
            });
        if confirmed {
            self.confirm = None;
            self.send(root, &op, args);
        } else if modal.should_close() {
            self.confirm = None;
        }
    }
}
