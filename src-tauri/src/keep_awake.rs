use std::sync::Mutex;

#[cfg(target_os = "windows")]
mod platform {
    use std::sync::mpsc::{self, Sender};
    use std::sync::OnceLock;
    use windows::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
    };

    enum SleepCmd {
        Prevent,
        Allow,
    }

    static SLEEP_TX: OnceLock<Sender<SleepCmd>> = OnceLock::new();

    fn worker_sender() -> &'static Sender<SleepCmd> {
        SLEEP_TX.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<SleepCmd>();
            std::thread::Builder::new()
                .name("wifidrop-keep-awake".into())
                .spawn(move || {
                    while let Ok(cmd) = rx.recv() {
                        unsafe {
                            match cmd {
                                SleepCmd::Prevent => {
                                    SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
                                }
                                SleepCmd::Allow => {
                                    SetThreadExecutionState(ES_CONTINUOUS);
                                }
                            }
                        }
                    }
                    unsafe {
                        SetThreadExecutionState(ES_CONTINUOUS);
                    }
                })
                .expect("failed to spawn keep-awake thread");
            tx
        })
    }

    pub struct PlatformAwake;

    impl PlatformAwake {
        pub fn new() -> Self {
            Self
        }

        pub fn prevent(&mut self) {
            let _ = worker_sender().send(SleepCmd::Prevent);
        }

        pub fn allow(&mut self) {
            let _ = worker_sender().send(SleepCmd::Allow);
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::process::{Child, Command};

    pub struct PlatformAwake {
        child: Option<Child>,
    }

    impl PlatformAwake {
        pub fn new() -> Self {
            Self { child: None }
        }

        pub fn prevent(&mut self) {
            if self.child.is_some() {
                return;
            }
            let pid = std::process::id().to_string();
            if let Ok(child) = Command::new("caffeinate").args(["-i", "-w", &pid]).spawn() {
                self.child = Some(child);
            }
        }

        pub fn allow(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    impl Drop for PlatformAwake {
        fn drop(&mut self) {
            self.allow();
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::process::{Child, Command, Stdio};

    pub struct PlatformAwake {
        child: Option<Child>,
        dbus_cookie: Option<u32>,
    }

    impl PlatformAwake {
        pub fn new() -> Self {
            Self {
                child: None,
                dbus_cookie: None,
            }
        }

        pub fn prevent(&mut self) {
            if self.child.is_some() || self.dbus_cookie.is_some() {
                return;
            }

            if let Ok(child) = Command::new("systemd-inhibit")
                .args([
                    "--what=sleep:idle",
                    "--who=WifiDrop",
                    "--why=Active Wi-Fi file transfer",
                    "--mode=block",
                    "sleep",
                    "86400",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                self.child = Some(child);
                return;
            }

            // Fallback via org.freedesktop.ScreenSaver D-Bus interface
            if let Ok(out) = Command::new("dbus-send")
                .args([
                    "--session",
                    "--dest=org.freedesktop.ScreenSaver",
                    "--type=method_call",
                    "--print-reply=literal",
                    "/org/freedesktop/ScreenSaver",
                    "org.freedesktop.ScreenSaver.Inhibit",
                    "string:WifiDrop",
                    "string:Active Wi-Fi file transfer",
                ])
                .output()
            {
                if out.status.success() {
                    let text = String::from_utf8_lossy(&out.stdout);
                    if let Some(cookie) = text
                        .split_whitespace()
                        .last()
                        .and_then(|s| s.parse::<u32>().ok())
                    {
                        self.dbus_cookie = Some(cookie);
                    }
                }
            }
        }

        pub fn allow(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            if let Some(cookie) = self.dbus_cookie.take() {
                let _ = Command::new("dbus-send")
                    .args([
                        "--session",
                        "--dest=org.freedesktop.ScreenSaver",
                        "--type=method_call",
                        "/org/freedesktop/ScreenSaver",
                        "org.freedesktop.ScreenSaver.UnInhibit",
                        &format!("uint32:{}", cookie),
                    ])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .output();
            }
        }
    }

    impl Drop for PlatformAwake {
        fn drop(&mut self) {
            self.allow();
        }
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
mod platform {
    // On Android (`WAKE_LOCK` in AndroidManifest.xml) and iOS, screen/transfer
    // lifecycle is managed cleanly by the platform shell without spawning CLI tools.
    pub struct PlatformAwake {
        active: bool,
    }

    impl PlatformAwake {
        pub fn new() -> Self {
            Self { active: false }
        }
        pub fn prevent(&mut self) {
            self.active = true;
        }
        pub fn allow(&mut self) {
            self.active = false;
        }
    }
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux",
    target_os = "android",
    target_os = "ios"
)))]
mod platform {
    pub struct PlatformAwake;

    impl PlatformAwake {
        pub fn new() -> Self {
            Self
        }
        pub fn prevent(&mut self) {}
        pub fn allow(&mut self) {}
    }
}

struct KeepAwakeInner {
    ref_count: usize,
    platform: platform::PlatformAwake,
}

/// Reference-counted cross-platform sleep inhibitor.
pub struct KeepAwake {
    inner: Mutex<KeepAwakeInner>,
}

impl KeepAwake {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(KeepAwakeInner {
                ref_count: 0,
                platform: platform::PlatformAwake::new(),
            }),
        }
    }

    pub fn acquire(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.ref_count += 1;
            if guard.ref_count == 1 {
                guard.platform.prevent();
            }
        }
    }

    pub fn release(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            if guard.ref_count > 0 {
                guard.ref_count -= 1;
                if guard.ref_count == 0 {
                    guard.platform.allow();
                }
            }
        }
    }

    pub fn force_release_all(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.ref_count = 0;
            guard.platform.allow();
        }
    }
}
