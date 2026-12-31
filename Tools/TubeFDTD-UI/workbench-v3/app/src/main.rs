#![cfg_attr(windows, windows_subsystem = "windows")]
mod local;
mod router;
use std::{env, path::PathBuf};

fn base() -> PathBuf {
    tube_studio::installation_root().expect("可执行文件安装路径无效")
}
fn worker() -> PathBuf {
    let entry = if cfg!(target_os = "macos") {
        "local/mac_worker.py"
    } else {
        "local/worker.py"
    };
    #[cfg(all(test, feature = "optics-audit"))]
    {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(entry)
    }
    #[cfg(not(all(test, feature = "optics-audit")))]
    base().join(entry)
}

#[cfg(all(test, feature = "optics-audit"))]
#[test]
#[ignore = "requires a real LSF fixture and local CPU runtime"]
fn optical_workflow() {
    let path = |name| PathBuf::from(env::var_os(name).unwrap());
    let root = path("TUBE_TEST_OUT");
    std::fs::create_dir(&root).unwrap();
    let port = router::open(root.clone()).unwrap();
    tube_studio::optical_proof(
        port,
        root,
        path("TUBE_TEST_OPTICS_FILE"),
        path("TUBE_TEST_BLOCK_FILE"),
    );
}
fn python() -> Result<PathBuf, String> {
    tube_studio::python_runtime()
}
fn start() -> Result<(), String> {
    let override_path = env::var_os("TUBE_STUDIO_ROOT").map(PathBuf::from);
    let root = match override_path {
        Some(root) => root,
        None => tube_studio::application_data()?.join("Studio"),
    };
    if !root.is_absolute() {
        return Err("请指定绝对路径作为工作台数据目录".into());
    }
    let legacy = env::var_os("TUBEFDTD_LEGACY_HISTORY")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir());
    let port = router::open(root.clone())?;
    tube_studio::run_with_backend(
        port,
        tube_studio::Options { root, legacy },
        tube_remote::backend::call,
    )
}
fn main() {
    if let Err(e) = start() {
        rfd::MessageDialog::new()
            .set_title("TubeFDTD 无法启动")
            .set_description(e)
            .show();
    }
}
