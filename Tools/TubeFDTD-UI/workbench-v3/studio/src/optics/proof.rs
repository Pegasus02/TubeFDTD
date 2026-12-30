//! Deterministic egui input for offline tests. Not built into the desktop release.
use super::*;

pub(super) fn frame(ctx: &Context, a: &mut Studio, events: Vec<Event>) -> FullOutput {
    ctx.run(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1366., 860.))),
            events,
            ..Default::default()
        },
        |ctx| a.draw(ctx),
    )
}

pub(super) fn click(ctx: &Context, a: &mut Studio, label: &str) {
    frame(ctx, a, vec![]);
    let output = frame(ctx, a, vec![]);
    let rect = output
        .shapes
        .iter()
        .rev()
        .find_map(|s| match &s.shape {
            Shape::Text(t) if t.galley.text() == label => {
                Some((s.clip_rect, t.pos + 0.5 * t.galley.size()))
            }
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!(
                "missing {label} among {:?}",
                output
                    .shapes
                    .iter()
                    .filter_map(|s| if let Shape::Text(t) = &s.shape {
                        Some(t.galley.text())
                    } else {
                        None
                    })
                    .collect::<Vec<_>>()
            )
        });
    let (clip, pos) = rect;
    assert!(clip.contains(pos), "clipped control {label}");
    let event = |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    frame(ctx, a, vec![Event::PointerMoved(pos), event(true)]);
    frame(ctx, a, vec![event(false)]);
}

#[cfg(feature = "optics-audit")]
fn wait_for(a: &mut Studio, stage: &str, ready: impl Fn(&Studio) -> bool) {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    loop {
        a.poll_events();
        assert!(
            a.error.is_empty(),
            "{stage} failed: {} ({})",
            a.error,
            a.notice
        );
        if ready(a) {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(160),
            "timeout at {stage}: {}",
            a.notice
        );
        std::thread::sleep(Duration::from_millis(12));
    }
    println!("{stage}  {} ms", start.elapsed().as_millis());
}

#[cfg(feature = "optics-audit")]
fn run(ctx: &Context, a: &mut Studio, tag: &str) -> Value {
    assert_eq!(a.solve.target["engine"], "local.cpu");
    assert_eq!(a.solve.target["precision"], "fp64");
    assert_eq!(pending(&a.book.draft.scene), 0);
    click(ctx, a, "检查网格 →");
    assert!(a.link.busy("prepare"), "{}", a.notice);
    wait_for(a, "prepare", |app| app.prepared.is_some());
    click(ctx, a, "选择引擎 →");
    assert!(a.page == Page::Solve);
    wait_for(a, "capabilities", |app| !app.link.busy("capabilities"));
    assert_eq!(a.solve.caps[0]["available"], true, "{}", a.solve.caps[0]);
    click(ctx, a, "预检");
    assert!(a.link.busy("preflight"), "{}", a.notice);
    wait_for(a, "preflight", |app| app.solve.ticket.is_some());
    click(ctx, a, "启动求解");
    let id = a
        .solve
        .active
        .clone()
        .unwrap_or_else(|| panic!("{}: {}", a.error, a.notice));
    wait_for(a, "launch + verify", |app| app.solve.active.is_none());
    assert!(a.page == Page::Results);
    assert_eq!(a.history.id, id);
    assert_eq!(
        a.history.reader.snapshot().as_ref(),
        Some(&a.book.draft.scene)
    );
    let out = a.link.root.join(tag);
    std::fs::create_dir(&out).unwrap();
    a.history.reader.export(&out.join("time")).unwrap();
    click(ctx, a, "频谱");
    let spectrum = out.join("spectrum");
    a.history.reader.export(&spectrum).unwrap();
    let metadata = doc(&spectrum.join("metadata.json")).unwrap();
    assert_eq!(metadata["selection"]["domain"], "spectrum");
    for (name, digest) in metadata["files_sha256"].as_object().unwrap() {
        file_hash(&inside(&spectrum, name).unwrap(), text(digest).unwrap()).unwrap();
    }
    let manifest = doc(&a.history.manifest).unwrap();
    assert_eq!(manifest["precision"], "fp64");
    let stat = json!({"id":id,"case":tag,"input":manifest["input_sha256"],"eps":manifest["eps_sha256"],
        "flux":manifest["flux_w_s2"],"steps":manifest["steps_done"],
        "arrays":manifest["arrays"].as_array().unwrap().iter().map(|v|v["sha256"].clone()).collect::<Vec<_>>(),
        "spectrum":metadata["files_sha256"]});
    println!("{stat}");
    stat
}

/// Runs only in the separate opt-in Cargo proof target. Uses the ordinary
/// production Port and egui widgets. File picker paths are supplied directly.
#[cfg(feature = "optics-audit")]
pub fn optical_proof(port: Box<dyn api::Port>, root: PathBuf, source: PathBuf, blocked: PathBuf) {
    use std::fs;
    let ctx = Context::default();
    theme::init(&ctx);
    let mut a = Studio::new(
        port,
        Options {
            root: root.clone(),
            legacy: None,
        },
        false,
    );
    a.backend.call = Some(|_, _, _, _| panic!("this check may never contact a remote service"));
    let reader = verified_reader(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../local")).unwrap();
    let open = |path: &Path| {
        let before = read(path, 8 << 20).unwrap();
        let packet = inspect(&reader, path).unwrap();
        decode(path.into(), before, packet).unwrap()
    };
    let mut review = open(&source);
    assert!(!review.blocked, "{:?}", review.items);
    assert!(review.accepted.is_empty());
    let ids = review
        .items
        .iter()
        .filter(|i| i["level"] == "approx")
        .map(|i| i["id"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert!(!ids.is_empty());
    review.search.clear();
    a.optics.review = Some(review);
    click(&ctx, &mut a, "打开草稿 →");
    click(&ctx, &mut a, "检查网格 →");
    assert!(!a.link.busy("prepare") && a.optics.review.is_some());
    assert_eq!(pending(&a.book.draft.scene), ids.len());
    for (i, id) in ids.iter().enumerate() {
        a.optics.review.as_mut().unwrap().search = id.clone();
        click(&ctx, &mut a, "接受此近似");
        assert_eq!(a.optics.review.as_ref().unwrap().accepted[i], *id);
    }
    click(&ctx, &mut a, "应用选择");
    assert_eq!(pending(&a.book.draft.scene), 0);
    assert!(a.error.is_empty(), "{}", a.error);
    let first = run(&ctx, &mut a, "400nm");
    click(&ctx, &mut a, "建模");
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
    assert!(a.prepared.is_none() && a.solve.ticket.is_none());
    let geometry = &a.book.draft.scene["nodes"][0]["geometry"];
    assert_eq!(geometry["lo_nm"][0].as_f64(), Some(-250.));
    assert_eq!(geometry["hi_nm"][0].as_f64(), Some(250.));
    let edited = a.book.draft.scene.clone();
    let path = root.join("已编辑 500.tubeproj");
    a.book.write_single(&path, None).unwrap();
    let to = root.join("迁移 测试");
    fs::create_dir(&to).unwrap();
    let copy = to.join("跨目录 500.tubeproj");
    fs::copy(&path, &copy).unwrap();
    a.execute(Intent::Blank);
    a.optics.review = Some(open(&copy));
    click(&ctx, &mut a, "打开草稿 →");
    assert_eq!(a.book.draft.scene, edited);
    a.optics.review = Some(open(&blocked));
    assert!(a.optics.review.as_ref().unwrap().blocked);
    click(&ctx, &mut a, "关闭报告");
    assert_eq!(a.book.draft.scene, edited);
    a.error.clear();
    let second = run(&ctx, &mut a, "500nm");
    for field in ["input", "eps", "flux", "arrays"] {
        assert_ne!(first[field], second[field]);
    }
    write_json(&root.join("passed.json"),&json!({"source_sha256":sha(&read(&source,8<<20).unwrap()),
        "controller":"egui pointer and keyboard events + production Port","picker":"paths supplied by test",
        "engine":a.solve.target,"guarded_before_consent":true,"blocked_unchanged":true,
        "confirmed":ids,"cases":[first,second]})).unwrap();
}
