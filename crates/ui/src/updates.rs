//! App update checks: reads the latest GitHub release, downloads its Windows installer,
//! and launches it in place once its SHA-256 matches the release asset's `digest`.
//! Without an installer asset and a usable digest, only the release page is offered.
//!
//! The check runs once on startup when the app options enable it, and on demand from
//! the sidebar. An available release shows a notice above the workspace; anything else
//! (no release, offline, GitHub error) stays quiet unless the user asked.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use gpui_kit::component::{
    Disableable, Icon, IconName, Sizable, WindowExt,
    alert::Alert,
    button::{Button, ButtonVariants},
    h_flex,
    notification::Notification,
};
use gpui_kit::*;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::app::AgnoPeriphApp;

/// Version of this build, compared against the latest release tag.
///
/// Release builds are stamped with the workflow's `APP_VERSION` (for example `0.1.0.2`);
/// a local build falls back to the workspace version.
pub const CURRENT_VERSION: &str = env!("AGNO_APP_VERSION");
/// GitHub endpoint that returns the newest published release.
pub const RELEASES_API: &str = "https://api.github.com/repos/D9theCoder/AgnoPeriph/releases/latest";
/// Repository releases base URL, used for web fallback when the REST API is rate-limited.
pub const RELEASES_BASE: &str = "https://github.com/D9theCoder/AgnoPeriph/releases";
/// Human-facing release list, used when a release carries no usable link.
pub const RELEASES_PAGE: &str = "https://github.com/D9theCoder/AgnoPeriph/releases/latest";
/// Default filename for the published Windows installer asset.
pub const DEFAULT_INSTALLER_NAME: &str = "AgnoPeriph-Setup-x64.exe";

/// A published release newer than the running build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    version: String,
    url: String,
    installer_name: Option<String>,
    installer_url: Option<String>,
    installer_sha256: Option<[u8; 32]>,
}

impl UpdateInfo {
    pub fn new(version: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            version: version.into(),
            url: url.into(),
            installer_name: None,
            installer_url: None,
            installer_sha256: None,
        }
    }

    /// Attaches a direct Windows installer asset to download and run in-app.
    /// The download is only launched if it hashes to `sha256`.
    pub fn with_installer(
        mut self,
        name: impl Into<String>,
        download_url: impl Into<String>,
        sha256: [u8; 32],
    ) -> Self {
        self.installer_name = Some(name.into());
        self.installer_url = Some(download_url.into());
        self.installer_sha256 = Some(sha256);
        self
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn installer_name(&self) -> Option<&str> {
        self.installer_name.as_deref()
    }

    pub fn installer_url(&self) -> Option<&str> {
        self.installer_url.as_deref()
    }

    pub fn installer_sha256(&self) -> Option<[u8; 32]> {
        self.installer_sha256
    }

    pub fn has_installer(&self) -> bool {
        self.installer_url.is_some()
    }

    pub fn summary(&self) -> String {
        format!(
            "AgnoPeriph {} is available. You’re on {CURRENT_VERSION}.",
            self.version
        )
    }
}

/// Where release metadata and installer downloads come from.
/// Blocking: called on the background executor.
pub trait ReleaseSource: Send + Sync {
    fn latest(&self) -> Result<Option<UpdateInfo>, String>;

    /// Downloads the installer at `url` into `destination`.
    fn download_installer(&self, url: &str, destination: &Path) -> Result<(), String> {
        let _ = (url, destination);
        Err("this release source does not support installer downloads".to_owned())
    }
}

/// GitHub's latest-release API, read with the `curl.exe` that ships with Windows.
///
/// Falls back to GitHub's web `/releases/latest` JSON endpoint when the unauthenticated
/// REST API hits its 60 req/hr per-IP rate limit (common on VPN/WARP/CGNAT exits).
/// That endpoint carries no asset digest, so a fallback result only links to the release page.
#[derive(Debug, Clone)]
pub struct GithubReleases {
    endpoint: String,
    web_base: Option<String>,
}

impl Default for GithubReleases {
    fn default() -> Self {
        Self {
            endpoint: RELEASES_API.to_owned(),
            web_base: Some(RELEASES_BASE.to_owned()),
        }
    }
}

impl GithubReleases {
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            web_base: None,
        }
    }
}

impl ReleaseSource for GithubReleases {
    fn latest(&self) -> Result<Option<UpdateInfo>, String> {
        let api_result = fetch(&self.endpoint, "application/vnd.github+json")
            .and_then(|body| latest_release(&body, CURRENT_VERSION));
        match api_result {
            Ok(info) => Ok(info),
            Err(api_err) => {
                let Some(web_base) = self.web_base.as_deref() else {
                    return Err(api_err);
                };
                let web_url = format!("{web_base}/latest");
                let Ok(web_body) = fetch(&web_url, "application/json") else {
                    return Err(api_err);
                };
                latest_release_from_web_json(&web_body, CURRENT_VERSION, web_base)
                    .map_err(|_| api_err)
            }
        }
    }

    fn download_installer(&self, url: &str, destination: &Path) -> Result<(), String> {
        download_file(url, destination)
    }
}

#[cfg(windows)]
fn fetch(endpoint: &str, accept: &str) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    let output = Command::new("curl")
        .args([
            "-sSL",
            "--max-time",
            "8",
            "-A",
            concat!("AgnoPeriph/", env!("CARGO_PKG_VERSION")),
            "-H",
            &format!("Accept: {accept}"),
            endpoint,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        // Release builds are GUI apps: the child must not flash a console window.
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|err| format!("start curl: {err}"))?;
    if !output.status.success() {
        return Err(format!("curl exited with {}", output.status));
    }
    String::from_utf8(output.stdout).map_err(|_| "the reply was not UTF-8".to_owned())
}

#[cfg(not(windows))]
fn fetch(_endpoint: &str, _accept: &str) -> Result<String, String> {
    Err("update checks run on Windows only".to_owned())
}

#[cfg(windows)]
fn download_file(url: &str, destination: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    if !is_valid_https_url(url) {
        return Err("installer link must use https".to_owned());
    }
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("prepare the update folder: {err}"))?;
    }

    let part_path = part_download_path(destination);
    let _ = std::fs::remove_file(&part_path);

    let output = Command::new("curl")
        .args([
            "-fsSL",
            "--connect-timeout",
            "15",
            "--max-time",
            "300",
            "-A",
            concat!("AgnoPeriph/", env!("CARGO_PKG_VERSION")),
            "-o",
        ])
        .arg(&part_path)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        // Release builds are GUI apps: the child must not flash a console window.
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|err| format!("start curl: {err}"))?;

    if !output.status.success() {
        let _ = std::fs::remove_file(&part_path);
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return if detail.is_empty() {
            Err(format!("download failed ({})", output.status))
        } else {
            Err(format!("download failed: {detail}"))
        };
    }

    if let Err(err) = verify_pe_executable(&part_path) {
        let _ = std::fs::remove_file(&part_path);
        return Err(err);
    }

    let _ = std::fs::remove_file(destination);
    std::fs::rename(&part_path, destination).map_err(|err| {
        let _ = std::fs::remove_file(&part_path);
        format!("finalize the downloaded installer: {err}")
    })
}

#[cfg(not(windows))]
fn download_file(_url: &str, _destination: &Path) -> Result<(), String> {
    Err("installing updates runs on Windows only".to_owned())
}

/// Destination path inside `%TEMP%\AgnoPeriph-Update` for a versioned installer download.
pub fn installer_download_path(version: &str, asset_name: &str) -> PathBuf {
    let safe_version = sanitize_filename_part(version);
    let stem = Path::new(asset_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(sanitize_filename_part)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "AgnoPeriph-Setup-x64".to_owned());
    let file_name = if safe_version.is_empty() {
        format!("{stem}.exe")
    } else {
        format!("{stem}-{safe_version}.exe")
    };
    std::env::temp_dir()
        .join("AgnoPeriph-Update")
        .join(file_name)
}

fn part_download_path(destination: &Path) -> PathBuf {
    let mut name = destination.file_name().map_or_else(
        || std::ffi::OsString::from(DEFAULT_INSTALLER_NAME),
        std::ffi::OsStr::to_os_string,
    );
    name.push(".part");
    destination.with_file_name(name)
}

fn sanitize_filename_part(raw: &str) -> String {
    raw.chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        .collect::<String>()
        .trim_matches('.')
        .to_owned()
}

/// Verifies that a downloaded file starts with the Windows PE `MZ` header.
pub fn verify_pe_executable(path: &Path) -> Result<(), String> {
    let mut file =
        File::open(path).map_err(|err| format!("read the downloaded installer: {err}"))?;
    let mut magic = [0u8; 2];
    file.read_exact(&mut magic)
        .map_err(|_| "downloaded installer was empty or incomplete".to_owned())?;
    if &magic != b"MZ" {
        return Err("downloaded file is not a valid Windows installer".to_owned());
    }
    Ok(())
}

/// Parses a release asset `digest` of the form `sha256:<64 hex digits>`.
pub fn parse_sha256_digest(digest: &str) -> Option<[u8; 32]> {
    let hex = digest.strip_prefix("sha256:")?.as_bytes();
    if hex.len() != 64 {
        return None;
    }
    let nibble = |byte: u8| char::from(byte).to_digit(16);
    let mut out = [0u8; 32];
    for (slot, pair) in out.iter_mut().zip(hex.as_chunks::<2>().0) {
        *slot = u8::try_from((nibble(pair[0])? << 4) | nibble(pair[1])?).ok()?;
    }
    Some(out)
}

/// Checks the installer about to be launched against `expected`, deleting it when it differs.
///
/// Keep the returned handle open until the launch has started: on Windows it stops other
/// processes from rewriting or replacing the checked file.
pub fn verify_installer(path: &Path, expected: &[u8; 32]) -> Result<File, String> {
    let checked = open_and_hash(path).and_then(|(file, actual)| {
        if actual == *expected {
            Ok(file)
        } else {
            Err("the downloaded installer doesn’t match the release checksum".to_owned())
        }
    });
    if checked.is_err() {
        let _ = std::fs::remove_file(path);
    }
    checked
}

fn open_and_hash(path: &Path) -> Result<(File, [u8; 32]), String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ only: no writing, renaming or deleting while the handle is open.
        options.share_mode(0x0000_0001);
    }
    let read_error = |err: std::io::Error| format!("read the downloaded installer: {err}");
    let mut file = options.open(path).map_err(read_error)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).map_err(read_error)?;
    Ok((file, hasher.finalize().into()))
}

fn is_valid_https_url(url: &str) -> bool {
    url.starts_with("https://") && !url.chars().any(char::is_whitespace)
}

fn is_safe_exe_asset_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && !trimmed.contains('/')
        && !trimmed.contains('\\')
        && !trimmed.contains("..")
        && Path::new(trimmed)
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
}

fn find_installer_asset(value: &Value) -> Option<(&str, &str, &Value)> {
    let assets = value.get("assets")?.as_array()?;
    let mut fallback = None;
    for asset in assets {
        let Some(name) = asset.get("name").and_then(Value::as_str) else {
            continue;
        };
        if !is_safe_exe_asset_name(name) {
            continue;
        }
        let Some(download_url) = asset
            .get("browser_download_url")
            .and_then(Value::as_str)
            .filter(|url| is_valid_https_url(url))
        else {
            continue;
        };
        if name.eq_ignore_ascii_case(DEFAULT_INSTALLER_NAME) {
            return Some((name, download_url, asset));
        }
        if fallback.is_none() {
            fallback = Some((name, download_url, asset));
        }
    }
    fallback
}

/// Reads a GitHub release reply and returns it when it is newer than `current`.
///
/// A `"Not Found"` reply (the 404 body when the repository has no releases yet) means there
/// is nothing to offer; other API error messages (such as HTTP 403 rate limits) are surfaced
/// as errors rather than falsely reporting "up to date".
pub fn latest_release(json: &str, current: &str) -> Result<Option<UpdateInfo>, String> {
    let value: Value =
        serde_json::from_str(json).map_err(|err| format!("read the release reply: {err}"))?;
    let Some(tag) = value.get("tag_name").and_then(Value::as_str) else {
        if let Some(message) = value.get("message").and_then(Value::as_str) {
            if message.eq_ignore_ascii_case("Not Found") {
                return Ok(None);
            }
            return Err(message.to_owned());
        }
        return Err("unexpected release reply".to_owned());
    };
    let flagged = |field: &str| value.get(field).and_then(Value::as_bool) == Some(true);
    if flagged("draft") || flagged("prerelease") || !is_newer(tag, current) {
        return Ok(None);
    }
    let url = value
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|url| is_valid_https_url(url))
        .unwrap_or(RELEASES_PAGE);
    let mut info = UpdateInfo::new(tag.trim().trim_start_matches(['v', 'V']), url);
    if let Some((name, download_url, asset)) = find_installer_asset(&value)
        && let Some(sha256) = asset
            .get("digest")
            .and_then(Value::as_str)
            .and_then(parse_sha256_digest)
    {
        info = info.with_installer(name, download_url, sha256);
    }
    Ok(Some(info))
}

fn is_safe_release_tag(tag: &str) -> bool {
    !tag.is_empty()
        && !tag.contains("..")
        && !tag
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '/' | '\\' | '?' | '#'))
}

/// Parses GitHub's web `/releases/latest` JSON reply (`Accept: application/json`), which is
/// not subject to the 60 req/hr unauthenticated REST API rate limit.
pub fn latest_release_from_web_json(
    json: &str,
    current: &str,
    releases_base: &str,
) -> Result<Option<UpdateInfo>, String> {
    let value: Value =
        serde_json::from_str(json).map_err(|err| format!("read the release reply: {err}"))?;
    let Some(raw_tag) = value
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|tag| is_safe_release_tag(tag))
    else {
        return Err("missing release tag".to_owned());
    };
    if !is_newer(raw_tag, current) {
        return Ok(None);
    }
    let base = releases_base.trim_end_matches('/');
    let page_url = format!("{base}/tag/{raw_tag}");
    let url = if is_valid_https_url(&page_url) {
        page_url
    } else {
        RELEASES_PAGE.to_owned()
    };
    let version = raw_tag.trim_start_matches(['v', 'V']);
    Ok(Some(UpdateInfo::new(version, url)))
}

/// Whether release tag `candidate` is a later version than `current`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (version_parts(candidate), version_parts(current)) {
        (Some(next), Some(now)) => next > now,
        _ => false,
    }
}

fn version_parts(raw: &str) -> Option<Vec<u64>> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let trimmed = trimmed.split('+').next()?;
    let (core, build) = match trimmed.split_once('-') {
        Some((core, build)) => (core, Some(build)),
        None => (trimmed, None),
    };
    let mut parts = Vec::new();
    for part in core.split('.') {
        parts.push(part.parse::<u64>().ok()?);
    }
    if let Some(build) = build {
        // Release tags are `v<version>-<run number>`, so a numeric suffix is a build
        // number, not a prerelease. Text suffixes (`-beta`) are never offered.
        parts.push(build.parse::<u64>().ok()?);
    }
    while parts.last() == Some(&0) {
        parts.pop();
    }
    (!parts.is_empty()).then_some(parts)
}

/// Update-check and installer state owned by the app.
#[derive(Debug, Default)]
pub(crate) struct UpdateUi {
    available: Option<UpdateInfo>,
    is_checking: bool,
    is_installing: bool,
    dismissed: bool,
    /// The user asked for this check, so its outcome is reported even when it finds nothing.
    manual: bool,
}

impl UpdateUi {
    fn notice(&self) -> Option<&UpdateInfo> {
        self.available.as_ref().filter(|_| !self.dismissed)
    }
}

enum InstallError {
    /// The download or the launch failed; trying again may work.
    Failed(String),
    /// The downloaded file failed verification and was not run.
    Rejected(String),
}

/// Marks the "up to date" / "couldn’t check" notifications so a new check replaces the old one.
struct UpdateCheckNotice;

impl AgnoPeriphApp {
    /// The newer release waiting for the user, if any.
    pub fn update_available(&self) -> Option<&UpdateInfo> {
        self.updates.notice()
    }

    pub fn is_checking_updates(&self) -> bool {
        self.updates.is_checking
    }

    pub fn is_installing_update(&self) -> bool {
        self.updates.is_installing
    }

    /// Asks the release source for the newest version, off the UI thread.
    pub(crate) fn check_for_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.updates.is_checking || self.updates.is_installing {
            return;
        }
        self.updates.is_checking = true;
        self.updates.manual = manual;
        let source = self.releases.clone();
        cx.spawn(async move |this, cx| {
            let reply = cx.background_spawn(async move { source.latest() }).await;
            let _ = this.update(cx, |this, cx| this.finish_update_check(reply, cx));
        })
        .detach();
        cx.notify();
    }

    fn finish_update_check(
        &mut self,
        reply: Result<Option<UpdateInfo>, String>,
        cx: &mut Context<Self>,
    ) {
        self.updates.is_checking = false;
        let manual = std::mem::take(&mut self.updates.manual);
        match reply {
            Ok(Some(info)) => {
                self.updates.available = Some(info);
                self.updates.dismissed = false;
            }
            Ok(None) => {
                self.updates.available = None;
                if manual {
                    self.notify_update_check(
                        Notification::success(format!(
                            "AgnoPeriph {CURRENT_VERSION} is up to date."
                        )),
                        cx,
                    );
                }
            }
            Err(err) => {
                if manual {
                    self.notify_update_check(
                        Notification::error(format!("Couldn’t check for updates: {err}.")),
                        cx,
                    );
                }
            }
        }
        cx.notify();
    }

    fn notify_update_check(&self, note: Notification, cx: &mut Context<Self>) {
        let Some(handle) = self.window_handle else {
            return;
        };
        let note = note.id::<UpdateCheckNotice>();
        cx.spawn(async move |_, cx| {
            let _ = cx.update_window(handle, |_, window, cx| window.push_notification(note, cx));
        })
        .detach();
    }

    fn dismiss_update(&mut self, cx: &mut Context<Self>) {
        if self.updates.is_installing {
            return;
        }
        self.updates.dismissed = true;
        cx.notify();
    }

    fn open_update(&mut self, url: &str, cx: &mut Context<Self>) {
        if let Err(err) = self.system.open_url(url) {
            self.show_banner(
                "Couldn’t open the download page".to_owned(),
                format!("{err}."),
            );
        }
        cx.notify();
    }

    /// Downloads the release installer off the UI thread and launches it to update in place.
    fn install_update(&mut self, cx: &mut Context<Self>) {
        if self.updates.is_installing {
            return;
        }
        let Some(info) = self.updates.available.clone() else {
            return;
        };
        let (Some(installer_url), Some(sha256)) = (
            info.installer_url().map(str::to_owned),
            info.installer_sha256(),
        ) else {
            self.open_update(info.url(), cx);
            return;
        };
        let asset_name = info.installer_name().unwrap_or(DEFAULT_INSTALLER_NAME);
        let destination = installer_download_path(info.version(), asset_name);
        let source = self.releases.clone();
        let system = self.system.clone();

        self.updates.is_installing = true;
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move {
                    source
                        .download_installer(&installer_url, &destination)
                        .map_err(InstallError::Failed)?;
                    let _checked =
                        verify_installer(&destination, &sha256).map_err(InstallError::Rejected)?;
                    system
                        .launch_installer(&destination)
                        .map_err(InstallError::Failed)
                })
                .await;
            let _ = this.update(cx, |this, cx| this.finish_update_install(outcome, cx));
        })
        .detach();
        cx.notify();
    }

    fn finish_update_install(
        &mut self,
        outcome: Result<bool, InstallError>,
        cx: &mut Context<Self>,
    ) {
        self.updates.is_installing = false;
        match outcome {
            Ok(should_quit) => {
                if should_quit {
                    cx.quit();
                }
            }
            Err(err) => {
                let message = match err {
                    InstallError::Failed(err) => format!("{err}."),
                    InstallError::Rejected(err) => {
                        // The notice now offers the release page. A new check restores
                        // in-app install.
                        if let Some(info) = &mut self.updates.available {
                            info.installer_name = None;
                            info.installer_url = None;
                            info.installer_sha256 = None;
                        }
                        format!(
                            "It was not run: {err}. Use Download to get it from the release page."
                        )
                    }
                };
                self.show_banner("Couldn’t install the update".to_owned(), message);
            }
        }
        cx.notify();
    }
}

/// The update notice above the workspace, when a newer release is waiting.
pub(crate) fn render_notice(
    app: &AgnoPeriphApp,
    cx: &mut Context<AgnoPeriphApp>,
) -> Option<impl IntoElement + use<>> {
    let info = app.updates.notice()?.clone();
    let is_installing = app.updates.is_installing;
    let has_installer = info.has_installer();
    let url = info.url().to_owned();
    let message = if is_installing {
        format!(
            "Downloading AgnoPeriph {} installer… AgnoPeriph will close to apply the update.",
            info.version()
        )
    } else {
        info.summary()
    };
    let action_label = if is_installing {
        "Downloading…"
    } else if has_installer {
        "Download & install"
    } else {
        "Download"
    };
    let action_icon = if has_installer {
        Icon::new(gpui_kit::assets::IconName::Download)
    } else {
        Icon::new(IconName::ExternalLink)
    };

    Some(
        h_flex()
            .gap_3()
            .items_start()
            .child(
                Alert::info("update-banner", message)
                    .title("Update available")
                    .flex_1(),
            )
            .child(
                Button::new("update-download")
                    .outline()
                    .small()
                    .icon(action_icon)
                    .label(action_label)
                    .loading(is_installing)
                    .disabled(is_installing)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if has_installer {
                            this.install_update(cx);
                        } else {
                            this.open_update(&url, cx);
                        }
                    })),
            )
            .child(
                Button::new("update-dismiss")
                    .ghost()
                    .small()
                    .label("Later")
                    .disabled(is_installing)
                    .on_click(cx.listener(|this, _, _, cx| this.dismiss_update(cx))),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        RELEASES_BASE, RELEASES_PAGE, installer_download_path, is_newer, latest_release,
        latest_release_from_web_json, parse_sha256_digest, verify_installer, verify_pe_executable,
    };

    /// SHA-256 of `abc` (FIPS 180-2 test vector).
    const ABC_DIGEST: &str =
        "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn release_with_assets(assets: &str) -> String {
        format!(r#"{{"tag_name": "v0.2.0", "assets": [{assets}]}}"#)
    }

    fn installer_asset(name: &str, digest_field: &str) -> String {
        format!(
            r#"{{"name": "{name}", "browser_download_url": "https://example.com/{name}"{digest_field}}}"#
        )
    }

    fn scratch_file(name: &str, contents: &[u8]) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("agnoperiph-digest-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn compares_dotted_versions_ignoring_the_v_prefix() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("0.1.1", "0.1.0"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("v0.1.0", "0.1.0.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("nightly", "0.1.0"));
    }

    #[test]
    fn release_build_numbers_are_part_of_the_version() {
        assert!(is_newer("v0.1.0-2", "0.1.0"));
        assert!(is_newer("v0.1.0-10", "0.1.0.2"));
        assert!(!is_newer("v0.1.0-2", "0.1.0.2"));
        assert!(!is_newer("v0.1.0-2", "0.1.0-2"));
        assert!(!is_newer("v0.2.0-beta", "0.1.0"));
        assert!(!is_newer("v0.2.0-rc1", "0.1.0"));
    }

    #[test]
    fn reads_a_newer_release_and_its_https_page() {
        let json = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/D9theCoder/AgnoPeriph/releases/tag/v0.2.0",
            "draft": false,
            "prerelease": false
        }"#;
        let release = latest_release(json, "0.1.0").unwrap().unwrap();
        assert_eq!(release.version(), "0.2.0");
        assert_eq!(
            release.url(),
            "https://github.com/D9theCoder/AgnoPeriph/releases/tag/v0.2.0"
        );
        assert!(!release.has_installer());
    }

    #[test]
    fn reads_the_windows_installer_asset_when_present() {
        let json = r#"{
            "tag_name": "v0.1.0-42",
            "html_url": "https://github.com/D9theCoder/AgnoPeriph/releases/tag/v0.1.0-42",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "checksums.txt",
                    "browser_download_url": "https://github.com/D9theCoder/AgnoPeriph/releases/download/v0.1.0-42/checksums.txt"
                },
                {
                    "name": "other-tool.exe",
                    "browser_download_url": "https://github.com/D9theCoder/AgnoPeriph/releases/download/v0.1.0-42/other-tool.exe"
                },
                {
                    "name": "AgnoPeriph-Setup-x64.exe",
                    "browser_download_url": "https://github.com/D9theCoder/AgnoPeriph/releases/download/v0.1.0-42/AgnoPeriph-Setup-x64.exe",
                    "digest": "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                }
            ]
        }"#;
        let release = latest_release(json, "0.1.0").unwrap().unwrap();
        assert!(release.has_installer());
        assert_eq!(release.installer_name(), Some("AgnoPeriph-Setup-x64.exe"));
        assert_eq!(
            release.installer_url(),
            Some(
                "https://github.com/D9theCoder/AgnoPeriph/releases/download/v0.1.0-42/AgnoPeriph-Setup-x64.exe"
            )
        );
        assert_eq!(release.installer_sha256(), parse_sha256_digest(ABC_DIGEST));
    }

    #[test]
    fn ignores_non_https_and_path_traversal_installer_assets() {
        let json = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/D9theCoder/AgnoPeriph/releases/tag/v0.2.0",
            "assets": [
                {
                    "name": "AgnoPeriph-Setup-x64.exe",
                    "browser_download_url": "http://example.com/AgnoPeriph-Setup-x64.exe",
                    "digest": "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                },
                {
                    "name": "..\\evil.exe",
                    "browser_download_url": "https://example.com/evil.exe",
                    "digest": "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                }
            ]
        }"#;
        let release = latest_release(json, "0.1.0").unwrap().unwrap();
        assert!(!release.has_installer());
    }

    #[test]
    fn skips_drafts_prereleases_and_current_releases() {
        let draft = r#"{"tag_name": "v0.3.0", "draft": true}"#;
        let beta = r#"{"tag_name": "v0.3.0", "prerelease": true}"#;
        let current = r#"{"tag_name": "v0.1.0"}"#;
        for json in [draft, beta, current] {
            assert_eq!(latest_release(json, "0.1.0").unwrap(), None);
        }
    }

    #[test]
    fn a_repository_without_releases_reports_nothing() {
        let json = r#"{"message": "Not Found"}"#;
        assert_eq!(latest_release(json, "0.1.0").unwrap(), None);
    }

    #[test]
    fn api_rate_limit_reply_is_an_error_not_up_to_date() {
        let json = r#"{
            "message": "API rate limit exceeded for 104.28.213.128.",
            "documentation_url": "https://docs.github.com/rest/overview/resources-in-the-rest-api#rate-limiting"
        }"#;
        let err = latest_release(json, "0.1.0.8").unwrap_err();
        assert!(err.contains("rate limit"));
    }

    #[test]
    fn web_release_fallback_links_the_page_without_an_unverifiable_installer() {
        let json = r#"{"id":460312233,"tag_name":"v0.1.0-9","update_url":"/D9theCoder/AgnoPeriph/releases/tag/v0.1.0-9"}"#;
        let release = latest_release_from_web_json(json, "0.1.0.8", RELEASES_BASE)
            .unwrap()
            .expect("v0.1.0-9 must be offered over 0.1.0.8");
        assert_eq!(release.version(), "0.1.0-9");
        assert_eq!(
            release.url(),
            "https://github.com/D9theCoder/AgnoPeriph/releases/tag/v0.1.0-9"
        );
        assert!(!release.has_installer());
        assert_eq!(
            latest_release_from_web_json(json, "0.1.0.9", RELEASES_BASE).unwrap(),
            None
        );
    }

    #[test]
    fn non_https_pages_fall_back_to_the_release_list() {
        let json = r#"{"tag_name": "v0.2.0", "html_url": "http://example.com/release"}"#;
        let release = latest_release(json, "0.1.0").unwrap().unwrap();
        assert_eq!(release.url(), RELEASES_PAGE);
    }

    #[test]
    fn a_broken_reply_is_an_error_not_an_update() {
        assert!(latest_release("<html>bad gateway</html>", "0.1.0").is_err());
    }

    #[test]
    fn installer_download_path_sanitizes_version_and_asset_name() {
        let path = installer_download_path("0.1.0-42/../bad", "AgnoPeriph-Setup-x64.exe");
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("AgnoPeriph-Setup-x64-"));
        assert!(
            std::path::Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        );
        assert!(!name.contains('/'));
        assert!(!name.contains('\\'));
    }

    #[test]
    fn parses_only_well_formed_sha256_digests() {
        let digest = parse_sha256_digest(ABC_DIGEST).unwrap();
        assert_eq!(digest[..4], [0xba, 0x78, 0x16, 0xbf]);
        assert_eq!(digest[31], 0xad);
        let hex = &ABC_DIGEST["sha256:".len()..];
        let upper = format!("sha256:{}", hex.to_uppercase());
        assert_eq!(parse_sha256_digest(&upper), Some(digest));

        for malformed in [
            String::new(),
            "sha256:".to_owned(),
            hex.to_owned(),
            format!("sha512:{hex}"),
            format!("sha256:{}", &hex[..63]),
            format!("sha256:{hex}0"),
            format!("sha256:+{}", &hex[1..]),
            format!("sha256:{}g", &hex[..63]),
            format!("sha256:é{}", &hex[2..]),
        ] {
            assert_eq!(parse_sha256_digest(&malformed), None, "{malformed:?}");
        }
    }

    #[test]
    fn a_missing_or_malformed_digest_offers_only_the_release_page() {
        for digest_field in [
            "",
            r#", "digest": null"#,
            r#", "digest": 7"#,
            r#", "digest": """#,
            r#", "digest": "sha256:abc""#,
            r#", "digest": "md5:900150983cd24fb0d6963f7d28e17f72""#,
        ] {
            let json =
                release_with_assets(&installer_asset("AgnoPeriph-Setup-x64.exe", digest_field));
            let release = latest_release(&json, "0.1.0").unwrap().unwrap();
            assert!(!release.has_installer(), "{digest_field}");
            assert_eq!(release.installer_sha256(), None);
            assert_eq!(release.url(), RELEASES_PAGE);
        }
    }

    #[test]
    fn another_executable_never_replaces_an_installer_without_a_digest() {
        let digest_field = format!(r#", "digest": "{ABC_DIGEST}""#);
        let json = release_with_assets(&format!(
            "{},{}",
            installer_asset("other-tool.exe", &digest_field),
            installer_asset("AgnoPeriph-Setup-x64.exe", ""),
        ));
        let release = latest_release(&json, "0.1.0").unwrap().unwrap();
        assert!(!release.has_installer());
    }

    #[test]
    fn an_installer_matching_the_digest_is_kept() {
        let path = scratch_file("good.exe", b"abc");
        let expected = parse_sha256_digest(ABC_DIGEST).unwrap();
        let checked = verify_installer(&path, &expected).unwrap();
        #[cfg(windows)]
        assert!(
            std::fs::write(&path, b"swapped").is_err(),
            "the checked file must stay unchanged until it is launched"
        );
        drop(checked);
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_modified_or_truncated_installer_is_rejected_and_deleted() {
        let expected = parse_sha256_digest(ABC_DIGEST).unwrap();
        for (name, contents) in [
            ("modified.exe", &b"abd"[..]),
            ("truncated.exe", &b"ab"[..]),
            ("empty.exe", &b""[..]),
            ("appended.exe", &b"abcd"[..]),
        ] {
            let path = scratch_file(name, contents);
            let err = verify_installer(&path, &expected).unwrap_err();
            assert!(err.contains("checksum"), "{name}: {err}");
            assert!(!path.exists(), "{name} must not be left behind");
        }
    }

    #[test]
    fn verifies_pe_header_before_launching() {
        let dir = std::env::temp_dir().join("agnoperiph-pe-test");
        std::fs::create_dir_all(&dir).unwrap();
        let valid = dir.join("valid.exe");
        let invalid = dir.join("invalid.exe");
        std::fs::write(&valid, b"MZ\x90\x00test").unwrap();
        std::fs::write(&invalid, b"<html>404</html>").unwrap();

        assert!(verify_pe_executable(&valid).is_ok());
        assert!(verify_pe_executable(&invalid).is_err());

        let _ = std::fs::remove_file(&valid);
        let _ = std::fs::remove_file(&invalid);
    }
}
