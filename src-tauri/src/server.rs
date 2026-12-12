use axum::{
    body::Body,
    extract::{Path as AxumPath, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Json, Response},
    routing::get,
    Router,
};
use bytes::Bytes;
use futures_util::stream;
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, CONTROLS};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::{HashMap, HashSet};
use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, RwLock};
use tokio::task::JoinHandle;
use walkdir::WalkDir;

pub const HTTP_SERVER_PORT: u16 = 8080;
pub const CHUNK_SIZE: usize = 64 * 1024;

// Keep '/' unencoded in URL paths while encoding spaces, '#', '?', '%', etc.
const URL_PATH_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}')
    .add(b'&')
    .add(b'+');

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SharedInputItem {
    pub kind: String, // "file" | "folder"
    pub path: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectedItem {
    pub kind: String,
    pub path: String,
    pub name: String,
    pub file_count: usize,
    pub total_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectedSelection {
    pub items: Vec<InspectedItem>,
    pub total_files: usize,
    pub total_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferProgressPayload {
    pub direction: String,
    pub file_name: String,
    pub url_path: String,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
    pub percentage: f64,
    pub speed_bps: u64,
    pub status: String,
}

#[derive(Clone, Debug)]
pub struct FileEntryInfo {
    pub url_path: String,
    pub disk_path: PathBuf,
    pub file_name: String,
    pub size: u64,
}

#[derive(Default)]
struct SharedSnapshot {
    map: HashMap<String, FileEntryInfo>,
    ordered: Vec<FileEntryInfo>,
}

#[derive(Clone)]
struct RouterState {
    snapshot: Arc<RwLock<SharedSnapshot>>,
    app: Option<AppHandle>,
}

fn build_router(state: RouterState) -> Router {
    Router::new()
        .route("/", get(handle_index))
        .route("/manifest.json", get(handle_manifest))
        .route("/{*file_path}", get(handle_file))
        .with_state(state)
}

fn emit_send_progress(app: &Option<AppHandle>, payload: TransferProgressPayload) {
    if let Some(handle) = app {
        let _ = handle.emit("transfer-progress", payload);
    }
}

pub struct HttpServerManager {
    snapshot: Arc<RwLock<SharedSnapshot>>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
    active_url: Option<String>,
}

impl HttpServerManager {
    pub fn new() -> Self {
        Self {
            snapshot: Arc::new(RwLock::new(SharedSnapshot::default())),
            shutdown_tx: None,
            task: None,
            active_url: None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.task.is_some()
    }

    pub async fn start_with_items(
        &mut self,
        app: AppHandle,
        url: String,
        items: Vec<SharedInputItem>,
    ) -> Result<usize, String> {
        let entries = tokio::task::spawn_blocking(move || expand_shared_items(&items))
            .await
            .map_err(|e| format!("Failed to scan shared items: {}", e))??;

        let count = entries.len();
        if count == 0 {
            return Err("No readable files found in the selected items.".into());
        }

        let mut map = HashMap::with_capacity(entries.len());
        for entry in &entries {
            map.insert(entry.url_path.clone(), entry.clone());
        }

        {
            let mut guard = self.snapshot.write().await;
            guard.map = map;
            guard.ordered = entries;
        }

        self.bind_and_serve(app, url).await?;
        Ok(count)
    }

    pub async fn rebind_for_url(&mut self, app: AppHandle, new_url: String) -> Result<(), String> {
        if !self.is_running() {
            return Ok(());
        }
        self.bind_and_serve(app, new_url).await
    }

    async fn bind_and_serve(&mut self, app: AppHandle, url: String) -> Result<(), String> {
        self.stop_keep_snapshot().await;

        let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))
            .map_err(|e| format!("Failed to create HTTP server socket: {}", e))?;
        sock.set_reuse_address(true)
            .map_err(|e| format!("Failed to set SO_REUSEADDR on HTTP socket: {}", e))?;

        let bind_addr: SocketAddr = format!("0.0.0.0:{}", HTTP_SERVER_PORT)
            .parse()
            .map_err(|e| format!("Invalid HTTP bind address: {}", e))?;
        sock.bind(&bind_addr.into())
            .map_err(|e| format!("Failed to bind HTTP server on port {}: {}", HTTP_SERVER_PORT, e))?;
        sock.listen(128)
            .map_err(|e| format!("Failed to listen on HTTP port {}: {}", HTTP_SERVER_PORT, e))?;
        sock.set_nonblocking(true)
            .map_err(|e| format!("Failed to set HTTP listener nonblocking: {}", e))?;

        let std_listener: StdTcpListener = sock.into();
        let listener = TcpListener::from_std(std_listener)
            .map_err(|e| format!("Failed to convert HTTP TcpListener: {}", e))?;

        let router = build_router(RouterState {
            snapshot: self.snapshot.clone(),
            app: Some(app),
        });

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let server = axum::serve(listener, router).with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            });
            let _ = server.await;
        });

        self.shutdown_tx = Some(shutdown_tx);
        self.task = Some(handle);
        self.active_url = Some(url);
        Ok(())
    }

    async fn stop_keep_snapshot(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.task.take() {
            handle_abort_guard(handle).await;
        }
        self.active_url = None;
    }

    pub async fn stop(&mut self) {
        self.stop_keep_snapshot().await;
        let mut guard = self.snapshot.write().await;
        guard.map.clear();
        guard.ordered.clear();
    }
}

async fn handle_abort_guard(mut handle: JoinHandle<()>) {
    if tokio::time::timeout(Duration::from_millis(350), &mut handle)
        .await
        .is_err()
    {
        handle.abort();
        let _ = handle.await;
    }
}

fn ensure_unique_url_path(used: &mut HashSet<String>, desired: String) -> String {
    if used.insert(desired.clone()) {
        return desired;
    }
    let path = std::path::Path::new(&desired);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = path.extension().and_then(|e| e.to_str());
    let parent = path
        .parent()
        .and_then(|p| p.to_str())
        .unwrap_or("")
        .trim_end_matches('/');

    let mut idx = 2usize;
    loop {
        let candidate = match ext {
            Some(e) if !e.is_empty() => format!("{}/{} ({}).{}", parent, stem, idx, e),
            _ => format!("{}/{} ({})", parent, stem, idx),
        };
        let normalized = if candidate.starts_with('/') {
            candidate
        } else {
            format!("/{}", candidate)
        };
        if used.insert(normalized.clone()) {
            return normalized;
        }
        idx += 1;
    }
}

fn expand_shared_items(items: &[SharedInputItem]) -> Result<Vec<FileEntryInfo>, String> {
    let mut entries = Vec::new();
    let mut used_urls = HashSet::new();

    for item in items {
        let path = PathBuf::from(&item.path);
        if !path.exists() {
            continue;
        }

        if item.kind == "file" || path.is_file() {
            let meta = std::fs::metadata(&path)
                .map_err(|e| format!("Failed to stat file {:?}: {}", path, e))?;
            if !meta.is_file() {
                continue;
            }
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "file".to_string());
            let url_path = ensure_unique_url_path(&mut used_urls, format!("/{}", file_name));
            entries.push(FileEntryInfo {
                url_path,
                disk_path: path,
                file_name,
                size: meta.len(),
            });
        } else if item.kind == "folder" || path.is_dir() {
            let base_folder_name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "Folder".to_string());

            for walk_res in WalkDir::new(&path).follow_links(false) {
                let Ok(entry) = walk_res else {
                    continue;
                };
                if !entry.file_type().is_file() {
                    continue;
                }
                let full_path = entry.path().to_path_buf();
                let Ok(rel) = full_path.strip_prefix(&path) else {
                    continue;
                };
                let rel_slash = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().to_string())
                    .collect::<Vec<_>>()
                    .join("/");
                if rel_slash.is_empty() {
                    continue;
                }
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                let file_name = entry.file_name().to_string_lossy().to_string();
                let raw_url = format!("/{}/{}", base_folder_name, rel_slash);
                let url_path = ensure_unique_url_path(&mut used_urls, raw_url);
                entries.push(FileEntryInfo {
                    url_path,
                    disk_path: full_path,
                    file_name,
                    size,
                });
            }
        }
    }

    Ok(entries)
}

pub fn inspect_shared_items_sync(items: &[SharedInputItem]) -> InspectedSelection {
    let mut inspected = Vec::new();
    let mut total_files = 0usize;
    let mut total_bytes = 0u64;

    for item in items {
        let path = PathBuf::from(&item.path);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| item.path.clone());

        if path.is_file() {
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            total_files += 1;
            total_bytes += size;
            inspected.push(InspectedItem {
                kind: "file".into(),
                path: item.path.clone(),
                name,
                file_count: 1,
                total_bytes: size,
            });
        } else if path.is_dir() {
            let mut count = 0usize;
            let mut folder_bytes = 0u64;
            for entry in WalkDir::new(&path).follow_links(false).into_iter().flatten() {
                if entry.file_type().is_file() {
                    count += 1;
                    folder_bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
                }
            }
            total_files += count;
            total_bytes += folder_bytes;
            inspected.push(InspectedItem {
                kind: "folder".into(),
                path: item.path.clone(),
                name,
                file_count: count,
                total_bytes: folder_bytes,
            });
        }
    }

    InspectedSelection {
        items: inspected,
        total_files,
        total_bytes,
    }
}

fn html_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut val = bytes as f64;
    let mut idx = 0;
    while val >= 1024.0 && idx < UNITS.len() - 1 {
        val /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{} B", bytes)
    } else {
        format!("{:.1} {}", val, UNITS[idx])
    }
}

async fn handle_manifest(State(state): State<RouterState>) -> impl IntoResponse {
    let guard = state.snapshot.read().await;
    let files: Vec<String> = guard.ordered.iter().map(|e| e.url_path.clone()).collect();
    let sizes: HashMap<String, u64> = guard
        .ordered
        .iter()
        .map(|e| (e.url_path.clone(), e.size))
        .collect();
    Json(serde_json::json!({
        "files": files,
        "sizes": sizes,
    }))
}

async fn handle_index(State(state): State<RouterState>) -> Html<String> {
    let guard = state.snapshot.read().await;

    let mut links_html = String::new();
    for entry in &guard.ordered {
        let display_name = html_escape(entry.url_path.trim_start_matches('/'));
        let encoded_href = utf8_percent_encode(&entry.url_path, URL_PATH_ENCODE_SET).to_string();
        let size_label = format_bytes(entry.size);
        links_html.push_str(&format!(
            r#"<a class="file-link" href="{href}">
                <span class="file-name">{name}</span>
                <span class="file-size">{size}</span>
            </a>"#,
            href = encoded_href,
            name = display_name,
            size = size_label
        ));
    }

    if guard.ordered.is_empty() {
        links_html.push_str(r#"<p class="empty">No files currently shared.</p>"#);
    }

    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    <title>WifiDrop — Shared Files &amp; Folders</title>
    <style>
        :root {{ color-scheme: light dark; }}
        * {{ box-sizing: border-box; }}
        body {{
            font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
            margin: 0;
            padding: 24px 16px;
            background: #0f172a;
            color: #f8fafc;
            display: flex;
            justify-content: center;
        }}
        .container {{
            width: 100%;
            max-width: 680px;
            background: #1e293b;
            border: 1px solid #334155;
            border-radius: 16px;
            padding: 24px;
            box-shadow: 0 20px 45px rgba(0, 0, 0, 0.35);
        }}
        h2 {{
            margin: 0 0 6px 0;
            font-size: 1.35rem;
            color: #f8fafc;
        }}
        .subtitle {{
            margin: 0 0 18px 0;
            font-size: 0.9rem;
            color: #94a3b8;
        }}
        .file-link {{
            display: flex;
            align-items: center;
            justify-content: space-between;
            gap: 12px;
            padding: 14px 16px;
            margin: 10px 0;
            background: linear-gradient(135deg, #2563eb, #1d4ed8);
            color: #ffffff;
            text-decoration: none;
            border-radius: 10px;
            font-weight: 600;
            word-break: break-word;
            transition: transform 0.12s ease, opacity 0.12s ease;
        }}
        .file-link:hover {{
            opacity: 0.94;
            transform: translateY(-1px);
        }}
        .file-size {{
            flex-shrink: 0;
            font-size: 0.8rem;
            font-weight: 500;
            background: rgba(255, 255, 255, 0.18);
            padding: 4px 10px;
            border-radius: 999px;
        }}
        .empty {{
            color: #94a3b8;
            font-style: italic;
        }}
    </style>
</head>
<body>
    <div class="container">
        <h2>Shared Files &amp; Folders</h2>
        <p class="subtitle">Tap any item below to download it directly over local Wi-Fi.</p>
        {links}
    </div>
</body>
</html>"#,
        links = links_html
    );

    Html(html)
}

async fn handle_file(
    State(state): State<RouterState>,
    AxumPath(raw_path): AxumPath<String>,
) -> Response {
    let decoded = percent_decode_str(&raw_path)
        .decode_utf8_lossy()
        .to_string();
    let normalized_key = format!("/{}", decoded.trim_start_matches('/'));

    let entry_opt = {
        let guard = state.snapshot.read().await;
        guard.map.get(&normalized_key).cloned()
    };

    let Some(entry) = entry_opt else {
        return (
            StatusCode::FORBIDDEN,
            "403 Forbidden: Authorized file access only or file not found.",
        )
            .into_response();
    };

    let file = match tokio::fs::File::open(&entry.disk_path).await {
        Ok(f) => f,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to open file: {}", e),
            )
                .into_response();
        }
    };

    let total_size = file
        .metadata()
        .await
        .map(|m| m.len())
        .unwrap_or(entry.size);

    let safe_disposition_name = entry
        .file_name
        .replace(['"', '\\', '\r', '\n'], "_");

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(cd) = HeaderValue::from_str(&format!(
        "attachment; filename=\"{}\"",
        safe_disposition_name
    )) {
        headers.insert(header::CONTENT_DISPOSITION, cd);
    }
    if let Ok(len_val) = HeaderValue::from_str(&total_size.to_string()) {
        headers.insert(header::CONTENT_LENGTH, len_val);
    }

    let app = state.app.clone();
    let file_name = entry.file_name.clone();
    let url_path = entry.url_path.clone();

    emit_send_progress(
        &app,
        TransferProgressPayload {
            direction: "send".into(),
            file_name: file_name.clone(),
            url_path: url_path.clone(),
            bytes_transferred: 0,
            total_bytes: total_size,
            percentage: if total_size == 0 { 100.0 } else { 0.0 },
            speed_bps: 0,
            status: format!("Sending: {}", file_name),
        },
    );

    let stream = stream::unfold(
        (file, 0u64, Instant::now(), Instant::now(), false),
        move |(mut file, mut sent, started_at, mut last_emit, finished)| {
            let app = app.clone();
            let file_name = file_name.clone();
            let url_path = url_path.clone();
            async move {
                if finished {
                    return None;
                }

                let mut buf = vec![0u8; CHUNK_SIZE];
                match file.read(&mut buf).await {
                    Ok(0) => {
                        let elapsed = started_at.elapsed().as_secs_f64().max(0.001);
                        let speed_bps = (sent as f64 / elapsed) as u64;
                        emit_send_progress(
                            &app,
                            TransferProgressPayload {
                                direction: "send".into(),
                                file_name: file_name.clone(),
                                url_path: url_path.clone(),
                                bytes_transferred: sent,
                                total_bytes: total_size,
                                percentage: 100.0,
                                speed_bps,
                                status: "Ready / Transfer Complete!".into(),
                            },
                        );
                        None
                    }
                    Ok(n) => {
                        buf.truncate(n);
                        sent += n as u64;
                        let pct = if total_size == 0 {
                            100.0
                        } else {
                            ((sent as f64 / total_size as f64) * 100.0).min(100.0)
                        };

                        if last_emit.elapsed() >= Duration::from_millis(60) || sent >= total_size {
                            let elapsed = started_at.elapsed().as_secs_f64().max(0.001);
                            let speed_bps = (sent as f64 / elapsed) as u64;
                            emit_send_progress(
                                &app,
                                TransferProgressPayload {
                                    direction: "send".into(),
                                    file_name: file_name.clone(),
                                    url_path: url_path.clone(),
                                    bytes_transferred: sent,
                                    total_bytes: total_size,
                                    percentage: pct,
                                    speed_bps,
                                    status: format!("Sending {} ({:.0}%)", file_name, pct),
                                },
                            );
                            last_emit = Instant::now();
                        }

                        Some((
                            Ok::<Bytes, std::io::Error>(Bytes::from(buf)),
                            (file, sent, started_at, last_emit, false),
                        ))
                    }
                    Err(e) => {
                        emit_send_progress(
                            &app,
                            TransferProgressPayload {
                                direction: "send".into(),
                                file_name: file_name.clone(),
                                url_path: url_path.clone(),
                                bytes_transferred: sent,
                                total_bytes: total_size,
                                percentage: 0.0,
                                speed_bps: 0,
                                status: format!("Transfer interrupted: {}", e),
                            },
                        );
                        Some((Err(e), (file, sent, started_at, last_emit, true)))
                    }
                }
            }
        },
    );

    (StatusCode::OK, headers, Body::from_stream(stream)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_url_paths_disambiguate_duplicates() {
        let mut used = HashSet::new();
        assert_eq!(
            ensure_unique_url_path(&mut used, "/report.pdf".into()),
            "/report.pdf"
        );
        assert_eq!(
            ensure_unique_url_path(&mut used, "/report.pdf".into()),
            "/report (2).pdf"
        );
        assert_eq!(
            ensure_unique_url_path(&mut used, "/report.pdf".into()),
            "/report (3).pdf"
        );
    }

    #[test]
    fn html_escape_neutralizes_special_chars() {
        assert_eq!(
            html_escape("<script>a&b\"'</script>"),
            "&lt;script&gt;a&amp;b&quot;&#39;&lt;/script&gt;"
        );
    }

    #[test]
    fn expand_shared_items_maps_files_and_folders() {
        let base = std::env::temp_dir().join(format!("wifidrop_test_{}", std::process::id()));
        let folder = base.join("album");
        let sub = folder.join("day1");
        std::fs::create_dir_all(&sub).unwrap();
        let file_a = base.join("hello world.txt");
        let file_b = sub.join("pic.png");
        std::fs::write(&file_a, b"abc123").unwrap();
        std::fs::write(&file_b, b"pngdata").unwrap();

        let entries = expand_shared_items(&[
            SharedInputItem {
                kind: "file".into(),
                path: file_a.to_string_lossy().into(),
            },
            SharedInputItem {
                kind: "folder".into(),
                path: folder.to_string_lossy().into(),
            },
        ])
        .unwrap();

        let urls: Vec<&str> = entries.iter().map(|e| e.url_path.as_str()).collect();
        assert!(urls.contains(&"/hello world.txt"));
        assert!(urls.contains(&"/album/day1/pic.png"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn http_server_serves_manifest_html_chunks_and_403() {
        let base = std::env::temp_dir().join(format!("wifidrop_http_test_{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let src_file = base.join("payload big.bin");
        // > 3 chunks (200 KB) to exercise 64 KB chunk streaming
        let payload: Vec<u8> = (0..(200 * 1024)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src_file, &payload).unwrap();

        let entries = expand_shared_items(&[SharedInputItem {
            kind: "file".into(),
            path: src_file.to_string_lossy().into(),
        }])
        .unwrap();

        let mut map = HashMap::new();
        for e in &entries {
            map.insert(e.url_path.clone(), e.clone());
        }
        let snapshot = Arc::new(RwLock::new(SharedSnapshot {
            map,
            ordered: entries,
        }));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(RouterState {
            snapshot,
            app: None,
        });

        let (tx, rx) = oneshot::channel::<()>();
        let srv = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });

        let base_url = format!("http://{}", addr);
        let client = reqwest::Client::new();

        // 1. GET /manifest.json
        let manifest: serde_json::Value = client
            .get(format!("{}/manifest.json", base_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(manifest["files"][0], "/payload big.bin");

        // 2. GET /
        let html = client
            .get(format!("{}/", base_url))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(html.contains("Shared Files &amp; Folders"));
        assert!(html.contains("/payload%20big.bin"));

        // 3. GET /payload%20big.bin
        let downloaded = client
            .get(format!("{}/payload%20big.bin", base_url))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(downloaded.as_ref(), payload.as_slice());

        // 4. GET unauthorized file -> 403 Forbidden
        let forbidden = client
            .get(format!("{}/secret.txt", base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(forbidden.status(), reqwest::StatusCode::FORBIDDEN);

        let _ = tx.send(());
        let _ = srv.await;
        let _ = std::fs::remove_dir_all(&base);
    }
}
