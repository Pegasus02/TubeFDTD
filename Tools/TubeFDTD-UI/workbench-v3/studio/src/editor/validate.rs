use super::*;
use std::collections::{HashMap, HashSet};

fn check(ok: bool, message: &str) -> Result<(), String> {
    if ok {
        Ok(())
    } else {
        Err(message.into())
    }
}
pub(super) fn valid_id(v: &Value) -> bool {
    let id = string(v);
    id.len() <= 64
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

// The pinned Python 3.11 worker accepts COM0/LPT0 as local file stems.
// Remote v1 rejects those too, both at submission and during receipt.
pub(crate) fn valid_monitor_id(v: &Value, remote: bool) -> bool {
    if !valid_id(v) {
        return false;
    }
    match string(v).to_ascii_uppercase().as_str() {
        "AUX" | "CON" | "PRN" | "NUL" => false,
        "COM0" | "LPT0" => !remote,
        name => !matches!(
            name.as_bytes(),
            [b'C', b'O', b'M', b'1'..=b'9'] | [b'L', b'P', b'T', b'1'..=b'9']
        ),
    }
}

fn array<'a>(v: &'a Value, what: &str) -> Result<&'a Vec<Value>, String> {
    v.as_array().ok_or_else(|| format!("{what}应为数组"))
}

fn vector(v: &Value, len: usize, test: impl Fn(&Value) -> bool) -> bool {
    v.as_array()
        .is_some_and(|a| a.len() == len && a.iter().all(test))
}
fn number(v: &Value) -> bool {
    v.as_f64().is_some_and(f64::is_finite)
}
fn positive(v: &Value) -> bool {
    number(v) && num(v) > 0.
}
fn triple(v: &Value) -> bool {
    vector(v, 3, number)
}
fn unit(v: &Value) -> bool {
    matches!(string(v), "nm" | "um" | "mm" | "m")
}

fn keys(v: &Value, list: &str) -> Result<(), String> {
    for key in v.as_object().ok_or("应为对象")?.keys() {
        if !list.split_ascii_whitespace().any(|s| s == key) {
            return Err(format!(
                "包含当前版本无法识别的字段 {key}，请用匹配的版本打开"
            ));
        }
    }
    Ok(())
}

fn node(n: &Value) -> Result<(), String> {
    keys(
        n,
        "id name parent kind material priority visible enabled transform geometry",
    )?;
    let t = &n["transform"];
    keys(t, "translation_nm rotation_xyzw scale")?;
    check(
        n["enabled"].is_boolean()
            && n["visible"].is_boolean()
            && n["priority"].is_i64()
            && n.get("parent").is_some()
            && n.get("material").is_some(),
        "请检查分组、显示开关、材料与整数优先级",
    )?;
    check(
        triple(&t["translation_nm"]) && vector(&t["scale"], 3, positive),
        "平移值应为有限数，各轴缩放必须大于 0",
    )?;
    let q = &t["rotation_xyzw"];
    check(
        vector(q, 4, number) && ((0..4).map(|i| num(&q[i]).powi(2)).sum::<f64>() - 1.).abs() < 1e-7,
        "旋转量应为归一化四元数 xyzw",
    )?;
    let g = &n["geometry"];
    check(g.is_object(), "几何参数缺失")?;
    keys(
        g,
        match string(&n["kind"]) {
            "box" => "lo_nm hi_nm",
            "cylinder" => "center_nm axis length_nm diameter_nm",
            "hollow_tube" => "center_nm axis length_nm outer_diameter_nm wall_nm",
            "boolean" => "op operands",
            "mesh" => "path sha256 unit unit_basis up handedness object_index chord_nm min_wall_nm",
            _ => "",
        },
    )?;
    match string(&n["kind"]) {
        "group" => check(
            n["material"].is_null() && g.as_object().unwrap().is_empty(),
            "请给组内实体分别赋材",
        ),
        "box" => check(
            triple(&g["lo_nm"])
                && triple(&g["hi_nm"])
                && (0..3).all(|i| num(&g["hi_nm"][i]) > num(&g["lo_nm"][i])),
            "长方体三个方向的尺寸均需大于 0",
        ),
        "cylinder" | "hollow_tube" => {
            check(
                triple(&g["center_nm"])
                    && matches!(string(&g["axis"]), "X" | "Y" | "Z")
                    && positive(&g["length_nm"]),
                "请核对轴向和中心坐标，轴长必须大于 0",
            )?;
            if n["kind"] == "cylinder" {
                check(positive(&g["diameter_nm"]), "直径必须大于 0")
            } else {
                let d = num(&g["outer_diameter_nm"]);
                check(positive(&g["outer_diameter_nm"]), "外径必须大于 0")?;
                if !positive(&g["wall_nm"]) || 2. * num(&g["wall_nm"]) >= d {
                    return Err(format!(
                        "管壁需大于 0 且小于 {} nm。当前输入会使管壁或内腔消失，已保留原值。",
                        d * 0.5
                    ));
                }
                Ok(())
            }
        }
        "boolean" => check(
            matches!(string(&g["op"]), "union" | "intersection" | "difference")
                && vector(&g["operands"], 2, valid_id)
                && g["operands"][0] != g["operands"][1],
            "请为并、差或交指定两个不同实体",
        ),
        "mesh" => {
            let path = string(&g["path"]);
            let sha = string(&g["sha256"]);
            check(
                !path
                    .split('/')
                    .any(|p| matches!(p, "" | "." | "..") || p.contains(['\\', ':']))
                    && sha.len() == 64
                    && sha.bytes().all(|b| b.is_ascii_hexdigit()),
                "网格需要工程内相对路径和 SHA-256 摘要",
            )?;
            check(
                (unit(&g["unit"])
                    || g["unit_basis"] == "metadata" && g.get("unit").is_some_and(Value::is_null))
                    && (g["unit_basis"] != "metadata"
                        || matches!(
                            path.rsplit('.')
                                .next()
                                .unwrap_or("")
                                .to_ascii_lowercase()
                                .as_str(),
                            "step" | "stp"
                        ))
                    && ["chord_nm", "min_wall_nm"]
                        .into_iter()
                        .all(|k| g.get(k).is_none_or(positive))
                    && matches!(string(&g["unit_basis"]), "explicit" | "metadata")
                    && matches!(string(&g["up"]), "+X" | "-X" | "+Y" | "-Y" | "+Z" | "-Z")
                    && matches!(string(&g["handedness"]), "right" | "left")
                    && g["object_index"].is_u64(),
                "请重新导入并确认单位、坐标轴和对象序号",
            )
        }
        _ => Err("不支持的几何体类型".into()),
    }
}

// Check group and boolean dependencies in one graph. Avoid unbounded recursion on external files.
fn hierarchy(nodes: &[Value]) -> Result<(), String> {
    let lookup: HashMap<_, _> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (string(&n["id"]), i))
        .collect();
    check(lookup.len() == nodes.len(), "几何对象 ID 重复")?;
    let mut incoming = vec![0usize; nodes.len()];
    let mut dependents = vec![Vec::new(); nodes.len()];
    for (i, n) in nodes.iter().enumerate() {
        let mut edge = |v: &Value, group: bool| -> Result<(), String> {
            let j = *lookup
                .get(string(v))
                .ok_or_else(|| format!("{} 引用了不存在的对象", label(n)))?;
            check(
                (nodes[j]["kind"] == "group") == group,
                "父节点必须为组，布尔操作数必须为实体",
            )?;
            incoming[i] += 1;
            dependents[j].push(i);
            Ok(())
        };
        if !n["parent"].is_null() {
            edge(&n["parent"], true)?;
        }
        if n["kind"] == "boolean" {
            for operand in n["geometry"]["operands"].as_array().unwrap() {
                edge(operand, false)?;
            }
        }
    }
    let mut ready: Vec<usize> = (0..nodes.len()).filter(|&i| incoming[i] == 0).collect();
    let mut done = 0;
    let mut group_depth = vec![0usize; nodes.len()];
    let mut csg_depth = vec![0usize; nodes.len()];
    while let Some(i) = ready.pop() {
        done += 1;
        for &j in &dependents[i] {
            if nodes[i]["kind"] == "group" {
                group_depth[j] = group_depth[i] + 1;
                check(group_depth[j] < 64, "分组层级超过 64，请减少嵌套层数")?;
            } else {
                csg_depth[j] = csg_depth[j].max(csg_depth[i] + 1);
                check(csg_depth[j] <= 32, "布尔表达式层级超过 32，请拆分后操作")?;
            }
            incoming[j] -= 1;
            if incoming[j] == 0 {
                ready.push(j)
            }
        }
    }
    check(
        done == nodes.len(),
        "分组或布尔表达式存在循环，请选择其他对象",
    )
}

fn physics(s: &Value) -> Result<(), String> {
    let p = &s["physics"];
    keys(p, "schema grid boundary source monitors steps optimized")?;
    check(
        p["schema"] == "tube-physics/2.0" && p["optimized"] == false,
        "仅支持 tube-physics/2.0 常规推进",
    )?;
    let grid = &p["grid"];
    keys(grid, "origin_nm shape pitch_nm courant x_order x_closure")?;
    check(
        grid["x_order"] == 2 && grid["x_closure"] == "legacy" && grid["courant"] == 0.9,
        "本版支持二阶 legacy 和 Courant 0.9",
    )?;
    check(
        triple(&grid["origin_nm"]) && vector(&grid["pitch_nm"], 3, positive),
        "请输入有限原点坐标和正网格间距",
    )?;
    check(
        vector(&grid["shape"], 3, |v| {
            v.as_u64().is_some_and(|k| k >= 2 && k <= i32::MAX as u64)
        }),
        "各轴至少需要 2 个网格",
    )?;
    let n = shape(s);
    check(
        (0..3).all(|i| {
            let lo = num(&grid["origin_nm"][i]);
            let pitch = num(&grid["pitch_nm"][i]);
            let hi = lo + pitch * n[i] as f64;
            hi.is_finite() && lo + pitch > lo && hi > lo + pitch * (n[i] - 1) as f64
        }),
        "坐标范围超出数值分辨能力，请核对原点和格距的单位",
    )?;
    check(
        n.iter()
            .try_fold(1usize, |a, b| a.checked_mul(*b))
            .and_then(|v| v.checked_mul(24))
            .is_some(),
        "网格规模超过寻址范围，请减少各轴格数",
    )?;
    check(
        p["steps"].as_u64().is_some_and(|u| u > 0),
        "时间步数需要为正整数",
    )?;
    let b = &p["boundary"];
    keys(b, "cpml_cells order target alpha_hz")?;
    let cp = &b["cpml_cells"];
    check(
        vector(cp, 3, Value::is_u64)
            && (0..3).all(|i| cp[i].as_u64().unwrap() < n[i].div_ceil(2) as u64),
        "每轴两侧 CPML 总厚度应小于该轴格数。填 0 表示周期边界",
    )?;
    check(
        b["order"].as_u64().is_some_and(|u| u > 0)
            && positive(&b["target"])
            && num(&b["target"]) < 1.
            && number(&b["alpha_hz"])
            && num(&b["alpha_hz"]) >= 0.,
        "请检查 CPML 阶数、反射目标和衰减",
    )?;
    let src = &p["source"];
    let strength = match string(&src["kind"]) {
        "soft_point" => "amplitude_v_m",
        "electric_dipole" => "moment_cm",
        _ => return Err("仅支持电偶极与高斯软点源".into()),
    };
    keys(
        src,
        &format!("kind component ijk {strength} center_step sigma_steps frequency_hz"),
    )?;
    check(
        matches!(string(&src["component"]), "Ex" | "Ey" | "Ez")
            && positive(&src["frequency_hz"])
            && number(&src[strength])
            && (strength != "moment_cm" || num(&src[strength]) != 0.)
            && positive(&src["sigma_steps"])
            && number(&src["center_step"])
            && num(&src["center_step"]) >= 0.,
        "请检查点激励的分量、频率、脉冲宽度和幅值",
    )?;
    check(
        vector(&src["ijk"], 3, Value::is_u64)
            && (0..3).all(|i| num(&src["ijk"][i]) < (n[i] as f64)),
        "点激励超出计算域，请移动激励或增大格数",
    )?;
    let mut ids = HashSet::new();
    for m in array(&p["monitors"], "监视面")? {
        keys(m, "id kind axis region frequencies_hz")?;
        check(
            valid_monitor_id(&m["id"], false),
            "监视面 ID 须以英文字母开头，限 64 个英文字母、数字、_ 或 -。请避开 AUX、CON、PRN、NUL、COM1–9 和 LPT1–9。",
        )?;
        check(
            ids.insert(string(&m["id"]).to_ascii_lowercase()),
            "监视面 ID 重复，大小写视为相同。",
        )?;
        let r = &m["region"];
        check(
            m["kind"] == "spectrum"
                && m["axis"].as_u64().is_some_and(|a| a < 3)
                && vector(r, 3, |v| vector(v, 3, Value::is_u64)),
            "需要有效的频谱面、法向和三轴采样范围",
        )?;
        for i in 0..3 {
            let (lo, hi) = (num(&r[i][0]), num(&r[i][1]));
            check(
                hi <= n[i] as f64 && lo < hi && r[i][2] == 1 && (m["axis"] != i || hi == lo + 1.),
                "监视面范围无效。请按左闭右开设置，步距为 1，法向仅占一格。",
            )?;
        }
        let hz = array(&m["frequencies_hz"], "频率")?;
        check(
            !hz.is_empty() && hz.iter().all(positive),
            "监视面需要至少一个正频率",
        )?;
    }
    Ok(())
}

/// Structural checks for editable drafts. The geometry service owns topology, grid sampling,
/// boundary clearance, missing material and device budget checks before a solve.
pub fn validate(scene: &Value) -> Result<(), String> {
    check(
        scene["schema"] == "tube-scene/2.0",
        "只支持 tube-scene/2.0 工程",
    )?;
    keys(
        scene,
        "schema id revision display_unit note materials background nodes assembly physics optics",
    )?;
    if let Some(import) = scene.get("optics") {
        crate::optics::validate(import)?;
    }
    check(
        valid_id(&scene["id"]) && scene["revision"].is_u64(),
        "工程 ID 或修订号无效",
    )?;
    check(
        unit(&scene["display_unit"]),
        "长度单位请选择 nm、μm、mm 或 m",
    )?;
    let mut materials = HashSet::new();
    for m in array(&scene["materials"], "材料")? {
        keys(m, "id eps_r name color")?;
        check(
            valid_id(&m["id"]) && materials.insert(string(&m["id"])),
            "材料 ID 重复或无效",
        )?;
        check(
            number(&m["eps_r"]) && num(&m["eps_r"]) >= 1.,
            "相对介电常数必须为不小于 1 的实数",
        )?;
    }
    check(
        materials.contains(string(&scene["background"])),
        "请从已有材料中指定背景介质",
    )?;
    let nodes = array(&scene["nodes"], "场景对象")?;
    check(
        nodes.len() <= 512,
        "每个工程最多 512 个节点，请分组拆分工程",
    )?;
    for n in nodes {
        check(
            valid_id(&n["id"]),
            "对象 ID 需要以字母开头，最多 64 个英文字符、数字、短横线或下划线",
        )?;
        check(
            n["material"].is_null() || materials.contains(string(&n["material"])),
            "对象引用了未知材料",
        )?;
        node(n).map_err(|e| format!("{} · {e}", label(n)))?;
    }
    hierarchy(nodes)?;
    let a = &scene["assembly"];
    if !a.is_null() {
        keys(a, "turns top_clad_nm external_gap_nm interfilm_gap_nm")?;
        check(
            positive(&a["top_clad_nm"])
                && number(&a["external_gap_nm"])
                && num(&a["external_gap_nm"]) >= 0.
                && a["turns"] == 1
                && a.get("interfilm_gap_nm").is_some_and(Value::is_null),
            "单圈示例中，上包层应为正厚度，外部间隙非负，卷膜间隙需留空",
        )?;
    }
    physics(scene)
}
