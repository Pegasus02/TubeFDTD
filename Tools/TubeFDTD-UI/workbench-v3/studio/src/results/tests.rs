use super::*;
use crate::project::{doc, file_hash, sha};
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
        let size = image
            .next_frame(&mut vec![0; image.output_buffer_size()])
            .unwrap();
        assert_eq!(json!([size.width, size.height]), meta["selection"]["size"]);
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
