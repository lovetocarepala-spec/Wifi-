mod discovery;
mod hotspot;
mod keep_awake;
mod network;
mod paths;
mod receiver;
mod server;
mod state;

use state::AppState;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use tauri::WebviewWindowBuilder;
use tauri::{Manager, RunEvent, WindowEvent};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app_state = AppState::new();

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .manage(app_state)
        .setup(|app| {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                let win_cfg = app
                    .config()
                    .app
                    .windows
                    .first()
                    .cloned()
                    .ok_or_else(|| "Missing main window configuration".to_string())?;

                let mut win_builder = WebviewWindowBuilder::from_config(app, &win_cfg)?;

                // Ensure zero AppData / Library persistence across desktop platforms:
                // - Windows/Linux: direct WebView data inside ./wifidrop_data/webview next to executable (only if writable)
                // - macOS: use ephemeral incognito data store so WKWebView writes nothing to ~/Library
                #[cfg(not(target_os = "macos"))]
                {
                    let exe_dir = paths::exe_dir();
                    if paths::is_dir_writable(&exe_dir) {
                        if let Ok(data_dir) = paths::ensure_portable_data_dir() {
                            let webview_dir = data_dir.join("webview");
                            let _ = std::fs::create_dir_all(&webview_dir);
                            win_builder = win_builder.data_directory(webview_dir);
                        }
                    } else {
                        win_builder = win_builder.incognito(true);
                    }
                }

                #[cfg(target_os = "macos")]
                {
                    win_builder = win_builder.incognito(true);
                }

                win_builder.build()?;
            }

            #[cfg(any(target_os = "android", target_os = "ios"))]
            {
                // On mobile, if the main webview wasn't auto-created by tauri.conf.json,
                // create it safely without desktop-only data_directory/window options.
                if app.get_webview_window("main").is_none() {
                    if let Some(win_cfg) = app.config().app.windows.first().cloned() {
                        tauri::WebviewWindowBuilder::from_config(app, &win_cfg)?.build()?;
                    }
                }
            }

            Ok(())
        });

    let app = builder
        .on_window_event(|window, event| match event {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed => {
                let app_handle = window.app_handle();
                let state = app_handle.state::<AppState>();
                state.cleanup_all_blocking();
            }
            #[cfg(any(target_os = "android", target_os = "ios"))]
            WindowEvent::Suspended => {
                let app_handle = window.app_handle();
                let state = app_handle.state::<AppState>();
                state.awake.force_release_all();
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            paths::get_default_download_dir,
            paths::get_portable_paths_info,
            network::list_local_ips,
            state::inspect_shared_paths,
            state::start_sharing,
            state::stop_sharing,
            state::get_default_hotspot_credentials,
            state::start_hotspot,
            state::stop_hotspot,
            state::get_hotspot_status,
            state::open_macos_sharing_settings,
            state::auto_discover_and_download,
            state::download_from_sender_url,
            state::cancel_receive,
        ])
        .build(tauri::generate_context!())
        .expect("error while building WifiDrop application");

    app.run(|app_handle, event| {
        if let RunEvent::ExitRequested { .. } | RunEvent::Exit = event {
            let state = app_handle.state::<AppState>();
            state.cleanup_all_blocking();
        }
    });
}
