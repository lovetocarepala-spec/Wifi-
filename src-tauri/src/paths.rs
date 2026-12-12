use std::path::PathBuf;
use tauri::AppHandle;

pub fn current_platform() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "windows"
    }
    #[cfg(target_os = "macos")]
    {
        "macos"
    }
    #[cfg(target_os = "linux")]
    {
        "linux"
    }
    #[cfg(target_os = "android")]
    {
        "android"
    }
    #[cfg(target_os = "ios")]
    {
        "ios"
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux",
        target_os = "android",
        target_os = "ios"
    )))]
    {
        "unknown"
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod desktop {
    use super::*;
    use std::path::Path;

    /// Returns the parent directory of the running executable.
    /// On Linux AppImage mounts, resolves relative to the outer `.AppImage` file path
    /// so portable data and Downloads live next to the portable file on USB/disk.
    pub fn exe_dir() -> PathBuf {
        #[cfg(target_os = "linux")]
        if let Some(appimage) = std::env::var_os("APPIMAGE") {
            let appimage_path = PathBuf::from(appimage);
            if let Some(parent) = appimage_path.parent() {
                return parent.to_path_buf();
            }
        }

        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    }

    /// Resolves `./wifidrop_data` next to the binary without creating it upfront.
    pub fn portable_data_dir() -> PathBuf {
        exe_dir().join("wifidrop_data")
    }

    /// Creates `./wifidrop_data` next to the executable only when needed and if writable.
    pub fn ensure_portable_data_dir() -> Result<PathBuf, String> {
        let dir = portable_data_dir();
        if !dir.exists() {
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("Failed to create portable data directory {:?}: {}", dir, e))?;
        }
        Ok(dir)
    }

    /// Returns true when the executable directory appears writable.
    pub fn is_dir_writable(dir: &Path) -> bool {
        if !dir.exists() && std::fs::create_dir_all(dir).is_err() {
            return false;
        }
        let probe = dir.join(".wifidrop_write_probe");
        match std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&probe)
        {
            Ok(_) => {
                let _ = std::fs::remove_file(&probe);
                true
            }
            Err(_) => false,
        }
    }

    /// Detects whether the application is running from removable/portable media.
    pub fn is_portable_media() -> bool {
        let dir = exe_dir();

        #[cfg(target_os = "windows")]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows::core::PCWSTR;
            use windows::Win32::Storage::FileSystem::GetDriveTypeW;

            const DRIVE_REMOVABLE: u32 = 2;

            if let Some(prefix) = dir.components().next() {
                let mut root = PathBuf::from(prefix.as_os_str());
                root.push("\\");
                let wide: Vec<u16> = root
                    .as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                let drive_type = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
                if drive_type == DRIVE_REMOVABLE {
                    return true;
                }
            }
        }

        #[cfg(target_os = "macos")]
        {
            let s = dir.to_string_lossy();
            if s.starts_with("/Volumes/") && !s.starts_with("/Volumes/Macintosh HD") {
                return true;
            }
        }

        #[cfg(target_os = "linux")]
        {
            let s = dir.to_string_lossy();
            if s.starts_with("/media/") || s.starts_with("/run/media/") || s.starts_with("/mnt/") {
                return true;
            }
        }

        false
    }

    /// Defaults the Receive download directory to the user's Downloads (or Desktop) folder,
    /// falling back to `./Downloads` next to the executable on removable/portable media
    /// or when user directories are unavailable.
    pub fn default_download_dir() -> PathBuf {
        let portable_downloads = exe_dir().join("Downloads");

        if is_portable_media() {
            return portable_downloads;
        }

        if let Some(downloads) = dirs::download_dir() {
            if downloads.exists() || std::fs::create_dir_all(&downloads).is_ok() {
                return downloads;
            }
        }

        if let Some(desktop) = dirs::desktop_dir() {
            if desktop.exists() {
                return desktop;
            }
        }

        portable_downloads
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub use desktop::{ensure_portable_data_dir, exe_dir, is_dir_writable};

#[cfg(any(target_os = "android", target_os = "ios"))]
mod mobile {
    use super::*;
    use tauri::Manager;

    pub fn download_dir(app: &AppHandle) -> PathBuf {
        let resolver = app.path();
        resolver
            .download_dir()
            .ok()
            .or_else(|| resolver.document_dir().ok())
            .or_else(|| resolver.app_local_data_dir().ok())
            .or_else(|| resolver.app_cache_dir().ok())
            .unwrap_or_else(std::env::temp_dir)
    }

    pub fn cache_dir(app: &AppHandle) -> PathBuf {
        let resolver = app.path();
        resolver
            .app_cache_dir()
            .ok()
            .or_else(|| resolver.app_local_data_dir().ok())
            .unwrap_or_else(std::env::temp_dir)
    }
}

pub fn resolve_default_download_dir(app: &AppHandle) -> PathBuf {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = app;
        desktop::default_download_dir()
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        mobile::download_dir(app)
    }
}

pub fn resolve_runtime_data_dir(app: &AppHandle) -> PathBuf {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = app;
        desktop::portable_data_dir()
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        mobile::cache_dir(app)
    }
}

#[tauri::command]
pub fn get_default_download_dir(app: AppHandle) -> String {
    resolve_default_download_dir(&app)
        .to_string_lossy()
        .to_string()
}

#[tauri::command]
pub fn get_portable_paths_info(app: AppHandle) -> serde_json::Value {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let (exe_dir_str, portable_media) = (
        desktop::exe_dir().to_string_lossy().to_string(),
        desktop::is_portable_media(),
    );

    #[cfg(any(target_os = "android", target_os = "ios"))]
    let (exe_dir_str, portable_media) = (String::new(), false);

    serde_json::json!({
        "exe_dir": exe_dir_str,
        "data_dir": resolve_runtime_data_dir(&app).to_string_lossy(),
        "default_download_dir": resolve_default_download_dir(&app).to_string_lossy(),
        "portable_media": portable_media,
        "platform": current_platform(),
    })
}

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod tests {
    use super::desktop::*;

    #[test]
    fn portable_data_dir_is_relative_to_exe() {
        let data = portable_data_dir();
        assert_eq!(data, exe_dir().join("wifidrop_data"));
        let dl = default_download_dir();
        assert!(!dl.as_os_str().is_empty());
    }
}
