use super::*;

fn display_unit(ui: &mut Ui, scene: &mut Value) {
    pick(
        ui,
        "显示单位",
        &mut scene["display_unit"],
        ["nm", "um", "mm", "m"].into_iter().map(|name| {
            (
                json!(name),
                if name == "um" {
                    "μm".into()
                } else {
                    name.into()
                },
            )
        }),
    );
}

fn grid(ui: &mut Ui, scene: &mut Value) {
    title(ui, "计算域与网格");
    display_unit(ui, scene);
    let u = Units::from_scene(scene);
    let g = &mut scene["physics"]["grid"];
    xyz(ui, "低角原点", &mut g["origin_nm"], u);
    triple(ui, "总格数   X / Y / Z", &mut g["shape"], 1., 0.3, true, "");
    xyz(ui, "格距", &mut g["pitch_nm"], NM);
    let size = (0..3)
        .map(|i| short(num(&g["shape"][i]) * num(&g["pitch_nm"][i]) / u.nm))
        .collect::<Vec<_>>()
        .join(" × ");
    let count = (0..3).map(|i| num(&g["shape"][i])).product::<f64>();
    tip(
        ui,
        format!(
            "{size} {}  ·  {} 格\n含边界层，原点为域的低角。",
            u.name,
            short(count)
        ),
        count > 2e6,
    );
    if count > 2e6 {
        tip(ui, "超过小工程 200 万格上限，请减少格数。", true)
    }
    integer(ui, "时间步数", &mut scene["physics"]["steps"]);
    ui.collapsing("离散设置", |ui| {
        readout(ui, "空间阶数", "二阶 · legacy");
        readout(ui, "Courant", "0.9");
        caption(ui, "时间步长由求解器根据三轴格距计算。");
    });
    if scene["physics"]["monitors"]
        .as_array()
        .is_some_and(Vec::is_empty)
    {
        tip(ui, "请添加至少一个频谱监视面。", true)
    }
}

fn boundary(ui: &mut Ui, scene: &mut Value) {
    title(ui, "边界条件");
    let p = &mut scene["physics"];
    let b = &mut p["boundary"];
    caption(
        ui,
        "每轴两侧采用相同边界。填 0 为周期，其余为每侧的 CPML 格数。",
    );
    for (i, name) in AXES.iter().enumerate() {
        let mode = if b["cpml_cells"][i] == 0 {
            "周期"
        } else {
            "CPML"
        };
        integer(ui, &format!("{name} · {mode}"), &mut b["cpml_cells"][i]);
    }
    if b["cpml_cells"] != json!([0, 0, 0]) {
        ui.separator();
        integer(ui, "阶数", &mut b["order"]);
        field(ui, "反射目标", &mut b["target"], 1., "", 1e-10);
        field(ui, "衰减 α", &mut b["alpha_hz"], 1e12, "THz", 0.01);
        caption(ui, "反射目标是边界设计参数，需另行验证反射水平。");
    }
}

fn coordinate(g: &Value, i: usize, x: f64) -> f64 {
    num(&g["origin_nm"][i]) + x * num(&g["pitch_nm"][i])
}
fn source(ui: &mut Ui, scene: &mut Value) {
    let u = Units::from_scene(scene);
    let dipole = scene["physics"]["source"]["kind"] == "electric_dipole";
    title(ui, if dipole { "电偶极" } else { "软点源" });
    let p = &mut scene["physics"];
    let g = p["grid"].clone();
    let cp = vec3(&p["boundary"]["cpml_cells"]);
    let count = num(&p["steps"]);
    let src = &mut p["source"];
    pick(
        ui,
        "分量",
        &mut src["component"],
        ["Ex", "Ey", "Ez"].into_iter().map(|v| (json!(v), v.into())),
    );
    triple(
        ui,
        "网格索引   i / j / k  ·  从 0 起",
        &mut src["ijk"],
        1.,
        0.3,
        true,
        "",
    );
    let dir = ["Ex", "Ey", "Ez"]
        .iter()
        .position(|v| src["component"] == *v)
        .unwrap_or_default();
    let mut outside = false;
    let point = (0..3)
        .map(|i| {
            let j = num(&src["ijk"][i]);
            if j < cp[i] || j >= num(&g["shape"][i]) - cp[i] {
                outside = true;
            }
            short(coordinate(&g, i, j + if i == dir { 0.5 } else { 0. }) / u.nm)
        })
        .collect::<Vec<_>>()
        .join(", ");
    caption(ui, format!("电边位置   ({point}) {}", u.name));
    if outside {
        tip(ui, "激励需移入计算域，避开吸收层。", true)
    } else {
        tip(ui, "切到剖面后单击网格，可直接放置激励。", false)
    }
    ui.separator();
    field(ui, "载频", &mut src["frequency_hz"], 1e12, "THz", 0.05);
    if num(&src["frequency_hz"]) > 0. {
        readout(
            ui,
            "真空波长",
            NM.text(299_792_458e9 / num(&src["frequency_hz"])),
        );
    }
    let strength = if dipole {
        field(
            ui,
            "电偶极矩",
            &mut src["moment_cm"],
            1e-30,
            "10^-30 C·m",
            0.01,
        );
        num(&src["moment_cm"])
    } else {
        field(ui, "峰值", &mut src["amplitude_v_m"], 1., "V/m", 0.01);
        num(&src["amplitude_v_m"])
    };
    field(ui, "脉冲中心", &mut src["center_step"], 1., "步", 0.1);
    field(ui, "宽度 σ", &mut src["sigma_steps"], 1., "步", 0.1);
    if num(&src["center_step"]) > count || strength == 0. {
        tip(ui, "请将脉冲中心移入时间窗，激励幅度需非零。", true)
    }
    caption(
        ui,
        if dipole {
            "电偶极矩沿所选电边。按每步偶极矩的负差分注入，幅值单位为库仑·米。"
        } else {
            "高斯包络软点源，逐步叠加至电场。可双向传播。"
        },
    );
}

fn monitor(ui: &mut Ui, scene: &mut Value, selected: &mut String, i: usize) -> Result<(), String> {
    let u = Units::from_scene(scene);
    let mut m = scene["physics"]["monitors"]
        .get(i)
        .ok_or("请重新选择监视面")?
        .clone();
    title(ui, &format!("频谱监视面 · {}", string(&m["id"])));
    let axis = m["axis"].as_u64().unwrap() as usize;
    pick(
        ui,
        "正法向",
        &mut m["axis"],
        AXES.iter()
            .enumerate()
            .map(|(a, v)| (json!(a), format!("+{v}"))),
    );
    let a = m["axis"].as_u64().unwrap() as usize;
    if axis != a {
        m["region"] = region(scene, a);
    }
    let r = &mut m["region"];
    let old = r[a][0].clone();
    integer(ui, "法向索引", &mut r[a][0]);
    if r[a][0] != old {
        r[a][1] = json!(r[a][0].as_i64().unwrap_or(0).saturating_add(1));
    }
    let g = &scene["physics"]["grid"];
    readout(ui, AXES[a], u.text(coordinate(g, a, num(&r[a][0]) + 0.5)));
    caption(ui, "频域采样在格心，法向坐标含半格偏移。");
    caption(ui, "采样范围 · 起点含，终点不含");
    for (k, axis) in AXES.iter().enumerate() {
        if k != a {
            integer(ui, &format!("{axis} 起点"), &mut r[k][0]);
            integer(ui, &format!("{axis} 终点"), &mut r[k][1]);
        }
    }
    let cp = vec3(&scene["physics"]["boundary"]["cpml_cells"]);
    if (0..3).any(|k| {
        let n = num(&g["shape"][k]);
        num(&r[k][0]) < cp[k] || num(&r[k][1]) > n - cp[k].max(1.)
    }) {
        tip(ui, "监视面需避开 CPML 并留一格用于插值。", true)
    } else {
        tip(ui, "在含法向的剖面单击网格，可移动监视面。", false);
    }
    ui.separator();
    let hz = m["frequencies_hz"].as_array_mut().unwrap();
    for (k, v) in hz.iter_mut().enumerate() {
        field(ui, &format!("频点 {}", k + 1), v, 1e12, "THz", 0.1);
    }
    ui.horizontal_wrapped(|ui| {
        if ui.button("添加频点").clicked() {
            hz.push(scene["physics"]["source"]["frequency_hz"].clone());
        }
        if ui
            .add_enabled(hz.len() > 1, egui::Button::new("移除末项"))
            .on_disabled_hover_text("至少保留一个频点")
            .clicked()
        {
            hz.pop();
        }
    });
    caption(ui, "完整时间窗，步距 1。有符号谱通量单位为 W·s²。");
    scene["physics"]["monitors"][i] = m;
    if ui.button("删除监视面").clicked() {
        apply(scene, selected, "delete")?;
    }
    Ok(())
}

impl Editor {
    fn materials(&mut self, ui: &mut Ui, s: &mut Value) -> Result<(), String> {
        title(ui, "材料与单位");
        display_unit(ui, s);
        let mut background = s["background"].clone();
        material(
            ui,
            "背景介质",
            &mut background,
            s["materials"].as_array().unwrap(),
        );
        s["background"] = background;
        ui.separator();
        caption(ui, "相对介电常数 εr · 静态、非磁、无色散");
        for m in s["materials"].as_array_mut().unwrap() {
            let name = material_name(m).to_owned();
            field(ui, &name, &mut m["eps_r"], 1., "", 0.01);
        }
        ui.separator();
        caption(ui, "新增材料 · 输入英文标识");
        ui.add(
            egui::TextEdit::singleline(&mut self.added_material)
                .desired_width(ui.available_width())
                .char_limit(64)
                .hint_text("如 glass"),
        );
        let id = self.added_material.trim();
        let valid = validate::valid_id(&json!(id))
            && !s["materials"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["id"] == id);
        if ui
            .add_enabled(valid, egui::Button::new("新增材料"))
            .on_disabled_hover_text(
                "输入未使用的英文标识，以字母开头，只可包含字母、数字、短横线和下划线。",
            )
            .clicked()
        {
            s["materials"]
                .as_array_mut()
                .unwrap()
                .push(json!({"id":id,"eps_r":1}));
            self.added_material.clear();
        }
        caption(
            ui,
            "新材料默认 εr = 1。设置后，在实体属性中选择材料。修改会影响所有使用该材料的实体。",
        );
        Ok(())
    }

    pub(super) fn settings(
        &mut self,
        ui: &mut Ui,
        s: &mut Value,
        key: &mut String,
    ) -> Result<(), String> {
        match key.as_str() {
            "@grid" => grid(ui, s),
            "@boundary" => boundary(ui, s),
            "@source" => source(ui, s),
            "@materials" => self.materials(ui, s)?,
            _ => {
                if let Some(i) = monitor_id(key) {
                    monitor(ui, s, key, i)?
                } else {
                    title(ui, "对象属性");
                    caption(ui, "选择模型树中的对象，或直接点选几何体。");
                }
            }
        }
        Ok(())
    }
}
