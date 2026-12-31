use super::*;
use crate::project::{doc, file_hash, sha};
use std::fs;
use tempfile::tempdir;

fn verify_export(reader: &mut Results) {
    let tmp = tempdir().unwrap();
    for spectral in [false, true] {
        reader.view.spectral = spectral;
        let dir = tmp.path().join(if spectral { "frequency" } else { "time" });
        reader.export(&dir).unwrap();
        assert!(reader.export(&dir).is_err());
        let meta = doc(&dir.join("metadata.json")).unwrap();
        assert_eq!(
            meta["selection"]["domain"],
            if spectral { "spectrum" } else { "time" }
        );
        for (file, expected) in meta["files_sha256"].as_object().unwrap() {
            file_hash(&dir.join(file), expected.as_str().unwrap()).unwrap();
        }
        let decoder = png::Decoder::new(std::fs::File::open(dir.join("slice.png")).unwrap());
        let mut image = decoder.read_info().unwrap();
        let mut pixels = vec![0; image.output_buffer_size()];
        let size = image.next_frame(&mut pixels).unwrap();
        assert_eq!(json!([size.width, size.height]), meta["selection"]["size"]);
        let slice = reader.view.slice(reader.frame.as_ref().unwrap());
        let [width, height] = slice.size;
        for (i, point) in slice.points.iter().enumerate() {
            // File rows run top-to-bottom, data rows run bottom-to-top.
            let start = 3 * ((height - i / width - 1) * width + i % width);
            assert_eq!(
                pixels[start..start + 3],
                color(point.value, slice.limits).to_array()[..3]
            );
        }
        let raw = fs::read_to_string(dir.join("slice.csv")).unwrap();
        assert_eq!(
            raw.lines().next(),
            Some("i,j,k,x_nm,y_nm,z_nm,real,imaginary,value")
        );
        assert_eq!(raw.lines().count(), slice.points.len() + 1);
        for (line, p) in raw.lines().skip(1).zip(&slice.points) {
            let cols: Vec<&str> = line.split(',').collect();
            for axis in 0..3 {
                assert_eq!(cols[axis].parse::<usize>().unwrap(), p.ijk[axis]);
                assert_eq!(cols[3 + axis].parse::<f64>().unwrap(), p.xyz[axis]);
            }
            assert_eq!(cols[6].parse::<f64>().unwrap(), p.re);
            assert_eq!(cols[7].parse::<f64>().ok(), p.im);
            assert_eq!(cols[8].parse::<f64>().ok(), p.value);
        }
        assert_eq!(
            fs::read_to_string(dir.join("flux.csv"))
                .unwrap()
                .lines()
                .next(),
            Some("monitor_index,frequency_hz,flux_W_s2")
        );
        assert!(!dir.join("config.json").exists());
        assert!(reader.export_detailed(&dir).is_err());

        let full = dir.join("detailed");
        reader.export_detailed(&full).unwrap();
        assert!(reader.export_detailed(&full).is_err());
        assert!(reader.export(&full).is_err());
        let details = doc(&full.join("metadata.json")).unwrap();
        assert_eq!(details["schema"], "tube-studio/export/2.0");
        assert_eq!(details["physical_acceptance"], "not_performed");
        assert_eq!(details["selection"]["shape_uv"], meta["selection"]["size"]);
        assert_eq!(
            doc(&full.join("config.json")).unwrap(),
            reader.snapshot().unwrap()
        );
        for (file, expected) in details["files_sha256"].as_object().unwrap() {
            file_hash(&full.join(file), expected.as_str().unwrap()).unwrap();
        }
        assert_eq!(
            fs::read_to_string(full.join("flux.csv"))
                .unwrap()
                .lines()
                .next(),
            Some("run_id,monitor_id,axis,frequency_hz,flux_w_s2")
        );
        let csv = fs::read_to_string(full.join("field.csv")).unwrap();
        assert_eq!(csv.lines().count(), 1 + slice.points.len());
        for (line, p) in csv.lines().skip(1).zip(&slice.points) {
            let cols: Vec<&str> = line.split(',').collect();
            assert_eq!(cols[2], slice.component);
            assert_eq!(cols[13], slice.unit);
            for axis in 0..3 {
                assert_eq!(cols[3 + axis].parse::<usize>().unwrap(), p.ijk[axis]);
                assert_eq!(cols[6 + axis].parse::<f64>().unwrap(), p.xyz[axis]);
            }
            assert_eq!(cols[11].parse::<f64>().unwrap(), p.re);
            assert_eq!(cols[12].parse::<f64>().ok(), p.im);
        }
        let mut png = png::Decoder::new(fs::File::open(full.join("field.png")).unwrap())
            .read_info()
            .unwrap();
        let info = png
            .next_frame(&mut vec![0; png.output_buffer_size()])
            .unwrap();
        assert!(info.width >= size.width && info.height >= size.height);
    }
}

#[test]
#[ignore = "requires a real local result directory and a backend fetch response under TUBE_RESULTS_TEST"]
fn roundtrip_local_and_fetched() {
    let root = std::path::PathBuf::from(std::env::var_os("TUBE_RESULTS_TEST").unwrap());
    let mut view = Results::default();
    view.open(&root.join("cpu/result.json")).unwrap();
    verify_export(&mut view);
    let fetch = doc(&root.join("fetch.json")).unwrap();
    let path = root.join(fetch["manifest"].as_str().unwrap());
    let mut receipt = fetch["task"].clone();
    receipt["manifest_sha256"] = json!(sha(&std::fs::read(&path).unwrap()));
    view.open_fetched(&path, &receipt).unwrap();
    verify_export(&mut view);
    receipt["manifest_sha256"] = json!("wrong");
    assert!(view.open_fetched(&path, &receipt).is_err());
    assert!(view.frame.is_none());
}

#[test]
fn rejects_unverified_or_malformed_results() {
    let tmp = tempdir().unwrap();
    let file = tmp.path().join("result.json");
    for data in [
        r#"{"schema":"tube-result/2.0","fixture_only":true}"#,
        r#"{"schema":"tube-result/2.0","schema":"tube-result/2.0"}"#,
    ] {
        std::fs::write(&file, data).unwrap();
        assert!(files::load(&file).is_err());
    }
}

#[test]
fn sampling_origin_and_offsets() {
    let mon = Monitor {
        name: "test".into(),
        axis: 1,
        start: [1, 2, 1],
        shape: [2, 1, 2],
        hz: vec![2., 3.],
        flux: vec![0., 0.],
        field: std::array::from_fn(|_| (0..48).map(|n| n as f64).collect()),
    };
    let frame = Frame {
        id: "test".into(),
        stamp: String::new(),
        engine: String::new(),
        device: String::new(),
        precision: String::new(),
        config: Value::Null,
        input_hash: String::new(),
        legacy_check: None,
        n: [4, 5, 6],
        origin: [20., -30., 100.],
        pitch: [5., 10., 20.],
        steps: 8,
        dt: 0.01,
        field: std::array::from_fn(|_| (0..360).map(|n| n as f64).collect()),
        monitors: vec![mon],
    };
    let mut view = Selection {
        component: 3,
        normal: 0,
        layer: 2,
        ..Selection::default()
    };
    let s = view.slice(&frame);
    assert_eq!(s.points[0].xyz, [30., -25., 110.]);
    assert_eq!(s.points[0].re, 60. / Z0);
    assert_eq!(s.time, Some(0.075));
    assert_eq!(s.unit, "A/m");
    view.freq = 1;
    view.spectral = true;
    let s = view.slice(&frame);
    let last = s.points.last().unwrap();
    assert_eq!(last.xyz, [32.5, -5., 150.]);
    assert_eq!(last.ijk, [2, 2, 2]);
    assert_eq!(last.re, 30.);
    assert_eq!(last.im, Some(31.));
    assert_eq!(s.unit, "A·s/m");
}

#[test]
fn thin_plane_enlargement_is_optional_bounded_and_keeps_the_long_axis() {
    let plot = Rect::from_min_size(pos2(12., 24.), vec2(800., 480.));
    for span in [vec2(32769., 4.), vec2(4., 32769.)] {
        let (physical, thin) = preview_rect(plot, span, false);
        let (enlarged, offered) = preview_rect(plot, span, true);
        assert!(thin && offered);
        assert!(physical.size().min_elem() < 1.);
        assert_eq!(enlarged.size().min_elem(), 32.);
        assert_eq!(enlarged.size().max_elem(), physical.size().max_elem());
        assert_eq!(enlarged.center(), plot.center());
        assert!(plot.contains_rect(enlarged));
    }
    let span = vec2(10., 5.);
    let original = preview_rect(plot, span, false);
    assert!(!original.1);
    assert_eq!(preview_rect(plot, span, true), original);
}

#[test]
fn only_the_preview_is_limited_by_the_texture_size() {
    for [w, h] in [[4096, 2], [4097, 2], [4, 32769], [32769, 4]] {
        let slice = Slice {
            size: [w, h],
            spacing: [1., 2.],
            normal: 2,
            points: (0..w * h)
                .map(|i| Point {
                    ijk: [i % w, i / w, 0],
                    xyz: [0.; 3],
                    re: i as f64,
                    im: None,
                    value: Some(i as f64),
                })
                .collect(),
            component: "Ex",
            unit: "V/m",
            display_unit: "V/m",
            limits: [0., (w * h - 1) as f64],
            saturated: 0,
            time: Some(0.),
            freq: None,
        };
        let image = slice.preview(4096);
        assert_eq!(image.size, [w.min(4096), h.min(4096)]);
        let raw: Vec<_> = slice.pixels().collect();
        assert_eq!(raw.len(), w * h);
        assert_eq!(image.pixels.first(), raw.first());
        assert_eq!(image.pixels.last(), raw.last());
        if image.size == slice.size {
            assert_eq!(image.pixels, raw);
        }
        assert_eq!(slice.preview(1).pixels.len(), 1);
    }
}

// A tiny v2 directory for exercising the public readers without any archived tasks.
fn synthetic(dir: &Path) -> Value {
    synthetic_monitor(dir, "out")
}

fn synthetic_monitor(dir: &Path, id: &str) -> Value {
    let make = |name: &str, bytes: &[u8]| {
        fs::write(dir.join(name), bytes).unwrap();
        sha(bytes)
    };
    let mon = json!({"id":id,"kind":"spectrum","axis":0,"frequencies_hz":[5.0],"region":[[1,2,1],[1,3,1],[1,4,1]]});
    let physics = json!({"schema":"tube-physics/2.0","grid":{"shape":[4,5,6],"pitch_nm":[1,2,3],"origin_nm":[-10,-20,25]},
        "source":{"ijk":[1,2,3]},"monitors":[mon],"steps":16});
    let scene = json!({"schema":"tube-scene/2.0","id":"unit-test","physics":physics,"nodes":[]});
    let scene_hash = make("project.json", scene.to_string().as_bytes());
    let eps_hash = sha(b"fixture_only");
    let input = json!({"schema":"tube-input/2.0","physics":physics,"scene_sha256":scene_hash,"eps":{"sha256":eps_hash}});
    let input_hash = make("input.json", input.to_string().as_bytes());
    let mut arrays = vec![];
    let time = (0..360)
        .flat_map(|n| (n as f32).to_le_bytes())
        .collect::<Vec<_>>();
    let complex = (0..36)
        .flat_map(|n| (n as f64).to_le_bytes())
        .collect::<Vec<_>>();
    for name in ["e.bin", "z0h.bin"] {
        arrays.push(
            json!({"file":name,"dtype":"<f4","order":"C","axes":"CXYZ","shape":[3,4,5,6],
            "unit":"V/m","sha256":make(name,&time),"bytes":time.len()}),
        );
    }
    for (component, unit) in [("e", "V·s/m"), ("h", "A·s/m")] {
        let name = format!("{id}.{component}.bin");
        arrays.push(
            json!({"file":name,"dtype":"<c16","order":"C","axes":"FCXYZ","shape":[1,3,1,2,3],
            "unit":unit,"sha256":make(&name,&complex),"bytes":complex.len()}),
        );
    }
    let mut monitor = mon;
    monitor.as_object_mut().unwrap().extend(json!({"first_step":1,"last_step":16,"sample_count":16,"window":"rectangular",
        "normal":"+X","weighting":"dt*exp(+i2*pi*f*t)","time_unit":"dt","sampling":"cell_center","e_time":"n","h_time":"n-1/2","normalization":"none",
        "flux_unit":"W·s²"}).as_object().unwrap().clone());
    json!({"schema":"tube-result/2.0","run_id":"test","physical_acceptance":"not_performed","input_sha256":input_hash,
        "eps_sha256":eps_hash,"steps_done":16,"dt_s":0.01,"engine":"local.cpu","backend":"numpy","device":{"id":"test","name":"test"},
        "precision":"fp32","arrays":arrays,"flux_w_s2":{(id):[-0.125]},"monitor":[monitor]})
}

#[test]
fn monitor_names_match_editor_and_verified_local_history() {
    let mut scene = crate::project::demo();
    for name in ["COM1", "cOm9", "lpT1", "LPT9", "Nul", "CON", "../COM0", "0"] {
        scene["physics"]["monitors"][0]["id"] = json!(name);
        assert!(crate::editor::validate(&scene)
            .unwrap_err()
            .contains("监视面 ID"));
    }
    for name in ["sample", "COM0", "lPt0", "COM10"] {
        scene["physics"]["monitors"][0]["id"] = json!(name);
        crate::editor::validate(&scene).unwrap();
        let tmp = tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let path = dir.join("result.json");
        let m = synthetic_monitor(&dir, name);
        fs::write(&path, m.to_string()).unwrap();
        crate::verify_result(&path, "test").unwrap();
        let mut reader = Results::default();
        reader.open_run(&path, "test").unwrap();
        reader.view.spectral = true;
        let out = dir.join("export");
        reader.export_detailed(&out).unwrap();
        let meta = doc(&out.join("metadata.json")).unwrap();
        assert_eq!(meta["selection"]["monitor_id"], name);
        assert!(fs::read_to_string(out.join("flux.csv"))
            .unwrap()
            .contains(&format!("test,{name},+X,")));
        for (key, value) in [
            ("/arrays/2/sha256", json!("0".repeat(64))),
            ("/arrays/3/file", json!(format!("../{name}.h.bin"))),
            ("/monitor/0/id", json!("changed")),
            ("/input_sha256", json!("0".repeat(64))),
        ] {
            let mut bad = m.clone();
            *bad.pointer_mut(key).unwrap() = value;
            fs::write(&path, bad.to_string()).unwrap();
            assert!(crate::verify_result(&path, "test").is_err());
        }
        let mut remote = m;
        remote["engine"] = json!("remote.cpu");
        fs::write(&path, remote.to_string()).unwrap();
        assert_eq!(
            crate::verify_result(&path, "test").is_ok(),
            matches!(name, "sample" | "COM10")
        );
    }
}

#[test]
fn detailed_png_uses_physical_spacing_and_shared_cell_edges() {
    assert_eq!(publish::plot_size([384, 384], [10., 20.]), [384, 768]);
    assert_eq!(publish::plot_size([384, 384], [20., 10.]), [980, 490]);

    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let path = dir.join("result.json");
    fs::write(&path, synthetic(dir).to_string()).unwrap();
    let mut reader = Results::default();
    reader.open(&path).unwrap();
    let out = dir.join("annotated");
    reader.export_detailed(&out).unwrap();
    let slice = reader.view.slice(reader.frame.as_ref().unwrap());
    // The synthetic XY plane spans 4 x 10 nm, so the 525 px high plot
    // needs a width of 210 px, alternating between 53 and 52 px per cell.
    let mut png = png::Decoder::new(fs::File::open(out.join("field.png")).unwrap())
        .read_info()
        .unwrap();
    let mut rgb = vec![0; png.output_buffer_size()];
    let info = png.next_frame(&mut rgb).unwrap();
    let start = 185 + (980 - 210) / 2;
    for y in 0..525 {
        for x in 0..210 {
            let i = (4 - y / 105) * 4 + [53, 105, 158].partition_point(|&edge| edge <= x);
            let expected = color(slice.points[i].value, slice.limits);
            let at = 3 * ((210 + y) * info.width as usize + start + x);
            assert_eq!(rgb[at..at + 3], expected.to_array()[..3]);
        }
    }

    // Extreme pitch ratios must fail before allocation or directory creation.
    reader.frame.as_mut().unwrap().pitch[0] = 1e-300;
    let huge = dir.join("huge");
    assert!(reader.export_detailed(&huge).is_err());
    assert!(!huge.exists());
}

#[test]
fn verified_layout_and_both_exports() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let manifest = dir.join("result.json");
    let m = synthetic(dir);
    fs::write(&manifest, m.to_string()).unwrap();
    let mut reader = Results::default();
    reader.open_run(&manifest, "test").unwrap();
    assert!(!reader.detailed_export);
    assert!(reader.can_copy());
    assert_eq!(reader.view.layer, 3);
    let frame = reader.frame.as_ref().unwrap();
    assert_eq!(frame.monitors[0].flux, [-0.125]);
    let s = reader.view.slice(frame);
    assert_eq!(s.points[0].xyz, [-10., -19., 34.]);
    assert_eq!(s.points[0].re, 123.);
    reader.view.spectral = true;
    let s = reader.view.slice(frame);
    assert_eq!(s.size, [2, 3]);
    assert_eq!(s.points.last().unwrap().xyz, [-8.5, -15., 35.5]);
    assert_eq!(s.points.last().unwrap().re, 22.);
    assert_eq!(s.points.last().unwrap().im, Some(23.));
    verify_export(&mut reader);
    reader.view.range = 3;
    let clipped = dir.join("clipped");
    reader.export_detailed(&clipped).unwrap();
    let meta = doc(&clipped.join("metadata.json")).unwrap();
    assert!(meta["selection"]["saturated_samples"].as_u64().unwrap() > 0);
    reader.view.range = 0;
    let full = dir.join("full");
    reader.export_detailed(&full).unwrap();
    for file in ["field.csv", "flux.csv"] {
        assert_eq!(
            fs::read(clipped.join(file)).unwrap(),
            fs::read(full.join(file)).unwrap()
        );
    }
    assert!(reader.open_run(&manifest, "wrong").is_err());
    assert!(reader.snapshot().is_none());
}

#[test]
fn historical_paths_require_the_original_digest_and_sampling() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let manifest = dir.join("result.json");
    let m = synthetic(dir);
    fs::write(&manifest, m.to_string()).unwrap();
    let mut reader = Results::default();
    fs::create_dir(dir.join("input")).unwrap();
    fs::rename(dir.join("input.json"), dir.join("input/input.json")).unwrap();
    fs::rename(dir.join("project.json"), dir.join("input/project.json")).unwrap();
    reader.open(&manifest).unwrap();
    assert!(reader.can_copy());
    fs::create_dir(dir.join("bundle")).unwrap();
    fs::write(dir.join("bundle/input.json"), b"{}").unwrap();
    assert!(reader.open(&manifest).is_err());
    assert!(reader.snapshot().is_none());
    fs::copy(dir.join("input/input.json"), dir.join("bundle/input.json")).unwrap();
    reader.open(&manifest).unwrap();
    for (path, bad) in [
        ("/run_id", json!("../test")),
        ("/monitor/0/last_step", json!(15)),
        ("/monitor/0/h_time", json!("n")),
        ("/monitor/0/flux_unit", json!("W")),
        ("/arrays/0/axes", json!("CZYX")),
        ("/arrays/0/sha256", json!("modified")),
        ("/arrays/1/file", json!("e.bin")),
        ("/precision", json!("fp64")),
        ("/backend", json!("cuda")),
    ] {
        let mut damaged = m.clone();
        *damaged.pointer_mut(path).unwrap() = bad;
        fs::write(&manifest, damaged.to_string()).unwrap();
        assert!(reader.open(&manifest).is_err(), "accepted {path}");
        assert!(reader.snapshot().is_none());
    }
    fs::write(&manifest, m.to_string()).unwrap();
    fs::write(dir.join("e.bin"), [0; 10]).unwrap();
    assert!(reader.open(&manifest).is_err());
}

#[test]
fn fetched_job_ids_are_opaque_except_for_unsigned_manifest_numbers() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let manifest = dir.join("result.json");
    let mut m = synthetic(dir);
    m["engine"] = json!("remote.cpu");
    let mut reader = Results::default();
    let mut receipt = json!({"task_id":"test","engine":"remote.cpu","precision":"fp32",
        "input_sha256":m["input_sha256"],"eps_sha256":m["eps_sha256"]});
    for (job, id, ok) in [
        (json!(123), json!("123"), true),
        (json!("123"), json!("123"), true),
        (json!(123), json!("0123"), false),
        (json!(123.0), json!("123"), false),
        (json!(123), json!(123), false),
        (json!("win-ab"), json!("win-ab"), true),
        (json!("win-ab"), json!("win-AB"), false),
        (json!("win-ab"), json!("win-ac"), false),
        (json!("win-ab\n"), json!("win-ab\n"), false),
        (json!(""), json!(""), false),
    ] {
        m["job_id"] = job;
        let raw = m.to_string();
        fs::write(&manifest, &raw).unwrap();
        receipt["manifest_sha256"] = json!(sha(raw.as_bytes()));
        receipt["job_id"] = id;
        assert_eq!(reader.open_fetched(&manifest, &receipt).is_ok(), ok);
        assert_eq!(reader.snapshot().is_some(), ok);
        assert!(!reader.can_copy());
    }
    // Start the receipt mutation cases from a valid, independently hashed job.
    m["job_id"] = json!("win-ab");
    let raw = m.to_string();
    fs::write(&manifest, &raw).unwrap();
    receipt["manifest_sha256"] = json!(sha(raw.as_bytes()));
    receipt["job_id"] = m["job_id"].clone();
    reader.open_fetched(&manifest, &receipt).unwrap();
    assert!(reader.frame.as_ref().unwrap().device.contains("win-ab"));
    for field in [
        "task_id",
        "engine",
        "precision",
        "input_sha256",
        "eps_sha256",
    ] {
        let mut wrong = receipt.clone();
        wrong[field] = json!("wrong");
        assert!(reader.open_fetched(&manifest, &wrong).is_err());
        assert!(reader.snapshot().is_none());
    }
    receipt["manifest_sha256"] = json!("wrong");
    assert!(reader.open_fetched(&manifest, &receipt).is_err());
    assert!(reader.snapshot().is_none());
    let summary = dir.join("summary.zip");
    fs::write(&summary, b"PK").unwrap();
    assert!(reader.open_fetched(&summary, &receipt).is_err());
}

#[test]
fn stale_cache_does_not_leak_into_phase_or_flux_exports() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let manifest = dir.join("result.json");
    let mut m = synthetic(dir);
    let zeros = vec![0_u8; 36 * 8];
    fs::write(dir.join("out.e.bin"), &zeros).unwrap();
    m["arrays"][2]["sha256"] = json!(sha(&zeros));
    fs::write(&manifest, m.to_string()).unwrap();
    let mut reader = Results::default();
    reader.open(&manifest).unwrap();
    let old = reader.view.slice(reader.frame.as_ref().unwrap());
    let texture = egui::Context::default().load_texture(
        "test",
        egui::ColorImage::filled(old.size, Color32::BLACK),
        egui::TextureOptions::NEAREST,
    );
    reader.cached = Some((reader.view, old, texture));
    reader.view.spectral = true;
    reader.view.projection = 3;
    let raw = dir.join("raw");
    reader.export(&raw).unwrap();
    let meta = doc(&raw.join("metadata.json")).unwrap();
    assert_eq!(meta["selection"]["display_unit"], "rad");
    assert_eq!(meta["selection"]["size"], json!([2, 3]));
    let csv = fs::read_to_string(raw.join("slice.csv")).unwrap();
    assert!(csv.lines().skip(1).all(|row| row.ends_with(",0,0,")));
    assert_eq!(
        fs::read_to_string(raw.join("flux.csv"))
            .unwrap()
            .lines()
            .nth(1),
        Some("0,5,-0.125")
    );
    let full = dir.join("full");
    reader.export_detailed(&full).unwrap();
    let detailed = fs::read_to_string(full.join("flux.csv")).unwrap();
    let row = detailed.lines().nth(1).unwrap();
    assert!(row.starts_with("test,out,+X,"));
    assert_eq!(
        row.rsplit(',').next().unwrap().parse::<f64>().unwrap(),
        -0.125
    );
}

#[test]
fn invalid_coordinates_and_complex_magnitudes_are_rejected_with_valid_digests() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let manifest = dir.join("result.json");
    let mut m = synthetic(dir);
    let mut input = doc(&dir.join("input.json")).unwrap();
    input["physics"]["grid"]["origin_nm"][0] = json!(1e100);
    let mut project = doc(&dir.join("project.json")).unwrap();
    project["physics"] = input["physics"].clone();
    fs::write(dir.join("project.json"), project.to_string()).unwrap();
    input["scene_sha256"] = json!(sha(project.to_string().as_bytes()));
    fs::write(dir.join("input.json"), input.to_string()).unwrap();
    m["input_sha256"] = json!(sha(input.to_string().as_bytes()));
    fs::write(&manifest, m.to_string()).unwrap();
    assert!(files::load(&manifest).is_err());
    let mut m = synthetic(dir);
    let raw = f64::MAX.to_le_bytes().repeat(36);
    fs::write(dir.join("out.e.bin"), &raw).unwrap();
    m["arrays"][2]["sha256"] = json!(sha(&raw));
    fs::write(&manifest, m.to_string()).unwrap();
    assert!(files::load(&manifest).is_err());
}
