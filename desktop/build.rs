fn main() {
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "open_dot_login",
            "finish_dot_login",
            "open_slack_composer",
            "close_slack_composer",
        ]),
    ))
    .expect("build Mossline desktop permissions");
}
