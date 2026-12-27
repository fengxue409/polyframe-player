fn main() {
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(&["desktop"]))
            .plugin(
                "polyframe",
                tauri_build::InlinedPlugin::new()
                    .commands(&["pf_call", "register_listener", "remove_listener"])
                    .default_permission(tauri_build::DefaultPermissionRule::AllowAllCommands),
            ),
    )
    .expect("Tauri build configuration");
}
