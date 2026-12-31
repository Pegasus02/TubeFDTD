//! Scene commands and the inspector share the same validated tube-scene values.
//! Geometry stays in nm, including after switching display units and reopening.
use eframe::egui::{self, Color32, RichText, Ui};
use serde_json::{json, Value};

mod ops;
mod physics;
#[cfg(test)]
mod tests;
mod validate;
pub use ops::{apply, place};
use ops::{index, monitor_id, reference, region, release, shape};
pub(crate) use validate::valid_monitor_id;
pub use validate::validate;

#[derive(Default)]
pub struct Editor {
    operand: String,
    last_selection: String,
    added_material: String,
}

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or_default()
}
fn vec3(v: &Value) -> [f64; 3] {
    std::array::from_fn(|i| num(&v[i]))
}
const MUTED: Color32 = Color32::from_rgb(75, 99, 131);
const BLUE: Color32 = Color32::from_rgb(22, 77, 174);
const WARN: Color32 = Color32::from_rgb(165, 68, 12);
const AXES: [&str; 3] = ["X", "Y", "Z"];

fn op_name(s: &str) -> &str {
    match s {
        "union" => "并集",
        "difference" => "差集",
        "intersection" => "交集",
        _ => s,
    }
}

pub fn label(node: &Value) -> String {
    if let Some(name) = node["name"].as_str().filter(|s| !s.trim().is_empty()) {
        return name.to_owned();
    }
    let id = string(&node["id"]);
    let kind = string(&node["kind"]);
    let base = match (id, kind) {
        ("tube", "hollow_tube") => return "空心微管".into(),
        ("tube", "mesh") => return "微管 · 导入".into(),
        ("bus", "group") => return "平面波导".into(),
        ("base", "box") => return "下包层".into(),
        ("core", "box") => return "波导芯层".into(),
        ("core", "mesh") => return "芯层 · 导入".into(),
        ("cap", "box") => return "上包层".into(),
        (_, "box") if id.starts_with("base") => "下包层",
        (_, "box") if id.starts_with("cap") => "上包层",
        (_, "box") if id.starts_with("core") => "芯层",
        (_, "box") => "长方体",
        (_, "cylinder") => "圆柱",
        (_, "hollow_tube") => "空心管",
        (_, "boolean") => op_name(string(&node["geometry"]["op"])),
        (_, "mesh") => "导入体",
        (_, "group") if id.starts_with("guide") => "多层波导",
        (_, "group") => "对象组",
        _ => "对象",
    };
    let number = id.trim_start_matches(|c: char| !c.is_ascii_digit());
    format!(
        "{base} {}",
        if number.is_empty() || id.starts_with("copy") {
            id
        } else {
            number
        }
    )
}

#[derive(Clone, Copy)]
struct Units {
    name: &'static str,
    nm: f64,
}
const NM: Units = Units { name: "nm", nm: 1. };
impl Units {
    fn from_scene(s: &Value) -> Self {
        match string(&s["display_unit"]) {
            "um" => Self {
                name: "μm",
                nm: 1e3,
            },
            "mm" => Self {
                name: "mm",
                nm: 1e6,
            },
            "m" => Self { name: "m", nm: 1e9 },
            _ => NM,
        }
    }
    fn text(self, nm: f64) -> String {
        format!("{} {}", short(nm / self.nm), self.name)
    }
}

fn short(f: f64) -> String {
    if f == 0. {
        return "0".into();
    }
    if !(1e-6..1e7).contains(&f.abs()) {
        return format!("{f:.4e}");
    }
    format!("{f:.10}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .into()
}
fn compact(f: f64, inline: bool) -> String {
    let raw = short(f);
    let len = if inline { 10 } else { 7 };
    if raw.len() <= len {
        return raw;
    }
    if (1e-3..1e6).contains(&f.abs()) {
        let trimmed = format!(
            "{:.*}",
            len.saturating_sub(format!("{:.0}", f.trunc()).len() + 1),
            f
        );
        if trimmed.len() <= len {
            return if trimmed.contains('.') {
                trimmed.trim_end_matches('0').trim_end_matches('.').into()
            } else {
                trimmed
            };
        }
    }
    format!("{f:.2e}")
}

fn caption(ui: &mut Ui, text: impl Into<String>) {
    ui.label(RichText::new(text).size(13.).color(MUTED));
}

fn tip(ui: &mut Ui, text: impl Into<String>, warning: bool) {
    let (fill, fg) = if warning {
        (Color32::from_rgb(255, 243, 228), WARN)
    } else {
        (Color32::from_rgb(235, 243, 255), BLUE)
    };
    egui::Frame::new()
        .fill(fill)
        .inner_margin(9)
        .corner_radius(7)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).size(13.).color(fg));
        });
}

fn title(ui: &mut Ui, text: &str) {
    caption(ui, "当前选中");
    ui.add(egui::Label::new(RichText::new(text).size(19.).strong()).truncate())
        .on_hover_text(text);
    ui.separator();
}

fn row(ui: &mut Ui, label: &str, body: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        let w = ui.available_width() * 0.35;
        ui.add_sized(
            [w, 26.],
            egui::Label::new(RichText::new(label).color(MUTED).size(14.))
                .truncate()
                .halign(egui::Align::Min),
        )
        .on_hover_text(label);
        body(ui);
    });
}
fn readout(ui: &mut Ui, key: &str, value: impl Into<String>) {
    let value = value.into();
    row(ui, key, |ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add(egui::Label::new(RichText::new(&value).size(14.).strong()).truncate())
                .on_hover_text(&value);
        });
    });
}

// Compare physical dimensions before converting. A bare number uses the field's
// displayed unit; the JSON schema always receives nm, Hz and integer grid indices.
fn parse_value(s: &str, unit: &str, integral: bool) -> Option<f64> {
    fn dimension(s: &str) -> Option<(&'static str, f64)> {
        Some(match s {
            "nm" => ("length", 1.),
            "μm" | "µm" | "um" => ("length", 1e3),
            "mm" => ("length", 1e6),
            "m" => ("length", 1e9),
            "Hz" => ("frequency", 1.),
            "kHz" => ("frequency", 1e3),
            "MHz" => ("frequency", 1e6),
            "GHz" => ("frequency", 1e9),
            "THz" => ("frequency", 1e12),
            "10^-30 C·m" | "10⁻³⁰ C·m" => ("moment", 1e-30),
            "C·m" | "C*m" => ("moment", 1.),
            _ => return None,
        })
    }
    let s = s.trim().replace('−', "-");
    let p = s
        .find(|c: char| !matches!(c, '0'..='9' | '-' | '+' | '.' | 'E' | 'e'))
        .unwrap_or(s.len());
    let mut x = s[..p].parse::<f64>().ok()?;
    let suffix = s[p..].trim();
    if !suffix.is_empty() && suffix != unit {
        let (a, from) = dimension(suffix)?;
        let (b, to) = dimension(unit)?;
        if a != b {
            return None;
        }
        x *= from / to;
    }
    (x.is_finite() && (!integral || x.fract() == 0.)).then_some(x)
}

// Only commit when an entry is accepted, so typing "250" does not push three undo records.
fn edit(ui: &mut Ui, v: &mut f64, speed: f64, unit: &str, integral: bool, inline: bool) -> bool {
    let before = *v;
    let prior = compact(before, inline);
    let bad = std::cell::Cell::new(false);
    let mut drag = egui::DragValue::new(v)
        .update_while_editing(false)
        .speed(speed)
        .max_decimals(if integral { 0 } else { 12 })
        .custom_parser(|s| {
            if s == prior {
                return Some(before);
            }
            let parsed = parse_value(s, unit, integral);
            bad.set(parsed.is_none());
            parsed
        })
        .custom_formatter(|x, _| compact(x, inline));
    if inline && !unit.is_empty() {
        drag = drag.suffix(format!(" {unit}"));
    }
    ui.add_sized([ui.available_width(), 31.], drag)
        .on_hover_text(format!(
            "{before} {unit}\n{}",
            if matches!(unit, "nm" | "μm" | "mm" | "m") {
                "单击输入或直接拖动。可带单位，例如 0.25 μm、250 nm。"
            } else {
                "单击输入，回车确认，也可左右拖动。Shift 拖动可微调。"
            }
        ));
    if bad.get() {
        ui.data_mut(|d| d.insert_temp(egui::Id::new("studio/number-error"), true));
    }
    before != *v
}
fn field(ui: &mut Ui, key: &str, v: &mut Value, scale: f64, unit: &str, step: f64) {
    let mut f = num(v) / scale;
    row(ui, key, |ui| {
        if edit(ui, &mut f, step, unit, false, true) {
            *v = json!(f * scale);
        }
    });
}
fn length(ui: &mut Ui, key: &str, v: &mut Value, u: Units) {
    field(ui, key, v, u.nm, u.name, 1. / u.nm)
}
fn integer(ui: &mut Ui, key: &str, v: &mut Value) {
    let mut x = num(v);
    row(ui, key, |ui| {
        if edit(ui, &mut x, 0.3, "", true, true) {
            *v = json!(x.round() as i64);
        }
    });
}

fn triple(
    ui: &mut Ui,
    key: &str,
    v: &mut Value,
    scale: f64,
    speed: f64,
    integer: bool,
    unit: &str,
) {
    caption(ui, key);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.;
        ui.spacing_mut().button_padding.x = 3.;
        let w = ((ui.available_width() - 8.) / 3.).max(36.);
        for i in 0..3 {
            let mut f = num(&v[i]) / scale;
            ui.allocate_ui_with_layout(
                egui::vec2(w, 30.),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    if edit(ui, &mut f, speed, unit, integer, false) {
                        v[i] = if integer {
                            json!(f.round() as i64)
                        } else {
                            json!(f * scale)
                        };
                    }
                },
            )
            .response
            .on_hover_text(format!("{} 轴", AXES[i]));
        }
    });
}
fn xyz(ui: &mut Ui, text: &str, v: &mut Value, u: Units) {
    triple(
        ui,
        &format!("{text}   X / Y / Z  ·  {}", u.name),
        v,
        u.nm,
        1. / u.nm,
        false,
        u.name,
    );
}

fn pick(ui: &mut Ui, key: &str, v: &mut Value, choices: impl Iterator<Item = (Value, String)>) {
    let options: Vec<_> = choices.collect();
    let current = options
        .iter()
        .find(|(id, _)| id == v)
        .map(|(_, txt)| txt.as_str())
        .unwrap_or("未指定");
    row(ui, key, |ui| {
        egui::ComboBox::from_id_salt(key)
            .width(ui.available_width())
            .selected_text(current)
            .truncate()
            .show_ui(ui, |ui| {
                for (id, text) in &options {
                    ui.selectable_value(v, id.clone(), text);
                }
            })
            .response
            .on_hover_text(current);
    });
}

fn material_name(m: &Value) -> &str {
    let id = string(&m["id"]);
    match id {
        "air" => "空气",
        "nitride" => "SiN",
        "oxide" => "SiO₂",
        _ => m["name"].as_str().unwrap_or(id),
    }
}
fn material(ui: &mut Ui, key: &str, v: &mut Value, mats: &[Value]) {
    let opts = mats.iter().map(|m| {
        let name = material_name(m);
        (
            m["id"].clone(),
            format!("{name} · εr {}", short(num(&m["eps_r"]))),
        )
    });
    pick(ui, key, v, opts);
    if v.is_null() {
        tip(ui, "请选择材料后再检查网格。", true);
    }
}

fn box_size(ui: &mut Ui, g: &mut Value, u: Units, centered: bool) {
    let lo = vec3(&g["lo_nm"]);
    let mut span = json!(std::array::from_fn::<_, 3, _>(
        |i| num(&g["hi_nm"][i]) - lo[i]
    ));
    let old = span.clone();
    xyz(ui, "尺寸", &mut span, u);
    if centered {
        let mut center = json!(std::array::from_fn::<_, 3, _>(
            |i| lo[i] + 0.5 * num(&old[i])
        ));
        let original = center.clone();
        xyz(ui, "局部中心", &mut center, u);
        for i in 0..3 {
            if span[i] != old[i] || center[i] != original[i] {
                g["lo_nm"][i] = json!(num(&center[i]) - 0.5 * num(&span[i]));
                g["hi_nm"][i] = json!(num(&center[i]) + 0.5 * num(&span[i]));
            }
        }
        caption(
            ui,
            "修改尺寸时保持中心。源对象位置见「位置、旋转与缩放」的平移量。",
        );
        return;
    }
    xyz(ui, "起点", &mut g["lo_nm"], u);
    for i in 0..3 {
        if span[i] != old[i] || num(&g["lo_nm"][i]) != lo[i] {
            g["hi_nm"][i] = json!(num(&g["lo_nm"][i]) + num(&span[i]));
        }
    }
}

// Fixed axes applied X, then Y, then Z (Rz * Ry * Rx), canonicalized at gimbal lock.
fn angles(v: &Value) -> Value {
    let [x, y, z, w]: [f64; 4] = std::array::from_fn(|i| num(&v[i]));
    let sy = 2. * (w * y - z * x);
    let (rx, rz) = if sy.abs() > 1. - 1e-12 {
        (0., 2. * z.atan2(w))
    } else {
        (
            (2. * (w * x + y * z)).atan2(1. - 2. * (x * x + y * y)),
            (2. * (w * z + x * y)).atan2(1. - 2. * (y * y + z * z)),
        )
    };
    json!([rx, sy.clamp(-1., 1.).asin(), rz].map(f64::to_degrees))
}
fn quaternion(deg: &Value) -> Value {
    let [(sx, cx), (sy, cy), (sz, cz)] = vec3(deg).map(|a| (a.to_radians() / 2.).sin_cos());
    json!([
        sx * cy * cz - cx * sy * sz,
        cx * sy * cz + sx * cy * sz,
        cx * cy * sz - sx * sy * cz,
        cx * cy * cz + sx * sy * sz
    ])
}
fn transform(ui: &mut Ui, node: &mut Value, groups: &[(Value, String)], u: Units) {
    let t = &mut node["transform"];
    xyz(ui, "平移", &mut t["translation_nm"], u);
    let mut euler = angles(&t["rotation_xyzw"]);
    let old = euler.clone();
    triple(
        ui,
        "旋转   X / Y / Z  ·  °",
        &mut euler,
        1.,
        0.5,
        false,
        "°",
    );
    if old != euler {
        t["rotation_xyzw"] = quaternion(&euler);
    }
    triple(
        ui,
        "缩放   X / Y / Z  ·  倍",
        &mut t["scale"],
        1.,
        0.01,
        false,
        "倍",
    );
    if ui.button("重置变换").clicked() {
        *t = json!({"translation_nm":[0,0,0],"rotation_xyzw":[0,0,0,1],"scale":[1,1,1]});
    }
    if !groups.is_empty() {
        pick(
            ui,
            "所在组",
            &mut node["parent"],
            std::iter::once((Value::Null, "根目录".into())).chain(groups.iter().cloned()),
        );
    }
    caption(
        ui,
        "相对父组，先按局部原点缩放，再依次绕 X、Y、Z 轴旋转，最后平移。",
    );
}

fn align(s: &mut Value) -> Result<(), String> {
    let tube = index(s, "tube").ok_or("缺少微管")?;
    let cap = index(s, "cap").ok_or("缺少上包层")?;
    if s["nodes"][tube]["kind"] != "hollow_tube" || s["nodes"][cap]["kind"] != "box" {
        return Err("导入几何按实际表面核对，不能反推参数。".into());
    }
    let a = &s["assembly"];
    let top = num(&s["nodes"][cap]["geometry"]["lo_nm"][2]) + num(&a["top_clad_nm"]);
    let center = top
        + num(&a["external_gap_nm"])
        + 0.5 * num(&s["nodes"][tube]["geometry"]["outer_diameter_nm"]);
    s["nodes"][cap]["geometry"]["hi_nm"][2] = json!(top);
    s["nodes"][tube]["geometry"]["center_nm"][2] = json!(center);
    Ok(())
}

// A thickness edit, unlike a free transform, retains the named assembly constraints.
// Each dependent coordinate is derived afresh so repeated edits do not accumulate offsets.
fn align_layer(s: &mut Value, layer: &str) -> Result<(), String> {
    let cap = index(s, "cap").ok_or("示例上包层缺失")?;
    if layer == "cap" {
        let g = &s["nodes"][cap]["geometry"];
        s["assembly"]["top_clad_nm"] = json!(num(&g["hi_nm"][2]) - num(&g["lo_nm"][2]));
    } else {
        let core = index(s, "core").ok_or("示例芯层缺失")?;
        s["nodes"][cap]["geometry"]["lo_nm"][2] = s["nodes"][core]["geometry"]["hi_nm"][2].clone();
    }
    align(s)
}

fn assembly(ui: &mut Ui, s: &mut Value, standalone: bool) -> Result<(), String> {
    if s["assembly"].is_null() {
        caption(ui, "自由建模。单圈示例可联动调整管与波导的间隙。");
        return Ok(());
    }
    let linked = index(s, "tube").is_some_and(|i| s["nodes"][i]["kind"] == "hollow_tube")
        && index(s, "cap").is_some_and(|i| s["nodes"][i]["kind"] == "box");
    let a = &mut s["assembly"];
    let old = a.clone();
    if linked {
        length(ui, "外部间隙", &mut a["external_gap_nm"], NM);
        length(ui, "上包层", &mut a["top_clad_nm"], NM);
    } else {
        readout(ui, "外部间隙", NM.text(num(&a["external_gap_nm"])));
        readout(ui, "上包层", NM.text(num(&a["top_clad_nm"])));
    }
    readout(ui, "卷膜间隙", "单圈 · 不适用");
    if old != *a {
        align(s)?;
    }
    if standalone {
        caption(
            ui,
            if linked {
                "外部间隙从上包层表面量至管外壁，改动会联动更新管中心。"
            } else {
                "导入几何的尺寸约束需由网格服务核对。"
            },
        );
        if ui.button("解除示例约束").clicked() {
            release(s);
        }
    }
    caption(ui, "示例假设 · 尺寸与材料均非实测");
    Ok(())
}

fn geometry(ui: &mut Ui, n: &mut Value, u: Units, centered: bool) {
    let kind = string(&n["kind"]).to_owned();
    let g = &mut n["geometry"];
    match kind.as_str() {
        "box" => box_size(ui, g, u, centered),
        "cylinder" | "hollow_tube" => {
            let hollow = kind == "hollow_tube";
            if hollow {
                length(ui, "外径", &mut g["outer_diameter_nm"], u);
            } else {
                length(ui, "直径", &mut g["diameter_nm"], u);
            }
            length(
                ui,
                &format!("轴长 · {}", string(&g["axis"])),
                &mut g["length_nm"],
                u,
            );
            if hollow {
                length(ui, "壁厚", &mut g["wall_nm"], NM);
                let inner = num(&g["outer_diameter_nm"]) - 2. * num(&g["wall_nm"]);
                readout(
                    ui,
                    "内径",
                    if inner > 0. {
                        u.text(inner)
                    } else {
                        "无内腔".into()
                    },
                );
            }
        }
        "mesh" => {
            readout(
                ui,
                "原始单位",
                if g["unit"].is_null() {
                    "元数据"
                } else {
                    string(&g["unit"])
                },
            );
            readout(ui, "正上方", string(&g["up"]));
            readout(ui, "实体序号", format!("{}", g["object_index"]));
            caption(ui, string(&g["path"]).rsplit('/').next().unwrap_or(""));
        }
        "boolean" => {
            readout(ui, "运算", op_name(string(&g["op"])));
            readout(ui, "左实体", string(&g["operands"][0]));
            readout(ui, "右实体", string(&g["operands"][1]));
            caption(ui, "原实体保留在树中，仅结果按此处材料参与网格。");
        }
        "group" => caption(ui, "选择子对象分别设置材料和尺寸。"),
        _ => {}
    }
}

impl Editor {
    fn controls(&mut self, ui: &mut Ui, s: &Value, n: &Value) -> Option<String> {
        let mut command = None;
        if n["kind"] != "group" {
            ui.collapsing("布尔运算", |ui| {
                let candidates = s["nodes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|v| v["kind"] != "group" && v["id"] != n["id"])
                    .map(|v| (v["id"].clone(), label(v)));
                let mut target = json!(self.operand);
                pick(ui, "右实体", &mut target, candidates);
                self.operand = string(&target).into();
                let valid = index(s, &self.operand).is_some_and(|i| {
                    s["nodes"][i]["kind"] != "group" && s["nodes"][i]["id"] != n["id"]
                });
                ui.horizontal_wrapped(|ui| {
                    for op in ["union", "difference", "intersection"] {
                        if ui
                            .add_enabled(valid, egui::Button::new(op_name(op)))
                            .on_disabled_hover_text("请先选一个不同的右实体")
                            .clicked()
                        {
                            command = Some(format!("{op}:{}", self.operand))
                        }
                    }
                });
                caption(ui, "差集从当前实体中减去右实体，结果沿用当前材料。");
            });
        }
        ui.horizontal_wrapped(|ui| {
            for (op, text) in [
                ("duplicate", "复制"),
                (
                    "hide",
                    if n["visible"] == true {
                        "隐藏"
                    } else {
                        "显示"
                    },
                ),
                ("delete", "删除"),
            ] {
                if ui.button(text).clicked() {
                    command = Some(op.into())
                }
            }
        });
        command
    }

    fn inspect(
        &mut self,
        ui: &mut Ui,
        s: &mut Value,
        key: &mut String,
        i: usize,
    ) -> Result<(), String> {
        let u = Units::from_scene(s);
        let mut n = s["nodes"][i].clone();
        let original = n.clone();
        title(ui, &label(&n));
        geometry(ui, &mut n, u, s.get("optics").is_some());
        let tube = n["kind"] == "hollow_tube";
        if n["kind"] != "group" {
            material(
                ui,
                if tube { "管壁材料" } else { "材料" },
                &mut n["material"],
                s["materials"].as_array().unwrap(),
            );
        }
        let linked = reference(key) && !s["assembly"].is_null();
        if linked && key == "tube" {
            ui.separator();
            assembly(ui, s, false)?;
            // Apply linked Z changes to the staged node before committing it.
            if n["kind"] == "hollow_tube" {
                n["geometry"]["center_nm"][2] = s["nodes"][i]["geometry"]["center_nm"][2].clone();
            }
        }
        let needs_transformed_check = !n["parent"].is_null()
            || vec3(&n["transform"]["scale"]) != [1.; 3]
            || vec3(&n["transform"]["rotation_xyzw"]) != [0.; 3];
        if tube && needs_transformed_check {
            tip(
                ui,
                "当前显示局部尺寸。请在实际电边网格中检查变换后的管壁格数。",
                false,
            );
        } else if tube {
            let pitch = vec3(&s["physics"]["grid"]["pitch_nm"])
                .into_iter()
                .fold(0., f64::max);
            let count = num(&n["geometry"]["wall_nm"]) / pitch;
            let suffix = if count < 2. {
                "，局部请加密"
            } else if count <= 3. {
                "，请核对阶梯近似"
            } else {
                ""
            };
            tip(
                ui,
                format!(
                    "局部壁厚约 {} 格 · 最大格距 {} nm{suffix}",
                    short(count),
                    short(pitch)
                ),
                count < 2.,
            );
        }
        ui.separator();
        ui.collapsing("位置、旋转与缩放", |ui| {
            if n["kind"] == "cylinder" || tube {
                xyz(ui, "中心", &mut n["geometry"]["center_nm"], u);
                pick(
                    ui,
                    "轴向",
                    &mut n["geometry"]["axis"],
                    AXES.iter().map(|v| (json!(v), v.to_string())),
                );
            }
            let groups = s["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|v| v["kind"] == "group" && v["id"] != n["id"])
                .map(|v| (v["id"].clone(), label(v)))
                .collect::<Vec<_>>();
            transform(ui, &mut n, &groups, u);
            if linked {
                caption(ui, "自由变换将解除示例间隙约束，可用撤销恢复。");
            }
        });
        ui.collapsing("求解与显示", |ui| {
            if n["kind"] != "group" {
                integer(ui, "优先级", &mut n["priority"]);
                caption(ui, "数值越大越优先。同优先级的不同材料不能重叠。");
            }
            let mut visible = n["visible"] == true;
            let mut enabled = n["enabled"] == true;
            if ui.checkbox(&mut visible, "在视图中显示").changed() {
                n["visible"] = json!(visible)
            }
            if ui.checkbox(&mut enabled, "参与求解").changed() {
                n["enabled"] = json!(enabled)
            }
            caption(ui, "隐藏不影响计算。停用组会排除其全部子项。");
            readout(ui, "标识", string(&n["id"]));
        });
        let command = self.controls(ui, s, &n);
        if n != original {
            let layer_change = linked
                && matches!(key.as_str(), "cap" | "core")
                && n["kind"] == "box"
                && n["geometry"]["lo_nm"] == original["geometry"]["lo_nm"]
                && index(s, "tube").is_some_and(|j| s["nodes"][j]["kind"] == "hollow_tube")
                && index(s, "cap").is_some_and(|j| s["nodes"][j]["kind"] == "box");
            let free = n["transform"] != original["transform"]
                || n["parent"] != original["parent"]
                || n["enabled"] != original["enabled"]
                || (n["geometry"] != original["geometry"]
                    && !layer_change
                    && (!tube
                        || n["geometry"]["axis"] != original["geometry"]["axis"]
                        || n["geometry"]["center_nm"] != s["nodes"][i]["geometry"]["center_nm"]));
            let outer_change =
                n["geometry"]["outer_diameter_nm"] != original["geometry"]["outer_diameter_nm"];
            let resize_layer =
                layer_change && n["geometry"]["hi_nm"][2] != original["geometry"]["hi_nm"][2];
            s["nodes"][i] = n;
            if linked && free {
                release(s)
            } else if resize_layer {
                align_layer(s, key)?;
            } else if linked && tube && outer_change {
                align(s)?;
            }
        }
        if let Some(op) = command {
            apply(s, key, &op)?;
        }
        Ok(())
    }

    pub fn properties(
        &mut self,
        ui: &mut Ui,
        scene: &mut Value,
        selected: &mut String,
    ) -> Result<(), String> {
        if self.last_selection != *selected {
            self.operand.clear();
            self.last_selection = selected.clone();
        }
        ui.spacing_mut().item_spacing = egui::vec2(6., 7.);
        ui.spacing_mut().interact_size = egui::vec2(36., 29.);
        ui.style_mut().drag_value_text_style = egui::TextStyle::Body;
        ui.style_mut().explanation_tooltips = false;
        let key = selected.clone();
        ui.push_id(("props", &key), |ui| {
            if let Some(i) = index(scene, &key) {
                self.inspect(ui, scene, selected, i)?;
            } else if key == "@assembly" {
                title(ui, "示例装配");
                assembly(ui, scene, true)?;
            } else {
                self.settings(ui, scene, selected)?;
            }
            if ui
                .data_mut(|d| d.remove_temp::<bool>(egui::Id::new("studio/number-error")))
                .unwrap_or(false)
            {
                return Err("数值或单位无效。请按标注输入，格数与索引需为整数。".into());
            }
            validate(scene)
        })
        .inner
    }
}
