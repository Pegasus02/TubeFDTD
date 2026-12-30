use super::*;
use serde_json::json;

fn demo() -> Value {
    serde_json::from_str(include_str!("../../../spec/fixtures/editable.json")).unwrap()
}

// The original grouped-csg counterexample is reconstructed here so tests
// remain runnable from a source package without the reviewer's workspace.
fn group(id: &str, x: i32, y: i32) -> Value {
    json!({"id":id,"kind":"group","transform":{"translation_nm":[x,y,0]}})
}
fn block(id: &str, parent: &str, lo: [i32; 3], hi: [i32; 3]) -> Value {
    json!({"id":id,"parent":parent,"kind":"box","geometry":{"lo_nm":lo,"hi_nm":hi}})
}
fn operation(id: &str, parent: &str, op: &str, operands: [&str; 2], x: i32) -> Value {
    json!({"id":id,"parent":parent,"kind":"boolean","geometry":{"op":op,"operands":operands},
           "transform":{"translation_nm":[x,0,0]}})
}

// Exercise the actual ray-crossing raster and egui picking buffer. The 3D
// camera looks down -Y. The test hole goes through Z and has a front wall.
fn verify_csg(nodes: Vec<Value>, id: &str, lo: [f64; 3], hi: [f64; 3], hole: bool) {
    let mut scene = demo();
    scene["nodes"] = Value::Array(nodes);
    let d = Domain::new(&scene);
    let model = Model::new(&scene, &HashMap::new());
    assert!(model.issues.is_empty(), "{:?}", model.issues);
    assert_eq!(model.objects.len(), 1);
    let object = &model.objects[0];
    assert_eq!(object.id, id);
    for b in [object.bounds, model.bounds] {
        for i in 0..3 {
            assert!((b.lo[i] - lo[i]).abs() < 1e-8, "lo {:?}", b.lo);
            assert!((b.hi[i] - hi[i]).abs() < 1e-8, "hi {:?}", b.hi);
        }
    }
    let ctx = egui::Context::default();
    for mode in [0, 1, 2, 3] {
        let mut cam = camera(d, mode);
        let [u, v, k] = plane(mode).unwrap_or([0, 2, 1]);
        // XY section index 14 from the acceptance case. The other sections
        // cross the middle of the solid and, for the nested cut, its opening.
        cam.center.0[k] = if k == 2 { 700. } else { (lo[k] + hi[k]) * 0.5 };
        let raster = Raster::new(&model, cam, rect(), 1., id);
        assert!(raster.issue.is_none());
        assert!(raster.data.contains(&BLUE));
        let rendered = Rendered::new(&ctx, 0, raster);
        for i in 0..d.n[u] {
            for j in 0..d.n[v] {
                let mut point = cam.center;
                point.0[u] = (i as f64 + 0.5) * 50.;
                point.0[v] = (j as f64 + 0.5) * 50.;
                let inside = (0..3).all(|axis| (lo[axis]..hi[axis]).contains(&point[axis]));
                let cut = mode != 0
                    && hole
                    && (1200.0..1600.0).contains(&point[0])
                    && (700.0..900.0).contains(&point[1]);
                let picked = rendered
                    .pick(&model, rect(), cam.pos(point))
                    .map(|o| o.id.as_str());
                assert_eq!(
                    picked,
                    (inside && !cut).then_some(id),
                    "mode {mode} {point:?}"
                );
            }
        }
    }
}

fn grouped_csg() -> Vec<Value> {
    vec![
        group("shift", 200, 0),
        block("a", "shift", [500, 500, 500], [900, 900, 900]),
        block("b", "shift", [800, 500, 500], [1200, 900, 900]),
        operation("joined", "shift", "union", ["a", "b"], 0),
    ]
}

#[test]
fn csg_applies_shared_parent_translation_once() {
    verify_csg(
        grouped_csg(),
        "joined",
        [700., 500., 500.],
        [1400., 900., 900.],
        false,
    );
}

#[test]
fn csg_all_xy_picks_match_reviewed_center_and_yee_material_buffers() {
    use sha2::{Digest, Sha256};
    // Independent B04 grouped-csg/preview.json. These axis-aligned faces lie
    // on whole-cell boundaries, so all four half-open maps have this digest.
    let accepted = "fb33da5fddb88076db9c30dc22b86bce851ec200482a48fa2edab675aa7d9d9e";
    let mut scene = demo();
    scene["nodes"] = Value::Array(grouped_csg());
    let d = Domain::new(&scene);
    assert_eq!(d.n, [64, 40, 48]);
    let model = Model::new(&scene, &HashMap::new());
    let ctx = egui::Context::default();
    let rect = Rect::from_min_size(Pos2::ZERO, vec2(64., 40.));
    let [nx, ny, nz] = d.n;
    // Place the center of each raster pixel on the requested staggered sample.
    // Use the worker's one-sided tie break at faces, accounting for screen Y.
    let bias = V([1., 2f64.sqrt(), 3f64.sqrt()]) * (50. * 2e-6);
    for (name, off) in SAMPLES[1..].iter().zip(OFFSETS) {
        let mut labels = vec![0; nx * ny * nz * 4];
        for k in 0..nz {
            let mut cam = Camera::new(rect, d.bounds(), [0.; 2], plane(1), Vec2::ZERO, 1.);
            cam.center = d.at([nx / 2, ny / 2 - 1, k], off) + V([-25., 25., 0.]) + bias;
            let raster = Raster::new(&model, cam, rect, 1., "joined");
            assert!(raster.issue.is_none());
            let rendered = Rendered::new(&ctx, 0, raster);
            for i in 0..nx {
                for j in 0..ny {
                    let point = d.at([i, j, k], off) + bias;
                    let picked = rendered.pick(&model, rect, cam.pos(point));
                    let label = u32::from(picked.is_some_and(|obj| obj.id == "joined"));
                    let byte = ((i * ny + j) * nz + k) * 4;
                    labels[byte..byte + 4].copy_from_slice(&label.to_le_bytes());
                }
            }
        }
        assert_eq!(format!("{:x}", Sha256::digest(labels)), accepted, "{name}");
    }
}

#[test]
fn csg_cross_group_intersection_clips_to_both_operands() {
    verify_csg(
        vec![
            group("pa", 200, 0),
            group("pb", 100, 100),
            block("a", "pa", [400, 600, 500], [1200, 1200, 1000]),
            block("b", "pb", [800, 300, 400], [1600, 900, 900]),
            operation("both", "pb", "intersection", ["a", "b"], 100),
        ],
        "both",
        [1000., 600., 500.],
        [1500., 1000., 900.],
        false,
    );
}

#[test]
fn csg_nested_difference_moves_operand_and_cutter_in_their_own_frames() {
    let mut inner = group("inner", 100, 0);
    inner["parent"] = json!("outer");
    verify_csg(
        vec![
            group("outer", 100, 0),
            inner,
            block("a", "inner", [500, 500, 500], [1100, 1100, 900]),
            block("b", "inner", [900, 500, 500], [1500, 1100, 900]),
            // The cutter overhangs both end faces. It must not inflate the bounds.
            block("hole", "inner", [900, 700, 400], [1300, 900, 1000]),
            operation("joined", "inner", "union", ["a", "b"], 100),
            operation("cut", "outer", "difference", ["joined", "hole"], 100),
        ],
        "cut",
        [900., 500., 500.],
        [1900., 1100., 900.],
        true,
    );
}

#[test]
fn csg_rotated_and_scaled_group_or_boolean_give_equivalent_positions() {
    let q = std::f64::consts::FRAC_1_SQRT_2;
    for on_parent in [true, false] {
        let mut turn = group("turn", 2100, 100);
        let mut joined = operation("joined", "turn", "union", ["a", "b"], 100);
        let target = if on_parent {
            &mut turn
        } else {
            turn = group("turn", 150, 50);
            joined["transform"]["translation_nm"] = json!([1950, 200, 0]);
            &mut joined
        };
        target["transform"]["rotation_xyzw"] = json!([0., 0., q, q]);
        target["transform"]["scale"] = json!([1.5, 0.75, 1.25]);
        verify_csg(
            vec![
                turn,
                block("a", "turn", [300, 400, 400], [700, 1200, 800]),
                block("b", "turn", [600, 400, 400], [900, 1200, 800]),
                joined,
            ],
            "joined",
            [1200., 700., 500.],
            [1800., 1600., 1000.],
            false,
        );
    }
}

#[test]
fn csg_cross_group_rotations_and_nonuniform_scale_do_not_commute() {
    // P(x,y)=(2000-y,100+2x), B(x,y)=(800-y,x).
    // P B P^-1 on world inputs gives (2050-y/2,2x-2300).
    let q = std::f64::consts::FRAC_1_SQRT_2;
    let mut output = group("output", 2000, 100);
    output["transform"]["rotation_xyzw"] = json!([0., 0., q, q]);
    output["transform"]["scale"] = json!([2, 1, 1]);
    let mut joined = operation("joined", "output", "union", ["a", "b"], 800);
    joined["transform"]["rotation_xyzw"] = json!([0., 0., q, q]);
    verify_csg(
        vec![
            group("left", 100, 0),
            group("right", 200, 0),
            output,
            block("a", "left", [1300, 500, 500], [1550, 1100, 900]),
            block("b", "right", [1350, 500, 500], [1600, 1100, 900]),
            joined,
        ],
        "joined",
        [1500., 500., 500.],
        [1800., 1300., 900.],
        false,
    );
}

#[test]
fn egui_pointer_drives_selection_orbit_pan_zoom_and_placement() {
    use egui::{Event, Modifiers, PointerButton};
    let ctx = egui::Context::default();
    let mut view = View::default();
    let scene = demo();
    let draw = |view: &mut View, sel: &str, events: Vec<Event>| {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(540., 340.))),
            events,
            ..Default::default()
        };
        let mut result = None;
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                result = view.show(ui, &scene, sel, &HashMap::new(), None);
            });
        });
        result
    };
    let click = |pos, button, pressed| Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: Modifiers::default(),
    };
    let primary = PointerButton::Primary;
    let secondary = PointerButton::Secondary;
    let pos = pos2(280., 110.);
    draw(&mut view, "core", vec![]);
    assert_eq!(
        draw(
            &mut view,
            "core",
            vec![
                Event::PointerMoved(pos),
                click(pos, primary, true),
                click(pos, primary, false)
            ]
        ),
        Some(Action::Select("tube".into()))
    );
    for b in [primary, secondary] {
        draw(
            &mut view,
            "tube",
            vec![Event::PointerMoved(pos), click(pos, b, true)],
        );
        let target = pos + vec2(30., 13.);
        draw(&mut view, "tube", vec![Event::PointerMoved(target)]);
        draw(&mut view, "tube", vec![click(target, b, false)]);
    }
    assert_ne!(view.orbit, DEFAULT_ORBIT);
    assert!(view.pan.length() > 10.);
    draw(
        &mut view,
        "tube",
        vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., 80.),
            modifiers: Modifiers::default(),
        }],
    );
    assert!(view.zoom > 1.);
    view.reset();
    assert_eq!(view.orbit, DEFAULT_ORBIT);
    assert_eq!(view.pan, Vec2::ZERO);
    assert_eq!(view.zoom, 1.);
    view.section("XZ");
    draw(&mut view, "@source", vec![]);
    let at = pos2(262., 198.);
    let action = draw(
        &mut view,
        "@source",
        vec![
            Event::PointerMoved(at),
            click(at, primary, true),
            click(at, primary, false),
        ],
    );
    assert!(matches!(action, Some(Action::Place([_, 20, _]))));
    let fields = view.cursor.unwrap();
    assert_eq!(action, Some(Action::Place(fields)));
    view.section("YZ");
    draw(&mut view, "@source", vec![]);
    assert_eq!(view.cursor, Some(fields));
}
fn rect() -> Rect {
    Rect::from_min_size(Pos2::ZERO, vec2(320., 240.))
}
fn camera(d: Domain, mode: usize) -> Camera {
    Camera::new(rect(), d.bounds(), [0., 0.], plane(mode), Vec2::ZERO, 1.)
}
fn sample<'a>(m: &'a Model, r: &Raster, c: Camera, p: [f64; 3]) -> Option<&'a str> {
    let q = c.pos(V(p));
    let [w, h] = r.size;
    let i = (q.x as usize).min(w - 1);
    let j = (q.y as usize).min(h - 1);
    m.objects
        .get(r.ids[j * w + i] as usize)
        .map(|o| o.id.as_str())
}

#[test]
fn xz_lumen_wall_gap_and_caps_are_distinct() {
    let mut scene = demo();
    let d = Domain::new(&scene);
    let c = camera(d, 2);
    let mat = |s: &Value, point: [f64; 3]| {
        let m = Model::new(s, &HashMap::new());
        let r = Raster::new(&m, c, rect(), 1., "tube");
        sample(&m, &r, c, point).map(str::to_owned)
    };
    for (z, expected) in [
        (1400., None),
        (900., Some("tube")),
        (750., None),
        (650., Some("cap")),
        (500., Some("core")),
        (300., Some("base")),
    ] {
        assert_eq!(mat(&scene, [1600., 1000., z]).as_deref(), expected);
    }
    assert_eq!(mat(&scene, [1975., 1000., 1400.]), None);
    scene["nodes"][4]["geometry"]["wall_nm"] = json!(250.);
    assert_eq!(mat(&scene, [1975., 1000., 1400.]).as_deref(), Some("tube"));
    scene["nodes"][0]["visible"] = json!(false);
    assert!(mat(&scene, [1600., 1000., 500.]).is_none());
}

#[test]
fn depth_and_selection_follow_the_frontmost_visible_face() {
    let mut scene = demo();
    let mut body = scene["nodes"][2].clone();
    body["id"] = json!("near");
    body["transform"]["translation_nm"] = json!([0, -500, 0]);
    body["priority"] = json!(-1);
    scene["nodes"].as_array_mut().unwrap().push(body);
    let m = Model::new(&scene, &HashMap::new());
    let cam = camera(Domain::new(&scene), 0);
    let r = Raster::new(&m, cam, rect(), 1., "near");
    assert_eq!(sample(&m, &r, cam, [1200., 1000., 500.]), Some("near"));
    assert_eq!(sample(&m, &r, cam, [1600., 1000., 1400.]), None);
    assert!(r.data.contains(&BLUE));
    let ctx = egui::Context::default();
    let view = Rendered::new(&ctx, 1, r);
    assert_eq!(
        view.pick(&m, rect(), cam.pos(V([1200., 1000., 500.])))
            .unwrap()
            .id,
        "near"
    );
}

#[test]
fn csg_occupancy_and_occlusion_agree_in_slice_and_3d() {
    for (op, expected) in [
        ("union", [true, true, true]),
        ("difference", [true, false, false]),
        ("intersection", [false, true, false]),
    ] {
        let scene = json!({
            "physics":{"grid":{"origin_nm":[0,0,0],"pitch_nm":[1,1,1],"shape":[320,240,240]}},
            "nodes":[
                {"id":"a","kind":"box","geometry":{"lo_nm":[40,40,40],"hi_nm":[180,180,180]}},
                {"id":"b","kind":"box","geometry":{"lo_nm":[120,40,40],"hi_nm":[280,180,180]}},
                {"id":"bool","kind":"boolean","geometry":{"op":op,"operands":["a","b"]}}
            ]
        });
        let m = Model::new(&scene, &HashMap::new());
        assert_eq!(m.objects.len(), 1);
        for mode in [0, 1, 2] {
            let c = camera(Domain::new(&scene), mode);
            let r = Raster::new(&m, c, rect(), 1., "bool");
            assert_eq!(
                [80., 145., 200.].map(|x| sample(&m, &r, c, [x, 120., 120.]).is_some()),
                expected,
                "{op} plane {mode}"
            );
        }
    }
}

#[test]
fn obj_normalized_mesh_preserves_nested_parent_rotation_scale_and_translation() {
    use std::io::Write;
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(
        b"v 0 0 0\nv 50 0 0\nv 0 50 0\nv 0 0 50\nf 1 2 3\nf 1/1/1 3 4\nf -4 -1 -3\nf 2 4 3\n",
    )
    .unwrap();
    let scene = json!({"nodes":[
        {"id":"group","kind":"group","transform":{"translation_nm":[300,0,0],"rotation_xyzw":[0.,0.,1.,1.]}},
        {"id":"mesh","kind":"mesh","parent":"group","transform":{"scale":[2,1,1],"translation_nm":[10,0,0]}}
    ]});
    let m = Model::new(
        &scene,
        &HashMap::from([("mesh".into(), file.path().to_owned())]),
    );
    assert!(m.issues.is_empty());
    assert_eq!(m.objects[0].pieces[0].len(), 4);
    for (p, expected) in [
        (m.bounds.lo, V([250., 10., 0.])),
        (m.bounds.hi, V([300., 110., 50.])),
    ] {
        assert!((p - expected).dot(p - expected) < 1e-16);
    }
}

#[test]
fn camera_roundtrip_and_actual_yee_xyz_order() {
    let d = Domain::new(&demo());
    for mode in 1..4 {
        let c = camera(d, mode);
        let [u, v, k] = plane(mode).unwrap();
        let mut p = d.bounds().center();
        p.0[u] += 150.;
        p.0[v] -= 100.;
        let q = c.world(c.pos(p));
        assert_eq!(q, p);
        assert_eq!(q[k], d.bounds().center()[k]);
        assert_eq!(d.index(q), Some(q.0.map(|x| (x / 50.) as usize)));
    }
    let g = Grid {
        shape: [3, 4, 5],
        materials: vec!["air".into(), "wall".into()],
        data: std::array::from_fn(|mode| {
            let mut a = vec![0; 60];
            a[(2 * 4 + 1) * 5 + mode] = 1;
            a
        }),
    };
    for k in 0..4 {
        assert_eq!(material_id(&g, k, [2, 1, k]), Some("wall"));
        assert_eq!(material_id(&g, k, [1, 2, k]), Some("air"));
        assert_eq!(material_id(&g, k, [2, 1, 5]), None);
    }
    assert_eq!(d.at([12, 19, 10], OFFSETS[2]), V([600., 975., 500.]));
}

#[test]
fn plane_exactly_on_box_face_uses_positive_limit() {
    let s = demo();
    let d = Domain::new(&s);
    let m = Model::new(&s, &HashMap::new());
    for (z, id) in [
        (200., Some("base")),
        (400., Some("core")),
        (600., Some("cap")),
        (700., None),
    ] {
        let mut c = camera(d, 1);
        c.center.0[2] = z;
        let r = Raster::new(&m, c, rect(), 1., "");
        assert_eq!(sample(&m, &r, c, [1600., 1000., z]), id);
    }
}

#[test]
fn shared_tube_obj_preview_is_hollow_and_matches_probe_locations() {
    // Reproduce only the fixture's explicit μm → nm conversion here. In the
    // application the local converter provides this normalized mesh.
    use std::io::Write;
    let mut obj = tempfile::NamedTempFile::new().unwrap();
    for line in include_str!("../../../spec/fixtures/tube.obj").lines() {
        if let Some(coords) = line.strip_prefix("v ") {
            let p = coords
                .split_whitespace()
                .map(|n| n.parse::<f64>().unwrap() * 1000.)
                .collect::<Vec<_>>();
            writeln!(obj, "v {} {} {}", p[0], p[1], p[2]).unwrap();
        } else {
            writeln!(obj, "{line}").unwrap();
        }
    }
    let mut scene: Value =
        serde_json::from_str(include_str!("../../../spec/fixtures/imported.json")).unwrap();
    scene["nodes"]
        .as_array_mut()
        .unwrap()
        .retain(|n| n["id"] == "tube");
    let model = Model::new(
        &scene,
        &HashMap::from([("tube".into(), obj.path().to_owned())]),
    );
    assert!(model.issues.is_empty());
    assert_eq!(model.objects[0].pieces[0].len(), 1024);
    let domain = Domain::new(&scene);
    let probes: Value =
        serde_json::from_str(include_str!("../../../spec/fixtures/geometry.json")).unwrap();
    for p in probes["probes"].as_array().unwrap() {
        let idx = std::array::from_fn(|i| p["ijk"][i].as_u64().unwrap() as usize);
        let loc = domain.at(idx, OFFSETS[0]);
        let mut c = camera(domain, 2);
        c.center.0[1] = loc[1];
        let r = Raster::new(&model, c, rect(), 1., "");
        assert_eq!(
            sample(&model, &r, c, loc.0).is_some(),
            p["inside"] == "tube.obj",
            "{}",
            p["name"]
        );
    }
}
