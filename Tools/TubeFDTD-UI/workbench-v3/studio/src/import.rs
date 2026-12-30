use crate::{project::*, theme::*, viewport, wire::Link, Result};
use eframe::egui::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub fn pick() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .add_filter("三维模型", &["step", "stp", "stl", "obj"])
        .pick_file()
}
fn ident() -> Value {
    json!({"translation_nm":[0,0,0],"rotation_xyzw":[0,0,0,1],"scale":[1,1,1]})
}
pub struct Import {
    pub file: PathBuf,
    pub unit: String,
    pub up: String,
    pub chord: f64,
    pub preview: Option<Draft>,
    pub manifest: Value,
    pub error: String,
    pub request: String,
    pub diag: String,
}
impl Import {
    pub fn begin(file: PathBuf, scene: &Value) -> Self {
        let pitch = scene["physics"]["grid"]["pitch_nm"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_f64)
            .fold(f64::INFINITY, f64::min);
        Self {
            file,
            unit: String::new(),
            up: "+Z".into(),
            chord: pitch / 8.,
            preview: None,
            manifest: Value::Null,
            error: String::new(),
            request: String::new(),
            diag: String::new(),
        }
    }
    fn ext(&self) -> String {
        self.file
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase()
    }
    pub fn send(&mut self, link: &mut Link, epoch: u64) -> Result<()> {
        let ext = self.ext();
        check(
            matches!(ext.as_str(), "step" | "stp" | "stl" | "obj"),
            "请导出 STEP、STP、OBJ 或 STL 后导入",
        )?;
        check(
            !self.unit.is_empty() || matches!(ext.as_str(), "step" | "stp"),
            "OBJ 和 STL 没有可靠的长度单位。请先选择原单位",
        )?;
        let b = read(&self.file, 64 << 20)?;
        check(!b.is_empty(), "文件没有几何数据，请检查源文件")?;
        let path = format!("incoming/{}/model.{ext}", uuid());
        immutable(&inside(&link.root, &path)?, &b)?;
        let unit = if self.unit.is_empty() {
            Value::Null
        } else {
            json!(self.unit)
        };
        self.request = link.send(
            "import",
            epoch,
            json!({"path":path,"unit":unit,"up":self.up,"chord_nm":self.chord}),
        )?;
        self.error.clear();
        Ok(())
    }
    pub fn receive(&mut self, root: &Path, body: &Value, b: &Value, base: &Value) -> Result<()> {
        let manifest = inside(root, text(&b["manifest"])?)?;
        let m = doc(&manifest)?;
        let source = inside(root, text(&body["path"])?)?;
        let digest = sha(&read(&source, 64 << 20)?);
        check(
            m["source_sha256"].is_null() || m["source_sha256"] == digest,
            "转换结果与原件不匹配",
        )?;
        let items = objects(&m["objects"])?;
        check(
            (1..=256).contains(&items.len()),
            "没有有效实体，或实体数超过 256，请分件",
        )?;
        let mut preview = Draft::new(blank());
        preview.scene["materials"] = base["materials"].clone();
        preview.scene["background"] = base["background"].clone();
        let mut nodes = vec![];
        let prefix = format!("cad_{}", &uuid()[..8]);
        let group = |id: String, name: Value, parent: Value| json!({"id":id,"name":name,"parent":parent,"kind":"group","visible":true,"enabled":true,"priority":0,"material":null,"transform":ident(),"geometry":{}});
        let parent = |x: &Value| {
            x["parent"]
                .as_str()
                .map(|id| format!("{prefix}_{id}"))
                .unwrap_or_else(|| prefix.clone())
        };
        nodes.push(group(
            prefix.clone(),
            json!(self.file.file_name().unwrap_or_default().to_string_lossy()),
            Value::Null,
        ));
        for g in m["groups"].as_array().into_iter().flatten() {
            nodes.push(group(
                format!("{prefix}_{}", text(&g["id"])?),
                g["name"].clone(),
                json!(parent(g)),
            ));
        }
        for (index, item) in items.iter().enumerate() {
            let id = format!("{prefix}_{}", text(&item["id"])?);
            let (mesh, meta) = display_mesh(root, &manifest, item)?;
            let geo = json!({"path":format!("assets/{digest}/source.{}",self.ext()),"sha256":digest,
                "unit":body["unit"],"unit_basis":if body["unit"].is_null(){"metadata"}else{"explicit"},
                "up":self.up,"handedness":"right","object_index":index,"chord_nm":self.chord});
            preview.assets.insert(
                geometry_key(&geo),
                Asset {
                    source: source.clone(),
                    obj: Some(mesh),
                    meta,
                },
            );
            nodes.push(json!({"id":id,"parent":parent(item),"name":item["name"],"kind":"mesh","geometry":geo,
                "material":null,"visible":true,"enabled":true,"priority":50,"transform":item["transform"]}));
            if index == 0 {
                preview.selected = id;
            }
        }
        preview.scene["nodes"] = Value::Array(nodes);
        crate::editor::validate(&preview.scene)?;
        self.diag = diagnostics(b);
        self.preview = Some(preview);
        self.manifest = m;
        Ok(())
    }
    pub fn add(&mut self, draft: &mut Draft) -> Result<()> {
        let mut d = self.preview.take().ok_or("请先生成预览")?;
        let nodes = d.scene["nodes"].as_array_mut().unwrap();
        draft.scene["nodes"]
            .as_array_mut()
            .ok_or("缺少几何树")?
            .append(nodes);
        draft.assets.extend(d.assets);
        draft.selected = d.selected;
        Ok(())
    }
    // Explicit shortcut for the shared imported control. Match bytes, shape
    // and units, preserve unrelated edits and keep all source evidence.
    fn replacement(&self, base: &Value) -> Option<(usize, Value)> {
        if self.up != "+Z" || self.unit != "um" || base["assembly"].is_null() {
            return None;
        }
        let preview = self.preview.as_ref()?;
        let parts = self.manifest["objects"].as_array()?;
        if parts.len() != 1 {
            return None;
        }
        let node = preview.scene["nodes"].as_array()?.last()?;
        let control: Value =
            serde_json::from_str(include_str!("../../spec/fixtures/imported.json")).ok()?;
        let item = control["nodes"].as_array()?.iter().find(|n| {
            n["kind"] == "mesh" && n["geometry"]["sha256"] == node["geometry"]["sha256"]
        })?;
        let pos = base["nodes"].as_array()?.iter().position(|n| {
            n["id"] == item["id"] && n["kind"] != "mesh" && n["material"] == item["material"]
        })?;
        if base["nodes"][pos] != demo()["nodes"][pos] {
            return None;
        }
        Some((pos, item.clone()))
    }
    pub fn replace_sample(&mut self, draft: &mut Draft) -> Result<()> {
        let (i, node) = self
            .replacement(&draft.scene)
            .ok_or("样例已改变，请重新选择")?;
        let preview = self.preview.as_ref().ok_or("缺少预览")?;
        let asset = preview
            .assets
            .values()
            .next()
            .ok_or("缺少已校验的实体")?
            .clone();
        draft.assets.insert(geometry_key(&node["geometry"]), asset);
        draft.selected = text(&node["id"])?.into();
        draft.scene["nodes"][i] = node;
        if ["core", "tube"].iter().all(|id| {
            draft.scene["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n["id"] == *id && n["kind"] == "mesh")
        }) {
            draft.scene["id"] = json!("imported-four");
        }
        Ok(())
    }
    pub fn show(&mut self, ui: &mut Ui, link: &mut Link, epoch: u64, base: &Value) -> i8 {
        let mut action = 0;
        ui.horizontal(|ui| {
            ui.label(h("导入三维模型", 21.));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("取消").clicked() {
                    action = -1
                }
            });
        });
        ui.add_space(4.);
        ui.horizontal(|ui| {
            if ui.button("选择文件").clicked() {
                if let Some(file) = pick() {
                    self.file = file;
                    self.unit.clear();
                    self.preview = None;
                    self.request.clear();
                    self.error.clear();
                }
            }
            ui.add(
                Label::new(h(
                    self.file.file_name().unwrap_or_default().to_string_lossy(),
                    16.,
                ))
                .truncate(),
            );
        });
        let cad = matches!(self.ext().as_str(), "step" | "stp");
        ui.horizontal_wrapped(|ui| {
            let prev = (self.unit.clone(), self.up.clone());
            ui.label("原单位");
            ComboBox::from_id_salt("units")
                .selected_text(if self.unit.is_empty() {
                    if cad {
                        "读取元数据"
                    } else {
                        "请选择"
                    }
                } else {
                    unit(&self.unit)
                })
                .show_ui(ui, |ui| {
                    if cad {
                        ui.selectable_value(&mut self.unit, String::new(), "读取元数据");
                    }
                    for key in ["nm", "um", "mm", "m"] {
                        ui.selectable_value(&mut self.unit, key.to_owned(), unit(key));
                    }
                });
            ui.label("向上轴");
            ComboBox::from_id_salt("up")
                .width(60.)
                .selected_text(&self.up)
                .show_ui(ui, |ui| {
                    for a in ["+Z", "+X", "+Y", "-Z", "-X", "-Y"] {
                        ui.selectable_value(&mut self.up, a.to_owned(), a);
                    }
                });
            if prev != (self.unit.clone(), self.up.clone()) {
                self.preview = None;
                self.manifest = Value::Null;
                self.request.clear();
                self.error.clear();
            }
            if ui
                .add_enabled(!link.busy("import"), primary("解析并预览"))
                .clicked()
            {
                if let Err(e) = self.send(link, epoch) {
                    self.error = e
                }
            }
            if link.busy("import") {
                ui.spinner();
            }
        });
        if !self.error.is_empty() {
            ui.colored_label(BAD, &self.error);
        }
        let replace = self.replacement(base);
        if let Some(d) = &mut self.preview {
            let meshes = d.meshes();
            ui.separator();
            let values = self.manifest["objects"].as_array().unwrap();
            let height = (ui.ctx().content_rect().height() * 0.42).clamp(156., 360.);
            ui.columns(2, |cols| {
                cols[0].allocate_ui_with_layout(
                    vec2(cols[0].available_width(), height),
                    Layout::top_down(Align::Min),
                    |ui| {
                        viewport::preview(ui, &d.scene, &meshes);
                    },
                );
                let ui = &mut cols[1];
                ui.label(h(
                    format!("{} 个实体  ·  {} 向上", values.len(), self.up),
                    16.,
                ));
                ScrollArea::vertical()
                    .id_salt("pieces")
                    .max_height(height - 30.)
                    .show(ui, |ui| {
                        for (j, v) in values.iter().enumerate() {
                            let a = &v["aabb_nm"];
                            let dim = (0..3)
                                .map(|i| {
                                    format!(
                                        "{:.4}",
                                        (a[1][i].as_f64().unwrap_or_default()
                                            - a[0][i].as_f64().unwrap_or_default())
                                            / 1000.
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join(" × ");
                            ui.label(h(
                                format!(
                                    "{}. {}  ·  {}",
                                    j + 1,
                                    v["name"].as_str().unwrap_or("实体"),
                                    unit(v["source_unit"].as_str().unwrap_or("—"))
                                ),
                                15.,
                            ));
                            ui.label(format!("{dim} μm"));
                            let xyz = |v: &Value| {
                                (0..3)
                                    .map(|i| {
                                        format!("{:.3}", v[i].as_f64().unwrap_or_default())
                                            .trim_end_matches('0')
                                            .trim_end_matches('.')
                                            .to_string()
                                    })
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            };
                            ui.label(note(format!(
                                "包围盒 nm   ({}) 至 ({})",
                                xyz(&a[0]),
                                xyz(&a[1])
                            )))
                            .on_hover_text(a.to_string());
                            ui.separator();
                        }
                    });
            });

            ui.label(note(if self.diag.is_empty() {
                "已核对网格摘要。添加后请逐个选中实体并赋材。"
            } else {
                &self.diag
            }));
            ui.horizontal_wrapped(|ui| {
                if ui.add(primary("添加到模型树")).clicked() {
                    action = 1;
                }
                if let Some((_, n)) = replace {
                    let label = if n["id"] == "tube" {
                        "微管"
                    } else {
                        "波导芯层"
                    };
                    if ui
                        .button(format!("替换示例{label}，沿用 SiN"))
                        .on_hover_text(
                            "源文件与四端对照模型摘要相符。保留示例中的位置、材料和优先级。",
                        )
                        .clicked()
                    {
                        action = 2;
                    }
                }
            });
        } else if self.error.is_empty() {
            ui.label(note(if cad {
                "STEP / STP 从文件读取单位，保留装配层级与实例位置。"
            } else {
                "OBJ / STL 请明确原始单位。换算后的尺寸和包围盒将在这里显示。"
            }));
        }
        action
    }
}
pub fn diagnostics(b: &Value) -> String {
    b["diagnostics"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| {
            v.as_str()
                .map(String::from)
                .unwrap_or_else(|| v.to_string())
        })
        .collect::<Vec<_>>()
        .join(" · ")
}
pub fn unit(s: &str) -> &str {
    if s == "um" {
        "μm"
    } else {
        s
    }
}
pub fn display_mesh(root: &Path, m: &Path, item: &Value) -> Result<(PathBuf, Value)> {
    let mesh = asset_path(root, m, text(&item["mesh"])?)?;
    // local/convert.py returns a local nm OBJ. Both the viewport and raster.py
    // apply the scene's instance transform once, including for STEP assemblies.
    file_hash(&mesh, text(&item["sha256"])?)?;
    Ok((mesh, item.clone()))
}
