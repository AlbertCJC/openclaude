fn main() {
    // Remote origins (the 127.0.0.1 sidecar) only reach commands listed here and granted in capabilities/desktop.json.
    let cmds = &["pick_folder", "confirm_config", "confirm_plugin"];
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(cmds))).unwrap();
}
