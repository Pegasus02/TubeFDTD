use super::*;
#[cfg(feature = "fixture")]
use std::fs;
use tempfile::tempdir;
struct Stub(VecDeque<String>);
impl api::Port for Stub {
    fn send(&mut self, s: String) -> Result<()> {
        let cmd = parse(s.as_bytes())?;
        let evt = json!({"v":2,"id":cmd["id"],"run_id":null,"seq":1,"type":"error","fixture_only":true,"body":{"code":"NO_DEVICE","message":"模拟设备不可用"}});
        self.0.push_back(evt.to_string());
        Ok(())
    }
    fn poll(&mut self) -> Option<String> {
        self.0.pop_front()
    }
}
#[cfg(feature = "fixture")]
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(4)
        .unwrap()
        .to_path_buf()
}
#[test]
fn guard_paths_versions_and_disk_changes() {
    let tmp = tempdir().unwrap();
    for name in [
        "../src",
        "..",
        "abc\\file",
        "c:/x",
        "https://x",
        "//host/file",
        "/root",
        "x/../y",
        "a/./q",
        "bad/",
    ] {
        assert!(inside(tmp.path(), name).is_err(), "{name}");
    }
    assert!(parse(br#"{"x":[{"a":1,"a":2}]}"#).is_err());
    let mut b = Book::default();
    let p = b.save(Some(tmp.path().into())).unwrap();
    let before = b.draft.scene.clone();
    write_json(&p, &json!({"schema":"tube-scene/99"})).unwrap();
    assert!(b.open(&p).is_err());
    assert_eq!(b.draft.scene, before);
    assert!(b.save(None).is_err());
    assert_eq!(doc(&p).unwrap()["schema"], "tube-scene/99");
    write_json(&p, &demo()).unwrap();
    write_json(&tmp.path().join("verification.json"), &json!({})).unwrap();
    b.open(&p).unwrap();
    assert!(b.file.is_none());
    assert!(b.save(None).is_err());
}
#[test]
fn save_reopen_history_undo_redo() {
    let tmp = tempdir().unwrap();
    let legacy = std::env::var_os("TUBEFDTD_LEGACY_RESULT").map(PathBuf::from);
    let mut app = Studio::new(
        Box::new(Stub(Default::default())),
        Options {
            root: tmp.path().into(),
            legacy: legacy
                .as_ref()
                .and_then(|p| p.parent()?.parent())
                .map(Path::to_owned),
        },
        true,
    );
    app.execute(Intent::Demo);
    let old = app.book.draft.clone();
    app.solve.ticket = Some(json!({"ticket":"invalidated"}));
    app.book.draft.scene["nodes"][4]["geometry"]["wall_nm"] = json!(250);
    app.edited(old, Ok(()));
    assert!(app.solve.ticket.is_none());
    app.travel(false);
    assert_eq!(app.book.draft.scene["nodes"][4]["geometry"]["wall_nm"], 200);
    app.travel(true);
    assert_eq!(app.book.draft.scene["revision"], 4);
    let first = app.book.save(Some(tmp.path().join("示例工程"))).unwrap();
    let scene = app.book.draft.scene.clone();
    app.op("duplicate");
    app.book.open(&first).unwrap();
    assert_eq!(app.book.draft.scene, scene);
    app.op("hide");
    let expected = app.book.draft.scene.clone();
    assert!(app.book.dirty);
    assert_eq!(app.book.draft.scene, expected);
    assert_eq!(doc(&first).unwrap(), scene);
    if let Some(legacy) = legacy {
        let (entry, _) = app.history.old.iter().find(|(p, _)| *p == legacy).unwrap();
        app.read_old(entry.clone());
        assert!(app.history.reader.legacy(), "{}", app.history.err);
        assert_eq!(app.history.reader.snapshot().unwrap()["steps"], 96);
        app.switch(Page::Model);
        assert_eq!(app.book.draft.scene, expected);
        assert!(app.book.dirty);
        assert_eq!(doc(&first).unwrap(), scene);
        app.travel(false);
        assert_eq!(app.book.draft.scene["nodes"][4]["geometry"]["wall_nm"], 250);
    }
}
#[test]
fn fixture_never_accepted_by_host_and_gpu_error_does_not_fall_back() {
    for fixture in [true, false] {
        let tmp = tempdir().unwrap();
        let mut app = Studio::new(
            Box::new(Stub(Default::default())),
            Options {
                root: tmp.path().into(),
                legacy: None,
            },
            fixture,
        );
        app.solve.target = wire::targets()[3].clone();
        app.refresh_caps();
        app.poll_events();
        assert_eq!(app.solve.target["engine"], "remote.gpu");
        if fixture {
            assert_eq!(app.solve.caps[3]["available"], false);
            assert!(app.solve.caps[3]["reason"]
                .as_str()
                .unwrap()
                .contains("NO_DEVICE"))
        } else {
            assert!(app.error.contains("演示"))
        }
        assert!(app.launch().is_err());
    }
}
#[cfg(feature = "fixture")]
fn wait(app: &mut Studio, op: &str) {
    let time = std::time::Instant::now();
    while app.link.busy(op) {
        assert!(time.elapsed().as_secs() < 135, "timeout {op}");
        std::thread::sleep(std::time::Duration::from_millis(35));
        app.poll_events();
    }
}
#[cfg(feature = "fixture")]
#[test]
fn local_geometry_service_roundtrip_and_real_grid() {
    let Some(data) = std::env::var_os("TUBE_STUDIO_EVIDENCE") else {
        return;
    };
    let data = PathBuf::from(data);
    fs::create_dir_all(&data).unwrap();
    let mut app = Studio::new(
        Box::new(bench::Local::open(&root(), &data)),
        Options {
            root: data.clone(),
            legacy: None,
        },
        true,
    );
    app.execute(Intent::Blank);
    let mut report = vec![];
    let fixtures = root().join("Tools/TubeFDTD-UI/workbench-v3/spec/fixtures");
    let other = root().join("Tools/TubeFDTD-UI/workbench-v3/Examples/CAD");
    for (file, unit) in [
        (fixtures.join("tube.obj"), "um"),
        (fixtures.join("box.stl"), "um"),
        (other.join("box.stp"), ""),
        (other.join("assembly.step"), ""),
    ] {
        let mut i = Import::begin(file.clone(), &app.book.draft.scene);
        if unit == "um" {
            assert!(i.send(&mut app.link, app.book.epoch).is_err());
        }
        i.unit = unit.into();
        i.send(&mut app.link, app.book.epoch).unwrap();
        app.import = Some(i);
        wait(&mut app, "import");
        let mut i = app.import.take().unwrap();
        let d = i
            .preview
            .as_ref()
            .unwrap_or_else(|| panic!("{}: {}", file.display(), i.error));
        assert_eq!(
            d.meshes().len(),
            i.manifest["objects"].as_array().unwrap().len()
        );
        assert!(!d.meshes().is_empty());
        if file.starts_with(&fixtures) {
            let mut sample = Draft::new(demo());
            i.replace_sample(&mut sample).unwrap();
            assert_eq!(sample.meshes().len(), 1);
            assert_eq!(sample.scene["nodes"].as_array().unwrap().len(), 5);
        }
        let mut draft = Draft::new(blank());
        i.add(&mut draft).unwrap();
        for n in draft.scene["nodes"].as_array_mut().unwrap() {
            if n["kind"] == "mesh" {
                assert!(n["material"].is_null());
                n["material"] = json!("nitride");
            }
        }
        let dir = data.join(file.file_name().unwrap());
        draft.write(&dir, None).unwrap();
        let reopened = Draft::load(&dir.join("project.json")).unwrap();
        assert_eq!(draft.scene, reopened.scene);
        assert_eq!(draft.meshes().len(), reopened.meshes().len());
        let list = objects(&i.manifest["objects"]).unwrap();
        report.push(json!({"file":file.file_name().unwrap().to_str(),"unit":unit,"solids":list.len(),"first_box_nm":list[0]["aabb_nm"],"first_instance":list[0]["transform"],"sha256":i.manifest["source_sha256"]}));
        if file.ends_with("assembly.step") {
            assert!(list.len() > 1);
        }
    }
    let open = data.join("open.obj");
    fs::write(&open, b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
    let mut bad = Import::begin(open, &app.book.draft.scene);
    bad.unit = "um".into();
    bad.send(&mut app.link, app.book.epoch).unwrap();
    app.import = Some(bad);
    wait(&mut app, "import");
    let bad = app.import.take().unwrap();
    assert!(bad.preview.is_none() && !bad.error.is_empty());
    report.push(json!({"rejected":bad.error}));
    write_json(&data.join("imports.json"), &json!(report)).unwrap();
    app.execute(Intent::Open(fixtures.join("imported.json")));
    wait(&mut app, "import");
    assert_eq!(app.book.draft.meshes().len(), 2, "{}", app.error);
    let p = app.book.save(Some(data.join("四路同一工程"))).unwrap();
    app.book.open(&p).unwrap();
    assert_eq!(app.book.draft.meshes().len(), 2);
    app.prepare();
    wait(&mut app, "prepare");
    let prepared = app
        .prepared
        .as_ref()
        .unwrap_or_else(|| panic!("{}", app.error));
    assert_eq!(prepared.grid.shape, [64, 40, 48]);
    for d in &prepared.grid.data {
        assert_eq!(d[(32 * 40 + 20) * 48 + 28], 0);
        assert_eq!(d[(32 * 40 + 20) * 48 + 38], 1);
    }
    let meta = prepared.meta.clone();
    app.switch(Page::Solve);
    wait(&mut app, "capabilities");
    assert_eq!(app.solve.caps[0]["available"], true, "{:?}", app.solve.caps);
    app.preflight().unwrap();
    wait(&mut app, "preflight");
    assert!(app.solve.ticket.is_some(), "{}", app.error);
    let summary = json!({"prepared":meta,"devices":app.solve.caps,"preflight_cpu":"checked","launch":false,"electric_edge_entries_checked":3*64*40*48});
    write_json(&data.join("grid.json"), &summary).unwrap();
    let grid = inside(&data, text(&meta["preview"]).unwrap()).unwrap();
    let v = doc(&grid).unwrap();
    // Tamper with a fresh isolated copy only.
    let tmp = tempdir().unwrap();
    let mut copy = v.clone();
    for key in ["center", "Ex"] {
        let mut bytes = fs::read(grid.parent().unwrap().join(text(&v[key]).unwrap())).unwrap();
        if key == "Ex" {
            bytes[0] ^= 1;
        }
        atomic(&tmp.path().join(key), &bytes).unwrap();
        copy[key] = json!(key);
    }
    write_json(&tmp.path().join("preview.json"), &copy).unwrap();
    let mut desc = meta.clone();
    desc["preview"] = json!("preview.json");
    assert!(Prepared::load(tmp.path(), &app.book.draft.scene, "project.json", &desc).is_err());
    app.op("duplicate");
    assert!(app.solve.ticket.is_none() && app.prepared.is_none());
}
