use crate::network;
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::{watch, Notify, RwLock};
use tokio::task::JoinHandle;

pub const UDP_DISCOVERY_PORT: u16 = 50050;
pub const URL_PREFIX: &str = "WIFI_BEAMER_URL:";

pub struct UdpBroadcaster {
    url: Arc<RwLock<String>>,
    notify: Arc<Notify>,
    stop_tx: Option<watch::Sender<bool>>,
    task: Option<JoinHandle<()>>,
}

impl UdpBroadcaster {
    pub fn new() -> Self {
        Self {
            url: Arc::new(RwLock::new(String::new())),
            notify: Arc::new(Notify::new()),
            stop_tx: None,
            task: None,
        }
    }

    pub async fn start(&mut self, initial_url: String) -> Result<(), String> {
        self.stop().await;

        {
            let mut guard = self.url.write().await;
            *guard = initial_url;
        }

        let std_sock = StdUdpSocket::bind("0.0.0.0:0")
            .map_err(|e| format!("Failed to bind UDP broadcaster socket: {}", e))?;
        std_sock
            .set_broadcast(true)
            .map_err(|e| format!("Failed to enable UDP broadcast: {}", e))?;
        std_sock
            .set_nonblocking(true)
            .map_err(|e| format!("Failed to set UDP socket nonblocking: {}", e))?;

        let socket = UdpSocket::from_std(std_sock)
            .map_err(|e| format!("Failed to wrap tokio UDP socket: {}", e))?;

        let (stop_tx, mut stop_rx) = watch::channel(false);
        let url_arc = self.url.clone();
        let notify = self.notify.clone();

        let handle = tokio::spawn(async move {
            loop {
                if *stop_rx.borrow() {
                    break;
                }

                let current_url = url_arc.read().await.clone();
                if !current_url.is_empty() {
                    let payload = format!("{}{}", URL_PREFIX, current_url);
                    let bytes = payload.as_bytes();
                    for target_ip in network::broadcast_targets() {
                        let addr = SocketAddr::from((target_ip, UDP_DISCOVERY_PORT));
                        let _ = socket.send_to(bytes, addr).await;
                    }
                }

                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {},
                    _ = notify.notified() => {},
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            break;
                        }
                    }
                }
            }
        });

        self.stop_tx = Some(stop_tx);
        self.task = Some(handle);
        Ok(())
    }

    pub async fn update_url(&self, new_url: String) {
        {
            let mut guard = self.url.write().await;
            *guard = new_url;
        }
        self.notify.notify_one();
    }

    pub async fn stop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(true);
        }
        self.notify.notify_one();
        if let Some(handle) = self.task.take() {
            let _ = tokio::time::timeout(Duration::from_millis(500), handle).await;
        }
    }
}

/// Listens on UDP port 50050 for up to 15 seconds for a `WIFI_BEAMER_URL:<url>` broadcast.
pub async fn listen_for_sender(mut cancel_rx: watch::Receiver<bool>) -> Result<Option<String>, String> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        .map_err(|e| format!("Failed to create UDP listener socket: {}", e))?;
    sock.set_reuse_address(true)
        .map_err(|e| format!("Failed to set SO_REUSEADDR on UDP listener: {}", e))?;

    #[cfg(all(unix, not(target_os = "solaris"), not(target_os = "illumos")))]
    let _ = sock.set_reuse_port(true);

    let bind_addr: SocketAddr = format!("0.0.0.0:{}", UDP_DISCOVERY_PORT)
        .parse()
        .map_err(|e| format!("Invalid bind address: {}", e))?;
    sock.bind(&bind_addr.into())
        .map_err(|e| format!("Socket bind error on port {}: {}", UDP_DISCOVERY_PORT, e))?;
    sock.set_nonblocking(true)
        .map_err(|e| format!("Failed to set nonblocking on UDP listener: {}", e))?;

    let std_sock: StdUdpSocket = sock.into();
    let socket = UdpSocket::from_std(std_sock)
        .map_err(|e| format!("Failed to convert UDP listener socket: {}", e))?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut buf = [0u8; 2048];

    loop {
        if *cancel_rx.borrow() {
            return Ok(None);
        }

        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Ok(None);
        }

        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => {
                return Ok(None);
            }
            changed = cancel_rx.changed() => {
                if changed.is_ok() && *cancel_rx.borrow() {
                    return Ok(None);
                }
            }
            recv = socket.recv_from(&mut buf) => {
                match recv {
                    Ok((len, _peer)) => {
                        if let Ok(msg) = std::str::from_utf8(&buf[..len]) {
                            if let Some(url) = msg.strip_prefix(URL_PREFIX) {
                                let trimmed = url.trim();
                                if !trimmed.is_empty() {
                                    return Ok(Some(trimmed.to_string()));
                                }
                            }
                        }
                    }
                    Err(e) => {
                        return Err(format!("UDP receive error: {}", e));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn udp_broadcaster_and_listener_exchange_url() {
        let mut broadcaster = UdpBroadcaster::new();
        let expected = "http://127.0.0.1:8080".to_string();
        broadcaster.start(expected.clone()).await.expect("broadcaster starts");

        let (_tx, rx) = watch::channel(false);
        let found = listen_for_sender(rx).await.expect("listener succeeds");
        broadcaster.stop().await;

        assert_eq!(found, Some(expected));
    }
}
