//! Native scene viewport. It never synthesizes a material map: the four map
//! choices only appear with a checked worker preview for the current draft.
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Ui, Vec2,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    path::PathBuf,
};

mod geometry;
mod overlays;
mod raster;
#[cfg(test)]
mod tests;
use geometry::*;
use overlays::*;
use raster::*;

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}
const BLUE: Color32 = rgb(24, 83, 200);
const INK: Color32 = rgb(19, 42, 74);
const MUTED: Color32 = rgb(80, 103, 139);
const PALE: Color32 = rgb(229, 239, 255);
const AXES: [&str; 3] = ["X", "Y", "Z"];
const NAMES: [&str; 4] = ["三维", "XY", "XZ", "YZ"];
const SAMPLES: [&str; 5] = ["几何", "格心", "Ex", "Ey", "Ez"];
const OFFSETS: [V; 4] = [
    V([0.5; 3]),
    V([0.5, 0., 0.]),
    V([0., 0.5, 0.]),
    V([0., 0., 0.5]),
];
const DEFAULT_ORBIT: [f64; 2] = [0.43, 0.31];
const UV: Rect = Rect {
    min: Pos2::ZERO,
    max: Pos2 { x: 1., y: 1. },
};

#[derive(Debug, PartialEq)]
pub enum Action {
    Select(String),
    Place([usize; 3]),
}

#[derive(Clone, Debug)]
pub struct Grid {
    pub shape: [usize; 3],
    pub materials: Vec<String>,
    /// Little-endian worker arrays, decoded to C-order XYZ, Z fastest.
    pub data: [Vec<u32>; 4],
}

#[derive(Clone, Copy)]
struct Domain {
    origin: V,
    pitch: V,
    n: [usize; 3],
}
impl Domain {
    fn new(s: &Value) -> Self {
        let g = &s["physics"]["grid"];
        let n = std::array::from_fn(|i| {
            g["shape"][i].as_u64().unwrap_or(1).clamp(1, 1_000_000_000) as usize
        });
        let mut pitch = V::from_json(&g["pitch_nm"], 1.);
        for v in &mut pitch.0 {
            if *v <= 0. || !v.is_finite() {
                *v = 1.;
            }
        }
        Self {
            origin: V::from_json(&g["origin_nm"], 0.),
            pitch,
            n,
        }
    }
    fn bounds(&self) -> Bounds {
        Bounds {
            lo: self.origin,
            hi: self.at(self.n, V::default()),
        }
    }
    fn at(&self, c: [usize; 3], offset: V) -> V {
        V(std::array::from_fn(|i| {
            self.origin[i] + self.pitch[i] * (c[i] as f64 + offset[i])
        }))
    }
    fn index(&self, p: V) -> Option<[usize; 3]> {
        let q = [0, 1, 2].map(|i| ((p[i] - self.origin[i]) / self.pitch[i]).floor());
        if q.iter()
            .enumerate()
            .any(|(i, &v)| !v.is_finite() || v < 0. || v >= self.n[i] as f64)
        {
            return None;
        }
        Some(q.map(|v| v as usize))
    }
}

fn hash(v: impl Hash) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}
fn model_key(scene: &Value, meshes: &HashMap<String, PathBuf>) -> u64 {
    let mut files = meshes.iter().collect::<Vec<_>>();
    files.sort_by_key(|(k, _)| *k);
    hash((scene["nodes"].to_string(), files))
}
fn plane(index: usize) -> Option<[usize; 3]> {
    match index {
        1 => Some([0, 1, 2]),
        2 => Some([0, 2, 1]),
        3 => Some([1, 2, 0]),
        _ => None,
    }
}

/// The same orthographic geometry and light as the editor. The caller supplies
/// the card background, text and interaction. The image is cached per size.
pub fn hero(ui: &mut Ui, scene: &Value) {
    preview(ui, scene, &HashMap::new());
}

pub fn preview(ui: &mut Ui, scene: &Value, meshes: &HashMap<String, PathBuf>) {
    let (id, r) = ui.allocate_space(ui.available_size());
    if r.width() < 2. || r.height() < 2. {
        return;
    }
    let scale = ui.ctx().pixels_per_point().clamp(1., 2.5);
    let key = hash((
        model_key(scene, meshes),
        r.width().to_bits(),
        r.height().to_bits(),
        scale.to_bits(),
    ));
    let cache = ui.data(|d| d.get_temp::<(u64, egui::TextureHandle, Bounds, Option<String>)>(id));
    let prepare = |b| {
        Camera::new(
            r.shrink2(r.size() * 0.035),
            b,
            DEFAULT_ORBIT,
            None,
            Vec2::ZERO,
            1.,
        )
    };
    let (_, tex, b, issue) = cache.filter(|v| v.0 == key).unwrap_or_else(|| {
        let model = Model::new(scene, meshes);
        let out = Raster::new(&model, prepare(model.bounds), r, (scale * 1.6).min(3.), "");
        let tex = Rendered::new(ui.ctx(), key, out).texture;
        let data = (key, tex, model.bounds, model.issues.into_iter().next());
        ui.data_mut(|d| d.insert_temp(id, data.clone()));
        data
    });
    let p = ui.painter_at(r);
    floor(&p, b, prepare(b));
    p.image(tex.id(), r, UV, Color32::WHITE);
    if let Some(msg) = issue {
        text(
            &p,
            r.left_bottom(),
            Align2::LEFT_BOTTOM,
            msg,
            13.,
            rgb(168, 65, 22),
        );
    }
}

pub struct View {
    mode: usize,
    orbit: [f64; 2],
    zoom: f32,
    pan: Vec2,
    cursor: Option<[usize; 3]>,
    linked: bool,
    lines: bool,
    sample: usize,
    model: Option<(u64, Model)>,
    render: Option<Rendered>,
    map: Option<(u64, egui::TextureHandle)>,
    showing_grid: bool,
}
impl Default for View {
    fn default() -> Self {
        Self {
            mode: 0,
            orbit: DEFAULT_ORBIT,
            zoom: 1.,
            pan: Vec2::ZERO,
            cursor: None,
            linked: false,
            lines: true,
            sample: 0,
            model: None,
            render: None,
            map: None,
            showing_grid: false,
        }
    }
}
impl View {
    pub(crate) fn section_trace(&self) -> Value {
        serde_json::json!({
            "plane": NAMES[self.mode],
            "sample": SAMPLES[self.sample],
            "indices": self.cursor
        })
    }

    pub fn section(&mut self, plane: &str) {
        self.mode = NAMES.iter().position(|v| *v == plane).unwrap_or(0);
        self.fit();
    }
    pub fn fit(&mut self) {
        self.zoom = 1.;
        self.pan = Vec2::ZERO;
    }
    pub fn reset(&mut self) {
        self.fit();
        self.mode = 0;
        self.orbit = DEFAULT_ORBIT;
    }
    fn controls(
        &mut self,
        ui: &mut Ui,
        d: Domain,
        cursor: &mut [usize; 3],
        ready: bool,
        selected: &str,
    ) {
        let width = ui.available_width();
        ui.horizontal(|ui| {
            ui.spacing_mut().button_padding = vec2(7., 4.);
            ui.spacing_mut().item_spacing.x = 3.;
            for (i, name) in NAMES.iter().enumerate() {
                let active = self.mode == i;
                let b = egui::Button::new(RichText::new(*name).size(14.).color(if active {
                    BLUE
                } else {
                    INK
                }))
                .fill(if active { PALE } else { Color32::WHITE })
                .stroke(egui::Stroke::new(
                    1_f32,
                    if active {
                        rgb(153, 188, 247)
                    } else {
                        rgb(206, 220, 241)
                    },
                ));
                if ui.add(b).clicked() {
                    self.section(name);
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button("复位")
                    .on_hover_text("恢复三维视角和缩放")
                    .clicked()
                {
                    self.reset();
                }
                if width > 345. && ui.button("＋").on_hover_text("放大").clicked() {
                    self.zoom *= 1.25;
                    self.pan *= 1.25;
                }
                if ui
                    .button("适配")
                    .on_hover_text("适配全图，保留朝向")
                    .clicked()
                {
                    self.fit();
                }
                if width > 345. && ui.button("−").on_hover_text("缩小").clicked() {
                    self.zoom /= 1.25;
                    self.pan /= 1.25;
                }
            });
        });
        let tiny = width < 475.;
        if let Some([_, _, k]) = plane(self.mode) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.;
                ui.spacing_mut().button_padding = vec2(6., 3.);
                ui.label(RichText::new(AXES[k]).color(MUTED).size(13.));
                let slide = egui::DragValue::new(&mut cursor[k])
                    .range(0..=d.n[k] - 1)
                    .speed(0.25);
                ui.add(slide)
                    .on_hover_text("剖面索引从 0 起，拖动或单击输入");
                let off = if self.sample == 0 {
                    V::default()
                } else {
                    OFFSETS[self.sample - 1]
                };
                let coord = d.at(*cursor, off)[k];
                if width > 350. {
                    ui.label(
                        RichText::new(format!("{coord:.2} nm"))
                            .size(13.)
                            .color(MUTED),
                    );
                }
                ui.checkbox(&mut self.lines, "网格")
                    .on_hover_text("显示域的网格线，求解材料需先生成网格");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    egui::ComboBox::from_id_salt("material-map")
                        .width(if tiny { 75. } else { 114. })
                        .selected_text(if self.sample == 0 {
                            "几何".into()
                        } else {
                            format!("{} 材料", SAMPLES[self.sample])
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.sample, 0, SAMPLES[0]);
                            ui.add_enabled_ui(ready, |ui| {
                                for (a, s) in SAMPLES.iter().enumerate().skip(1) {
                                    ui.selectable_value(&mut self.sample, a, format!("{s} 材料"));
                                }
                            });
                            if !ready {
                                ui.label(RichText::new("请先生成求解网格").size(13.).color(MUTED));
                            }
                        });
                });
            });
        } else if ui.available_height() > 280. {
            let hint = if placement(selected) {
                "切到 XY、XZ 或 YZ 后点选格点放置"
            } else if tiny {
                "拖动旋转 · 滚轮缩放 · 右拖平移"
            } else {
                "拖动旋转  ·  滚轮缩放  ·  Shift 拖动或右拖平移"
            };
            ui.label(RichText::new(hint).size(13.).color(MUTED));
        }
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        scene: &Value,
        selected: &str,
        meshes: &HashMap<String, PathBuf>,
        grid: Option<&Grid>,
    ) -> Option<Action> {
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(12, 10))
            .show(ui, |ui| {
                self.show_content(ui, scene, selected, meshes, grid)
            })
            .inner
    }

    fn show_content(
        &mut self,
        ui: &mut Ui,
        scene: &Value,
        selected: &str,
        meshes: &HashMap<String, PathBuf>,
        grid: Option<&Grid>,
    ) -> Option<Action> {
        let d = Domain::new(scene);
        let mut cursor = self.cursor.unwrap_or_else(|| d.n.map(|n| n / 2));
        for (i, v) in cursor.iter_mut().enumerate() {
            *v = (*v).min(d.n[i] - 1);
        }
        let grid = grid.filter(|g| g.shape == d.n);
        if grid.is_none() {
            self.sample = 0;
            self.map = None;
        }
        if grid.is_some() && !self.showing_grid {
            self.sample = 1;
            if self.mode == 0 {
                self.section("XZ");
            }
        }
        self.showing_grid = grid.is_some();
        self.controls(ui, d, &mut cursor, grid.is_some(), selected);
        let axes = plane(self.mode);
        let size = ui.available_size();
        if size.x < 32. || size.y < 32. {
            return None;
        }
        let (all, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
        let pad = if all.height() > 190. { 26. } else { 0. };
        let r = Rect::from_min_max(all.min, all.max - vec2(0., pad));
        let p = ui.painter_at(r);
        let ptr = response.hover_pos().filter(|q| r.contains(*q));
        let shift = ui.input(|i| i.modifiers.shift);
        let drag = response.drag_delta();
        if response.dragged() {
            if axes.is_some()
                || shift
                || response.dragged_by(egui::PointerButton::Secondary)
                || response.dragged_by(egui::PointerButton::Middle)
            {
                self.pan += drag;
            } else {
                self.orbit[0] += drag.x as f64 * 0.007;
                self.orbit[1] = (self.orbit[1] + drag.y as f64 * 0.007).clamp(-1.565, 1.565);
            }
        }
        if let Some(mouse) = ptr {
            let wheel = ui.input(|i| i.smooth_scroll_delta.y);
            if wheel.abs() > 0. {
                let old = self.zoom;
                self.zoom = (self.zoom * (wheel * 0.0045).exp()).clamp(0.08, 32.);
                let delta = mouse - r.center();
                self.pan = delta - (delta - self.pan) * (self.zoom / old);
            }
        }
        self.zoom = self.zoom.clamp(0.08, 32.);
        if response.double_clicked() {
            self.fit();
        }
        self.cursor = Some(cursor);
        let key = model_key(scene, meshes);
        if self.model.as_ref().is_none_or(|(k, _)| *k != key) {
            self.model = Some((key, Model::new(scene, meshes)));
            self.render = None;
        }
        let model = &self.model.as_ref()?.1;
        let physics_on = selected == "@grid" || selected == "@boundary" || placement(selected);
        let mut b = model.bounds;
        if axes.is_some() || physics_on {
            b = d.bounds();
            if axes.is_none() {
                for i in 0..3 {
                    b.lo.0[i] = b.lo[i].min(model.bounds.lo[i]);
                    b.hi.0[i] = b.hi[i].max(model.bounds.hi[i]);
                }
            }
        }
        let margin = if axes.is_some() {
            vec2(20., 21.)
        } else {
            r.size() * 0.047
        };
        let fit = r.shrink2(margin.min(r.size() * 0.16));
        let mut cam = Camera::new(fit, b, self.orbit, axes, self.pan, self.zoom);
        if let Some([_, _, k]) = axes {
            cam.center.0[k] = d.at(cursor, V::default())[k];
            p.rect_filled(section_box(d, cam), 0, Color32::WHITE);
        } else {
            floor(&p, b, cam);
        }
        let mut action = None;
        let mut hint = String::new();
        let mut issue = model.issues.first().cloned();
        if let (Some(g), Some(ax), Some(m)) = (grid, axes, self.sample.checked_sub(1)) {
            let map_key = hash((ax, cursor[ax[2]], m, g.shape, &g.materials, &g.data[m]));
            if self.map.as_ref().is_none_or(|(k, _)| *k != map_key) {
                self.map = material_texture(ui.ctx(), g, m, ax, cursor).map(|v| (map_key, v));
            }
            if let Some((_, tex)) = &self.map {
                p.image(tex.id(), section_box(d, cam), UV, Color32::WHITE);
            } else {
                issue = Some("网格数据不完整或超出显卡纹理限制".into());
            }
            hint = format!("{} · 实际材料索引 · XYZ 格位", SAMPLES[self.sample]);
        } else {
            let scale = ui.ctx().pixels_per_point();
            let factor = if response.dragged() { 0.85 } else { 1.35 };
            let density = (scale * factor)
                .min(2400. / r.width())
                .min(2000. / r.height())
                .max(0.1);
            let draw_key = hash((
                key,
                selected,
                self.mode,
                self.orbit.map(f64::to_bits),
                [
                    self.pan.x,
                    self.pan.y,
                    self.zoom,
                    r.width(),
                    r.height(),
                    density,
                ]
                .map(f32::to_bits),
                cam.center.0.map(f64::to_bits),
                cam.pixels_per_nm.to_bits(),
                axes.map(|a| cursor[a[2]]),
            ));
            if self.render.as_ref().is_none_or(|v| v.key != draw_key) {
                let raster = Raster::new(model, cam, r, density, selected);
                self.render = Some(Rendered::new(ui.ctx(), draw_key, raster));
            }
            let render = self.render.as_ref()?;
            p.image(render.texture.id(), r, UV, Color32::WHITE);
            if render.issue.is_some() {
                issue = render.issue.clone();
            }
            if axes.is_none() || !placement(selected) {
                if let Some(obj) = ptr.and_then(|q| render.pick(model, r, q)) {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    if response.clicked() {
                        action = Some(Action::Select(obj.id.clone()));
                    }
                }
            }
            if axes.is_none() && !physics_on {
                label_wall(&p, scene, selected, model, r, cam);
            }
        }
        if let Some(ax) = axes {
            lattice(&p, d, cam, ax, self.lines);
            if self.mode == 2 && self.sample == 0 && selected == "tube" {
                section_dimensions(&p, scene, model, cam);
            }
            let off = if self.sample == 0 {
                V::default()
            } else {
                OFFSETS[self.sample - 1]
            };
            if self.linked {
                crosshair(&p, d, cam, cursor, off);
            }
            if let Some(mut idx) = ptr.and_then(|q| d.index(cam.world(q))) {
                idx[ax[2]] = cursor[ax[2]];
                let [x, y, z] = idx;
                hint = format!("格位  {x}, {y}, {z}");
                if let Some((g, m)) = grid.zip(self.sample.checked_sub(1)) {
                    let mat = material_id(g, m, idx).unwrap_or("未知");
                    let [x, y, z] = d.at(idx, off).0;
                    if r.width() > 460. {
                        hint = format!(
                            "{mat}  ·  ({x:.1}, {y:.1}, {z:.1}) nm  ·  {}",
                            SAMPLES[self.sample]
                        );
                    } else {
                        hint = format!("{mat}  ·  {hint}");
                    }
                }
                if response.clicked() {
                    self.cursor = Some(idx);
                    self.linked = true;
                    if placement(selected) {
                        action = Some(Action::Place(idx));
                    }
                }
            } else if self.sample == 0 {
                hint = "几何剖面 · 单击联动其他剖面".into();
            }
            if placement(selected) && r.width() > 370. {
                hint = format!("单击放置  ·  {hint}");
            }
        } else {
            triad(&p, r, cam);
            if model.objects.is_empty() && !physics_on {
                text(
                    &p,
                    r.center(),
                    Align2::CENTER_CENTER,
                    "从“创建”添加几何体，或导入三维模型",
                    15.,
                    MUTED,
                );
            }
        }
        if physics_on {
            let handles = physics(&p, scene, selected, d, cam, axes, cursor);
            if let Some(mouse) = ptr {
                if let Some((key, _)) = handles.iter().find(|(_, q)| q.distance(mouse) < 9.) {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    if response.clicked() && !matches!(action, Some(Action::Place(_))) {
                        action = Some(Action::Select(key.clone()));
                    }
                }
            }
        }
        if pad > 0. {
            let p = ui.painter_at(all);
            let at = all.left_bottom() - vec2(0., 12.);
            if let Some(msg) = issue {
                text(&p, at, Align2::LEFT_CENTER, &msg, 13., rgb(168, 65, 22));
                response.on_hover_text(msg);
            } else if !hint.is_empty() {
                text(&p, at, Align2::LEFT_CENTER, hint, 13., MUTED);
            } else {
                legend(&p, model, r, at, scene);
            }
        }
        action
    }
}

fn placement(s: &str) -> bool {
    s == "@source" || s.starts_with("@monitor:")
}

fn legend(p: &egui::Painter, model: &Model, r: Rect, at: Pos2, scene: &Value) {
    let mut offset = 0.;
    let mut shown = Vec::new();
    for obj in &model.objects {
        if shown.contains(&obj.color) || offset + 86. > r.width() - 90. {
            continue;
        }
        shown.push(obj.color);
        let label = match obj.id.as_str() {
            "tube" => "管壁",
            "core" => "芯层",
            "base" | "cap" => "包层",
            _ => obj.id.as_str(),
        };
        let c = at + vec2(offset + 5., 0.);
        p.rect_filled(Rect::from_center_size(c, vec2(10., 10.)), 2., obj.color);
        let s: String = label.chars().take(6).collect();
        let rr = p.text(
            c + vec2(11., 0.),
            Align2::LEFT_CENTER,
            s,
            FontId::proportional(13.),
            MUTED,
        );
        offset = rr.right() - at.x + 16.;
    }
    let unit = match scene["display_unit"].as_str() {
        Some("um") => "μm",
        Some(u) => u,
        _ => "nm",
    };
    text(
        p,
        pos2(r.right(), at.y),
        Align2::RIGHT_CENTER,
        format!("几何 · {unit}"),
        13.,
        MUTED,
    );
}

fn label_wall(p: &egui::Painter, scene: &Value, sel: &str, model: &Model, r: Rect, cam: Camera) {
    if r.width() < 500. || r.height() < 270. {
        return;
    }
    let Some(n) = scene["nodes"].as_array().and_then(|a| {
        a.iter()
            .find(|n| n["id"] == sel && n["kind"] == "hollow_tube")
    }) else {
        return;
    };
    let Some(obj) = model.objects.iter().find(|o| o.id == sel) else {
        return;
    };
    let Some(t) = n["geometry"]["wall_nm"].as_f64() else {
        return;
    };
    let spot = obj
        .pieces
        .iter()
        .flatten()
        .flatten()
        .map(|q| cam.pos(*q))
        .min_by(|a, b| a.x.total_cmp(&b.x));
    let Some(c) = spot.filter(|c| r.contains(*c) && c.x - r.left() > 118. && c.y - r.top() > 66.)
    else {
        return;
    };
    let knee = c - vec2(25., 32.);
    let end = knee - vec2(84., 0.);
    p.add(egui::Shape::line(
        vec![c, knee, end],
        egui::Stroke::new(1.35_f32, BLUE),
    ));
    text(
        p,
        end - vec2(0., 6.),
        Align2::LEFT_BOTTOM,
        format!("壁厚 {t} nm"),
        14.,
        BLUE,
    );
}
