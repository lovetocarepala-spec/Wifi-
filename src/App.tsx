import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ArrowDownToLine, ArrowUpFromLine, Usb, Wifi } from "lucide-react";
import { SendTab } from "./components/SendTab";
import { ReceiveTab } from "./components/ReceiveTab";
import type { PortablePathsInfo } from "./types";

type ActiveTab = "send" | "receive";

export function App() {
  const [activeTab, setActiveTab] = useState<ActiveTab>("send");
  const [portableInfo, setPortableInfo] = useState<PortablePathsInfo | null>(
    null
  );

  useEffect(() => {
    invoke<PortablePathsInfo>("get_portable_paths_info")
      .then(setPortableInfo)
      .catch(() => {});
  }, []);

  return (
    <div className="app-shell">
      <header className="app-header">
        <div className="brand">
          <div className="brand-logo">
            <Wifi size={20} />
          </div>
          <div>
            <h1>WifiDrop</h1>
            <span className="brand-sub">Zero-Install Portable Wi-Fi Transfer</span>
          </div>
        </div>

        <div className="header-right">
          {portableInfo?.portable_media && (
            <span className="portable-pill" title={portableInfo.exe_dir}>
              <Usb size={13} />
              USB Portable Mode
            </span>
          )}
          <nav className="tab-bar" aria-label="Transfer Mode">
            <button
              type="button"
              className={`tab-btn ${activeTab === "send" ? "active" : ""}`}
              onClick={() => setActiveTab("send")}
            >
              <ArrowUpFromLine size={16} />
              Send
            </button>
            <button
              type="button"
              className={`tab-btn ${activeTab === "receive" ? "active" : ""}`}
              onClick={() => setActiveTab("receive")}
            >
              <ArrowDownToLine size={16} />
              Receive
            </button>
          </nav>
        </div>
      </header>

      <main className="app-main">
        <div style={{ display: activeTab === "send" ? "block" : "none" }}>
          <SendTab platform={portableInfo?.platform} />
        </div>
        <div style={{ display: activeTab === "receive" ? "block" : "none" }}>
          <ReceiveTab />
        </div>
      </main>
    </div>
  );
}

export default App;
