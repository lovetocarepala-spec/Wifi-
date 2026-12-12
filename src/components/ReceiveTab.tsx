import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import {
  CheckCircle2,
  Download,
  FolderOpen,
  Loader2,
  Radar,
  XCircle,
} from "lucide-react";
import type { DownloadSummary, ReceiveProgressPayload } from "../types";
import { formatBytes, formatSpeed } from "../utils/format";

export function ReceiveTab() {
  const [destDir, setDestDir] = useState("");
  const [manualUrl, setManualUrl] = useState("http://");
  const [busy, setBusy] = useState(false);
  const [progress, setProgress] = useState<ReceiveProgressPayload | null>(null);
  const [summary, setSummary] = useState<DownloadSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    invoke<string>("get_default_download_dir")
      .then((dir) => setDestDir(dir))
      .catch(() => {});

    const unlisten = listen<ReceiveProgressPayload>(
      "receive-progress",
      (event) => {
        setProgress(event.payload);
        if (event.payload.discoveredUrl) {
          setManualUrl(event.payload.discoveredUrl);
        }
      }
    );

    return () => {
      unlisten.then((fn) => fn());
    };
  }, []);

  const handleBrowseFolder = async () => {
    const chosen = await open({
      title: "Choose Save Destination",
      directory: true,
      multiple: false,
      defaultPath: destDir || undefined,
    });
    if (typeof chosen === "string" && chosen.length > 0) {
      setDestDir(chosen);
    }
  };

  const handleAutoDiscover = async () => {
    if (!destDir) {
      setError("Please select a save folder first.");
      return;
    }
    setBusy(true);
    setError(null);
    setSummary(null);
    try {
      const result = await invoke<DownloadSummary>(
        "auto_discover_and_download",
        {
          destDir,
        }
      );
      setSummary(result);
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleManualDownload = async () => {
    const trimmed = manualUrl.trim();
    if (!trimmed || trimmed === "http://" || trimmed === "https://") {
      setError("Please enter a valid Sender URL (e.g. http://192.168.137.1:8080).");
      return;
    }
    if (!destDir) {
      setError("Please select a save folder first.");
      return;
    }
    setBusy(true);
    setError(null);
    setSummary(null);
    try {
      const result = await invoke<DownloadSummary>("download_from_sender_url", {
        url: trimmed,
        destDir,
      });
      setSummary(result);
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleCancel = async () => {
    try {
      await invoke("cancel_receive");
    } catch {
      // Ignore cancel errors
    }
  };

  return (
    <div className="tab-content">
      {/* Save Destination Card */}
      <section className="card">
        <h3>Save Destination</h3>
        <p className="muted-sm">
          Received files and folder structures are saved directly into this
          directory.
        </p>

        <div className="dest-picker-row">
          <input
            type="text"
            readOnly
            value={destDir}
            className="mono-input"
            placeholder="Loading default folder..."
          />
          <button
            type="button"
            className="btn btn-secondary"
            onClick={handleBrowseFolder}
            disabled={busy}
          >
            <FolderOpen size={16} />
            Browse...
          </button>
        </div>
      </section>

      {/* Auto-Discover & Manual URL Card */}
      <section className="card">
        <h3>Receive Files &amp; Folders</h3>
        <p className="muted-sm">
          Listen automatically for a sender broadcasting on UDP port 50050, or
          enter the sender URL directly.
        </p>

        <div className="receive-actions">
          <button
            type="button"
            className="btn btn-primary btn-lg"
            onClick={handleAutoDiscover}
            disabled={busy}
          >
            {busy ? (
              <Loader2 size={18} className="spin" />
            ) : (
              <Radar size={18} />
            )}
            Auto-Discover &amp; Download
          </button>

          {busy && (
            <button
              type="button"
              className="btn btn-ghost"
              onClick={handleCancel}
            >
              <XCircle size={16} />
              Cancel
            </button>
          )}
        </div>

        <div className="divider-label">
          <span>OR Manual Entry</span>
        </div>

        <div className="manual-url-row">
          <input
            type="text"
            value={manualUrl}
            onChange={(e) => setManualUrl(e.target.value)}
            placeholder="http://192.168.137.1:8080"
            disabled={busy}
            className="mono-input"
            onKeyDown={(e) => {
              if (e.key === "Enter" && !busy) {
                handleManualDownload();
              }
            }}
          />
          <button
            type="button"
            className="btn btn-secondary"
            onClick={handleManualDownload}
            disabled={busy}
          >
            <Download size={16} />
            Download
          </button>
        </div>

        {progress && (
          <div className="progress-box">
            <div className="progress-header">
              <span>{progress.status}</span>
              <span>
                {Math.round(progress.percentage)}%
                {progress.speedBps > 0
                  ? ` • ${formatSpeed(progress.speedBps)}`
                  : ""}
              </span>
            </div>
            <div className="progress-track">
              <div
                className={`progress-fill ${
                  progress.phase === "done"
                    ? "done"
                    : progress.phase === "discovering"
                    ? "indeterminate"
                    : ""
                }`}
                style={{
                  width:
                    progress.phase === "discovering"
                      ? "35%"
                      : `${Math.min(100, progress.percentage)}%`,
                }}
              />
            </div>
            {progress.fileName && progress.totalFiles > 0 && (
              <div className="progress-sub">
                {progress.fileName} — {formatBytes(progress.bytesDownloaded)}
                {progress.totalBytes > 0
                  ? ` / ${formatBytes(progress.totalBytes)}`
                  : ""}
              </div>
            )}
          </div>
        )}

        {summary && (
          <div className="alert-success">
            <CheckCircle2 size={18} />
            <div>
              <strong>
                Downloaded {summary.filesDownloaded} file(s) (
                {formatBytes(summary.totalBytes)})
              </strong>
              <div className="muted-sm">Saved to {summary.destDir}</div>
            </div>
          </div>
        )}

        {error && <div className="alert-error">{error}</div>}
      </section>
    </div>
  );
}
