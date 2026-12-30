//! Immutable history reader. Only a verified task may hand the UI a v2 manifest.
//! The old branch is opened by the original task port, never reinterpreted as v2.
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, RichText, Stroke, Ui};
use serde_json::{json, Value};
use std::{path::Path, time::SystemTime};

mod files;
mod publish;
#[cfg(test)]
mod tests;

use crate::theme::{BLUE, FADE as MUTED, INK, LINE, PALE};
const AXIS: [&str; 3] = ["X", "Y", "Z"];
const INDEX: [&str; 3] = ["i", "j", "k"];
const PLANES: [&str; 3] = ["YZ", "XZ", "XY"];
const UV: [[usize; 2]; 3] = [[1, 2], [0, 2], [0, 1]];
const COMPONENTS: [&str; 9] = ["Ex", "Ey", "Ez", "Hx", "Hy", "Hz", "Z₀Hx", "Z₀Hy", "Z₀Hz"];
const PROJECTION: [&str; 4] = ["幅值", "实部", "虚部", "相位"];
const RANGE: [&str; 5] = ["全范围", "峰值 10%", "峰值 1%", "峰值 0.1%", "峰值 0.01%"];
const Z0: f64 = 376.730_313_668;

struct Monitor {
    name: String,
    axis: usize,
    start: [usize; 3],
    shape: [usize; 3],
    hz: Vec<f64>,
    flux: Vec<f64>,
    // FCXYZ, interleaved real/imaginary, E and H in SI units.
    field: [Vec<f64>; 2],
}

struct Frame {
    id: String,
    stamp: String,
    engine: String,
    device: String,
    precision: String,
    config: Value,
    input_hash: String,
    legacy_check: Option<bool>,
    n: [usize; 3],
    origin: [f64; 3],
    pitch: [f64; 3],
    steps: usize,
    dt: f64,
    // CXYZ: E, Z0H. Sampling occurs at two different times.
    field: [Vec<f64>; 2],
    monitors: Vec<Monitor>,
}

#[derive(Clone, Copy, PartialEq)]
struct Selection {
    spectral: bool,
    component: usize,
    projection: usize,
    normal: usize,
    layer: usize,
    monitor: usize,
    freq: usize,
    range: usize,
}
impl Default for Selection {
    fn default() -> Self {
        Self {
            spectral: false,
            component: 1,
            projection: 0,
            normal: 2,
            layer: 0,
            monitor: 0,
            freq: 0,
            range: 0,
        }
    }
}
struct Point {
    ijk: [usize; 3],
    xyz: [f64; 3], // nm, global coordinates of the selected staggered sample
    re: f64,
    im: Option<f64>,
    value: Option<f64>,
}
struct Slice {
    size: [usize; 2],
    spacing: [f64; 2],
    normal: usize,
    points: Vec<Point>, // origin lower left
    component: &'static str,
    unit: &'static str,
    display_unit: &'static str,
    limits: [f64; 2],
    saturated: usize,
    time: Option<f64>,
    freq: Option<f64>,
}
fn offset(component: usize, axis: usize, spectral: bool) -> f64 {
    if spectral || (component < 3) == (axis == component % 3) {
        0.5
    } else {
        0.0
    }
}

impl Selection {
    fn slice(self, data: &Frame) -> Slice {
        let mon = &data.monitors[self.monitor];
        let (normal, shape, base, field) = if self.spectral {
            (mon.axis, mon.shape, mon.start, &mon.field)
        } else {
            (self.normal, data.n, [0; 3], &data.field)
        };
        let magnetic = self.component >= 3;
        let [u, v] = UV[normal];
        let size = [shape[u], shape[v]];
        let mut points = Vec::with_capacity(size[0] * size[1]);
        let mut peak = 0.0f64;
        let mut local = [0; 3];
        if !self.spectral {
            local[normal] = self.layer;
        }
        let values = &field[usize::from(magnetic)];
        let a = self.component % 3;
        let c = if self.spectral { self.freq * 3 + a } else { a };
        for y in 0..size[1] {
            local[v] = y;
            for x in 0..size[0] {
                local[u] = x;
                let at = (0..3).fold(c, |n, i| n * shape[i] + local[i]);
                let ijk = std::array::from_fn(|i| local[i] + base[i]);
                let xyz = std::array::from_fn(|i| {
                    data.origin[i]
                        + data.pitch[i] * (ijk[i] as f64 + offset(self.component, i, self.spectral))
                });
                let (re, im, value) = if self.spectral {
                    let (r, j) = (values[at * 2], values[at * 2 + 1]);
                    let value = match self.projection {
                        0 => Some(r.hypot(j)),
                        1 => Some(r),
                        2 => Some(j),
                        _ if r == 0. && j == 0. => None,
                        _ => Some(j.atan2(r)),
                    };
                    (r, Some(j), value)
                } else {
                    let r = if (3..6).contains(&self.component) {
                        values[at] / Z0
                    } else {
                        values[at]
                    };
                    (r, None, Some(r))
                };
                peak = peak.max(value.unwrap_or(0.).abs());
                points.push(Point {
                    ijk,
                    xyz,
                    re,
                    im,
                    value,
                });
            }
        }
        let unit = match (self.spectral, self.component) {
            (true, 0..=2) => "V·s/m",
            (true, _) => "A·s/m",
            (false, 3..=5) => "A/m",
            (false, _) => "V/m",
        };
        let bound = peak * 10f64.powi(-(self.range as i32));
        let limits = match (self.spectral, self.projection) {
            (true, 0) => [0., bound],
            (true, 3) => [-std::f64::consts::PI, std::f64::consts::PI],
            _ => [-bound, bound],
        };
        let saturated = if self.range == 0 {
            0
        } else {
            points
                .iter()
                .filter(|p| p.value.is_some_and(|v| v.abs() > limits[1]))
                .count()
        };
        Slice {
            size,
            spacing: [data.pitch[u], data.pitch[v]],
            normal,
            points,
            component: COMPONENTS[self.component],
            unit,
            display_unit: if self.spectral && self.projection == 3 {
                "rad"
            } else {
                unit
            },
            limits,
            saturated,
            time: (!self.spectral)
                .then_some((data.steps as f64 - if magnetic { 0.5 } else { 0. }) * data.dt),
            freq: self.spectral.then(|| mon.hz[self.freq]),
        }
    }
}

#[derive(Default)]
pub struct Results {
    frame: Option<Frame>,
    view: Selection,
    probe: [usize; 2],
    pinned: bool,
    notice: String,
    cached: Option<(Selection, Slice, egui::TextureHandle)>,
}

impl Results {
    pub fn open(&mut self, manifest: &Path) -> Result<(), String> {
        *self = Self::default();
        let frame = files::load(manifest)?;
        self.show_frame(frame);
        Ok(())
    }
    pub fn open_fetched(&mut self, manifest: &Path, receipt: &Value) -> Result<(), String> {
        *self = Self::default();
        self.show_frame(files::fetched(manifest, receipt)?);
        Ok(())
    }
    fn show_frame(&mut self, frame: Frame) {
        self.view.layer = frame.config["physics"]["source"]["ijk"][2]
            .as_u64()
            .map_or(0, |z| (z as usize).min(frame.n[2] - 1));
        self.frame = Some(frame);
    }
    pub fn can_copy(&self) -> bool {
        self.frame.as_ref().is_some_and(|f| f.config["schema"] != "tube-input/2.0")
    }
    pub fn open_run(&mut self, manifest: &Path, run_id: &str) -> Result<(), String> {
        self.open(manifest)?;
        if self.frame.as_ref().is_none_or(|f| f.id != run_id) {
            *self = Self::default();
            return Err("回读的任务编号与选中任务不符，已停止显示".into());
        }
        Ok(())
    }
    pub fn snapshot(&self) -> Option<Value> {
        self.frame.as_ref().map(|f| f.config.clone())
    }
    pub fn legacy(&self) -> bool {
        self.frame
            .as_ref()
            .is_some_and(|f| f.legacy_check.is_some())
    }
    pub fn export(&self, dir: &Path) -> Result<(), String> {
        let data = self.frame.as_ref().ok_or("请先选择结果")?;
        publish::write(dir, data, self.view, &self.view.slice(data))
    }

    pub fn show(&mut self, ui: &mut Ui) -> Result<(), String> {
        let Some(data) = &self.frame else {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new("请从历史任务中选择一条已核验的结果").color(MUTED))
            });
            return Ok(());
        };
        let (area, _) = ui.allocate_exact_size(ui.available_size(), egui::Sense::hover());
        let compact = area.width() < 840. || area.height() < 465.;
        let gap = if compact { 9. } else { 17. };
        let right_w = (area.width() * 0.255).clamp(188., 266.);
        let split = area.right() - right_w;
        let sidebar = Rect::from_min_max(pos2(split, area.top()), area.max);
        ui.painter().rect_filled(sidebar, 0., Color32::WHITE);
        ui.painter()
            .vline(split, area.y_range(), Stroke::new(1_f32, LINE));
        let mut graph = Rect::from_min_max(area.min, pos2(split, area.bottom())).shrink(gap);
        // Let the short legacy slices breathe without leaving excess space inside the card.
        if !self.view.spectral && !compact {
            let [u, v] = UV[self.view.normal];
            let aspect = data.n[v] as f32 / data.n[u] as f32;
            let h = (315. + aspect * graph.width()).clamp(400., graph.height());
            graph = Rect::from_center_size(graph.center(), vec2(graph.width(), h));
        }
        ui.painter().rect_filled(graph, 9., Color32::WHITE);
        ui.painter().rect_stroke(
            graph,
            9.,
            Stroke::new(1_f32, LINE),
            egui::StrokeKind::Inside,
        );
        let child = |r| {
            egui::UiBuilder::new()
                .max_rect(r)
                .layout(egui::Layout::top_down(egui::Align::Min))
        };
        let mut center = ui.new_child(child(graph.shrink(gap)));
        center.spacing_mut().item_spacing = vec2(6., if compact { 4. } else { 10. });
        if !compact {
            let kind = if self.view.component < 3 {
                "电场"
            } else {
                "磁场"
            };
            let domain = if self.view.spectral {
                "频域"
            } else {
                "时域"
            };
            center.label(
                RichText::new(format!(
                    "{domain}{kind}  {}",
                    COMPONENTS[self.view.component]
                ))
                .size(21.)
                .strong()
                .color(INK),
            );
        }
        let previous = self.view;
        controls(&mut center, data, &mut self.view);
        if previous != self.view {
            self.probe = [0; 2];
            self.pinned = false;
            self.notice.clear();
        }
        // Sampling and texture upload are independent of mouse movement and window size.
        if self
            .cached
            .as_ref()
            .is_none_or(|(view, _, _)| *view != self.view)
        {
            self.cached = None;
            let slice = self.view.slice(data);
            let pixels = slice
                .points
                .chunks_exact(slice.size[0])
                .rev()
                .flatten()
                .map(|sample| color(sample.value, slice.limits))
                .collect();
            let texture = ui.ctx().load_texture(
                "result-slice",
                egui::ColorImage::new(slice.size, pixels),
                egui::TextureOptions::NEAREST,
            );
            self.cached = Some((self.view, slice, texture));
        }
        let (_, slice, texture) = self.cached.as_ref().unwrap();
        let point = &slice.points[0];
        let normal = slice.normal;
        let when = if let Some(t) = slice.time {
            let half = if self.view.component >= 3 {
                " − ½"
            } else {
                ""
            };
            format!("第 {}{half} 步   {:.6} fs", data.steps, t * 1e15)
        } else {
            format!("{:.6} THz", slice.freq.unwrap() * 1e-12)
        };
        center
            .label(
                RichText::new(format!(
                    "{when}    ·    {} = {} nm",
                    AXIS[normal],
                    decimal(point.xyz[normal])
                ))
                .color(MUTED)
                .size(if compact { 13. } else { 15. }),
            )
            .on_hover_text(format!(
                "{} = {}  ·  {}",
                INDEX[normal], point.ijk[normal], slice.display_unit
            ));
        let mut plot = center.available_rect_before_wrap();
        if plot.height() >= 200. {
            plot.max.y -= 25.;
            let help = if self.pinned {
                "已锁定读数   ·   方向键逐格移动，单击解锁"
            } else {
                "悬停读数   ·   单击锁定，方向键逐格移动"
            };
            center.painter().text(
                pos2(plot.left(), plot.bottom() + 14.),
                Align2::LEFT_CENTER,
                help,
                FontId::proportional(13.),
                MUTED,
            );
        }
        paint(
            &mut center,
            plot,
            slice,
            texture.id(),
            &mut self.probe,
            &mut self.pinned,
        );
        let mut side = ui.new_child(child(sidebar.shrink(gap)));
        side.spacing_mut().item_spacing = vec2(6., if compact { 5. } else { 10. });
        let export = egui::ScrollArea::vertical()
            .id_salt(("snapshot", &data.id))
            .auto_shrink([false, false])
            .show(&mut side, |ui| {
                let p = &slice.points[self.probe[1] * slice.size[0] + self.probe[0]];
                let mon = &data.monitors[self.view.monitor];
                let f = self.view.freq;
                ui.label(RichText::new("只读快照").size(18.).strong().color(INK));
                ui.label(
                    RichText::new(if data.legacy_check.is_some() {
                        "旧版真空平面波"
                    } else {
                        "已核验的任务记录"
                    })
                    .color(BLUE)
                    .background_color(PALE),
                );
                if let Some(t) = data.stamp.split('.').next().filter(|s| !s.is_empty()) {
                    ui.label(RichText::new(t.replace('T', " ")).color(MUTED).size(13.));
                }
                ui.label(format!("{}   {}", data.engine, data.precision))
                    .on_hover_text(&data.device);
                if data.legacy_check.is_none() {
                    ui.add(egui::Label::new(RichText::new(&data.device).size(13.).color(MUTED)).wrap())
                    .on_hover_text(&data.device);
                }
                ui.label(format!(
                    "网格    {} × {} × {}",
                    data.n[0], data.n[1], data.n[2]
                ));
                ui.separator();
                ui.strong(if self.pinned {
                    "光标读数 · 已锁定"
                } else {
                    "光标读数"
                });
                let val = p
                    .value
                    .map(|x| format!("{x:.8e} {}", slice.display_unit))
                    .unwrap_or_else(|| "零幅值，相位未定义".to_owned());
                ui.label(RichText::new(val).color(BLUE).strong());
                for i in 0..3 {
                    ui.label(format!("{}    {} nm", AXIS[i], decimal(p.xyz[i])))
                        .on_hover_text(format!(
                            "{} = {}    {:.15e} nm",
                            INDEX[i], p.ijk[i], p.xyz[i]
                        ));
                }
                if let Some(im) = p.im {
                    ui.small(format!(
                        "实部 {:.7e}\n虚部 {:.7e}\n{}",
                        p.re, im, slice.unit
                    ));
                }
                if !self.view.spectral || self.view.projection != 3 {
                    let old = self.view.range;
                    ui.horizontal_wrapped(|ui| {
                        ui.label("色限");
                        egui::ComboBox::from_id_salt("scale")
                            .width(116.)
                            .selected_text(RANGE[self.view.range])
                            .show_ui(ui, |ui| {
                                for (i, option) in RANGE.iter().enumerate() {
                                    ui.selectable_value(&mut self.view.range, i, *option);
                                }
                            })
                            .response
                            .on_hover_text("按本切面绝对峰值设置色标范围，缩小范围可看清弱场。");
                    });
                    if old != self.view.range {
                        self.notice.clear();
                        ui.ctx().request_repaint();
                    }
                    if slice.saturated > 0 {
                        ui.colored_label(
                            crate::theme::AMBER,
                            format!("超出色限 {} 格，光标与 CSV 保留原值。", slice.saturated),
                        );
                    }
                }
                let save = ui
                    .add_sized(
                        [ui.available_width(), 32.],
                        egui::Button::new("导出 CSV 与 PNG"),
                    )
                    .on_hover_text("在所选目录内新建子文件夹，保存整个切面与有符号谱通量")
                    .clicked();
                if !self.notice.is_empty() {
                    ui.colored_label(BLUE, &self.notice);
                }
                if self.view.spectral {
                    ui.separator();
                    ui.strong(format!("+{} 有符号谱通量", AXIS[mon.axis]));
                    ui.label(format!("{:.8e} W·s²", mon.flux[f]));
                    ui.small("整面有限窗积分，无额外归一化。");
                }
                ui.collapsing("任务详情", |ui| {
                    ui.label(format!(
                        "任务  {}\n设备  {}\n时间步  {:.8e} s",
                        data.id, data.device, data.dt
                    ));
                    if let Some(ok) = data.legacy_check {
                        ui.label(if ok {
                            "旧版示例判据通过"
                        } else {
                            "旧版示例判据未通过"
                        });
                        ui.label("四阶 consistent · 周期 · 初值激励");
                    } else {
                        ui.label(format!("输入 SHA-256\n{}", data.input_hash));
                        if let Some(nodes) = data.config["nodes"].as_array() {
                            ui.label(format!("实体及组  {}", nodes.len()));
                        } else {
                            ui.label("只读数值输入，未传输几何工程。");
                        }
                    }
                    ui.label(
                        "时域按 Yee 位置采样，E 在整步，H 在前半步。谱域取格心，按各自时刻积分。",
                    );
                    ui.collapsing("原始配置", |ui| {
                        ui.label(serde_json::to_string_pretty(&data.config).unwrap_or_default())
                    });
                });
                ui.label(
                    RichText::new("场值和谱通量不能直接解释为耦合效率。")
                        .color(MUTED)
                        .size(13.),
                );
                save
            })
            .inner;
        if export {
            if let Some(parent) = rfd::FileDialog::new()
                .set_title("选择导出位置，将创建独立子目录")
                .pick_folder()
            {
                let stamp = SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis();
                let path = parent.join(format!("TubeFDTD_{stamp}"));
                self.export(&path)?;
                self.notice = format!("已保存到 {}", path.display());
            }
        }
        Ok(())
    }
}

fn controls(ui: &mut Ui, d: &Frame, s: &mut Selection) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().combo_width = 76.;
        ui.selectable_value(&mut s.spectral, false, "时域");
        ui.selectable_value(&mut s.spectral, true, "频谱");
        if s.spectral && s.component >= 6 {
            s.component -= 3;
        }
        egui::ComboBox::from_id_salt("field")
            .width(74.)
            .selected_text(COMPONENTS[s.component])
            .show_ui(ui, |ui| {
                for (i, name) in COMPONENTS
                    .iter()
                    .enumerate()
                    .take(if s.spectral { 6 } else { 9 })
                {
                    ui.selectable_value(&mut s.component, i, *name);
                }
            });
        if !s.spectral {
            egui::ComboBox::from_id_salt("plane")
                .width(60.)
                .selected_text(PLANES[s.normal])
                .show_ui(ui, |ui| {
                    for (i, name) in PLANES.iter().enumerate() {
                        ui.selectable_value(&mut s.normal, i, *name);
                    }
                });
            s.layer = s.layer.min(d.n[s.normal] - 1);
            ui.add(
                egui::DragValue::new(&mut s.layer)
                    .prefix(format!("{} = ", INDEX[s.normal]))
                    .range(0..=d.n[s.normal] - 1),
            )
            .on_hover_text("拖动或单击输入切面序号，从 0 开始");
        } else {
            egui::ComboBox::from_id_salt("projection")
                .width(68.)
                .selected_text(PROJECTION[s.projection])
                .show_ui(ui, |ui| {
                    for (i, name) in PROJECTION.iter().enumerate() {
                        ui.selectable_value(&mut s.projection, i, *name);
                    }
                });
            egui::ComboBox::from_id_salt("monitor")
                .width(95.)
                .truncate()
                .selected_text(format!(
                    "{} · {}",
                    PLANES[d.monitors[s.monitor].axis], d.monitors[s.monitor].name
                ))
                .show_ui(ui, |ui| {
                    for (i, m) in d.monitors.iter().enumerate() {
                        if ui.selectable_value(&mut s.monitor, i, &m.name).changed() {
                            s.freq = 0;
                        }
                    }
                });
            let count = d.monitors[s.monitor].hz.len();
            if count > 1 {
                ui.add(
                    egui::DragValue::new(&mut s.freq)
                        .prefix("频点 ")
                        .range(0..=count - 1),
                );
            }
        }
    });
}

fn decimal(v: f64) -> String {
    if v.abs() >= 1e6 || v != 0. && v.abs() < 0.001 {
        format!("{v:.3e}")
    } else {
        format!("{v:.4}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    }
}

fn color(value: Option<f64>, limits: [f64; 2]) -> Color32 {
    let Some(value) = value else {
        return Color32::from_rgb(147, 155, 166);
    };
    let t = if limits[1] > 0. {
        (value / limits[1]).clamp(-1., 1.)
    } else {
        0.
    };
    let white = [247., 249., 251.];
    let (soft, strong) = if t < 0. {
        ([121., 184., 242.], [36., 74., 154.])
    } else {
        ([255., 173., 121.], [191., 49., 37.])
    };
    let (a, b, x) = if t.abs() < 0.5 {
        (white, soft, t.abs() * 2.)
    } else {
        (soft, strong, t.abs() * 2. - 1.)
    };
    let channel = |i: usize| ((1. - x) * a[i] + x * b[i]).round() as u8;
    Color32::from_rgb(channel(0), channel(1), channel(2))
}

fn paint(
    ui: &mut Ui,
    area: Rect,
    s: &Slice,
    texture: egui::TextureId,
    probe: &mut [usize; 2],
    pinned: &mut bool,
) {
    if area.height() < 105. || area.width() < 180. {
        ui.label("请放大窗口查看全图");
        return;
    }
    let p = ui.painter_at(area);
    let [w, h] = s.size;
    let [du, dv] = s.spacing;
    let [u, v] = UV[s.normal];
    let span = vec2((du * w as f64) as f32, (dv * h as f64) as f32);
    let plot = Rect::from_min_max(area.min + vec2(71., 19.), area.max - vec2(32., 57.));
    let scale = (plot.width() / span.x).min(plot.height() / span.y);
    let field = Rect::from_center_size(plot.center(), span * scale);
    let step = field.size() / vec2(w as f32, h as f32);
    let cell = |x: usize, y: usize| {
        Rect::from_min_size(
            field.left_bottom() + step * vec2(x as f32, -((y + 1) as f32)),
            step,
        )
    };
    let r = ui
        .interact(field, ui.id().with("inspect"), egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::Crosshair);
    if r.hovered() && (!*pinned || r.clicked()) {
        if let Some(pos) = r.hover_pos() {
            let d = (pos - field.left_bottom()) / step;
            *probe = [(d.x as usize).min(w - 1), ((-d.y) as usize).min(h - 1)];
        }
    }
    if r.clicked() {
        *pinned = !*pinned;
    }
    if !ui.ctx().wants_keyboard_input() {
        for (key, axis, direction) in [
            (egui::Key::ArrowLeft, 0, -1),
            (egui::Key::ArrowRight, 0, 1),
            (egui::Key::ArrowDown, 1, -1),
            (egui::Key::ArrowUp, 1, 1),
        ] {
            if ui.input(|i| i.key_pressed(key)) {
                *pinned = true;
                probe[axis] = probe[axis]
                    .saturating_add_signed(direction)
                    .min(s.size[axis] - 1);
            }
        }
    }
    p.image(
        texture,
        field,
        Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
        Color32::WHITE,
    );
    if step.min_elem() > 10. {
        let stroke = Stroke::new(0.7_f32, Color32::from_white_alpha(115));
        for i in 1..w {
            p.vline(cell(i, 0).left(), field.y_range(), stroke);
        }
        for j in 1..h {
            p.hline(field.x_range(), cell(0, j).bottom(), stroke);
        }
    }
    let rc = cell(probe[0], probe[1]);
    p.rect_stroke(
        rc.expand(1.),
        0.,
        Stroke::new(1_f32, Color32::WHITE),
        egui::StrokeKind::Outside,
    );
    p.rect_stroke(rc, 0., Stroke::new(2_f32, INK), egui::StrokeKind::Middle);
    let label = |pos, anchor, text: String| {
        p.text(pos, anchor, text, FontId::proportional(13.), MUTED);
    };
    let ticks = |count: usize, spacing: f32, gap: f32| {
        let stride=(gap/spacing).ceil().max(1.) as usize;
        let n = ((count-1)/stride).min(10);
        (0..=n).map(move |i| i * (count - 1) / n.max(1))
    };
    for i in ticks(w, step.x, 72.) {
        label(
            pos2(cell(i, 0).center().x, field.bottom() + 4.),
            Align2::CENTER_TOP,
            decimal(s.points[i].xyz[u]),
        );
    }
    for j in ticks(h, step.y, 19.) {
        label(
            pos2(field.left() - 6., cell(0, j).center().y),
            Align2::RIGHT_CENTER,
            decimal(s.points[j * w].xyz[v]),
        );
    }
    label(
        pos2(field.left() - 7., field.top() - 3.),
        Align2::RIGHT_BOTTOM,
        format!("{} / nm", AXIS[v]),
    );
    label(
        pos2(field.center().x, field.bottom() + 20.),
        Align2::CENTER_TOP,
        format!("{} / nm", AXIS[u]),
    );
    let legend = Rect::from_center_size(
        pos2(area.center().x, area.bottom() - 10.),
        vec2((area.width() - 236.).max(40.), 10.),
    );
    let [lo, hi] = s.limits;
    for i in 0..160 {
        let t = i as f64 / 159.;
        let a = legend.left() + legend.width() * (i as f32 / 160.);
        p.rect_filled(
            Rect::from_min_size(
                pos2(a, legend.top()),
                vec2(legend.width() / 160. + 0.4, legend.height()),
            ),
            0.,
            color(Some(lo * (1. - t) + hi * t), s.limits),
        );
    }
    let limit = |v: f64| {
        if v == 0. || (1e-3..1000.).contains(&v.abs()) {
            format!("{v:.4}")
        } else {
            format!("{v:.3e}")
        }
    };
    label(
        legend.left_center() - vec2(7., 0.),
        Align2::RIGHT_CENTER,
        limit(lo),
    );
    label(
        legend.right_center() + vec2(7., 0.),
        Align2::LEFT_CENTER,
        format!("{} {}", limit(hi), s.display_unit),
    );
}
