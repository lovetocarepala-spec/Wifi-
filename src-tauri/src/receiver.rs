use crate::discovery;
use crate::keep_awake::KeepAwake;
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, CONTROLS};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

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

#[derive(Debug, Deserialize)]
struct RemoteManifest {
    files: Vec<String>,
    #[serde(default)]
    sizes: Option<HashMap<String, u64>>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiveProgressPayload {
    pub phase: String, // "discovering" | "downloading" | "done" | "error" | "cancelled"
    pub current_file_index: usize,
    pub total_files: usize,
    pub file_name: String,
    pub bytes_downloaded: u64,
    pub total_bytes: u64,
    pub overall_bytes_downloaded: u64,
    pub overall_total_bytes: u64,
    pub percentage: f64,
    pub speed_bps: u64,
    pub status: String,
    pub discovered_url: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadSummary {
    pub files_downloaded: usize,
    pub total_bytes: u64,
    pub dest_dir: String,
    pub sender_url: String,
}

struct AwakeGuard {
    awake: Arc<KeepAwake>,
}

impl AwakeGuard {
    fn acquire(awake: Arc<KeepAwake>) -> Self {
        awake.acquire();
        Self { awake }
    }
}

impl Drop for AwakeGuard {
    fn drop(&mut self) {
        self.awake.release();
    }
}

/// Validates and joins a manifest file path to `dest_dir`, blocking any path traversal (`..`).
fn safe_dest_path(dest_dir: &Path, manifest_path: &str) -> Result<(PathBuf, String), String> {
    let trimmed = manifest_path.trim_start_matches('/');
    let decoded = percent_decode_str(trimmed).decode_utf8_lossy().to_string();

    let mut clean_rel = PathBuf::new();
    for segment in decoded.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err(format!("Blocked unsafe relative path: {}", manifest_path));
        }
        for comp in Path::new(segment).components() {
            match comp {
                Component::Normal(part) => clean_rel.push(part),
                _ => {
                    return Err(format!("Blocked invalid path component in: {}", manifest_path));
                }
            }
        }
    }

    if clean_rel.as_os_str().is_empty() {
        return Err(format!("Empty file path in manifest: {}", manifest_path));
    }

    let file_name = clean_rel
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "download".to_string());

    Ok((dest_dir.join(clean_rel), file_name))
}

pub async fn discover_and_download(
    app: AppHandle,
    awake: Arc<KeepAwake>,
    dest_dir: String,
    cancel_rx: watch::Receiver<bool>,
) -> Result<DownloadSummary, String> {
    let _ = app.emit(
        "receive-progress",
        ReceiveProgressPayload {
            phase: "discovering".into(),
            current_file_index: 0,
            total_files: 0,
            file_name: String::new(),
            bytes_downloaded: 0,
            total_bytes: 0,
            overall_bytes_downloaded: 0,
            overall_total_bytes: 0,
            percentage: 0.0,
            speed_bps: 0,
            status: "Listening on UDP 50050 for local sender...".into(),
            discovered_url: None,
        },
    );

    let maybe_url = discovery::listen_for_sender(cancel_rx.clone()).await?;
    if *cancel_rx.borrow() {
        return Err("Discovery cancelled.".into());
    }

    let Some(sender_url) = maybe_url else {
        let _ = app.emit(
            "receive-progress",
            ReceiveProgressPayload {
                phase: "error".into(),
                current_file_index: 0,
                total_files: 0,
                file_name: String::new(),
                bytes_downloaded: 0,
                total_bytes: 0,
                overall_bytes_downloaded: 0,
                overall_total_bytes: 0,
                percentage: 0.0,
                speed_bps: 0,
                status: "No sender found. Ensure both devices share the same Wi-Fi/Hotspot or enter the URL manually.".into(),
                discovered_url: None,
            },
        );
        return Err("No sender discovered within 15 seconds.".into());
    };

    let _ = app.emit(
        "receive-progress",
        ReceiveProgressPayload {
            phase: "downloading".into(),
            current_file_index: 0,
            total_files: 0,
            file_name: String::new(),
            bytes_downloaded: 0,
            total_bytes: 0,
            overall_bytes_downloaded: 0,
            overall_total_bytes: 0,
            percentage: 0.0,
            speed_bps: 0,
            status: format!("Found sender at {}", sender_url),
            discovered_url: Some(sender_url.clone()),
        },
    );

    download_from_url(app, awake, sender_url, dest_dir, cancel_rx).await
}

pub async fn download_from_url(
    app: AppHandle,
    awake: Arc<KeepAwake>,
    base_url: String,
    dest_dir: String,
    cancel_rx: watch::Receiver<bool>,
) -> Result<DownloadSummary, String> {
    let _guard = AwakeGuard::acquire(awake);

    let clean_base = base_url.trim().trim_end_matches('/').to_string();
    if !clean_base.starts_with("http://") && !clean_base.starts_with("https://") {
        return Err("Please enter a valid URL starting with http:// or https://".into());
    }

    let dest_root = PathBuf::from(&dest_dir);
    tokio::fs::create_dir_all(&dest_root)
        .await
        .map_err(|e| format!("Failed to create destination folder {:?}: {}", dest_root, e))?;

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(6))
        .user_agent("WifiDrop/2.0")
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {}", e))?;

    let _ = app.emit(
        "receive-progress",
        ReceiveProgressPayload {
            phase: "downloading".into(),
            current_file_index: 0,
            total_files: 0,
            file_name: String::new(),
            bytes_downloaded: 0,
            total_bytes: 0,
            overall_bytes_downloaded: 0,
            overall_total_bytes: 0,
            percentage: 0.0,
            speed_bps: 0,
            status: "Fetching file list from sender...".into(),
            discovered_url: Some(clean_base.clone()),
        },
    );

    let manifest_url = format!("{}/manifest.json", clean_base);
    let manifest_resp = client
        .get(&manifest_url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("Failed to connect to {}: {}", manifest_url, e))?;

    if !manifest_resp.status().is_success() {
        return Err(format!(
            "Sender returned HTTP {} for /manifest.json",
            manifest_resp.status()
        ));
    }

    let manifest: RemoteManifest = manifest_resp
        .json()
        .await
        .map_err(|e| format!("Invalid /manifest.json payload: {}", e))?;

    let total_files = manifest.files.len();
    if total_files == 0 {
        return Err("No files are currently shared on this sender.".into());
    }

    let overall_total_bytes: u64 = manifest
        .sizes
        .as_ref()
        .map(|s| manifest.files.iter().filter_map(|f| s.get(f)).sum())
        .unwrap_or(0);

    let mut overall_downloaded = 0u64;
    let overall_start = Instant::now();

    for (idx, manifest_path) in manifest.files.iter().enumerate() {
        if *cancel_rx.borrow() {
            return Err("Download cancelled.".into());
        }

        let current_index = idx + 1;
        let (target_path, file_name) = safe_dest_path(&dest_root, manifest_path)?;

        if let Some(parent) = target_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("Failed to create folder {:?}: {}", parent, e))?;
        }

        let normalized_req_path = if manifest_path.starts_with('/') {
            manifest_path.clone()
        } else {
            format!("/{}", manifest_path)
        };
        let encoded_path = utf8_percent_encode(&normalized_req_path, URL_PATH_ENCODE_SET).to_string();
        let file_url = format!("{}{}", clean_base, encoded_path);

        let mut resp = client
            .get(&file_url)
            .send()
            .await
            .map_err(|e| format!("Failed downloading {}: {}", file_name, e))?;

        if !resp.status().is_success() {
            return Err(format!(
                "Failed downloading {} (HTTP {})",
                file_name,
                resp.status()
            ));
        }

        let file_total_bytes = resp
            .content_length()
            .or_else(|| manifest.sizes.as_ref().and_then(|m| m.get(manifest_path).copied()))
            .unwrap_or(0);

        let mut out_file = tokio::fs::File::create(&target_path)
            .await
            .map_err(|e| format!("Failed creating {:?}: {}", target_path, e))?;

        let mut file_downloaded = 0u64;
        let file_start = Instant::now();
        let mut last_emit = Instant::now();

        loop {
            if *cancel_rx.borrow() {
                drop(out_file);
                let _ = tokio::fs::remove_file(&target_path).await;
                return Err("Download cancelled.".into());
            }

            let chunk_opt = resp
                .chunk()
                .await
                .map_err(|e| format!("Stream error downloading {}: {}", file_name, e))?;

            let Some(chunk) = chunk_opt else {
                break;
            };

            out_file
                .write_all(&chunk)
                .await
                .map_err(|e| format!("Disk write error for {}: {}", file_name, e))?;

            let len = chunk.len() as u64;
            file_downloaded += len;
            overall_downloaded += len;

            if last_emit.elapsed() >= Duration::from_millis(60) {
                let elapsed = file_start.elapsed().as_secs_f64().max(0.001);
                let speed_bps = (file_downloaded as f64 / elapsed) as u64;
                let pct = if overall_total_bytes > 0 {
                    ((overall_downloaded as f64 / overall_total_bytes as f64) * 100.0).min(100.0)
                } else if file_total_bytes > 0 {
                    ((file_downloaded as f64 / file_total_bytes as f64) * 100.0).min(100.0)
                } else {
                    50.0
                };

                let _ = app.emit(
                    "receive-progress",
                    ReceiveProgressPayload {
                        phase: "downloading".into(),
                        current_file_index: current_index,
                        total_files,
                        file_name: file_name.clone(),
                        bytes_downloaded: file_downloaded,
                        total_bytes: file_total_bytes,
                        overall_bytes_downloaded: overall_downloaded,
                        overall_total_bytes,
                        percentage: pct,
                        speed_bps,
                        status: format!(
                            "File {}/{}: {} ({:.0}%)",
                            current_index, total_files, file_name, pct
                        ),
                        discovered_url: Some(clean_base.clone()),
                    },
                );
                last_emit = Instant::now();
            }
        }

        out_file
            .flush()
            .await
            .map_err(|e| format!("Failed flushing {:?}: {}", target_path, e))?;

        let elapsed = file_start.elapsed().as_secs_f64().max(0.001);
        let speed_bps = (file_downloaded as f64 / elapsed) as u64;
        let pct = if overall_total_bytes > 0 {
            ((overall_downloaded as f64 / overall_total_bytes as f64) * 100.0).min(100.0)
        } else {
            ((current_index as f64 / total_files as f64) * 100.0).min(100.0)
        };

        let _ = app.emit(
            "receive-progress",
            ReceiveProgressPayload {
                phase: "downloading".into(),
                current_file_index: current_index,
                total_files,
                file_name: file_name.clone(),
                bytes_downloaded: file_downloaded,
                total_bytes: file_total_bytes,
                overall_bytes_downloaded: overall_downloaded,
                overall_total_bytes,
                percentage: pct,
                speed_bps,
                status: format!("Completed {}/{}: {}", current_index, total_files, file_name),
                discovered_url: Some(clean_base.clone()),
            },
        );
    }

    let total_elapsed = overall_start.elapsed().as_secs_f64().max(0.001);
    let avg_speed = (overall_downloaded as f64 / total_elapsed) as u64;

    let _ = app.emit(
        "receive-progress",
        ReceiveProgressPayload {
            phase: "done".into(),
            current_file_index: total_files,
            total_files,
            file_name: String::new(),
            bytes_downloaded: overall_downloaded,
            total_bytes: overall_downloaded,
            overall_bytes_downloaded: overall_downloaded,
            overall_total_bytes: overall_downloaded,
            percentage: 100.0,
            speed_bps: avg_speed,
            status: format!("All {} file(s) downloaded successfully!", total_files),
            discovered_url: Some(clean_base.clone()),
        },
    );

    Ok(DownloadSummary {
        files_downloaded: total_files,
        total_bytes: overall_downloaded,
        dest_dir,
        sender_url: clean_base,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_dest_path_blocks_traversal() {
        let root = Path::new("C:\\Downloads");
        assert!(safe_dest_path(root, "/../secret.txt").is_err());
        assert!(safe_dest_path(root, "/folder/%2e%2e/secret.txt").is_err());
        assert!(safe_dest_path(root, "/").is_err());

        let (resolved, name) =
            safe_dest_path(root, "/Photos/Trip/img 01.jpg").expect("safe path");
        assert_eq!(name, "img 01.jpg");
        assert_eq!(resolved, root.join("Photos").join("Trip").join("img 01.jpg"));
    }
}
