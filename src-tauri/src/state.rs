use crate::discovery::UdpBroadcaster;
use crate::hotspot::{self, DefaultHotspotCredentials, HotspotManager, HotspotMode, HotspotStatus};
use crate::keep_awake::KeepAwake;
use crate::network;
use crate::receiver::{self, DownloadSummary};
use crate::server::{
    self, HttpServerManager, InspectedSelection, SharedInputItem, HTTP_SERVER_PORT,
};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, State};
use tokio::sync::{watch, Mutex};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareStatus {
    pub sharing: bool,
    pub url: String,
    pub ip: String,
    pub port: u16,
    pub total_files: usize,
    pub hotspot_active: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerUrlChangedPayload {
    pub url: String,
    pub ip: String,
    pub hotspot_active: bool,
}

pub struct AppState {
    pub server: Arc<Mutex<HttpServerManager>>,
    pub broadcaster: Arc<Mutex<UdpBroadcaster>>,
    pub hotspot: Arc<HotspotManager>,
    pub awake: Arc<KeepAwake>,
    pub sharing_awake_held: Arc<AtomicBool>,
    pub receive_cancel: Arc<std::sync::Mutex<Option<watch::Sender<bool>>>>,
    pub guided_poll_stop: Arc<Mutex<Option<watch::Sender<bool>>>>,
    pub cleaned_up: Arc<AtomicBool>,
}

impl AppState {
    pub fn new() -> Self {
        Self {
            server: Arc::new(Mutex::new(HttpServerManager::new())),
            broadcaster: Arc::new(Mutex::new(UdpBroadcaster::new())),
            hotspot: Arc::new(HotspotManager::new()),
            awake: Arc::new(KeepAwake::new()),
            sharing_awake_held: Arc::new(AtomicBool::new(false)),
            receive_cancel: Arc::new(std::sync::Mutex::new(None)),
            guided_poll_stop: Arc::new(Mutex::new(None)),
            cleaned_up: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Idempotent synchronous cleanup invoked on window CloseRequested / Destroyed / App Exit.
    pub fn cleanup_all_blocking(&self) {
        if self.cleaned_up.swap(true, Ordering::SeqCst) {
            return;
        }

        // Cancel any active receive operation
        if let Ok(mut guard) = self.receive_cancel.lock() {
            if let Some(tx) = guard.take() {
                let _ = tx.send(true);
            }
        }

        // Stop HTTP server and UDP broadcaster using Tauri's async runtime handle
        let server = self.server.clone();
        let broadcaster = self.broadcaster.clone();
        let guided_poll = self.guided_poll_stop.clone();

        tauri::async_runtime::block_on(async move {
            if let Some(tx) = guided_poll.lock().await.take() {
                let _ = tx.send(true);
            }
            broadcaster.lock().await.stop().await;
            server.lock().await.stop().await;
        });

        // Tear down active OS hotspot synchronously so no orphaned hotspot remains
        self.hotspot.stop_sync_for_exit();

        // Release sleep prevention unconditionally
        self.sharing_awake_held.store(false, Ordering::SeqCst);
        self.awake.force_release_all();
    }
}

async fn resolve_active_share_ip(hotspot: &HotspotManager) -> (String, bool) {
    let hs = hotspot.get_status().await;
    if hs.active {
        let ip = hs
            .ip_address
            .unwrap_or_else(|| network::detect_best_ip(true));
        (ip, true)
    } else {
        (network::detect_best_ip(false), false)
    }
}

async fn refresh_sharing_endpoint(app: &AppHandle, state: &AppState) -> Result<(), String> {
    let is_running = state.server.lock().await.is_running();
    if !is_running {
        return Ok(());
    }

    let (ip, hotspot_active) = resolve_active_share_ip(&state.hotspot).await;
    let new_url = format!("http://{}:{}", ip, HTTP_SERVER_PORT);

    state
        .server
        .lock()
        .await
        .rebind_for_url(app.clone(), new_url.clone())
        .await?;
    state
        .broadcaster
        .lock()
        .await
        .update_url(new_url.clone())
        .await;

    let _ = app.emit(
        "server-url-changed",
        ServerUrlChangedPayload {
            url: new_url,
            ip,
            hotspot_active,
        },
    );
    Ok(())
}

async fn ensure_guided_polling(app: AppHandle, state: &AppState) {
    let mut poll_guard = state.guided_poll_stop.lock().await;
    if poll_guard.is_some() {
        return;
    }

    let (tx, mut rx) = watch::channel(false);
    *poll_guard = Some(tx);
    drop(poll_guard);

    let hotspot = state.hotspot.clone();
    let server = state.server.clone();
    let broadcaster = state.broadcaster.clone();

    tauri::async_runtime::spawn(async move {
        let mut last_active: Option<bool> = None;
        let mut last_ip: Option<String> = None;

        loop {
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_millis(1500)) => {},
                changed = rx.changed() => {
                    if changed.is_err() || *rx.borrow() {
                        break;
                    }
                }
            }

            if !hotspot.is_guided_watching().await {
                break;
            }

            let status = hotspot.get_status().await;
            let changed = last_active != Some(status.active) || last_ip != status.ip_address;
            if changed {
                last_active = Some(status.active);
                last_ip = status.ip_address.clone();
                let _ = app.emit("hotspot-status-changed", &status);

                if server.lock().await.is_running() {
                    let ip = if status.active {
                        status
                            .ip_address
                            .clone()
                            .unwrap_or_else(|| network::detect_best_ip(true))
                    } else {
                        network::detect_best_ip(false)
                    };
                    let new_url = format!("http://{}:{}", ip, HTTP_SERVER_PORT);
                    let _ = server
                        .lock()
                        .await
                        .rebind_for_url(app.clone(), new_url.clone())
                        .await;
                    broadcaster.lock().await.update_url(new_url.clone()).await;
                    let _ = app.emit(
                        "server-url-changed",
                        ServerUrlChangedPayload {
                            url: new_url,
                            ip,
                            hotspot_active: status.active,
                        },
                    );
                }
            }
        }
    });
}

#[tauri::command]
pub async fn inspect_shared_paths(items: Vec<SharedInputItem>) -> Result<InspectedSelection, String> {
    tokio::task::spawn_blocking(move || server::inspect_shared_items_sync(&items))
        .await
        .map_err(|e| format!("Failed inspecting selected items: {}", e))
}

#[tauri::command]
pub async fn start_sharing(
    app: AppHandle,
    state: State<'_, AppState>,
    items: Vec<SharedInputItem>,
) -> Result<ShareStatus, String> {
    if items.is_empty() {
        return Err("Please add at least one file or folder before starting sharing.".into());
    }

    let (ip, hotspot_active) = resolve_active_share_ip(&state.hotspot).await;
    let url = format!("http://{}:{}", ip, HTTP_SERVER_PORT);

    if !state.sharing_awake_held.swap(true, Ordering::SeqCst) {
        state.awake.acquire();
    }

    let start_res = async {
        let total_files = state
            .server
            .lock()
            .await
            .start_with_items(app.clone(), url.clone(), items)
            .await?;
        state.broadcaster.lock().await.start(url.clone()).await?;
        Ok::<usize, String>(total_files)
    }
    .await;

    match start_res {
        Ok(total_files) => Ok(ShareStatus {
            sharing: true,
            url,
            ip,
            port: HTTP_SERVER_PORT,
            total_files,
            hotspot_active,
        }),
        Err(err) => {
            if state.sharing_awake_held.swap(false, Ordering::SeqCst) {
                state.awake.release();
            }
            state.broadcaster.lock().await.stop().await;
            state.server.lock().await.stop().await;
            Err(err)
        }
    }
}

#[tauri::command]
pub async fn stop_sharing(state: State<'_, AppState>) -> Result<(), String> {
    state.broadcaster.lock().await.stop().await;
    state.server.lock().await.stop().await;
    if state.sharing_awake_held.swap(false, Ordering::SeqCst) {
        state.awake.release();
    }
    Ok(())
}

#[tauri::command]
pub async fn get_default_hotspot_credentials(
    state: State<'_, AppState>,
) -> Result<DefaultHotspotCredentials, String> {
    Ok(state.hotspot.default_credentials().await)
}

#[tauri::command]
pub async fn start_hotspot(
    app: AppHandle,
    state: State<'_, AppState>,
    ssid: Option<String>,
    password: Option<String>,
) -> Result<HotspotStatus, String> {
    let status = state.hotspot.start(ssid, password).await?;

    if status.mode == HotspotMode::Guided {
        ensure_guided_polling(app.clone(), &state).await;
    }

    let _ = app.emit("hotspot-status-changed", &status);
    let _ = refresh_sharing_endpoint(&app, &state).await;

    Ok(status)
}

#[tauri::command]
pub async fn stop_hotspot(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<HotspotStatus, String> {
    if let Some(tx) = state.guided_poll_stop.lock().await.take() {
        let _ = tx.send(true);
    }

    let status = state.hotspot.stop().await?;
    let _ = app.emit("hotspot-status-changed", &status);
    let _ = refresh_sharing_endpoint(&app, &state).await;

    Ok(status)
}

#[tauri::command]
pub async fn get_hotspot_status(state: State<'_, AppState>) -> Result<HotspotStatus, String> {
    Ok(state.hotspot.get_status().await)
}

#[tauri::command]
pub fn open_macos_sharing_settings() -> Result<(), String> {
    hotspot::open_macos_sharing_settings_impl()
}

#[tauri::command]
pub async fn auto_discover_and_download(
    app: AppHandle,
    state: State<'_, AppState>,
    dest_dir: String,
) -> Result<DownloadSummary, String> {
    let (tx, rx) = watch::channel(false);
    {
        let mut guard = state.receive_cancel.lock().map_err(|_| "State poisoned")?;
        if let Some(prev) = guard.take() {
            let _ = prev.send(true);
        }
        *guard = Some(tx);
    }

    let res = receiver::discover_and_download(app, state.awake.clone(), dest_dir, rx).await;

    if let Ok(mut guard) = state.receive_cancel.lock() {
        *guard = None;
    }
    res
}

#[tauri::command]
pub async fn download_from_sender_url(
    app: AppHandle,
    state: State<'_, AppState>,
    url: String,
    dest_dir: String,
) -> Result<DownloadSummary, String> {
    let (tx, rx) = watch::channel(false);
    {
        let mut guard = state.receive_cancel.lock().map_err(|_| "State poisoned")?;
        if let Some(prev) = guard.take() {
            let _ = prev.send(true);
        }
        *guard = Some(tx);
    }

    let res = receiver::download_from_url(app, state.awake.clone(), url, dest_dir, rx).await;

    if let Ok(mut guard) = state.receive_cancel.lock() {
        *guard = None;
    }
    res
}

#[tauri::command]
pub fn cancel_receive(state: State<'_, AppState>) -> Result<(), String> {
    if let Ok(guard) = state.receive_cancel.lock() {
        if let Some(tx) = guard.as_ref() {
            let _ = tx.send(true);
        }
    }
    Ok(())
}
