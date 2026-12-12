import { useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { exists } from "@tauri-apps/plugin-fs";
import { QRCodeSVG } from "qrcode.react";
import {
  Check,
  Copy,
  Eye,
  EyeOff,
  File as FileIcon,
  Folder,
  FolderPlus,
  Loader2,
  Play,
  Plus,
  Radio,
  RefreshCw,
  Settings,
  Square,
  Trash2,
  Wifi,
  X,
} from "lucide-react";
import type {
  DefaultHotspotCredentials,
  HotspotStatus,
  InspectedItem,
  InspectedSelection,
  ServerUrlChangedPayload,
  ShareStatus,
  SharedInputItem,
  TransferProgressPayload,
} from "../types";
import { buildWifiQrPayload, formatBytes, formatSpeed } from "../utils/format";

function CopyField({
  label,
  value,
  mono = true,
}: {
  label: string;
  value: string;
  mono?: boolean;
}) {
  const [copied, setCopied] = useState(false);

  const handleCopy = async () => {
    if (!value) return;
    try {
      await navigator.clipboard.writeText(value);
      setCopied(true);
      setTimeout(() => setCopied(false), 1600);
    } catch {
      // Clipboard fallback ignored if unfocused
    }
  };

  return (
    <div className="copy-field">
      <span className="copy-label">{label}</span>
      <div className="copy-row">
        <input
          type="text"
          readOnly
          value={value}
          className={mono ? "mono-input" : ""}
        />
        <button
          type="button"
          className="icon-btn"
          onClick={handleCopy}
          title={`Copy ${label}`}
        >
          {copied ? <Check size={15} className="text-green" /> : <Copy size={15} />}
        </button>
      </div>
    </div>
  );
}

export function SendTab({ platform = "unknown" }: { platform?: string }) {
  const [rawItems, setRawItems] = useState<SharedInputItem[]>([]);
  const [inspected, setInspected] = useState<InspectedItem[]>([]);
  const [totalFiles, setTotalFiles] = useState(0);
  const [totalBytes, setTotalBytes] = useState(0);

  const [sharing, setSharing] = useState(false);
  const [shareUrl, setShareUrl] = useState("");
  const [shareBusy, setShareBusy] = useState(false);
  const [shareError, setShareError] = useState<string | null>(null);
  const [transferProgress, setTransferProgress] =
    useState<TransferProgressPayload | null>(null);

  const [ssidInput, setSsidInput] = useState("");
  const [passwordInput, setPasswordInput] = useState("");
  const [showPassword, setShowPassword] = useState(false);
  const [hotspotStatus, setHotspotStatus] = useState<HotspotStatus>({
    active: false,
    ssid: "",
    password: "",
    ip_address: null,
    mode: "native",
    message: "Hotspot inactive",
  });
  const [hotspotBusy, setHotspotBusy] = useState(false);
  const [hotspotError, setHotspotError] = useState<string | null>(null);
  const [guidedEnabled, setGuidedEnabled] = useState(false);

  useEffect(() => {
    let mounted = true;

    const init = async () => {
      try {
        const creds = await invoke<DefaultHotspotCredentials>(
          "get_default_hotspot_credentials"
        );
        const hs = await invoke<HotspotStatus>("get_hotspot_status");
        if (!mounted) return;
        setSsidInput(hs.ssid || creds.ssid);
        setPasswordInput(hs.password || creds.password);
        setHotspotStatus(hs);
      } catch {
        // Initial status fallback
      }
    };
    init();

    const unlistenProgress = listen<TransferProgressPayload>(
      "transfer-progress",
      (event) => {
        setTransferProgress(event.payload);
      }
    );

    const unlistenHotspot = listen<HotspotStatus>(
      "hotspot-status-changed",
      (event) => {
        setHotspotStatus(event.payload);
        if (event.payload.ssid) setSsidInput(event.payload.ssid);
        if (event.payload.password) setPasswordInput(event.payload.password);
      }
    );

    const unlistenUrl = listen<ServerUrlChangedPayload>(
      "server-url-changed",
      (event) => {
        setShareUrl(event.payload.url);
      }
    );

    return () => {
      mounted = false;
      unlistenProgress.then((fn) => fn());
      unlistenHotspot.then((fn) => fn());
      unlistenUrl.then((fn) => fn());
    };
  }, []);

  const refreshSelectionStats = async (nextItems: SharedInputItem[]) => {
    setRawItems(nextItems);
    if (nextItems.length === 0) {
      setInspected([]);
      setTotalFiles(0);
      setTotalBytes(0);
      return;
    }
    try {
      const summary = await invoke<InspectedSelection>("inspect_shared_paths", {
        items: nextItems,
      });
      setInspected(summary.items);
      setTotalFiles(summary.totalFiles);
      setTotalBytes(summary.totalBytes);
    } catch (err) {
      setShareError(String(err));
    }
  };

  const handleAddFiles = async () => {
    setShareError(null);
    const picked = await open({
      title: "Select Files to Share",
      multiple: true,
      directory: false,
    });
    if (!picked) return;
    const paths = Array.isArray(picked) ? picked : [picked];
    const existing = new Set(rawItems.map((i) => i.path));
    const additions: SharedInputItem[] = [];
    for (const p of paths) {
      if (!existing.has(p)) {
        const ok = await exists(p).catch(() => true);
        if (ok) {
          additions.push({ kind: "file", path: p });
        }
      }
    }
    if (additions.length > 0) {
      await refreshSelectionStats([...rawItems, ...additions]);
    }
  };

  const handleAddFolder = async () => {
    setShareError(null);
    const picked = await open({
      title: "Select Folder to Share",
      multiple: true,
      directory: true,
    });
    if (!picked) return;
    const paths = Array.isArray(picked) ? picked : [picked];
    const existing = new Set(rawItems.map((i) => i.path));
    const additions: SharedInputItem[] = paths
      .filter((p) => !existing.has(p))
      .map((p) => ({ kind: "folder", path: p }));
    if (additions.length > 0) {
      await refreshSelectionStats([...rawItems, ...additions]);
    }
  };

  const handleRemoveItem = async (pathToRemove: string) => {
    const next = rawItems.filter((i) => i.path !== pathToRemove);
    await refreshSelectionStats(next);
    if (next.length === 0 && sharing) {
      await handleStopSharing();
    }
  };

  const handleClearList = async () => {
    if (sharing) {
      await handleStopSharing();
    }
    setShareError(null);
    setTransferProgress(null);
    await refreshSelectionStats([]);
  };

  const handleStartSharing = async () => {
    if (rawItems.length === 0) {
      setShareError("Please add files or folders first.");
      return;
    }
    setShareBusy(true);
    setShareError(null);
    try {
      const status = await invoke<ShareStatus>("start_sharing", {
        items: rawItems,
      });
      setSharing(status.sharing);
      setShareUrl(status.url);
      setTransferProgress({
        direction: "send",
        fileName: "",
        urlPath: "",
        bytesTransferred: 0,
        totalBytes: 0,
        percentage: 0,
        speedBps: 0,
        status: "Waiting for device connection...",
      });
    } catch (err) {
      setShareError(String(err));
      setSharing(false);
    } finally {
      setShareBusy(false);
    }
  };

  const handleStopSharing = async () => {
    setShareBusy(true);
    try {
      await invoke("stop_sharing");
      setSharing(false);
      setShareUrl("");
      setTransferProgress(null);
    } catch (err) {
      setShareError(String(err));
    } finally {
      setShareBusy(false);
    }
  };

  const handleToggleHotspot = async () => {
    setHotspotError(null);
    if (hotspotStatus.active || guidedEnabled) {
      setHotspotBusy(true);
      try {
        const status = await invoke<HotspotStatus>("stop_hotspot");
        setHotspotStatus(status);
        setGuidedEnabled(false);
      } catch (err) {
        setHotspotError(String(err));
      } finally {
        setHotspotBusy(false);
      }
      return;
    }

    setHotspotBusy(true);
    try {
      const status = await invoke<HotspotStatus>("start_hotspot", {
        ssid: ssidInput.trim() || null,
        password: passwordInput.trim() || null,
      });
      setHotspotStatus(status);
      if (status.mode === "guided") {
        setGuidedEnabled(true);
      }
    } catch (err) {
      setHotspotError(String(err));
    } finally {
      setHotspotBusy(false);
    }
  };

  const handleOpenMacosSharing = async () => {
    setHotspotError(null);
    try {
      await invoke("open_macos_sharing_settings");
    } catch (err) {
      setHotspotError(String(err));
    }
  };

  const handleRegenerateCreds = () => {
    const chars = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    const pwChars =
      "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let suffix = "";
    for (let i = 0; i < 4; i++) {
      suffix += chars[Math.floor(Math.random() * chars.length)];
    }
    let pw = "";
    for (let i = 0; i < 8; i++) {
      pw += pwChars[Math.floor(Math.random() * pwChars.length)];
    }
    setSsidInput(`WifiDrop-${suffix}`);
    setPasswordInput(pw);
  };

  const activeHotspotUrl = useMemo(() => {
    if (sharing && shareUrl) return shareUrl;
    if (hotspotStatus.active && hotspotStatus.ip_address) {
      return `http://${hotspotStatus.ip_address}:8080`;
    }
    return "";
  }, [sharing, shareUrl, hotspotStatus]);

  const wifiQrValue = useMemo(() => {
    if (!hotspotStatus.active || !hotspotStatus.ssid) return "";
    return buildWifiQrPayload(hotspotStatus.ssid, hotspotStatus.password);
  }, [hotspotStatus]);

  const isGuided = hotspotStatus.mode === "guided";
  const isMacGuided = isGuided && platform === "macos";
  const isMobileGuided = isGuided && (platform === "android" || platform === "ios");
  const isToggleChecked = hotspotStatus.active || (isGuided && guidedEnabled);

  return (
    <div className="tab-content">
      {/* Personal Hotspot Card */}
      <section className="card hotspot-card">
        <div className="card-header-row">
          <div className="card-title-group">
            <div className={`icon-badge ${hotspotStatus.active ? "active" : ""}`}>
              <Wifi size={18} />
            </div>
            <div>
              <h3>Create Personal Hotspot</h3>
              <p className="muted-sm">
                {isMacGuided
                  ? "Guided macOS Internet Sharing with automatic bridge100 detection"
                  : isMobileGuided
                  ? "Guided mobile Personal Hotspot with automatic subnet detection"
                  : "Direct zero-router Wi-Fi bridge for instant phone or PC transfers"}
              </p>
            </div>
          </div>

          <button
            type="button"
            role="switch"
            aria-checked={isToggleChecked}
            disabled={hotspotBusy || hotspotStatus.mode === "unsupported"}
            onClick={handleToggleHotspot}
            className={`toggle-switch ${isToggleChecked ? "on" : ""}`}
          >
            <span className="toggle-knob" />
          </button>
        </div>

        <div className="hotspot-fields">
          <div className="field-group">
            <label htmlFor="hs-ssid">Network Name (SSID)</label>
            <input
              id="hs-ssid"
              type="text"
              value={ssidInput}
              disabled={hotspotStatus.active || hotspotBusy}
              onChange={(e) => setSsidInput(e.target.value)}
              placeholder="WifiDrop-XXXX"
              maxLength={32}
            />
          </div>

          <div className="field-group">
            <label htmlFor="hs-pass">Password (WPA2, 8+ chars)</label>
            <div className="password-input-wrap">
              <input
                id="hs-pass"
                type={showPassword ? "text" : "password"}
                value={passwordInput}
                disabled={hotspotStatus.active || hotspotBusy}
                onChange={(e) => setPasswordInput(e.target.value)}
                placeholder="8-character password"
                maxLength={63}
              />
              <button
                type="button"
                className="icon-btn-inline"
                onClick={() => setShowPassword((s) => !s)}
                title={showPassword ? "Hide password" : "Show password"}
              >
                {showPassword ? <EyeOff size={15} /> : <Eye size={15} />}
              </button>
            </div>
          </div>

          {!hotspotStatus.active && !hotspotBusy && (
            <button
              type="button"
              className="btn btn-ghost btn-sm regen-btn"
              onClick={handleRegenerateCreds}
              title="Generate fresh random SSID and password"
            >
              <RefreshCw size={14} />
              New
            </button>
          )}
        </div>

        {isGuided && (
          <div className="guided-bar">
            {isMacGuided && (
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                onClick={handleOpenMacosSharing}
              >
                <Settings size={14} />
                Open Internet Sharing Settings
              </button>
            )}
            <span className={`poll-pill ${hotspotStatus.active ? "live" : ""}`}>
              <span className="pulse-dot" />
              {hotspotStatus.active
                ? `Hotspot active (${hotspotStatus.ip_address})`
                : isMacGuided
                ? "Polling bridge100 / en0..."
                : platform === "ios"
                ? "Watching iOS Personal Hotspot (172.20.10.1)..."
                : "Watching Android Wi-Fi Hotspot (192.168.43.1 / 192.168.137.1)..."}
            </span>
          </div>
        )}

        <div className="status-footnote">
          <span
            className={`status-pill ${
              hotspotStatus.active ? "pill-green" : "pill-muted"
            }`}
          >
            {hotspotBusy
              ? "Configuring hotspot..."
              : hotspotStatus.active
              ? `Active • ${hotspotStatus.ip_address ?? "Hotspot Ready"}`
              : hotspotStatus.message}
          </span>
        </div>

        {hotspotError && <div className="alert-error">{hotspotError}</div>}
      </section>

      {/* File & Folder Selection Card */}
      <section className="card">
        <div className="card-header-row">
          <div>
            <h3>Files &amp; Folders to Send</h3>
            <p className="muted-sm">
              {totalFiles > 0
                ? `${totalFiles} file(s) across ${inspected.length} item(s) • ${formatBytes(
                    totalBytes
                  )}`
                : "Select files or folders to host on your local Wi-Fi"}
            </p>
          </div>

          <div className="btn-row">
            <button
              type="button"
              className="btn btn-secondary"
              onClick={handleAddFiles}
              disabled={shareBusy}
            >
              <Plus size={16} />
              Add Files
            </button>
            <button
              type="button"
              className="btn btn-secondary"
              onClick={handleAddFolder}
              disabled={shareBusy}
            >
              <FolderPlus size={16} />
              Add Folder
            </button>
            <button
              type="button"
              className="btn btn-ghost"
              onClick={handleClearList}
              disabled={rawItems.length === 0 || shareBusy}
            >
              <Trash2 size={16} />
              Clear List
            </button>
          </div>
        </div>

        {inspected.length > 0 ? (
          <ul className="file-list">
            {inspected.map((item) => (
              <li key={item.path} className="file-row">
                <div className="file-row-main">
                  {item.kind === "folder" ? (
                    <Folder size={16} className="text-blue" />
                  ) : (
                    <FileIcon size={16} className="text-muted" />
                  )}
                  <div className="file-meta">
                    <span className="file-name" title={item.path}>
                      {item.name}
                    </span>
                    <span className="file-sub">
                      {item.kind === "folder"
                        ? `${item.fileCount} files • ${formatBytes(item.totalBytes)}`
                        : formatBytes(item.totalBytes)}
                    </span>
                  </div>
                </div>
                <button
                  type="button"
                  className="icon-btn"
                  onClick={() => handleRemoveItem(item.path)}
                  title="Remove item"
                >
                  <X size={14} />
                </button>
              </li>
            ))}
          </ul>
        ) : (
          <div className="empty-dropzone">
            No items selected yet. Click <strong>Add Files</strong> or{" "}
            <strong>Add Folder</strong> above.
          </div>
        )}

        <div className="share-action-bar">
          {!sharing ? (
            <button
              type="button"
              className="btn btn-primary btn-lg"
              disabled={rawItems.length === 0 || shareBusy}
              onClick={handleStartSharing}
            >
              {shareBusy ? (
                <Loader2 size={18} className="spin" />
              ) : (
                <Play size={18} />
              )}
              Start Sharing
            </button>
          ) : (
            <button
              type="button"
              className="btn btn-danger btn-lg"
              disabled={shareBusy}
              onClick={handleStopSharing}
            >
              <Square size={16} />
              Stop Sharing
            </button>
          )}

          {sharing && (
            <span className="broadcast-badge">
              <Radio size={15} className="pulse-icon" />
              Broadcasting on UDP 50050 &amp; HTTP 8080
            </span>
          )}
        </div>

        {shareError && <div className="alert-error">{shareError}</div>}

        {transferProgress && (
          <div className="progress-box">
            <div className="progress-header">
              <span>{transferProgress.status}</span>
              <span>
                {Math.round(transferProgress.percentage)}%
                {transferProgress.speedBps > 0
                  ? ` • ${formatSpeed(transferProgress.speedBps)}`
                  : ""}
              </span>
            </div>
            <div className="progress-track">
              <div
                className={`progress-fill ${
                  transferProgress.percentage >= 100 ? "done" : ""
                }`}
                style={{ width: `${Math.min(100, transferProgress.percentage)}%` }}
              />
            </div>
          </div>
        )}
      </section>

      {/* Dual-QR or Single-QR Connection Card */}
      {(hotspotStatus.active || sharing) && (
        <section className="card qr-section">
          {hotspotStatus.active ? (
            <div className="dual-qr-grid">
              <div className="qr-card">
                <div className="qr-step-badge">Step 1: Join Wi-Fi QR</div>
                <div className="qr-box">
                  <QRCodeSVG value={wifiQrValue} size={156} level="M" />
                </div>
                <p className="qr-hint">
                  Scan with phone camera to join this Personal Hotspot
                </p>
                <CopyField label="Wi-Fi SSID" value={hotspotStatus.ssid} />
                <CopyField label="Password" value={hotspotStatus.password} />
              </div>

              <div className="qr-card">
                <div className="qr-step-badge step-2">
                  Step 2: Open Transfer QR
                </div>
                <div className="qr-box">
                  <QRCodeSVG value={activeHotspotUrl} size={156} level="M" />
                </div>
                <p className="qr-hint">
                  {sharing
                    ? "Scan to browse & download shared files"
                    : "Click Start Sharing above, then scan to open files"}
                </p>
                <CopyField label="Transfer URL" value={activeHotspotUrl} />
              </div>
            </div>
          ) : (
            <div className="single-qr-wrap">
              <div className="qr-card single">
                <div className="qr-step-badge step-2">Open Transfer QR</div>
                <div className="qr-box">
                  <QRCodeSVG value={shareUrl} size={168} level="M" />
                </div>
                <p className="qr-hint">
                  Scan on another device on the same Wi-Fi network, or open the
                  URL below
                </p>
                <CopyField label="Direct Receiver URL" value={shareUrl} />
              </div>
            </div>
          )}
        </section>
      )}
    </div>
  );
}
