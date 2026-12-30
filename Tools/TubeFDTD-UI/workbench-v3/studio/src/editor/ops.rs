use super::*;
use std::collections::{HashMap, HashSet};

pub(super) fn index(s: &Value, id: &str) -> Option<usize> {
    s["nodes"].as_array()?.iter().position(|n| n["id"] == id)
}

pub(super) fn next_id<'a>(prefix: &str, values: impl Iterator<Item = &'a Value>) -> String {
    let ids: HashSet<_> = values.map(|v| string(&v["id"])).collect();
    (1..=ids.len() + 1)
        .map(|n| format!("{prefix}{n}"))
        .find(|id| !ids.contains(id.as_str()))
        .unwrap()
}

fn identity() -> Value {
    json!({"translation_nm":[0,0,0],"rotation_xyzw":[0,0,0,1],"scale":[1,1,1]})
}

fn add(
    s: &mut Value,
    prefix: &str,
    kind: &str,
    geometry: Value,
    parent: Value,
    material: Value,
) -> String {
    let nodes = s["nodes"].as_array_mut().unwrap();
    let id = next_id(prefix, nodes.iter());
    let priority = nodes
        .iter()
        .filter_map(|n| n["priority"].as_i64())
        .max()
        .unwrap_or(0)
        .saturating_add(10);
    nodes.push(json!({"id":id,"parent":parent,"kind":kind,"material":material,
        "priority":priority,"visible":true,"enabled":true,"transform":identity(),"geometry":geometry}));
    id
}

fn descendants(s: &Value, id: &str) -> HashSet<String> {
    let mut ids = HashSet::from([id.to_string()]);
    loop {
        let before = ids.len();
        for n in s["nodes"].as_array().unwrap() {
            if ids.contains(string(&n["parent"])) {
                ids.insert(string(&n["id"]).into());
            }
        }
        if ids.len() == before {
            return ids;
        }
    }
}

fn duplicate(s: &mut Value, id: &str) -> String {
    let copy = descendants(s, id);
    let nodes = s["nodes"].as_array_mut().unwrap();
    let start = nodes.len();
    let mut rename = HashMap::new();
    for i in 0..start {
        let old = string(&nodes[i]["id"]).to_owned();
        if !copy.contains(&old) {
            continue;
        }
        let new = next_id("copy", nodes.iter());
        let mut n = nodes[i].clone();
        if old == id {
            n["name"] = json!(format!(
                "{} · 副本 {}",
                label(&n).chars().take(24).collect::<String>(),
                new.trim_start_matches("copy")
            ));
        }
        n["id"] = json!(new);
        if old == id {
            n["visible"] = json!(true);
        }
        nodes.push(n);
        rename.insert(old, new);
    }
    // Group copies have independent children, including internal CSG references.
    for n in &mut nodes[start..] {
        if let Some(new) = rename.get(string(&n["parent"])) {
            n["parent"] = json!(new);
        }
        if let Some(ops) = n["geometry"]
            .get_mut("operands")
            .and_then(Value::as_array_mut)
        {
            for operand in ops {
                if let Some(new) = rename.get(string(operand)) {
                    *operand = json!(new);
                }
            }
        }
    }
    rename[id].clone()
}

fn remove(s: &mut Value, id: &str) -> Result<(), String> {
    let all = descendants(s, id);
    for n in s["nodes"].as_array().unwrap() {
        if !all.contains(string(&n["id"]))
            && n["geometry"]["operands"]
                .as_array()
                .is_some_and(|ops| ops.iter().any(|v| all.contains(string(v))))
        {
            return Err(format!(
                "仍被 {} 引用。请先删除布尔结果，原实体会恢复。",
                label(n)
            ));
        }
    }
    if all.iter().any(|key| reference(key)) {
        release(s);
    }
    s["nodes"]
        .as_array_mut()
        .unwrap()
        .retain(|n| !all.contains(string(&n["id"])));
    Ok(())
}

pub(super) fn reference(id: &str) -> bool {
    matches!(id, "tube" | "base" | "bus" | "core" | "cap")
}

pub(super) fn release(s: &mut Value) {
    s.as_object_mut().unwrap().remove("assembly");
}

pub(super) fn monitor_id(key: &str) -> Option<usize> {
    key.strip_prefix("@monitor:")?.parse().ok()
}

pub(super) fn shape(s: &Value) -> [usize; 3] {
    std::array::from_fn(|i| s["physics"]["grid"]["shape"][i].as_u64().unwrap_or(0) as usize)
}

pub(super) fn region(s: &Value, axis: usize) -> Value {
    let n = shape(s);
    let ranges: [_; 3] = std::array::from_fn(|i| {
        if i == axis {
            return [n[i] / 2, n[i] / 2 + 1, 1];
        }
        let m = s["physics"]["boundary"]["cpml_cells"][i]
            .as_u64()
            .unwrap_or(0) as usize;
        [m, n[i].saturating_sub(m.max(1)).max(m + 1), 1]
    });
    json!(ranges)
}

fn create(s: &mut Value, op: &str) -> Result<String, String> {
    let grid = &s["physics"]["grid"];
    let extent: [f64; 3] =
        std::array::from_fn(|i| num(&grid["pitch_nm"][i]) * num(&grid["shape"][i]));
    let center: [f64; 3] = std::array::from_fn(|i| num(&grid["origin_nm"][i]) + extent[i] * 0.5);
    let d = extent.into_iter().fold(f64::INFINITY, f64::min) * 0.3;
    let mat = |id: &str| {
        s["materials"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == id)
            .map(|m| m["id"].clone())
            .unwrap_or_default()
    };
    let (nitride, oxide) = (mat("nitride"), mat("oxide"));
    // Primitives are centred inside the current domain. Material starts unassigned.
    let geom = match op {
        "box" => json!({"lo_nm":center.map(|v|v-d*0.5),"hi_nm":center.map(|v|v+d*0.5)}),
        "cylinder" => json!({"center_nm":center,"axis":"Z","length_nm":d,"diameter_nm":d}),
        "hollow_tube" => {
            json!({"center_nm":center,"axis":"Y","length_nm":d,"outer_diameter_nm":d,"wall_nm":d/6.})
        }
        "group" => json!({}),
        "waveguide" => {
            let id = add(s, "guide", "group", json!({}), Value::Null, Value::Null);
            for (prefix, halfwidth, lo, hi, material) in [
                ("base", 0.33, -0.5, -0.1, oxide.clone()),
                ("core", 0.15, -0.1, 0.3, nitride),
                ("cap", 0.15, 0.3, 0.5, oxide),
            ] {
                let x = extent[0] * 0.375;
                let y = extent[1] * halfwidth;
                let geo = json!({"lo_nm":[center[0]-x,center[1]-y,center[2]+lo*d],
                    "hi_nm":[center[0]+x,center[1]+y,center[2]+hi*d]});
                add(s, prefix, "box", geo, json!(id), material);
            }
            return Ok(id);
        }
        _ => return Err(format!("未知几何操作 {op}")),
    };
    let prefix = if op == "hollow_tube" { "tube" } else { op };
    Ok(add(s, prefix, op, geom, Value::Null, Value::Null))
}

fn change(s: &mut Value, selected: &mut String, op: &str) -> Result<(), String> {
    if op == "monitor" {
        let next = region(s, 0);
        let hz = s["physics"]["source"]["frequency_hz"].clone();
        let monitors = s["physics"]["monitors"].as_array_mut().unwrap();
        let id = next_id("out", monitors.iter());
        *selected = format!("@monitor:{}", monitors.len());
        monitors
            .push(json!({"id":id,"kind":"spectrum","axis":0,"region":next,"frequencies_hz":[hz]}));
    } else if let Some(i) = monitor_id(selected).filter(|_| matches!(op, "delete" | "duplicate")) {
        let monitors = s["physics"]["monitors"].as_array_mut().unwrap();
        if i >= monitors.len() {
            return Err("请重新选择监视面".into());
        }
        if op == "delete" {
            monitors.remove(i);
            *selected = "@grid".into();
        } else {
            let mut m = monitors[i].clone();
            m["id"] = json!(next_id("out", monitors.iter()));
            *selected = format!("@monitor:{}", monitors.len());
            monitors.push(m);
        }
    } else if let Some((action, right)) = op.split_once(':') {
        if !matches!(action, "union" | "difference" | "intersection") {
            return Err("请选择并、差或交".into());
        }
        let Some((a, b)) = index(s, selected).zip(index(s, right)) else {
            return Err("请先选择两个实体".into());
        };
        if a == b || [a, b].iter().any(|i| s["nodes"][*i]["kind"] == "group") {
            return Err("布尔运算需要两个不同的实体。请从组中选中单个实体。".into());
        }
        if reference(selected) || reference(right) {
            release(s);
        }
        let material = s["nodes"][a]["material"].clone();
        *selected = add(
            s,
            "csg",
            "boolean",
            json!({"op":action,"operands":[selected,right]}),
            Value::Null,
            material,
        );
    } else if matches!(op, "delete" | "hide" | "duplicate") {
        let i = index(s, selected).ok_or("请先在模型树中选中几何对象")?;
        match op {
            "delete" => {
                remove(s, selected)?;
                *selected = "@grid".into();
            }
            "duplicate" => *selected = duplicate(s, selected),
            _ => s["nodes"][i]["visible"] = json!(s["nodes"][i]["visible"] != true),
        }
    } else {
        *selected = create(s, op)?;
    }
    Ok(())
}

/// Scene and selection are committed together. A failed edit leaves both untouched.
pub fn apply(scene: &mut Value, selected: &mut String, op: &str) -> Result<(), String> {
    validate(scene)?;
    let mut draft = scene.clone();
    let mut key = selected.clone();
    change(&mut draft, &mut key, op)?;
    validate(&draft)?;
    *scene = draft;
    *selected = key;
    Ok(())
}

pub fn place(scene: &mut Value, selected: &str, ijk: [usize; 3]) -> Result<(), String> {
    validate(scene)?;
    let n = shape(scene);
    if (0..3).any(|i| ijk[i] >= n[i]) {
        return Err("请在计算域内放置".into());
    }
    let mut draft = scene.clone();
    let cp = vec3(&draft["physics"]["boundary"]["cpml_cells"]).map(|v| v as usize);
    if selected == "@source" {
        if (0..3).any(|a| ijk[a] < cp[a] || ijk[a] >= n[a] - cp[a]) {
            return Err("点激励不能放在吸收层内，请向计算域内部移动".into());
        }
        draft["physics"]["source"]["ijk"] = json!(ijk);
    } else if let Some(i) = monitor_id(selected) {
        let m = draft["physics"]["monitors"]
            .get_mut(i)
            .ok_or("请重新选择监视面")?;
        let a = m["axis"].as_u64().unwrap() as usize;
        if ijk[a] < cp[a] || ijk[a] >= n[a] - cp[a].max(1) {
            return Err("监视面需避开吸收层并保留上邻格，请向内移动".into());
        }
        m["region"][a] = json!([ijk[a], ijk[a] + 1, 1]);
    } else {
        return Err("先选择点激励或监视面，再单击剖面放置".into());
    }
    validate(&draft)?;
    *scene = draft;
    Ok(())
}
