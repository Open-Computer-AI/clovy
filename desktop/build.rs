fn main() {
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "open_dot_login",
            "finish_dot_login",
            "dot_local_account",
            "dot_import",
            "dot_device_start",
            "dot_device_status",
            "dot_device_open",
            "dot_device_cancel",
            "open_fo_login",
            "open_slack_composer",
            "close_slack_composer",
            "prepare_update",
            "restart_to_update",
            "set_unread_count",
            "notify_reply",
        ]),
    ))
    .expect("build Mossline desktop permissions");
}
