use super::*;

fn sample() -> Value {
    serde_json::from_str(include_str!("../../../spec/fixtures/editable.json")).unwrap()
}

#[test]
fn convert_only_compatible_units() {
    assert_eq!(parse_value("0.25 μm", "nm", false), Some(250.));
    assert_eq!(parse_value("−320 nm", "μm", false), Some(-0.32));
    assert_eq!(parse_value("1.6e6 GHz", "THz", false), Some(1600.));
    assert_eq!(parse_value("150 Hz", "μm", false), None);
    assert_eq!(parse_value("1e999", "nm", false), None);
    assert_eq!(parse_value("2.5", "", true), None);
    let scaled = parse_value("1.95e-30 C·m", "10^-30 C·m", false).unwrap();
    assert!((scaled - 1.95).abs() < 1e-14);
    assert_eq!(parse_value("1 V/m", "10⁻³⁰ C·m", false), None);
}

#[test]
fn clone_group_and_remove_only_the_copy() {
    let mut s = sample();
    let original = s.clone();
    let mut selected = "bus".into();
    apply(&mut s, &mut selected, "duplicate").unwrap();
    assert_ne!(selected, "bus");
    let nodes = s["nodes"].as_array().unwrap();
    assert_eq!(nodes.iter().filter(|n| n["parent"] == selected).count(), 3);
    apply(&mut s, &mut selected, "delete").unwrap();
    assert_eq!(s, original);
    apply(&mut s, &mut selected, "waveguide").unwrap();
    let nodes = s["nodes"].as_array().unwrap();
    assert_eq!(
        nodes
            .iter()
            .filter(|n| n["parent"] == selected && n["kind"] == "box")
            .count(),
        3
    );
}

#[test]
fn boolean_order_and_transactional_errors() {
    let mut s = sample();
    let mut k = String::new();
    apply(&mut s, &mut k, "box").unwrap();
    let b = k.clone();
    apply(&mut s, &mut k, "cylinder").unwrap();
    let c = k.clone();
    for action in ["union", "difference", "intersection"] {
        k = b.clone();
        apply(&mut s, &mut k, &format!("{action}:{c}")).unwrap();
        let j = index(&s, &k).unwrap();
        assert_eq!(
            s["nodes"][j]["geometry"],
            json!({"op":action,"operands":[b,c]})
        );
        let original = s.clone();
        let mut child = b.clone();
        assert!(apply(&mut s, &mut child, "delete").is_err());
        assert_eq!((child, s.clone()), (b.clone(), original));
        s["nodes"][j]["geometry"]["operands"][0] = json!(k);
        assert!(validate(&s).is_err());
        s["nodes"][j]["geometry"]["operands"][0] = json!(b);
        apply(&mut s, &mut k, "delete").unwrap()
    }
    apply(&mut s, &mut k, "hollow_tube").unwrap();
    apply(&mut s, &mut k, "hide").unwrap();
    let n = &s["nodes"][index(&s, &k).unwrap()];
    assert_eq!(n["visible"], false);
    assert_eq!(n["enabled"], true);
    assert!(n["material"].is_null());
    assert!(s["assembly"].is_object());
}

#[test]
fn assembly_geometry_and_inner_diameter() {
    let mut s = sample();
    s["assembly"]["top_clad_nm"] = json!(125);
    s["assembly"]["external_gap_nm"] = json!(150);
    align(&mut s).unwrap();
    let cap = index(&s, "cap").unwrap();
    let tube = index(&s, "tube").unwrap();
    assert_eq!(num(&s["nodes"][cap]["geometry"]["hi_nm"][2]), 725.);
    assert_eq!(num(&s["nodes"][tube]["geometry"]["center_nm"][2]), 1475.);
    assert_eq!(s["assembly"]["interfilm_gap_nm"], Value::Null);
    s["nodes"][tube]["geometry"]["wall_nm"] = json!(250);
    validate(&s).unwrap();
    let g = &s["nodes"][tube]["geometry"];
    assert_eq!(
        Units::from_scene(&s).text(num(&g["outer_diameter_nm"]) - 2. * num(&g["wall_nm"])),
        "0.7 μm"
    );
    s["nodes"][tube]["geometry"]["wall_nm"] = json!(650);
    assert!(validate(&s).unwrap_err().contains("600 nm"));
}

#[test]
fn layer_thickness_keeps_external_gap() {
    let mut s = sample();
    let cap = index(&s, "cap").unwrap();
    let core = index(&s, "core").unwrap();
    let tube = index(&s, "tube").unwrap();
    s["nodes"][cap]["geometry"]["hi_nm"][2] = json!(750);
    align_layer(&mut s, "cap").unwrap();
    assert_eq!(num(&s["assembly"]["top_clad_nm"]), 150.);
    assert_eq!(num(&s["nodes"][tube]["geometry"]["center_nm"][2]), 1450.);
    s["nodes"][core]["geometry"]["hi_nm"][2] = json!(625);
    align_layer(&mut s, "core").unwrap();
    assert_eq!(num(&s["nodes"][cap]["geometry"]["lo_nm"][2]), 625.);
    assert_eq!(num(&s["nodes"][cap]["geometry"]["hi_nm"][2]), 775.);
    assert_eq!(num(&s["nodes"][tube]["geometry"]["center_nm"][2]), 1475.);
    assert_eq!(num(&s["assembly"]["external_gap_nm"]), 100.);
    validate(&s).unwrap();
}

#[test]
fn place_and_duplicate_physics_objects() {
    let mut s = sample();
    let mut id = String::new();
    apply(&mut s, &mut id, "monitor").unwrap();
    assert_eq!(id, "@monitor:1");
    place(&mut s, &id, [46, 8, 8]).unwrap();
    place(&mut s, "@source", [30, 17, 13]).unwrap();
    assert_eq!(s["physics"]["source"]["ijk"], json!([30, 17, 13]));
    assert_eq!(s["physics"]["monitors"][1]["region"][0], json!([46, 47, 1]));
    let saved = s.clone();
    assert!(place(&mut s, &id, [64, 8, 8]).is_err());
    assert!(place(&mut s, "@source", [1, 8, 8]).is_err());
    assert_eq!(s, saved);
    apply(&mut s, &mut id, "duplicate").unwrap();
    assert_eq!(id, "@monitor:2");
    apply(&mut s, &mut id, "delete").unwrap();
    assert_eq!(s, saved);
}

#[test]
fn reject_corrupt_structure_and_accept_stp_metadata() {
    let mut import: Value =
        serde_json::from_str(include_str!("../../../spec/fixtures/imported.json")).unwrap();
    validate(&import).unwrap();
    let i = index(&import, "tube").unwrap();
    import["nodes"][i]["geometry"]["unit_basis"] = json!("metadata");
    import["nodes"][i]["geometry"]["unit"] = Value::Null;
    import["nodes"][i]["geometry"]["path"] = json!("source.stp");
    validate(&import).unwrap();
    import["nodes"][i]["geometry"]["path"] = json!("../outside.obj");
    assert!(validate(&import).is_err());
    for (path, bad) in [
        ("/nodes/0/parent", json!("bus")),
        ("/nodes/1/geometry/lo_nm", json!([0, 1])),
        ("/nodes/2/id", json!("base")),
        ("/nodes/2/transform/rotation_xyzw", json!([0, 0, 0, 0])),
        ("/nodes/2/transform/scale", json!([1, -1, 1])),
        ("/materials/0/eps_r", json!(0.1)),
        ("/physics/boundary/cpml_cells", json!([32, 0, 0])),
        ("/physics/source/ijk", json!([64, 2, 3])),
        ("/physics/monitors/0/axis", json!(5)),
        ("/physics/monitors/0/region/0", json!([10, 15, 1])),
    ] {
        let mut s = sample();
        *s.pointer_mut(path).unwrap() = bad;
        assert!(validate(&s).is_err(), "{path}");
    }
}

#[test]
fn quaternion_preserves_rotation_at_poles() {
    for deg in [
        [0., 0., 0.],
        [20., 30., 70.],
        [38., 90., 70.],
        [-23., -90., 130.],
        [177., 165., 20.],
    ] {
        let q = quaternion(&json!(deg));
        let reconstructed = quaternion(&angles(&q));
        let dot = (0..4)
            .map(|i| num(&q[i]) * num(&reconstructed[i]))
            .sum::<f64>();
        assert!(
            (dot.abs() - 1.).abs() < 1e-10,
            "{deg:?} {q} {reconstructed}"
        );
    }
}

#[test]
fn idle_inspector_does_not_dirty_snapshot() {
    let mut editor = Editor::default();
    let ctx = egui::Context::default();
    crate::theme::init(&ctx);
    for key in [
        "tube",
        "cap",
        "core",
        "bus",
        "@assembly",
        "@grid",
        "@boundary",
        "@source",
        "@monitor:0",
        "@materials",
    ] {
        let mut s = sample();
        let before = s.clone();
        let mut k = String::from(key);
        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(260., 960.),
                )),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let width = ui.available_width();
                    editor.properties(ui, &mut s, &mut k).unwrap();
                    assert!(
                        ui.min_size().x <= width + 1.,
                        "{key} min width = {} > {width}",
                        ui.min_size().x
                    );
                });
            });
        }
        assert_eq!(before, s, "{key}");
    }
}

#[test]
fn keyboard_edit_wall_and_linked_gap() {
    use egui::{Event, Key, Modifiers, PointerButton};
    let ctx = egui::Context::default();
    crate::theme::init(&ctx);
    let mut editor = Editor::default();
    let mut key = String::from("tube");
    let mut s = sample();
    let mut frame = |events: Vec<Event>| {
        let input = egui::RawInput {
            events,
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(300., 1000.),
            )),
            ..Default::default()
        };
        ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                editor.properties(ui, &mut s, &mut key).unwrap();
            });
        })
    };
    let _ = frame(vec![]);
    for (prior, value) in [("200 nm", "0.25 um"), ("100 nm", "125")] {
        let drawn = frame(vec![]);
        let pos = drawn
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == prior => {
                    Some(t.pos + t.galley.size() * 0.5)
                }
                _ => None,
            })
            .expect("currently displayed dimension");
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(vec![Event::PointerMoved(pos), button(true)]);
        frame(vec![button(false)]);
        frame(vec![]);
        frame(vec![Event::Text(value.into())]);
        frame(vec![Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }]);
        frame(vec![Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: Modifiers::NONE,
        }]);
    }
    let g = &s["nodes"][index(&s, "tube").unwrap()]["geometry"];
    assert_eq!(num(&g["wall_nm"]), 250.);
    assert_eq!(num(&s["assembly"]["external_gap_nm"]), 125.);
    assert_eq!(num(&g["center_nm"][2]), 1425.);
}
