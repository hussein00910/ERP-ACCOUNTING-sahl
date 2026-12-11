//! The desktop shell: one window showing the React client.
//!
//! - `http`: the client talks to erp-server through Rust, so the server needs no CORS headers.
//! - `dialog` + `fs`: report exports are saved with a native "Save as" dialog; the dialog adds the
//!   chosen path to the fs scope, so the app can write only where the user picked.

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_http::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .run(tauri::generate_context!())
        .expect("error while running the Sahl ERP desktop app");
}
