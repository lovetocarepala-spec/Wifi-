use if_addrs::{get_if_addrs, IfAddr, IfOperStatus};
use serde::{Deserialize, Serialize};
use std::net::{Ipv4Addr, UdpSocket};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NetworkInterfaceInfo {
    pub name: String,
    pub ip: String,
    pub is_hotspot: bool,
    pub is_up: bool,
}

#[derive(Clone, Debug)]
struct Candidate {
    name: String,
    ip: Ipv4Addr,
    netmask: Ipv4Addr,
    is_hotspot: bool,
    score: i32,
}

fn is_virtual_interface_name(name_lower: &str) -> bool {
    const VIRTUAL_KEYWORDS: &[&str] = &[
        "vethernet",
        "hyper-v",
        "wsl",
        "docker",
        "vbox",
        "virtualbox",
        "vmware",
        "vmnet",
        "tailscale",
        "zerotier",
        "wireguard",
        "tun",
        "tap",
        "utun",
        "loopback",
        "teredo",
        "isatap",
        "tap-",
        "openvpn",
        "hotspotshield",
    ];
    VIRTUAL_KEYWORDS.iter().any(|k| name_lower.contains(k))
}

fn is_hotspot_interface(name: &str, ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let name_lower = name.to_ascii_lowercase();

    #[cfg(target_os = "windows")]
    {
        // Windows Mobile Hotspot / ICS always assigns 192.168.137.1 (or 192.168.137.x).
        if ip == Ipv4Addr::new(192, 168, 137, 1) {
            return true;
        }
        if octets[0] == 192 && octets[1] == 168 && octets[2] == 137 {
            return true;
        }
        if name_lower.contains("wi-fi direct") || name_lower.contains("local area connection*") {
            return !ip.is_link_local();
        }
        false
    }

    #[cfg(target_os = "linux")]
    {
        // NetworkManager hotspot default gateway is 10.42.0.1.
        if ip == Ipv4Addr::new(10, 42, 0, 1) {
            return true;
        }
        if octets[0] == 10 && octets[1] == 42 && octets[2] == 0 {
            return true;
        }
        if name_lower.starts_with("ap") && !ip.is_link_local() {
            return true;
        }
        false
    }

    #[cfg(target_os = "macos")]
    {
        // macOS Internet Sharing bridge interface is bridge100.
        let _ = octets;
        name_lower == "bridge100" && !ip.is_link_local()
    }

    #[cfg(target_os = "android")]
    {
        // Android Wi-Fi Hotspot / tethering commonly uses 192.168.43.1 or 192.168.137.1,
        // or softap interfaces (ap0 / swlan0 / wlan1).
        if ip == Ipv4Addr::new(192, 168, 43, 1) || ip == Ipv4Addr::new(192, 168, 137, 1) {
            return true;
        }
        if octets[0] == 192 && octets[1] == 168 && (octets[2] == 43 || octets[2] == 137) {
            return true;
        }
        if (name_lower.starts_with("ap")
            || name_lower.starts_with("swlan")
            || name_lower == "wlan1")
            && !ip.is_link_local()
        {
            return true;
        }
        false
    }

    #[cfg(target_os = "ios")]
    {
        // iOS Personal Hotspot bridge uses 172.20.10.1/28 (bridge100 / ap1).
        if ip == Ipv4Addr::new(172, 20, 10, 1) {
            return true;
        }
        if octets[0] == 172 && octets[1] == 20 && octets[2] == 10 {
            return true;
        }
        if (name_lower == "bridge100" || name_lower == "ap1") && !ip.is_link_local() {
            return true;
        }
        false
    }

    #[cfg(not(any(
        target_os = "windows",
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        target_os = "ios"
    )))]
    {
        let _ = (octets, name_lower);
        false
    }
}

fn default_route_ip() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("10.255.255.255:1").ok()?;
    match sock.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

fn collect_candidates() -> Vec<Candidate> {
    let Ok(ifaces) = get_if_addrs() else {
        return Vec::new();
    };

    let primary_lan = default_route_ip();
    let mut candidates = Vec::new();

    for iface in ifaces {
        if iface.is_loopback() || iface.oper_status != IfOperStatus::Up {
            continue;
        }

        let IfAddr::V4(v4) = iface.addr else {
            continue;
        };

        let ip = v4.ip;
        if ip.is_loopback() || ip.is_unspecified() {
            continue;
        }

        let name_lower = iface.name.to_ascii_lowercase();
        let hotspot = is_hotspot_interface(&iface.name, ip);

        if ip.is_link_local() && !hotspot {
            continue;
        }

        let mut score = 0;

        if hotspot {
            score += 1000;
            // Exact canonical hotspot gateway IPs get top score.
            if ip == Ipv4Addr::new(192, 168, 137, 1)
                || ip == Ipv4Addr::new(10, 42, 0, 1)
                || ip == Ipv4Addr::new(192, 168, 43, 1)
                || ip == Ipv4Addr::new(172, 20, 10, 1)
                || name_lower == "bridge100"
            {
                score += 500;
            }
        }

        if Some(ip) == primary_lan {
            score += 250;
        }

        if ip.is_private() {
            score += 100;
        }

        if is_virtual_interface_name(&name_lower) && !hotspot {
            score -= 300;
        }

        // Prefer common Wi-Fi / Ethernet interface names on macOS/Linux/Windows.
        if name_lower.contains("wi-fi")
            || name_lower.contains("wifi")
            || name_lower.starts_with("wl")
            || name_lower == "en0"
        {
            score += 40;
        }

        candidates.push(Candidate {
            name: iface.name,
            ip,
            netmask: v4.netmask,
            is_hotspot: hotspot,
            score,
        });
    }

    candidates.sort_by(|a, b| b.score.cmp(&a.score));
    candidates
}

/// Returns the active hotspot gateway IPv4 address if a hotspot interface is currently up.
pub fn detect_hotspot_ip() -> Option<String> {
    collect_candidates()
        .into_iter()
        .find(|c| c.is_hotspot)
        .map(|c| c.ip.to_string())
}

/// Detects the best non-loopback IPv4 address.
/// When `prefer_hotspot` is true (or whenever an active hotspot interface is detected),
/// hotspot gateway IPs take highest priority.
pub fn detect_best_ip(prefer_hotspot: bool) -> String {
    let candidates = collect_candidates();

    if prefer_hotspot {
        if let Some(hs) = candidates.iter().find(|c| c.is_hotspot) {
            return hs.ip.to_string();
        }
    }

    if let Some(hs) = candidates.iter().find(|c| c.is_hotspot) {
        return hs.ip.to_string();
    }

    if let Some(best) = candidates.first() {
        return best.ip.to_string();
    }

    default_route_ip()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

/// Returns all directed IPv4 broadcast addresses across active non-loopback interfaces,
/// plus global `255.255.255.255`, prioritizing hotspot interfaces first.
pub fn broadcast_targets() -> Vec<Ipv4Addr> {
    let mut targets = Vec::new();
    let candidates = collect_candidates();

    for c in candidates {
        let ip_u32 = u32::from(c.ip);
        let mask_u32 = u32::from(c.netmask);
        if mask_u32 != 0 {
            let bcast = Ipv4Addr::from(ip_u32 | !mask_u32);
            if !targets.contains(&bcast) {
                targets.push(bcast);
            }
        }
    }

    let global = Ipv4Addr::BROADCAST;
    if !targets.contains(&global) {
        targets.push(global);
    }

    targets
}

/// Returns interface IPv4 address by exact interface name (e.g. `bridge100`, `en0` on macOS).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn interface_ipv4_by_name(target_name: &str) -> Option<String> {
    let Ok(ifaces) = get_if_addrs() else {
        return None;
    };
    for iface in ifaces {
        if iface.oper_status == IfOperStatus::Up
            && iface.name.eq_ignore_ascii_case(target_name)
        {
            if let IfAddr::V4(v4) = iface.addr {
                if !v4.ip.is_loopback() && !v4.ip.is_link_local() && !v4.ip.is_unspecified() {
                    return Some(v4.ip.to_string());
                }
            }
        }
    }
    None
}

#[tauri::command]
pub fn list_local_ips() -> Vec<NetworkInterfaceInfo> {
    collect_candidates()
        .into_iter()
        .map(|c| NetworkInterfaceInfo {
            name: c.name,
            ip: c.ip.to_string(),
            is_hotspot: c.is_hotspot,
            is_up: true,
        })
        .collect()
}
