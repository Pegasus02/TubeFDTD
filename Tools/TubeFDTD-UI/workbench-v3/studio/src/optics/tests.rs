use super::*;
use tempfile::tempdir;

#[test]
fn packaged_paths_resolve_without_project_or_current_directory() {
    let t = tempdir().unwrap();
    let base = t.path().join("独立 客户端");
    let win = resource_root(&base.join("bin/TubeFDTD.exe")).unwrap();
    let mac = resource_root(&base.join("TubeFDTD.app/Contents/MacOS/TubeFDTD")).unwrap();
    assert_eq!(win, base);
    assert_eq!(mac, base.join("TubeFDTD.app/Contents/Resources"));
    for (root, windows, name) in [
        (&win, true, "runtime/python.exe"),
        (&mac, false, "runtime/bin/python3"),
    ] {
        assert!(bundled_python(root, windows).unwrap().is_none());
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        assert!(bundled_python(root, windows).is_err());
        std::fs::write(&path, b"layout only").unwrap();
        assert_eq!(bundled_python(root, windows).unwrap().unwrap(), path);
    }
}

// These are editor protocol tests only. The integration test at the end
// consumes the actual CAD export and the production reader.
struct NoCompute;
impl api::Port for NoCompute {
    fn send(&mut self, _: String) -> Result<()> {
        panic!("no worker may receive a request in this test")
    }
    fn poll(&mut self) -> Option<String> {
        None
    }
}
fn studio(root: &Path) -> Studio {
    Studio::new(
        Box::new(NoCompute),
        Options {
            root: root.to_owned(),
            legacy: None,
        },
        false,
    )
}
fn sample() -> Value {
    let mut s = demo();
    let import = json!({"raw":"{}","sha256":sha(b"{}"),"accepted":[],
        "report":[{"id":"axis","level":"approx","object":"a","message":"unit test"},
        {"id":"status","level":"info","object":"b","message":"unit test"}]});
    s["optics"] = import;
    let source = &mut s["physics"]["source"];
    source["kind"] = json!("electric_dipole");
    source.as_object_mut().unwrap().remove("amplitude_v_m");
    source["moment_cm"] = json!(-1.995e-30);
    s
}
#[test]
fn approval_is_explicit_reversible_and_gates_prepare() {
    let dir = tempdir().unwrap();
    let mut a = studio(dir.path());
    a.book.replace(Draft::new(sample()), None);
    assert_eq!(pending(&a.book.draft.scene), 1);
    a.prepare();
    assert!(a.error.contains("近似"));
    let mut dialog = a.optics.review.take().unwrap();
    assert!(dialog.accepted.is_empty());
    dialog.accepted.push(json!("axis"));
    a.accept_review(dialog).unwrap();
    assert!(a.book.dirty);
    assert_eq!(pending(&a.book.draft.scene), 0);
    a.solve.ticket = Some(json!({}));
    a.travel(false);
    assert_eq!(pending(&a.book.draft.scene), 1);
    assert!(a.solve.ticket.is_none());
    a.travel(true);
    assert_eq!(pending(&a.book.draft.scene), 0);
}

#[test]
fn reject_malformed_provenance_and_mixed_source_units() {
    let s = sample();
    editor::validate(&s).unwrap();
    for (pointer, bad) in [
        ("/optics/raw", json!("tampered")),
        ("/optics/accepted", json!(["axis", "axis"])),
        ("/optics/accepted", json!(["status"])),
        ("/optics/report/0/level", json!("block")),
        ("/optics/report/1/id", json!("axis")),
        ("/physics/source/kind", json!("soft_point")),
        ("/physics/source/moment_cm", json!(0)),
    ] {
        let mut changed = s.clone();
        *changed.pointer_mut(pointer).unwrap() = bad;
        assert!(editor::validate(&changed).is_err(), "{pointer}");
    }
    let mut mixed = s;
    mixed["physics"]["source"]["amplitude_v_m"] = json!(1.);
    assert!(editor::validate(&mixed).is_err());
}

#[test]
fn blocked_open_keeps_existing_draft_and_is_never_an_approval() {
    let dir = tempdir().unwrap();
    let mut a = studio(dir.path());
    a.execute(Intent::Demo);
    let saved = a.book.draft.scene.clone();
    let path = dir.path().join("反对称 边界.json");
    std::fs::write(&path, b"{}").unwrap();
    let packet = json!({"scene":null,"report":[{"id":"z","object":"FDTD","level":"block","message":"反对称"}],"objects":[]});
    let dialog = decode(path, b"{}".to_vec(), packet).unwrap();
    assert!(dialog.blocked);
    assert!(a.accept_review(dialog).is_err());
    assert_eq!(a.book.draft.scene, saved);
}

#[test]
fn single_file_save_preserves_edit_precision_and_external_changes() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("新 工程.tubeproj");
    let mut b = Book::default();
    b.replace(Draft::new(sample()), None);
    b.write_single(&path, None).unwrap();
    let snap = b.file.as_ref().unwrap().1.clone();
    assert_eq!(Draft::load(&path).unwrap().scene, b.draft.scene);
    assert!(b.write_single(&path, None).is_err());
    b.draft.scene["physics"]["source"]["moment_cm"] = json!(1.987654321123e-30);
    b.write_single(&path, Some(&snap)).unwrap();
    assert_eq!(Draft::load(&path).unwrap().scene, b.draft.scene);
    assert!(b.write_single(&path, Some(&snap)).is_err());
    std::fs::write(&path, b"external edit").unwrap();
    let last = b.file.as_ref().unwrap().1.clone();
    assert!(b.write_single(&path, Some(&last)).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"external edit");
    b.draft.scene["nodes"][0]["kind"] = json!("mesh");
    assert!(!portable(&b.draft.scene));
}

#[test]
fn numerical_snapshot_must_include_exact_approved_optics() {
    let mut s = sample();
    let pack = |scene: &Value| {
        let raw = scene.to_string();
        json!({"optical_scene":raw,"scene_sha256":sha(raw.as_bytes()),"physics":scene["physics"]})
    };
    assert!(recovered(&pack(&s)).is_err());
    s["optics"]["accepted"] = json!(["axis"]);
    let mut input = pack(&s);
    assert_eq!(recovered(&input).unwrap().unwrap(), s);
    input["physics"]["source"]["moment_cm"] = json!(0.);
    assert!(recovered(&input).is_err());
    input = pack(&s);
    input["optical_scene"] = json!(format!("{} ", s));
    assert!(recovered(&input).is_err());
    input.as_object_mut().unwrap().remove("optical_scene");
    assert!(check_snapshot(&input, s.to_string().as_bytes()).is_err());
    assert!(recovered(&input).unwrap().is_none());
}

#[test]
fn narrow_review_draws_and_only_one_drop_is_accepted() {
    let ctx = Context::default();
    theme::init(&ctx);
    let dir = tempdir().unwrap();
    let mut a = studio(dir.path());
    a.execute(Intent::Demo);
    let raw = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(780., 440.))),
        dropped_files: vec![DroppedFile::default(), DroppedFile::default()],
        ..Default::default()
    };
    let _ = ctx.run(raw, |ctx| a.draw(ctx));
    assert!(a.error.contains("一次拖入"));
    a.book.replace(Draft::new(sample()), None);
    a.review_optics();
    for w in [780., 1366.] {
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(w, 440.))),
            ..Default::default()
        };
        let _ = ctx.run(raw, |ctx| a.draw(ctx));
        assert!(a.optics.review.is_some());
        assert_eq!(pending(&a.book.draft.scene), 1);
    }
}

use super::proof::{click, frame};

#[test]
fn report_clicks_stage_accept_or_cancel_without_changing_engine() {
    let ctx = Context::default();
    theme::init(&ctx);
    let dir = tempdir().unwrap();
    let mut a = studio(dir.path());
    a.solve.target = wire::targets()[1].clone();
    let path = dir.path().join("工作台测试.json");
    std::fs::write(&path, b"{}").unwrap();
    let s = sample();
    let packet = json!({"scene":s,"report":s["optics"]["report"],"objects":[]});
    a.optics.review = Some(decode(path, b"{}".to_vec(), packet).unwrap());
    click(&ctx, &mut a, "打开草稿 →");
    assert_eq!(a.solve.target, wire::targets()[1]);
    assert_eq!(pending(&a.book.draft.scene), 1);
    click(&ctx, &mut a, "兼容报告");
    click(&ctx, &mut a, "接受此近似");
    assert_eq!(
        a.optics.review.as_ref().unwrap().accepted,
        vec![json!("axis")]
    );
    click(&ctx, &mut a, "取消");
    assert_eq!(pending(&a.book.draft.scene), 1);
    click(&ctx, &mut a, "兼容报告");
    click(&ctx, &mut a, "接受此近似");
    click(&ctx, &mut a, "应用选择");
    assert_eq!(pending(&a.book.draft.scene), 0);
    assert_eq!(a.solve.target, wire::targets()[1]);
}

/// Set TUBE_TEST_OPTICS_FILE to a real LSF export, TUBE_TEST_BLOCK_FILE to a
/// blocked export, and TUBE_TEST_OUT to a new directory. These paths are
/// deliberately not compiled into the product or routine test suite.
#[test]
#[ignore = "requires a local export, a blocked example and the installed Python runtime"]
fn real_export_edit_transfer_reopen() {
    let env = |key| PathBuf::from(std::env::var_os(key).unwrap());
    let source = env("TUBE_TEST_OPTICS_FILE");
    let blocked = env("TUBE_TEST_BLOCK_FILE");
    let output = env("TUBE_TEST_OUT");
    let reader = Path::new(env!("CARGO_MANIFEST_DIR")).join("../local/optics.py");
    let open = |p: &Path| {
        let before = read(p, 8 << 20).unwrap();
        let result = inspect(&reader, p).unwrap();
        decode(p.to_path_buf(), before, result).unwrap()
    };
    std::fs::create_dir_all(&output).unwrap();
    let mut a = studio(&output);
    let mut review = open(&source);
    assert!(!review.blocked, "{:?}", review.items);
    assert!(review.accepted.is_empty());
    let choices: Vec<Value> = review
        .items
        .iter()
        .filter(|d| d["level"] == "approx")
        .map(|d| d["id"].clone())
        .collect();
    assert!(!choices.is_empty());
    review.accepted = choices;
    a.accept_review(review).unwrap();
    assert_eq!(a.solve.target["precision"], "fp64");
    let i = a.book.draft.scene["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .position(|n| n["kind"] == "box")
        .unwrap();
    a.book.draft.selected = text(&a.book.draft.scene["nodes"][i]["id"])
        .unwrap()
        .to_string();
    let x = &a.book.draft.scene["nodes"][i]["geometry"];
    let lo = x["lo_nm"][0].as_f64().unwrap();
    let hi = x["hi_nm"][0].as_f64().unwrap();
    assert!(((hi - lo) - 400.).abs() < 1e-6);
    let ctx = Context::default();
    theme::init(&ctx);
    click(&ctx, &mut a, "400");
    let enter = |pressed| Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    frame(&ctx, &mut a, vec![Event::Text("500".into())]);
    frame(&ctx, &mut a, vec![enter(true)]);
    frame(&ctx, &mut a, vec![enter(false)]);
    let x = &a.book.draft.scene["nodes"][i]["geometry"];
    assert_eq!(x["lo_nm"][0], json!((hi + lo) * 0.5 - 250.));
    assert_eq!(x["hi_nm"][0], json!((hi + lo) * 0.5 + 250.));
    assert!(a.error.is_empty(), "{}", a.error);
    let after = a.book.draft.scene.clone();
    let path = output.join("增厚 500.tubeproj");
    a.book.write_single(&path, None).unwrap();
    let moved = output.join("独立 重开");
    std::fs::create_dir(&moved).unwrap();
    let target = moved.join("模型 500.tubeproj");
    std::fs::copy(&path, &target).unwrap();
    let mut b = studio(&moved);
    b.accept_review(open(&target)).unwrap();
    assert_eq!(b.book.draft.scene, after);
    assert_eq!(pending(&b.book.draft.scene), 0);
    assert!(b.accept_review(open(&blocked)).is_err());
    assert_eq!(b.book.draft.scene, after);
    println!(
        "source {} objects {} approvals {} digest {}",
        source.display(),
        a.optics.catalog.len(),
        after["optics"]["accepted"].as_array().unwrap().len(),
        sha(&read(&target, 8 << 20).unwrap())
    );
}
