use crate::network;
use rand::Rng;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum HotspotMode {
    Native,
    Guided,
    Unsupported,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HotspotStatus {
    pub active: bool,
    pub ssid: String,
    pub password: String,
    pub ip_address: Option<String>,
    pub mode: HotspotMode,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DefaultHotspotCredentials {
    pub ssid: String,
    pub password: String,
}

pub fn generate_default_ssid() -> String {
    const CHARSET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::thread_rng();
    let suffix: String = (0..4)
        .map(|_| CHARSET[rng.gen_range(0..CHARSET.len())] as char)
        .collect();
    format!("WifiDrop-{}", suffix)
}

pub fn generate_default_password() -> String {
    const CHARSET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut rng = rand::thread_rng();
    (0..8)
        .map(|_| CHARSET[rng.gen_range(0..CHARSET.len())] as char)
        .collect()
}

fn resolve_credentials(
    ssid: Option<String>,
    password: Option<String>,
    fallback_ssid: &str,
    fallback_password: &str,
) -> Result<(String, String), String> {
    let final_ssid = ssid
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if fallback_ssid.is_empty() {
                generate_default_ssid()
            } else {
                fallback_ssid.to_string()
            }
        });

    if final_ssid.len() > 32 {
        return Err("Hotspot SSID must be 32 bytes or fewer.".into());
    }

    let final_pass = password
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| {
            if fallback_password.is_empty() {
                generate_default_password()
            } else {
                fallback_password.to_string()
            }
        });

    if final_pass.len() < 8 || final_pass.len() > 63 {
        return Err("Hotspot password must be between 8 and 63 characters (WPA2 requirement).".into());
    }

    Ok((final_ssid, final_pass))
}

#[cfg(target_os = "windows")]
mod platform {
    use super::*;
    use std::sync::mpsc::{self, Sender};
    use std::time::Duration;
    use windows::core::HSTRING;
    use windows::Devices::WiFiDirect::{
        WiFiDirectAdvertisementListenStateDiscoverability, WiFiDirectAdvertisementPublisher,
        WiFiDirectAdvertisementPublisherStatus, WiFiDirectConnectionListener,
    };
    use windows::Networking::Connectivity::{ConnectionProfile, NetworkInformation};
    use windows::Networking::NetworkOperators::{
        NetworkOperatorTetheringAccessPointConfiguration, NetworkOperatorTetheringManager,
        TetheringCapability, TetheringOperationStatus, TetheringOperationalState,
    };
    use windows::Security::Credentials::PasswordCredential;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    enum ActiveEngine {
        None,
        Tethering(NetworkOperatorTetheringManager),
        WiFiDirect {
            publisher: WiFiDirectAdvertisementPublisher,
            _listener: WiFiDirectConnectionListener,
        },
    }

    enum Cmd {
        Start {
            ssid: String,
            password: String,
            reply: mpsc::SyncSender<Result<HotspotStatus, String>>,
        },
        Stop {
            reply: mpsc::SyncSender<Result<HotspotStatus, String>>,
        },
        Status {
            ssid: String,
            password: String,
            reply: mpsc::SyncSender<HotspotStatus>,
        },
    }

    pub struct PlatformHotspot {
        tx: Sender<Cmd>,
    }

    impl PlatformHotspot {
        pub fn new(default_ssid: String, default_password: String) -> Self {
            let (tx, rx) = mpsc::channel::<Cmd>();
            std::thread::Builder::new()
                .name("wifidrop-win-hotspot".into())
                .spawn(move || {
                    unsafe {
                        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    }
                    let mut engine = ActiveEngine::None;
                    let mut current_ssid = default_ssid;
                    let mut current_password = default_password;
                    let mut current_message = "Hotspot inactive".to_string();

                    while let Ok(cmd) = rx.recv() {
                        match cmd {
                            Cmd::Start {
                                ssid,
                                password,
                                reply,
                            } => {
                                let res = start_on_com_thread(
                                    &mut engine,
                                    &ssid,
                                    &password,
                                );
                                match res {
                                    Ok(status) => {
                                        current_ssid = status.ssid.clone();
                                        current_password = status.password.clone();
                                        current_message = status.message.clone();
                                        let _ = reply.send(Ok(status));
                                    }
                                    Err(err) => {
                                        current_message = err.clone();
                                        let _ = reply.send(Err(err));
                                    }
                                }
                            }
                            Cmd::Stop { reply } => {
                                let res = stop_on_com_thread(
                                    &mut engine,
                                    &current_ssid,
                                    &current_password,
                                );
                                match &res {
                                    Ok(status) => current_message = status.message.clone(),
                                    Err(err) => current_message = err.clone(),
                                }
                                let _ = reply.send(res);
                            }
                            Cmd::Status {
                                ssid,
                                password,
                                reply,
                            } => {
                                let status = status_on_com_thread(
                                    &mut engine,
                                    &ssid,
                                    &password,
                                    &current_message,
                                );
                                let _ = reply.send(status);
                            }
                        }
                    }

                    // Ensure cleanup if worker channel closes
                    let _ = stop_on_com_thread(&mut engine, &current_ssid, &current_password);
                })
                .expect("failed to spawn Windows hotspot worker");

            Self { tx }
        }

        pub fn start(&self, ssid: String, password: String) -> Result<HotspotStatus, String> {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            self.tx
                .send(Cmd::Start {
                    ssid,
                    password,
                    reply: reply_tx,
                })
                .map_err(|e| format!("Hotspot worker unavailable: {}", e))?;
            reply_rx
                .recv_timeout(Duration::from_secs(20))
                .map_err(|_| "Timed out waiting for Windows hotspot activation.".to_string())?
        }

        pub fn stop(&self) -> Result<HotspotStatus, String> {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            self.tx
                .send(Cmd::Stop { reply: reply_tx })
                .map_err(|e| format!("Hotspot worker unavailable: {}", e))?;
            reply_rx
                .recv_timeout(Duration::from_secs(12))
                .map_err(|_| "Timed out stopping Windows hotspot.".to_string())?
        }

        pub fn status(&self, ssid: &str, password: &str) -> HotspotStatus {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            if self
                .tx
                .send(Cmd::Status {
                    ssid: ssid.to_string(),
                    password: password.to_string(),
                    reply: reply_tx,
                })
                .is_ok()
            {
                if let Ok(st) = reply_rx.recv_timeout(Duration::from_secs(3)) {
                    return st;
                }
            }
            HotspotStatus {
                active: false,
                ssid: ssid.to_string(),
                password: password.to_string(),
                ip_address: None,
                mode: HotspotMode::Native,
                message: "Hotspot status unavailable".into(),
            }
        }
    }

    fn collect_profiles() -> Vec<ConnectionProfile> {
        let mut profiles = Vec::new();
        if let Ok(internet) = NetworkInformation::GetInternetConnectionProfile() {
            profiles.push(internet);
        }
        if let Ok(list) = NetworkInformation::GetConnectionProfiles() {
            for p in &list {
                profiles.push(p);
            }
        }
        profiles
    }

    fn try_tethering(ssid: &str, password: &str) -> Result<NetworkOperatorTetheringManager, String> {
        let profiles = collect_profiles();
        if profiles.is_empty() {
            return Err("No active Windows network connection profile found for Mobile Hotspot.".into());
        }

        let mut last_reason = String::from("Mobile Hotspot unavailable on current network adapter.");

        for profile in profiles {
            let cap = NetworkOperatorTetheringManager::GetTetheringCapabilityFromConnectionProfile(&profile);
            if let Ok(cap_val) = cap {
                if cap_val != TetheringCapability::Enabled {
                    last_reason = format!("Tethering capability returned {:?}.", cap_val);
                    continue;
                }
            }

            let manager = match NetworkOperatorTetheringManager::CreateFromConnectionProfile(&profile) {
                Ok(m) => m,
                Err(e) => {
                    last_reason = format!("CreateFromConnectionProfile failed: {}", e);
                    continue;
                }
            };

            if let Ok(state) = manager.TetheringOperationalState() {
                if state == TetheringOperationalState::On {
                    if let Ok(stop_op) = manager.StopTetheringAsync() {
                        let _ = stop_op.join();
                        std::thread::sleep(Duration::from_millis(350));
                    }
                }
            }

            let config = manager
                .GetCurrentAccessPointConfiguration()
                .or_else(|_| NetworkOperatorTetheringAccessPointConfiguration::new())
                .map_err(|e| format!("Failed to obtain hotspot configuration: {}", e))?;

            config
                .SetSsid(&HSTRING::from(ssid))
                .map_err(|e| format!("Failed to set hotspot SSID: {}", e))?;
            config
                .SetPassphrase(&HSTRING::from(password))
                .map_err(|e| format!("Failed to set hotspot password: {}", e))?;

            manager
                .ConfigureAccessPointAsync(&config)
                .map_err(|e| format!("ConfigureAccessPointAsync failed: {}", e))?
                .join()
                .map_err(|e| format!("Failed applying hotspot SSID/password: {}", e))?;

            let start_res = manager
                .StartTetheringAsync()
                .map_err(|e| format!("StartTetheringAsync failed: {}", e))?
                .join()
                .map_err(|e| format!("Failed starting Windows Mobile Hotspot: {}", e))?;

            let op_status = start_res.Status().unwrap_or(TetheringOperationStatus::Unknown);
            if op_status == TetheringOperationStatus::Success
                || op_status == TetheringOperationStatus::AlreadyOn
            {
                return Ok(manager);
            }

            let extra = start_res
                .AdditionalErrorMessage()
                .map(|s| s.to_string())
                .unwrap_or_default();
            last_reason = if extra.is_empty() {
                format!("Mobile Hotspot returned status {:?}.", op_status)
            } else {
                format!("Mobile Hotspot status {:?}: {}", op_status, extra)
            };
        }

        Err(last_reason)
    }

    fn try_wifi_direct(
        ssid: &str,
        password: &str,
    ) -> Result<(WiFiDirectAdvertisementPublisher, WiFiDirectConnectionListener), String> {
        let publisher = WiFiDirectAdvertisementPublisher::new()
            .map_err(|e| format!("WiFiDirectAdvertisementPublisher::new failed: {}", e))?;
        let listener = WiFiDirectConnectionListener::new()
            .map_err(|e| format!("WiFiDirectConnectionListener::new failed: {}", e))?;

        let adv = publisher
            .Advertisement()
            .map_err(|e| format!("Failed accessing WiFiDirectAdvertisement: {}", e))?;

        let _ = adv.SetListenStateDiscoverability(
            WiFiDirectAdvertisementListenStateDiscoverability::Intensive,
        );
        let _ = adv.SetIsAutonomousGroupOwnerEnabled(true);

        let legacy = adv
            .LegacySettings()
            .map_err(|e| format!("Failed accessing WiFiDirectLegacySettings: {}", e))?;
        legacy
            .SetIsEnabled(true)
            .map_err(|e| format!("Failed enabling Wi-Fi Direct Legacy SoftAP: {}", e))?;
        legacy
            .SetSsid(&HSTRING::from(ssid))
            .map_err(|e| format!("Failed setting Wi-Fi Direct SSID: {}", e))?;

        let cred = PasswordCredential::CreatePasswordCredential(
            &HSTRING::from("WifiDrop"),
            &HSTRING::from(ssid),
            &HSTRING::from(password),
        )
        .map_err(|e| format!("Failed creating PasswordCredential: {}", e))?;

        legacy
            .SetPassphrase(&cred)
            .map_err(|e| format!("Failed setting Wi-Fi Direct passphrase: {}", e))?;

        publisher
            .Start()
            .map_err(|e| format!("Failed starting Wi-Fi Direct SoftAP: {}", e))?;

        for _ in 0..20 {
            match publisher.Status() {
                Ok(st) if st == WiFiDirectAdvertisementPublisherStatus::Started => {
                    return Ok((publisher, listener));
                }
                Ok(st) if st == WiFiDirectAdvertisementPublisherStatus::Aborted => {
                    let _ = publisher.Stop();
                    return Err("Wi-Fi Direct SoftAP aborted by Windows wireless driver.".into());
                }
                _ => std::thread::sleep(Duration::from_millis(120)),
            }
        }

        let _ = publisher.Stop();
        Err("Timed out waiting for Wi-Fi Direct SoftAP to start.".into())
    }

    fn wait_for_hotspot_ip() -> String {
        for _ in 0..20 {
            if let Some(ip) = network::detect_hotspot_ip() {
                return ip;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        network::detect_hotspot_ip().unwrap_or_else(|| "192.168.137.1".to_string())
    }

    fn start_on_com_thread(
        engine: &mut ActiveEngine,
        ssid: &str,
        password: &str,
    ) -> Result<HotspotStatus, String> {
        let _ = stop_on_com_thread(engine, ssid, password);

        match try_tethering(ssid, password) {
            Ok(manager) => {
                let ip = wait_for_hotspot_ip();
                *engine = ActiveEngine::Tethering(manager);
                Ok(HotspotStatus {
                    active: true,
                    ssid: ssid.to_string(),
                    password: password.to_string(),
                    ip_address: Some(ip),
                    mode: HotspotMode::Native,
                    message: "Windows Mobile Hotspot active".into(),
                })
            }
            Err(tether_err) => match try_wifi_direct(ssid, password) {
                Ok((publisher, listener)) => {
                    let ip = wait_for_hotspot_ip();
                    *engine = ActiveEngine::WiFiDirect {
                        publisher,
                        _listener: listener,
                    };
                    Ok(HotspotStatus {
                        active: true,
                        ssid: ssid.to_string(),
                        password: password.to_string(),
                        ip_address: Some(ip),
                        mode: HotspotMode::Native,
                        message: "Wi-Fi Direct SoftAP active".into(),
                    })
                }
                Err(wfd_err) => Err(format!(
                    "Unable to start Windows Personal Hotspot. Mobile Hotspot: {} | Wi-Fi Direct fallback: {}",
                    tether_err, wfd_err
                )),
            },
        }
    }

    fn stop_on_com_thread(
        engine: &mut ActiveEngine,
        ssid: &str,
        password: &str,
    ) -> Result<HotspotStatus, String> {
        let prev = std::mem::replace(engine, ActiveEngine::None);
        match prev {
            ActiveEngine::None => {}
            ActiveEngine::Tethering(manager) => {
                if let Ok(op) = manager.StopTetheringAsync() {
                    let _ = op.join();
                }
            }
            ActiveEngine::WiFiDirect {
                publisher,
                _listener,
            } => {
                let _ = publisher.Stop();
                drop(publisher);
                drop(_listener);
            }
        }

        // Also ensure any externally active tethering created earlier is stopped if we had none
        Ok(HotspotStatus {
            active: false,
            ssid: ssid.to_string(),
            password: password.to_string(),
            ip_address: None,
            mode: HotspotMode::Native,
            message: "Hotspot stopped".into(),
        })
    }

    fn status_on_com_thread(
        engine: &mut ActiveEngine,
        ssid: &str,
        password: &str,
        last_message: &str,
    ) -> HotspotStatus {
        let mut active = false;
        let mut msg = last_message.to_string();

        match engine {
            ActiveEngine::None => {
                if let Some(ip) = network::detect_hotspot_ip() {
                    return HotspotStatus {
                        active: true,
                        ssid: ssid.to_string(),
                        password: password.to_string(),
                        ip_address: Some(ip),
                        mode: HotspotMode::Native,
                        message: "Windows hotspot interface active".into(),
                    };
                }
            }
            ActiveEngine::Tethering(manager) => {
                let is_on = manager
                    .TetheringOperationalState()
                    .map(|s| s == TetheringOperationalState::On || s == TetheringOperationalState::InTransition)
                    .unwrap_or(false);
                if is_on {
                    active = true;
                } else {
                    *engine = ActiveEngine::None;
                    msg = "Hotspot inactive".into();
                }
            }
            ActiveEngine::WiFiDirect { publisher, .. } => {
                let is_on = publisher
                    .Status()
                    .map(|s| s == WiFiDirectAdvertisementPublisherStatus::Started)
                    .unwrap_or(false);
                if is_on {
                    active = true;
                } else {
                    *engine = ActiveEngine::None;
                    msg = "Hotspot inactive".into();
                }
            }
        }

        let ip_address = if active {
            Some(network::detect_hotspot_ip().unwrap_or_else(|| "192.168.137.1".to_string()))
        } else {
            None
        };

        HotspotStatus {
            active,
            ssid: ssid.to_string(),
            password: password.to_string(),
            ip_address,
            mode: HotspotMode::Native,
            message: msg,
        }
    }

}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::io::ErrorKind;
    use std::process::Command;
    use std::time::Duration;

    pub struct PlatformHotspot {
        active: std::sync::atomic::AtomicBool,
        last_message: std::sync::Mutex<String>,
    }

    impl PlatformHotspot {
        pub fn new(_default_ssid: String, _default_password: String) -> Self {
            Self {
                active: std::sync::atomic::AtomicBool::new(false),
                last_message: std::sync::Mutex::new("Hotspot inactive".into()),
            }
        }

        fn ensure_nmcli() -> Result<(), String> {
            match Command::new("nmcli").arg("--version").output() {
                Ok(out) if out.status.success() => Ok(()),
                Ok(_) => Err("NetworkManager CLI (nmcli) returned an unexpected error.".into()),
                Err(e) if e.kind() == ErrorKind::NotFound => Err(
                    "NetworkManager CLI (nmcli) is missing. Install NetworkManager to create a Personal Hotspot on Linux."
                        .into(),
                ),
                Err(e) => Err(format!("Failed to invoke nmcli: {}", e)),
            }
        }

        fn find_ap_wifi_iface() -> Result<String, String> {
            let output = Command::new("nmcli")
                .args(["-t", "-f", "DEVICE,TYPE,STATE", "device"])
                .output()
                .map_err(|e| format!("Failed listing network devices via nmcli: {}", e))?;

            if !output.status.success() {
                let err = String::from_utf8_lossy(&output.stderr);
                return Err(format!("nmcli device listing failed: {}", err.trim()));
            }

            let stdout = String::from_utf8_lossy(&output.stdout);
            let mut wifi_ifaces = Vec::new();
            for line in stdout.lines() {
                let parts: Vec<&str> = line.split(':').collect();
                if parts.len() >= 2 && parts[1].eq_ignore_ascii_case("wifi") && !parts[0].is_empty() {
                    wifi_ifaces.push(parts[0].to_string());
                }
            }

            if wifi_ifaces.is_empty() {
                return Err("No Wi-Fi adapter detected by NetworkManager (nmcli).".into());
            }

            for iface in &wifi_ifaces {
                if let Ok(prop_out) = Command::new("nmcli")
                    .args(["-t", "-f", "WIFI-PROPERTIES.AP", "device", "show", iface])
                    .output()
                {
                    let prop_str = String::from_utf8_lossy(&prop_out.stdout).to_ascii_lowercase();
                    if prop_str.contains("yes") {
                        return Ok(iface.clone());
                    }
                }
            }

            Ok(wifi_ifaces[0].clone())
        }

        pub fn start(&self, ssid: String, password: String) -> Result<HotspotStatus, String> {
            Self::ensure_nmcli()?;
            let iface = Self::find_ap_wifi_iface()?;

            // Tear down any lingering Hotspot connection first
            let _ = Command::new("nmcli")
                .args(["connection", "down", "Hotspot"])
                .output();

            let out = Command::new("nmcli")
                .args([
                    "device",
                    "wifi",
                    "hotspot",
                    "ifname",
                    &iface,
                    "ssid",
                    &ssid,
                    "password",
                    &password,
                ])
                .output()
                .map_err(|e| format!("Failed running nmcli hotspot command: {}", e))?;

            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let combined = if !stderr.is_empty() { stderr } else { stdout };
                let lower = combined.to_ascii_lowercase();
                if lower.contains("not authorized")
                    || lower.contains("permission")
                    || lower.contains("privileges")
                    || lower.contains("polkit")
                {
                    return Err(format!(
                        "Permission denied starting hotspot via nmcli: {}. Grant NetworkManager hotspot privileges or run with appropriate polkit permissions.",
                        combined
                    ));
                }
                return Err(format!("nmcli hotspot failed: {}", combined));
            }

            let mut ip = None;
            for _ in 0..15 {
                if let Some(found) = network::detect_hotspot_ip() {
                    ip = Some(found);
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            let ip_val = ip.unwrap_or_else(|| "10.42.0.1".to_string());

            self.active.store(true, std::sync::atomic::Ordering::SeqCst);
            if let Ok(mut g) = self.last_message.lock() {
                *g = format!("Linux hotspot active on {}", iface);
            }

            Ok(HotspotStatus {
                active: true,
                ssid,
                password,
                ip_address: Some(ip_val),
                mode: HotspotMode::Native,
                message: format!("Linux hotspot active on {}", iface),
            })
        }

        pub fn stop(&self) -> Result<HotspotStatus, String> {
            let _ = Command::new("nmcli")
                .args(["connection", "down", "Hotspot"])
                .output();
            self.active.store(false, std::sync::atomic::Ordering::SeqCst);
            if let Ok(mut g) = self.last_message.lock() {
                *g = "Hotspot stopped".into();
            }
            Ok(HotspotStatus {
                active: false,
                ssid: String::new(),
                password: String::new(),
                ip_address: None,
                mode: HotspotMode::Native,
                message: "Hotspot stopped".into(),
            })
        }

        pub fn status(&self, ssid: &str, password: &str) -> HotspotStatus {
            let nmcli_ok = Self::ensure_nmcli().is_ok();
            let hotspot_ip = network::detect_hotspot_ip();
            let is_active = self.active.load(std::sync::atomic::Ordering::SeqCst) || hotspot_ip.is_some();
            let msg = self
                .last_message
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "Hotspot inactive".into());

            HotspotStatus {
                active: is_active,
                ssid: ssid.to_string(),
                password: password.to_string(),
                ip_address: if is_active {
                    Some(hotspot_ip.unwrap_or_else(|| "10.42.0.1".to_string()))
                } else {
                    None
                },
                mode: if nmcli_ok {
                    HotspotMode::Native
                } else {
                    HotspotMode::Unsupported
                },
                message: if nmcli_ok {
                    msg
                } else {
                    "nmcli not found — install NetworkManager for native Linux hotspot".into()
                },
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::process::Command;

    pub struct PlatformHotspot;

    impl PlatformHotspot {
        pub fn new(_default_ssid: String, _default_password: String) -> Self {
            Self
        }

        pub fn start(&self, ssid: String, password: String) -> Result<HotspotStatus, String> {
            Ok(self.status(&ssid, &password))
        }

        pub fn stop(&self) -> Result<HotspotStatus, String> {
            Ok(self.status("", ""))
        }

        pub fn status(&self, ssid: &str, password: &str) -> HotspotStatus {
            let bridge_ip = network::interface_ipv4_by_name("bridge100");
            let en0_ip = network::interface_ipv4_by_name("en0");

            if let Some(ip) = bridge_ip {
                HotspotStatus {
                    active: true,
                    ssid: ssid.to_string(),
                    password: password.to_string(),
                    ip_address: Some(ip),
                    mode: HotspotMode::Guided,
                    message: "macOS Internet Sharing detected (bridge100 active)".into(),
                }
            } else {
                let extra = en0_ip
                    .map(|ip| format!(" (en0 currently at {})", ip))
                    .unwrap_or_default();
                HotspotStatus {
                    active: false,
                    ssid: ssid.to_string(),
                    password: password.to_string(),
                    ip_address: None,
                    mode: HotspotMode::Guided,
                    message: format!(
                        "Open macOS Internet Sharing settings and turn on Wi-Fi sharing. Watching bridge100{}...",
                        extra
                    ),
                }
            }
        }

        pub fn open_sharing_settings() -> Result<(), String> {
            Command::new("open")
                .arg("x-apple.systempreferences:com.apple.Sharing-Settings.extension")
                .spawn()
                .map_err(|e| format!("Failed opening macOS Internet Sharing settings: {}", e))?;
            Ok(())
        }
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
mod platform {
    use super::*;

    pub struct PlatformHotspot;

    impl PlatformHotspot {
        pub fn new(_default_ssid: String, _default_password: String) -> Self {
            Self
        }

        pub fn start(&self, ssid: String, password: String) -> Result<HotspotStatus, String> {
            Ok(self.status(&ssid, &password))
        }

        pub fn stop(&self) -> Result<HotspotStatus, String> {
            Ok(self.status("", ""))
        }

        pub fn status(&self, ssid: &str, password: &str) -> HotspotStatus {
            let detected_ip = network::detect_hotspot_ip();

            #[cfg(target_os = "android")]
            let (subnet_hint, guide_msg) = (
                "192.168.43.1 / 192.168.137.1",
                "Open Android Settings -> Network & internet -> Hotspot & tethering -> Wi-Fi hotspot and enable it. Watching for 192.168.43.1 / 192.168.137.1...",
            );

            #[cfg(target_os = "ios")]
            let (subnet_hint, guide_msg) = (
                "172.20.10.1",
                "Open iOS Settings -> Personal Hotspot and enable Allow Others to Join. Watching for 172.20.10.1...",
            );

            if let Some(ip) = detected_ip {
                HotspotStatus {
                    active: true,
                    ssid: ssid.to_string(),
                    password: password.to_string(),
                    ip_address: Some(ip.clone()),
                    mode: HotspotMode::Guided,
                    message: format!("Mobile Personal Hotspot active ({} on {})", ip, subnet_hint),
                }
            } else {
                HotspotStatus {
                    active: false,
                    ssid: ssid.to_string(),
                    password: password.to_string(),
                    ip_address: None,
                    mode: HotspotMode::Guided,
                    message: guide_msg.into(),
                }
            }
        }
    }
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    target_os = "ios"
)))]
mod platform {
    use super::*;

    pub struct PlatformHotspot;

    impl PlatformHotspot {
        pub fn new(_default_ssid: String, _default_password: String) -> Self {
            Self
        }

        pub fn start(&self, _ssid: String, _password: String) -> Result<HotspotStatus, String> {
            Err("Personal Hotspot creation is not supported on this platform.".into())
        }

        pub fn stop(&self) -> Result<HotspotStatus, String> {
            Ok(self.status("", ""))
        }

        pub fn status(&self, ssid: &str, password: &str) -> HotspotStatus {
            HotspotStatus {
                active: false,
                ssid: ssid.to_string(),
                password: password.to_string(),
                ip_address: None,
                mode: HotspotMode::Unsupported,
                message: "Personal Hotspot is unsupported on this OS.".into(),
            }
        }
    }
}

struct HotspotInner {
    ssid: String,
    password: String,
    guided_watching: bool,
}

pub struct HotspotManager {
    inner: Mutex<HotspotInner>,
    platform: platform::PlatformHotspot,
}

impl HotspotManager {
    pub fn new() -> Self {
        let ssid = generate_default_ssid();
        let password = generate_default_password();
        let platform = platform::PlatformHotspot::new(ssid.clone(), password.clone());
        Self {
            inner: Mutex::new(HotspotInner {
                ssid,
                password,
                guided_watching: false,
            }),
            platform,
        }
    }

    pub async fn default_credentials(&self) -> DefaultHotspotCredentials {
        let guard = self.inner.lock().await;
        DefaultHotspotCredentials {
            ssid: guard.ssid.clone(),
            password: guard.password.clone(),
        }
    }

    pub async fn start(
        &self,
        ssid: Option<String>,
        password: Option<String>,
    ) -> Result<HotspotStatus, String> {
        let (final_ssid, final_password) = {
            let mut guard = self.inner.lock().await;
            let (s, p) = resolve_credentials(ssid, password, &guard.ssid, &guard.password)?;
            guard.ssid = s.clone();
            guard.password = p.clone();
            guard.guided_watching = true;
            (s, p)
        };

        let platform = &self.platform;
        // Run potentially blocking WinRT/CLI hotspot activation on tokio blocking pool
        let s_clone = final_ssid.clone();
        let p_clone = final_password.clone();
        tokio::task::block_in_place(|| platform.start(s_clone, p_clone))
    }

    pub async fn stop(&self) -> Result<HotspotStatus, String> {
        let (ssid, password) = {
            let mut guard = self.inner.lock().await;
            guard.guided_watching = false;
            (guard.ssid.clone(), guard.password.clone())
        };

        let mut status = tokio::task::block_in_place(|| self.platform.stop())?;
        if status.ssid.is_empty() {
            status.ssid = ssid;
        }
        if status.password.is_empty() {
            status.password = password;
        }
        Ok(status)
    }

    pub fn stop_sync_for_exit(&self) {
        let _ = self.platform.stop();
    }

    pub async fn get_status(&self) -> HotspotStatus {
        let (ssid, password, watching) = {
            let guard = self.inner.lock().await;
            (
                guard.ssid.clone(),
                guard.password.clone(),
                guard.guided_watching,
            )
        };

        #[allow(unused_mut)]
        let mut status = tokio::task::block_in_place(|| self.platform.status(&ssid, &password));
        if status.mode == HotspotMode::Guided && !watching && !status.active {
            #[cfg(target_os = "macos")]
            {
                status.message = "Enable toggle to guide macOS Internet Sharing setup".into();
            }
            #[cfg(any(target_os = "android", target_os = "ios"))]
            {
                status.message = "Enable toggle and turn on Personal Hotspot in device Settings".into();
            }
        }
        status
    }

    pub async fn is_guided_watching(&self) -> bool {
        self.inner.lock().await.guided_watching
    }
}

pub fn open_macos_sharing_settings_impl() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        return platform::PlatformHotspot::open_sharing_settings();
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("macOS Sharing settings shortcut is only available on macOS.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_credentials_match_requirements() {
        let ssid = generate_default_ssid();
        assert!(ssid.starts_with("WifiDrop-"));
        assert_eq!(ssid.len(), "WifiDrop-".len() + 4);

        let pass = generate_default_password();
        assert_eq!(pass.len(), 8);
        assert!(pass.chars().all(|c| c.is_ascii_alphanumeric()));
    }

    #[test]
    fn credential_validation_enforces_wpa2_bounds() {
        assert!(resolve_credentials(None, Some("short".into()), "WifiDrop-1234", "12345678").is_err());
        let (s, p) =
            resolve_credentials(Some("  MyDrop  ".into()), Some("Secret123".into()), "A", "12345678")
                .expect("valid credentials");
        assert_eq!(s, "MyDrop");
        assert_eq!(p, "Secret123");
    }

    #[cfg(target_os = "windows")]
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "Toggles real Windows Personal Hotspot adapter"]
    async fn windows_hotspot_start_status_stop_live() {
        let manager = HotspotManager::new();
        let started = manager
            .start(Some("WifiDrop-Test".into()), Some("TestPass99".into()))
            .await
            .expect("hotspot should start on Windows");
        println!("Live hotspot started: {:?}", started);
        assert!(started.active);
        assert_eq!(started.ssid, "WifiDrop-Test");
        assert_eq!(started.password, "TestPass99");
        assert!(started.ip_address.is_some());

        let status = manager.get_status().await;
        assert!(status.active);

        let stopped = manager.stop().await.expect("hotspot should stop");
        assert!(!stopped.active);
    }
}
