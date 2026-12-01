//! Operating-system integration seams: sign-in auto start and configuration persistence.
//!
//! Every side effect outside the HID backend goes through [`SystemIntegration`] so headless
//! tests never touch the registry or `%APPDATA%`.

use std::any::Any;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::game_profiles::AppConfig;

/// Registry key holding per-user sign-in launch entries.
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Value name AgnoPeriph registers under [`RUN_KEY`].
pub const RUN_VALUE: &str = "AgnoPeriph";
/// Command-line flag that starts AgnoPeriph hidden in the notification area.
pub const MINIMIZED_FLAG: &str = "--minimized";
/// Windows AppUserModelID registered under `HKCU\Software\Classes\AppUserModelId` for toasts.
pub const TOAST_APP_ID: &str = "AgnoPeriph.App";
/// Inno Setup flags used when launching a downloaded update installer.
///
/// `/SILENT` shows the minimal install progress bar without wizard prompts,
/// `/CLOSEAPPLICATIONS` closes any lingering instance, and `/RELAUNCH=1` tells
/// `agnoperiph.iss` to reopen the updated app when the silent install finishes.
pub const INSTALLER_ARGS: &[&str] = &[
    "/SP-",
    "/SILENT",
    "/CLOSEAPPLICATIONS",
    "/NORESTART",
    "/RELAUNCH=1",
];

/// Builds the title and body for a Windows notification after a Game Profile switches presets.
pub fn format_switch_notification(
    game_name: Option<&str>,
    switches: &[(String, String)],
) -> (String, String) {
    let title = match game_name {
        Some(name) => format!("{name} — Presets switched"),
        None => "Desktop / Default — Presets restored".to_owned(),
    };
    let body = switches
        .iter()
        .map(|(device, preset)| format!("{device} → {preset}"))
        .collect::<Vec<_>>()
        .join("\n");
    (title, body)
}

/// Builds the `Run` command line for `exe`, quoting the path and appending
/// [`MINIMIZED_FLAG`] when the app should start in the notification area.
pub fn run_command_line(exe: &Path, minimized: bool) -> String {
    let quoted = format!("\"{}\"", exe.display());
    if minimized {
        format!("{quoted} {MINIMIZED_FLAG}")
    } else {
        quoted
    }
}

/// Keeps a [`SystemIntegration::watch_foreground`] watch alive until dropped.
pub type ForegroundWatch = Box<dyn Any + Send>;

/// Side effects the app performs on the host system.
pub trait SystemIntegration: Send + Sync {
    /// Registers or removes the sign-in launch entry.
    fn set_start_with_windows(&self, enabled: bool, minimized: bool) -> Result<(), String>;

    /// Returns whether the sign-in launch entry is currently registered.
    fn is_start_with_windows_enabled(&self) -> bool;

    /// Persists the configuration. Called from a background executor.
    fn save_config(&self, config: &AppConfig) -> Result<(), String>;

    /// Displays a native desktop notification. Called from a background executor.
    fn send_notification(&self, title: &str, body: &str) -> Result<(), String>;

    /// Opens `url` in the user's default browser.
    fn open_url(&self, url: &str) -> Result<(), String>;

    /// Launches a downloaded Windows installer executable to apply an update.
    ///
    /// Returns `Ok(true)` when the app should quit so the installer can replace the
    /// running binary cleanly, or `Ok(false)` in detached/test harnesses.
    fn launch_installer(&self, path: &Path) -> Result<bool, String>;

    /// Calls `on_change` whenever another window comes to the foreground. It is called from
    /// another thread and must not block. `None` when nothing watches.
    fn watch_foreground(&self, on_change: Box<dyn Fn() + Send>) -> Option<ForegroundWatch> {
        let _ = on_change;
        None
    }
}

/// No-op integration for tests and previews: nothing leaves the process.
#[derive(Debug, Default)]
pub struct DetachedSystem;

impl SystemIntegration for DetachedSystem {
    fn set_start_with_windows(&self, _enabled: bool, _minimized: bool) -> Result<(), String> {
        Ok(())
    }

    fn is_start_with_windows_enabled(&self) -> bool {
        false
    }

    fn save_config(&self, _config: &AppConfig) -> Result<(), String> {
        Ok(())
    }

    fn send_notification(&self, _title: &str, _body: &str) -> Result<(), String> {
        Ok(())
    }

    fn open_url(&self, _url: &str) -> Result<(), String> {
        Ok(())
    }

    fn launch_installer(&self, _path: &Path) -> Result<bool, String> {
        Ok(false)
    }
}

/// Windows integration: `HKCU\...\Run` for auto start, JSON config persistence, and WinRT toasts.
pub struct WindowsSystem {
    config_path: Option<PathBuf>,
    toast_icon_path: OnceLock<Option<PathBuf>>,
    toast_registered: OnceLock<bool>,
    watches_foreground: bool,
}

impl fmt::Debug for WindowsSystem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowsSystem")
            .field("config_path", &self.config_path)
            .finish_non_exhaustive()
    }
}

impl WindowsSystem {
    pub fn new(config_path: Option<PathBuf>) -> Self {
        Self {
            config_path,
            toast_icon_path: OnceLock::new(),
            toast_registered: OnceLock::new(),
            watches_foreground: false,
        }
    }

    /// Whether to hook foreground window changes. Off by default, so only the real app does.
    pub fn with_foreground_hook(mut self, enabled: bool) -> Self {
        self.watches_foreground = enabled;
        self
    }

    pub fn config_path(&self) -> Option<&Path> {
        self.config_path.as_deref()
    }

    #[cfg(windows)]
    fn ensure_toast_icon(&self) -> Option<&Path> {
        self.toast_icon_path
            .get_or_init(|| {
                let dir = self
                    .config_path
                    .as_deref()
                    .and_then(Path::parent)
                    .map(Path::to_path_buf)
                    .or_else(|| {
                        std::env::var_os("APPDATA")
                            .map(PathBuf::from)
                            .map(|base| base.join("AgnoPeriph"))
                    })?;
                std::fs::create_dir_all(&dir).ok()?;
                let icon_path = dir.join("logo.png");
                if !icon_path.exists() {
                    std::fs::write(&icon_path, include_bytes!("../assets/logo_64.png")).ok()?;
                }
                Some(icon_path)
            })
            .as_deref()
    }

    #[cfg(windows)]
    fn ensure_toast_aumid(&self) -> bool {
        *self.toast_registered.get_or_init(|| {
            use winreg::RegKey;
            use winreg::enums::HKEY_CURRENT_USER;

            let key_path = format!(r"Software\Classes\AppUserModelId\{TOAST_APP_ID}");
            let Ok((key, _)) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(&key_path) else {
                return false;
            };
            if key.set_value("DisplayName", &"AgnoPeriph").is_err() {
                return false;
            }
            let _ = key.set_value("IconBackgroundColor", &"0");
            if let Some(icon) = self.ensure_toast_icon() {
                let _ = key.set_value("IconUri", &icon.display().to_string());
            }
            true
        })
    }
}

impl SystemIntegration for WindowsSystem {
    fn set_start_with_windows(&self, enabled: bool, minimized: bool) -> Result<(), String> {
        #[cfg(windows)]
        {
            use winreg::RegKey;
            use winreg::enums::HKEY_CURRENT_USER;
            let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
                .create_subkey(RUN_KEY)
                .map_err(|e| format!("open the Run key: {e}"))?;
            if enabled {
                let exe =
                    std::env::current_exe().map_err(|e| format!("locate AgnoPeriph.exe: {e}"))?;
                key.set_value(RUN_VALUE, &run_command_line(&exe, minimized))
                    .map_err(|e| format!("write the Run entry: {e}"))
            } else {
                match key.delete_value(RUN_VALUE) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(format!("remove the Run entry: {e}")),
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (enabled, minimized);
            Err("Starting with the system is only available on Windows".to_owned())
        }
    }

    fn is_start_with_windows_enabled(&self) -> bool {
        #[cfg(windows)]
        {
            use winreg::RegKey;
            use winreg::enums::HKEY_CURRENT_USER;
            RegKey::predef(HKEY_CURRENT_USER)
                .open_subkey(RUN_KEY)
                .and_then(|key| key.get_value::<String, _>(RUN_VALUE))
                .is_ok()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    fn save_config(&self, config: &AppConfig) -> Result<(), String> {
        match &self.config_path {
            Some(path) => config.save_to(path),
            None => Ok(()),
        }
    }

    fn send_notification(&self, title: &str, body: &str) -> Result<(), String> {
        #[cfg(windows)]
        {
            use tauri_winrt_notification::{Duration, IconCrop, Toast};

            let icon = self.ensure_toast_icon();
            let build = |app_id: &str| {
                let mut toast = Toast::new(app_id)
                    .title(title)
                    .duration(Duration::Short)
                    .sound(None);
                let mut lines = body.lines();
                if let Some(first) = lines.next() {
                    toast = toast.text1(first);
                }
                let rest: Vec<&str> = lines.collect();
                if !rest.is_empty() {
                    toast = toast.text2(&rest.join(" · "));
                }
                if let Some(icon_path) = icon {
                    toast = toast.icon(icon_path, IconCrop::Square, "AgnoPeriph");
                }
                toast
            };

            if self.ensure_toast_aumid() && build(TOAST_APP_ID).show().is_ok() {
                return Ok(());
            }
            build(Toast::POWERSHELL_APP_ID)
                .show()
                .map_err(|e| format!("show Windows notification: {e}"))
        }
        #[cfg(not(windows))]
        {
            let _ = (title, body);
            Ok(())
        }
    }

    fn open_url(&self, url: &str) -> Result<(), String> {
        #[cfg(windows)]
        {
            use std::process::Command;

            if !url.starts_with("https://") {
                return Err("only https links can be opened".to_owned());
            }
            // `explorer.exe` hands the URL to the default browser without a shell to quote
            // for, and it exits immediately instead of waiting for the browser.
            Command::new("explorer.exe")
                .arg(url)
                .spawn()
                .map(|_| ())
                .map_err(|err| format!("open the download page: {err}"))
        }
        #[cfg(not(windows))]
        {
            let _ = url;
            Err("opening links is only available on Windows".to_owned())
        }
    }

    fn launch_installer(&self, path: &Path) -> Result<bool, String> {
        #[cfg(windows)]
        {
            use std::process::{Command, Stdio};

            let is_exe = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
            if !is_exe {
                return Err("only .exe installers can be launched".to_owned());
            }
            if !path.is_file() {
                return Err(format!("installer not found at {}", path.display()));
            }
            let mut cmd = Command::new(path);
            cmd.args(INSTALLER_ARGS)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if let Some(dir) = path.parent() {
                cmd.current_dir(dir);
            }
            cmd.spawn()
                .map(|_| true)
                .map_err(|err| format!("launch the update installer: {err}"))
        }
        #[cfg(not(windows))]
        {
            let _ = path;
            Err("installing updates is only available on Windows".to_owned())
        }
    }

    fn watch_foreground(&self, on_change: Box<dyn Fn() + Send>) -> Option<ForegroundWatch> {
        #[cfg(windows)]
        {
            if !self.watches_foreground {
                return None;
            }
            // Without the hook the process poll still finds games.
            let hook = agnoperiph_winsys::foreground::ForegroundHook::new(on_change).ok()?;
            Some(Box::new(hook))
        }
        #[cfg(not(windows))]
        {
            let _ = on_change;
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_command_line_quotes_the_path_and_adds_the_tray_flag() {
        let exe = Path::new(r"C:\Program Files\AgnoPeriph\agnoperiph.exe");
        assert_eq!(
            run_command_line(exe, false),
            r#""C:\Program Files\AgnoPeriph\agnoperiph.exe""#
        );
        assert_eq!(
            run_command_line(exe, true),
            r#""C:\Program Files\AgnoPeriph\agnoperiph.exe" --minimized"#
        );
    }

    #[test]
    fn detached_system_never_reports_auto_start() {
        let system = DetachedSystem;
        assert!(system.set_start_with_windows(true, true).is_ok());
        assert!(!system.is_start_with_windows_enabled());
        assert!(system.save_config(&AppConfig::default()).is_ok());
        assert!(system.send_notification("Title", "Body").is_ok());
        assert!(
            system
                .open_url("https://github.com/D9theCoder/AgnoPeriph")
                .is_ok()
        );
        assert_eq!(
            system.launch_installer(Path::new("AgnoPeriph-Setup-x64.exe")),
            Ok(false)
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_system_only_opens_https_links() {
        let system = WindowsSystem::new(None);
        assert!(
            system
                .open_url("file:///C:/Windows/System32/calc.exe")
                .is_err()
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_system_rejects_non_exe_and_missing_installers() {
        let system = WindowsSystem::new(None);
        assert!(
            system
                .launch_installer(Path::new(r"C:\Windows\System32\drivers\etc\hosts"))
                .is_err()
        );
        assert!(
            system
                .launch_installer(Path::new(r"C:\NonExistent\AgnoPeriph-Setup-x64.exe"))
                .is_err()
        );
    }

    #[test]
    fn older_configs_without_new_fields_still_load() {
        let raw = r#"{"auto_switch_enabled": false, "game_profiles": []}"#;
        let config: AppConfig = serde_json::from_str(raw).unwrap();
        assert!(!config.auto_switch_enabled);
        assert!(config.notify_on_game_switch);
        assert!(config.close_to_tray);
        assert!(!config.start_with_windows);
        assert!(config.low_battery_alerts);
    }

    #[test]
    fn formats_switch_notification_for_game_and_desktop() {
        let switches = vec![
            ("Lamzu Atlantis".to_owned(), "FPS".to_owned()),
            ("ATK RS7".to_owned(), "Competitive".to_owned()),
        ];
        let (title, body) = format_switch_notification(Some("VALORANT"), &switches);
        assert_eq!(title, "VALORANT — Presets switched");
        assert_eq!(body, "Lamzu Atlantis → FPS\nATK RS7 → Competitive");

        let (title, body) = format_switch_notification(None, &switches[..1]);
        assert_eq!(title, "Desktop / Default — Presets restored");
        assert_eq!(body, "Lamzu Atlantis → FPS");
    }
}
