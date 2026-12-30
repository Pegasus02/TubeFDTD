#![cfg_attr(windows, windows_subsystem = "windows")]
fn main() {
    if let Err(e) = tube_studio::bench::start() {
        rfd::MessageDialog::new()
            .set_title("工作台启动失败")
            .set_description(e)
            .show();
    }
}
