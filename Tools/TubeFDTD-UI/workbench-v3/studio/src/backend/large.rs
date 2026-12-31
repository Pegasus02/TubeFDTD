//! Fixed four-GPU preset. Each process owns one CLI request only.
//! No disconnect or window-close path issues a control command.
use super::*;
mod client;
use client::{call, Action, Reply};

const PRESET: &str =
    "短轴整圆  ·  外径 200 μm  ·  轴向窗口 8 μm  ·  总线宽 1 μm  ·  6 ps  ·  5 个频点";

struct Request {
    action: Action,
    rx: Receiver<Result<Reply>>,
}

#[derive(Default)]
pub(super) struct Panel {
    pub(super) selected: bool,
    flight: Option<Request>,
    confirm: Option<(Action, Instant)>,
    last: Option<Action>,
    reply: Reply,
    error: String,
    updated: Option<Instant>,
}

impl Panel {
    pub(super) fn confirming(&self) -> bool {
        self.confirm.is_some()
    }

    fn start(&mut self, action: Action) {
        if self.flight.is_some() || self.confirming() {
            return;
        }
        if action == Action::Submit && !self.can_submit() {
            self.error = "提交核验已过期，请重新刷新状态。".into();
            return;
        }
        self.error.clear();
        let (tx, rx) = mpsc::channel();
        let request = action.clone();
        let target = self.reply.target.clone();
        match std::thread::Builder::new()
            .name(format!("large-{}", action.op()))
            .spawn(move || {
                let _ = tx.send(call(&request, &target));
            }) {
            Ok(_) => self.flight = Some(Request { action, rx }),
            Err(e) => self.error = io(e),
        }
    }

    fn can_submit(&self) -> bool {
        self.selected
            && self.last == Some(Action::Status)
            && self.reply.ready()
            && self
                .updated
                .is_some_and(|t| t.elapsed() <= Duration::from_secs(60))
    }

    pub(super) fn poll(&mut self, visible: bool) {
        if !visible || !self.selected {
            self.confirm = None;
            if let Some(request) = &mut self.flight {
                // A status reply can still be displayed, never reopen a stale confirmation.
                if matches!(request.action, Action::CheckCancel(_)) {
                    request.action = Action::Status;
                }
            }
        }
        let Some(request) = &self.flight else { return };
        let reply = match request.rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("请求中断，请重连核实远端状态。".to_owned()),
            Ok(r) => r,
        };
        let request = self.flight.take().unwrap();
        self.receive(request.action, reply);
    }

    fn receive(&mut self, action: Action, result: Result<Reply>) {
        self.confirm = None;
        self.error.clear();
        match result {
            Err(e) => {
                self.error = e;
                self.reply = Reply::default();
                self.updated = None;
            }
            Ok(reply) => {
                self.updated = Some(Instant::now());
                if let Action::CheckCancel(expected) = &action {
                    if reply.active()
                        && reply.id() == expected
                        && self.selected
                        && reply.target == self.reply.target
                    {
                        self.confirm = Some((Action::Cancel(expected.clone()), Instant::now()));
                    } else {
                        self.error =
                            "站点、作业或状态已变化，或已离开本面板。未发送取消请求。".into();
                    }
                }
                self.reply = reply;
            }
        }
        self.last = Some(action);
    }

    pub(super) fn show(&mut self, ui: &mut Ui) {
        ScrollArea::vertical()
            .id_salt("large:body")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                centered(ui, 1190., |ui| {
                    ui.add_space(8.);
                    ui.label(h("大规模求解", 23.));
                    ui.label(note(
                        "独立队列  ·  单节点四张 GPU，裸线和有管各两张。关闭工作台后作业继续运行。",
                    ));
                    ui.add_space(10.);
                    card().show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(h(PRESET, 18.));
                        ui.label(note(
                            "仅运行站点预装的整圆预设，当前草稿不会上传。摘要 ZIP 可能截尾或缺项，完整场数据保留在计算端。",
                        ));
                        if !self.reply.target.profile.is_empty() {
                            ui.label(format!("站点  ·  {}", self.reply.target.profile));
                        }
                        if !self.reply.target.preset_sha256.is_empty() {
                            ui.label(note(format!("预设 SHA-256  ·  {}", self.reply.target.preset_sha256)));
                        }
                        ui.add_space(8.);
                        let busy = self.flight.is_some();
                        let active = self.reply.active();
                        ui.add_enabled_ui(!busy && !self.confirming(), |ui| {
                            ui.horizontal_wrapped(|ui| {
                                if ui.add(primary("重连 / 刷新状态")).clicked() {
                                    self.start(Action::Status);
                                }
                                if ui.button("查看日志").clicked() {
                                    self.start(Action::Logs);
                                }
                                if ui.button("拉取摘要").clicked() {
                                    self.start(Action::Fetch);
                                }
                                ui.separator();
                                if ui
                                    .add_enabled(self.can_submit(), Button::new("提交短轴整圆"))
                                    .on_disabled_hover_text("先刷新状态。仅支持已核实空闲且资源充足的兼容预设。")
                                    .clicked()
                                {
                                    self.confirm = Some((Action::Submit, Instant::now()));
                                }
                                if ui
                                    .add_enabled(
                                        active,
                                        Button::new(RichText::new("取消作业").color(BAD)),
                                    )
                                    .on_disabled_hover_text("刷新并核对排队中或运行中的作业后可用")
                                    .clicked()
                                {
                                    self.start(Action::CheckCancel(self.reply.id().to_owned()));
                                }
                            });
                        });
                        ui.add_space(8.);
                        ui.horizontal_wrapped(|ui| {
                            if let Some(f) = &self.flight {
                                ui.spinner();
                                ui.label(note(format!("正在请求{}", f.action.label())));
                            } else if let Some(time) = self.updated {
                                if !self.reply.id().is_empty() {
                                    ui.label(format!("作业 {}", self.reply.id()));
                                }
                                if !self.reply.state().is_empty() {
                                    let color = match self.reply.state() {
                                        "COMPLETED" | "RUNNING" => OK,
                                        "FAILED" | "TIMEOUT" | "OUT_OF_MEMORY" => BAD,
                                        _ => AMBER,
                                    };
                                    ui.colored_label(
                                        color,
                                        super::state(&json!(self.reply.state())),
                                    );
                                }
                                ui.label(note(format!("{} 秒前更新", time.elapsed().as_secs())));
                            } else if self.last.is_none() {
                                ui.label(note("点击“重连 / 刷新状态”查看已提交的任务。"));
                            }
                        });
                        if !self.error.is_empty() {
                            ui.colored_label(BAD, &self.error);
                        }
                    });
                    if !self.reply.text.is_empty() {
                        ui.add_space(10.);
                        card().show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                let heading = self.last.as_ref().map_or("回执", Action::label);
                                ui.label(h(heading, 18.));
                                if ui.small_button("复制文本").clicked() {
                                    ui.ctx().copy_text(self.reply.text.clone());
                                }
                            });
                            ui.add_space(6.);
                            ui.add(Label::new(&self.reply.text).wrap().selectable(true));
                        });
                    }
                });
            });
        self.modal(ui.ctx());
    }

    fn modal(&mut self, ctx: &Context) {
        let Some((action, at)) = self.confirm.clone() else {
            return;
        };
        let mut accepted = false;
        let modal = Modal::new("large:confirmation".into())
            .frame(card())
            .show(ctx, |ui| {
                ui.set_width(450.);
                let label = match &action {
                    Action::Cancel(id) => {
                        ui.label(h(format!("取消预设作业 {id}？"), 20.));
                        ui.colored_label(BAD, "将停止本次作业，无法原地恢复。");
                        "确认取消作业"
                    }
                    Action::Submit => {
                        ui.label(h("提交到单节点四卡队列？", 20.));
                        ui.label("本次将申请四张 GPU。已受理的同版任务不会重复提交。");
                        "确认提交"
                    }
                    _ => return,
                };
                ui.label(note(PRESET));
                ui.label(format!("站点  ·  {}", self.reply.target.profile));
                if !self.reply.target.approved_account.is_empty() {
                    ui.label(format!(
                        "核准账户  ·  {}",
                        self.reply.target.approved_account
                    ));
                }
                if !self.reply.target.run_label.is_empty() {
                    ui.label(note(format!("任务  ·  {}", self.reply.target.run_label)));
                }
                ui.add_space(10.);
                ui.horizontal(|ui| {
                    if ui.button("返回").clicked() {
                        self.confirm = None;
                    }
                    accepted = ui.add(primary(label)).clicked();
                });
            });
        if accepted {
            self.confirm = None;
            if let Action::Cancel(id) = &action {
                if !self.reply.active()
                    || self.reply.id() != id
                    || at.elapsed() > Duration::from_secs(60)
                {
                    self.error = "取消确认已过期，请重新核对作业。".into();
                    return;
                }
            }
            self.start(action);
        } else if modal.should_close() {
            self.confirm = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: &str, state: &str) -> Reply {
        Reply {
            ok: true,
            text: "任务进度\n已完成 100 步".to_string(),
            id: Some(id.to_owned()),
            state: Some(state.to_owned()),
            can_cancel: true,
            target: client::Target {
                profile: "demo".into(),
                target_sha256: "b".repeat(64),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn fresh_matching_active_job_required_for_confirmation() {
        let mut panel = Panel {
            selected: true,
            ..Default::default()
        };
        for (id, state) in [("11", "RUNNING"), ("10", "COMPLETED"), ("10", "UNKNOWN")] {
            panel.receive(Action::CheckCancel("10".into()), Ok(sample(id, state)));
            assert!(!panel.confirming());
            assert!(panel.flight.is_none());
        }
        panel.receive(
            Action::CheckCancel("10".into()),
            Ok(sample("10", "PENDING")),
        );
        assert!(matches!(&panel.confirm, Some((Action::Cancel(id), _)) if id == "10"));
        assert!(panel.flight.is_none());
        panel.receive(Action::Status, Err("连接失败".into()));
        assert!(!panel.confirming());
        assert!(!panel.reply.active());
        assert!(!sample("--help", "RUNNING").active());
    }

    #[test]
    fn same_number_on_a_different_site_or_attempt_never_confirms() {
        let mut panel = Panel {
            selected: true,
            ..Default::default()
        };
        panel.receive(Action::Status, Ok(sample("42", "PENDING")));
        let mut changed = sample("42", "RUNNING");
        changed.target.target_sha256 = "c".repeat(64);
        panel.receive(Action::CheckCancel("42".into()), Ok(changed));
        assert!(!panel.confirming());
        panel.receive(Action::Status, Ok(sample("42", "PENDING")));
        let mut changed = sample("42", "RUNNING");
        changed.target.run_label = "ring_0000000000000042".into();
        panel.receive(Action::CheckCancel("42".into()), Ok(changed));
        assert!(!panel.confirming());
        assert!(panel.flight.is_none());
    }

    #[test]
    fn only_fresh_verified_idle_status_can_offer_submission() {
        let mut panel = Panel {
            selected: true,
            ..Default::default()
        };
        assert!(!panel.can_submit());
        for state in [
            "IDLE",
            "UNKNOWN",
            "SUBMITTING",
            "SUBMITTED",
            "CANCEL_REQUESTED",
            "CANCELLED",
            "COMPLETED",
            "FAILED",
            "PENDING",
            "RUNNING",
        ] {
            panel.receive(Action::Status, Ok(sample("", state)));
            assert!(!panel.can_submit());
            panel.reply.can_submit = true;
            panel.reply.target.preset_sha256 = "a".repeat(64);
            assert!(!panel.can_submit());
            panel.reply.target.approved_account = "approved".into();
            assert_eq!(panel.can_submit(), state == "IDLE");
            panel.updated = Some(Instant::now() - Duration::from_secs(61));
            assert!(!panel.can_submit());
        }
        panel.receive(Action::Status, Err("timeout".into()));
        assert!(!panel.can_submit());
        assert!(!sample("0", "RUNNING").active());
    }

    #[test]
    fn leaving_panel_during_check_never_opens_a_cancel_dialog() {
        let (tx, rx) = mpsc::channel();
        let mut panel = Panel {
            selected: true,
            flight: Some(Request {
                action: Action::CheckCancel("42".into()),
                rx,
            }),
            ..Default::default()
        };
        panel.poll(false);
        tx.send(Ok(sample("42", "RUNNING"))).unwrap();
        panel.poll(true);
        assert!(!panel.confirming());
        assert!(panel.flight.is_none());
        assert_eq!(panel.last, Some(Action::Status));
        panel.start(Action::Submit);
        assert!(panel.flight.is_none());
    }

    #[test]
    fn panel_renders_without_starting_a_request() {
        let ctx = Context::default();
        let mut panel = Panel {
            selected: true,
            ..Default::default()
        };
        panel.receive(Action::Status, Ok(sample("42", "RUNNING")));
        crate::theme::init(&ctx);
        let output = ctx.run(RawInput::default(), |ctx| {
            CentralPanel::default().show(ctx, |ui| panel.show(ui));
        });
        assert!(!output.shapes.is_empty());
        assert!(!panel.confirming());
        assert!(panel.flight.is_none());
    }
}
