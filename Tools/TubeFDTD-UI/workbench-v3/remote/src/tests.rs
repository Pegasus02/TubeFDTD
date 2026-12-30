use super::*;
#[test]
fn request_rejects_unapproved_input() {
    for x in [r#"{"v":2,"v":2}"#, r#"{"a":[{"z":1,"z":2}]}"#, "1e999"] {
        assert!(strict(x.as_bytes()).is_err())
    }
    let v = strict(include_bytes!("../../spec/fixtures/protocol.json")).unwrap();
    assert!(parse(&v.to_string()).is_err());
    assert!(parse(&v["command"].to_string()).is_err()); // project requires local preparation
    for bad in [
        "",
        "../outside",
        "shell;exit",
        "-oUser",
        "c:/x",
        "../../",
        "\\\\x",
        "$HOME",
        "a \nb",
    ] {
        assert!(!safe_path(bad))
    }
    assert!(uuid("2937bab8-aef6-453b-8161-daaaaaaabbbb"));
    assert!(!uuid("../../../other"));
}

#[cfg(windows)]
#[test]
fn state_file_survives_short_windows_sharing_lock() {
    use std::os::windows::fs::OpenOptionsExt;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("state.json");
    persist(root.path(), "state.json", &json!({"seq":2})).unwrap();
    let guard = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    let holder = thread::spawn(move || {
        thread::sleep(Duration::from_millis(120));
        drop(guard);
    });
    persist(root.path(), "state.json", &json!({"seq":3})).unwrap();
    holder.join().unwrap();
    assert_eq!(strict(&read(&path, MIB).unwrap()).unwrap()["seq"], 3);
}
