export type HotspotMode = "native" | "guided" | "unsupported";

export interface HotspotStatus {
  active: boolean;
  ssid: string;
  password: string;
  ip_address: string | null;
  mode: HotspotMode;
  message: string;
}

export interface DefaultHotspotCredentials {
  ssid: string;
  password: string;
}

export interface SharedInputItem {
  kind: "file" | "folder";
  path: string;
}

export interface InspectedItem {
  kind: "file" | "folder";
  path: string;
  name: string;
  fileCount: number;
  totalBytes: number;
}

export interface InspectedSelection {
  items: InspectedItem[];
  totalFiles: number;
  totalBytes: number;
}

export interface ShareStatus {
  sharing: boolean;
  url: string;
  ip: string;
  port: number;
  totalFiles: number;
  hotspotActive: boolean;
}

export interface ServerUrlChangedPayload {
  url: string;
  ip: string;
  hotspotActive: boolean;
}

export interface TransferProgressPayload {
  direction: string;
  fileName: string;
  urlPath: string;
  bytesTransferred: number;
  totalBytes: number;
  percentage: number;
  speedBps: number;
  status: string;
}

export interface ReceiveProgressPayload {
  phase: "discovering" | "downloading" | "done" | "error" | "cancelled";
  currentFileIndex: number;
  totalFiles: number;
  fileName: string;
  bytesDownloaded: number;
  totalBytes: number;
  overallBytesDownloaded: number;
  overallTotalBytes: number;
  percentage: number;
  speedBps: number;
  status: string;
  discoveredUrl: string | null;
}

export interface DownloadSummary {
  filesDownloaded: number;
  totalBytes: number;
  destDir: string;
  senderUrl: string;
}

export interface PortablePathsInfo {
  exe_dir: string;
  data_dir: string;
  default_download_dir: string;
  portable_media: boolean;
  platform?: "windows" | "macos" | "linux" | "android" | "ios" | "unknown";
}
