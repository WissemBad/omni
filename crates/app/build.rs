fn main() {
    // the window exists on Windows only: elsewhere the crate is an empty program, so that the workspace still builds
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        tauri_build::build();
    }
}
