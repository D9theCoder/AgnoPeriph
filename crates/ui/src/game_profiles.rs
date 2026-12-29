//! Cross-brand Game Profiles, custom preset naming, software profile storage,
//! Windows installed game discovery (Steam, Epic, Riot, Uninstall registry),
//! and lightweight active-process monitoring.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use agnoperiph_core::{
    ButtonSnapshot, DeviceId, DksBinding, KeyCode, KeyHallEffectConfig, KeyIndex,
    KeyboardConfigSnapshot, ModTapBinding, PointerSnapshot, ProfileSlot, RapidSwitchPair,
    RgbZoneState, SocdPair, ToggleKeyBinding, TravelHundredthsMm,
};
use agnoperiph_winsys::foreground::foreground_window;
use agnoperiph_winsys::processes::ProcessNames;
use gpui_kit::component::ThemeMode;
use serde::{Deserialize, Serialize};

use crate::design::Accent;
use crate::key_functions::KeyFunctions;

/// Number of default software profile slots provisioned for devices without multi-slot hardware profiles.
pub const DEFAULT_SOFTWARE_PROFILE_SLOTS: u8 = 4;

/// Storefront / source where an installed game was discovered on Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GameSource {
    Steam,
    Epic,
    Riot,
    HoyoPlay,
    Gog,
    Xbox,
    GameBar,
    Installed,
    Manual,
}

impl fmt::Display for GameSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Steam => f.write_str("Steam"),
            Self::Epic => f.write_str("Epic Games"),
            Self::Riot => f.write_str("Riot Games"),
            Self::HoyoPlay => f.write_str("HoYoPlay"),
            Self::Gog => f.write_str("GOG"),
            Self::Xbox => f.write_str("Xbox"),
            Self::GameBar => f.write_str("Detected"),
            Self::Installed => f.write_str("Windows"),
            Self::Manual => f.write_str("Manual"),
        }
    }
}

/// One installed Windows game or application detected by the local scanner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DetectedGame {
    pub name: String,
    pub exe_name: String,
    pub exe_path: String,
    pub source: GameSource,
}

impl DetectedGame {
    pub fn new(
        name: impl Into<String>,
        exe_name: impl Into<String>,
        exe_path: impl Into<String>,
        source: GameSource,
    ) -> Self {
        Self {
            name: name.into(),
            exe_name: exe_name.into(),
            exe_path: exe_path.into(),
            source,
        }
    }
}

/// One cross-brand automatic Game Profile mapping an executable to per-device preset slots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GameProfile {
    pub id: String,
    pub name: String,
    /// Executable filename matched case-insensitively (e.g. `VALORANT-Win64-Shipping.exe`).
    pub exe_name: String,
    /// Optional full executable path for display.
    pub exe_path: String,
    pub enabled: bool,
    /// Maps `DeviceId::as_str()` to target 0-based profile slot index.
    pub device_targets: BTreeMap<String, u8>,
}

impl GameProfile {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        exe_name: impl Into<String>,
        exe_path: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            exe_name: exe_name.into(),
            exe_path: exe_path.into(),
            enabled: true,
            device_targets: BTreeMap::new(),
        }
    }

    pub fn normalized_exe(&self) -> String {
        normalize_exe_name(&self.exe_name)
    }
}

/// Snapshot of device settings saved inside a host-managed software profile slot
/// (used for devices without onboard profiles, like the ATK RS7 and many mice).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct SavedPreset {
    /// `true` once Hall Effect state (per-key tuning & paired/advanced keys) has been saved here.
    pub has_hall_effect: bool,
    pub global_actuation: Option<TravelHundredthsMm>,
    pub top_deadzone: Option<TravelHundredthsMm>,
    pub bottom_deadzone: Option<TravelHundredthsMm>,
    /// Per-key actuation and Rapid Trigger configuration across the keyboard matrix.
    pub key_configs: Vec<KeyHallEffectConfig>,
    pub socd_pairs: Vec<SocdPair>,
    pub rapid_switch_pairs: Vec<RapidSwitchPair>,
    pub dks_bindings: Vec<DksBinding>,
    /// The key bound to each DKS slot. Presets saved by older builds have none.
    pub dks_keys: BTreeMap<u16, KeyIndex>,
    pub mod_tap_bindings: Vec<ModTapBinding>,
    pub toggle_bindings: Vec<ToggleKeyBinding>,
    pub rgb_zones: Vec<RgbZoneState>,
    pub keyboard_config: Option<KeyboardConfigSnapshot>,
    /// Sensor settings of a mouse, with its active DPI stage.
    pub pointer: Option<PointerSnapshot>,
    pub buttons: Option<ButtonSnapshot>,
}

impl SavedPreset {
    /// Returns `true` when nothing has been saved into this preset yet.
    pub fn is_empty(&self) -> bool {
        !self.has_hall_effect
            && self.global_actuation.is_none()
            && self.top_deadzone.is_none()
            && self.bottom_deadzone.is_none()
            && self.key_configs.is_empty()
            && self.socd_pairs.is_empty()
            && self.rapid_switch_pairs.is_empty()
            && self.dks_bindings.is_empty()
            && self.mod_tap_bindings.is_empty()
            && self.toggle_bindings.is_empty()
            && self.rgb_zones.is_empty()
            && self.keyboard_config.is_none()
            && self.pointer.is_none()
            && self.buttons.is_none()
    }

    pub(crate) fn key_functions(&self) -> KeyFunctions {
        KeyFunctions {
            socd_pairs: self.socd_pairs.clone(),
            rapid_switch_pairs: self.rapid_switch_pairs.clone(),
            dks_bindings: self.dks_bindings.clone(),
            dks_keys: self.dks_keys.clone(),
            mod_tap_bindings: self.mod_tap_bindings.clone(),
            toggle_bindings: self.toggle_bindings.clone(),
        }
    }

    pub(crate) fn set_key_functions(&mut self, functions: KeyFunctions) {
        self.socd_pairs = functions.socd_pairs;
        self.rapid_switch_pairs = functions.rapid_switch_pairs;
        self.dks_bindings = functions.dks_bindings;
        self.dks_keys = functions.dks_keys;
        self.mod_tap_bindings = functions.mod_tap_bindings;
        self.toggle_bindings = functions.toggle_bindings;
    }
}

/// A single-key function with everything needed to write it to the keyboard again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum KeyFunction {
    /// `binding.key` is the DKS slot; `key` is the key that triggers it.
    Dks {
        key: KeyIndex,
        binding: DksBinding,
    },
    ModTap(ModTapBinding),
    Toggle(ToggleKeyBinding),
}

/// What one profile slot remembers about its paired keys beyond what the keyboard stores.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct PairStore {
    /// Pairs switched off by the user. The keyboard only holds active pairs, so these live here.
    pub disabled_socd: Vec<SocdPair>,
    pub disabled_rapid_switch: Vec<RapidSwitchPair>,
    /// Single-key functions switched off by the user.
    pub disabled_functions: Vec<KeyFunction>,
    /// The keys' own settings from just before their pair was activated.
    pub key_settings: Vec<KeyHallEffectConfig>,
}

/// One host-managed software profile slot for a device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SoftwareProfileSlot {
    pub slot: u8,
    pub name: String,
    pub saved: SavedPreset,
}

impl SoftwareProfileSlot {
    pub fn new(slot: u8, name: impl Into<String>) -> Self {
        Self {
            slot,
            name: name.into(),
            saved: SavedPreset::default(),
        }
    }
}

/// Collection of host-managed software profiles for one device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DeviceSoftwareProfiles {
    pub active_slot: u8,
    pub slots: Vec<SoftwareProfileSlot>,
    /// A switch failed after some of its writes may have reached the keyboard, so the
    /// keyboard may hold parts of two presets. Until a switch completes, nothing is saved
    /// from the keyboard into a preset, and switching rewrites it even to `active_slot`.
    #[serde(default)]
    pub is_unconfirmed: bool,
}

impl Default for DeviceSoftwareProfiles {
    fn default() -> Self {
        Self {
            active_slot: 0,
            slots: vec![
                SoftwareProfileSlot::new(0, "Default"),
                SoftwareProfileSlot::new(1, "FPS / Gaming"),
                SoftwareProfileSlot::new(2, "Typing"),
                SoftwareProfileSlot::new(3, "Custom"),
            ],
            is_unconfirmed: false,
        }
    }
}

impl DeviceSoftwareProfiles {
    /// The default slots of a mouse.
    pub fn for_mouse() -> Self {
        let mut profiles = Self::default();
        "Desktop".clone_into(&mut profiles.slots[2].name);
        profiles
    }
}

/// Persistent AgnoPeriph user configuration (custom preset names, software profiles, game profiles).
///
/// Missing fields fall back to their defaults so configs written by older builds still load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct AppConfig {
    pub auto_switch_enabled: bool,
    /// Experimental: a game's presets apply only while its window is in the foreground.
    /// Another window in front applies its own Game Profile, or else the desktop presets.
    pub focus_switch_enabled: bool,
    /// Show a Windows toast notification when opening or closing a game switches presets.
    pub notify_on_game_switch: bool,
    /// Custom user-assigned names for any device's profile slots: `device_id -> slot -> label`.
    pub preset_names: BTreeMap<String, BTreeMap<u8, String>>,
    /// Host-managed software profiles for devices without multi-slot hardware memory.
    pub software_profiles: BTreeMap<String, DeviceSoftwareProfiles>,
    /// Disabled pairs and their keys' settings: `device_id -> slot -> store`.
    pub pair_stores: BTreeMap<String, BTreeMap<u8, PairStore>>,
    /// What keys sent before a DKS, Mod-tap or Toggle function took them: `device_id -> key`.
    /// Not per slot, because presets share the keymap.
    pub replaced_key_codes: BTreeMap<String, BTreeMap<u16, KeyCode>>,
    /// Automatic game-triggered cross-brand profiles.
    pub game_profiles: Vec<GameProfile>,
    /// Fallback per-device profile slots restored when no configured game is running.
    pub default_targets: BTreeMap<String, u8>,
    /// Closing the window keeps AgnoPeriph running in the notification area.
    pub close_to_tray: bool,
    /// Launch AgnoPeriph when the user signs in to Windows.
    pub start_with_windows: bool,
    /// Show a Windows notification when a wireless device's battery runs low.
    #[serde(default = "default_true")]
    pub low_battery_alerts: bool,
    /// Light or dark appearance.
    pub theme_mode: ThemeMode,
    /// Accent colour preset.
    pub accent: Accent,
}

fn default_true() -> bool {
    true
}

/// Why a configuration file that exists could not be loaded.
///
/// The file is left untouched. The app must not save over it before the user knows.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfigLoadError {
    /// The file could not be read, so no copy of it exists either.
    Unreadable { path: PathBuf, reason: String },
    /// The file does not parse. `backup` is the copy of it, or why none could be made.
    Damaged {
        path: PathBuf,
        reason: String,
        backup: Result<PathBuf, String>,
    },
}

impl ConfigLoadError {
    /// Whether the file can be replaced without losing it, because a copy exists.
    pub fn has_backup(&self) -> bool {
        matches!(self, Self::Damaged { backup: Ok(_), .. })
    }
}

/// `path` with `suffix` appended to its file name.
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Where [`AppConfig::save_to`] builds the next config. Named per process, so a second
/// instance can't truncate a file this one is about to rename.
fn temporary_path(path: &Path) -> PathBuf {
    sibling(path, &format!(".{}.tmp", std::process::id()))
}

fn write_synced(mut file: fs::File, bytes: &[u8]) -> io::Result<()> {
    file.write_all(bytes)?;
    file.sync_all()
}

/// Copies a config that failed to parse to `<name>.bak`, or the next free `<name>.bakN`.
///
/// An earlier copy with other contents is never replaced: it may be all that is left of
/// the user's profiles.
fn back_up(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let mut number = 0u32;
    loop {
        let suffix = if number == 0 {
            ".bak".to_owned()
        } else {
            format!(".bak{number}")
        };
        let backup = sibling(path, &suffix);
        match fs::File::create_new(&backup) {
            Ok(file) => {
                if let Err(err) = write_synced(file, bytes) {
                    let _ = fs::remove_file(&backup);
                    return Err(err);
                }
                return Ok(backup);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                // Starting again with the same bad file must not pile up copies.
                if fs::read(&backup).is_ok_and(|existing| existing == bytes) {
                    return Ok(backup);
                }
            }
            Err(err) => return Err(err),
        }
        number += 1;
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            auto_switch_enabled: true,
            focus_switch_enabled: false,
            notify_on_game_switch: true,
            preset_names: BTreeMap::new(),
            software_profiles: BTreeMap::new(),
            pair_stores: BTreeMap::new(),
            replaced_key_codes: BTreeMap::new(),
            game_profiles: Vec::new(),
            default_targets: BTreeMap::new(),
            close_to_tray: true,
            start_with_windows: false,
            low_battery_alerts: true,
            theme_mode: crate::design::default_mode(),
            accent: Accent::default(),
        }
    }
}

impl AppConfig {
    /// Returns the default Windows configuration file path (`%APPDATA%\AgnoPeriph\config.json`).
    pub fn default_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .map(|base| base.join("AgnoPeriph").join("config.json"))
    }

    /// Loads config from disk. No path, or no file yet, gives [`Self::default`].
    ///
    /// A file that does not parse is copied aside before this returns.
    pub fn load(path: Option<&Path>) -> Result<Self, ConfigLoadError> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => {
                return Err(ConfigLoadError::Unreadable {
                    path: path.to_path_buf(),
                    reason: err.to_string(),
                });
            }
        };
        serde_json::from_slice(&bytes).map_err(|err| ConfigLoadError::Damaged {
            path: path.to_path_buf(),
            reason: err.to_string(),
            backup: back_up(path, &bytes).map_err(|err| err.to_string()),
        })
    }

    /// Saves config to disk, replacing the previous file only once the new one is complete.
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create config dir: {e}"))?;
        }
        let body =
            serde_json::to_string_pretty(self).map_err(|e| format!("serialize config: {e}"))?;
        // Writing over the file in place would leave it truncated after a crash or power cut.
        let temporary = temporary_path(path);
        let saved = fs::File::create(&temporary)
            .and_then(|file| write_synced(file, body.as_bytes()))
            .map_err(|e| format!("write config: {e}"))
            .and_then(|()| {
                fs::rename(&temporary, path).map_err(|e| format!("replace config: {e}"))
            });
        if saved.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        saved
    }

    /// Returns the display name for one device profile slot, honoring user renames.
    pub fn preset_name(&self, device: &DeviceId, slot: ProfileSlot) -> String {
        if let Some(name) = self
            .preset_names
            .get(device.as_str())
            .and_then(|map| map.get(&slot.index()))
            .filter(|s| !s.trim().is_empty())
        {
            return name.clone();
        }
        if let Some(sw) = self.software_profiles.get(device.as_str())
            && let Some(entry) = sw.slots.iter().find(|s| s.slot == slot.index())
            && !entry.name.trim().is_empty()
        {
            return entry.name.clone();
        }
        slot.to_string()
    }

    /// Renames a device's profile slot (for either hardware or software profiles).
    pub fn set_preset_name(
        &mut self,
        device: &DeviceId,
        slot: ProfileSlot,
        name: impl Into<String>,
    ) {
        let trimmed = name.into().trim().to_owned();
        if trimmed.is_empty() {
            if let Some(map) = self.preset_names.get_mut(device.as_str()) {
                map.remove(&slot.index());
            }
        } else {
            self.preset_names
                .entry(device.as_str().to_owned())
                .or_default()
                .insert(slot.index(), trimmed.clone());
            if let Some(sw) = self.software_profiles.get_mut(device.as_str())
                && let Some(entry) = sw.slots.iter_mut().find(|s| s.slot == slot.index())
            {
                entry.name = trimmed;
            }
        }
    }

    /// Ensures host-managed software profiles exist for `device` and returns a mutable reference.
    pub fn ensure_software_profiles(&mut self, device: &DeviceId) -> &mut DeviceSoftwareProfiles {
        self.software_profiles
            .entry(device.as_str().to_owned())
            .or_default()
    }

    /// Adds or updates a Game Profile.
    pub fn upsert_game_profile(&mut self, profile: GameProfile) {
        if let Some(existing) = self.game_profiles.iter_mut().find(|p| p.id == profile.id) {
            *existing = profile;
        } else {
            self.game_profiles.push(profile);
        }
    }

    /// Returns the Game Profile with `id`.
    pub fn game_profile(&self, id: &str) -> Option<&GameProfile> {
        self.game_profiles.iter().find(|p| p.id == id)
    }

    /// Returns a mutable Game Profile with `id`.
    pub fn game_profile_mut(&mut self, id: &str) -> Option<&mut GameProfile> {
        self.game_profiles.iter_mut().find(|p| p.id == id)
    }

    /// Returns an id derived from `name` that no existing Game Profile uses.
    pub fn unique_game_profile_id(&self, name: &str) -> String {
        let base: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect::<String>()
            .trim_matches('-')
            .to_owned();
        let base = if base.is_empty() {
            "game".to_owned()
        } else {
            base
        };
        let mut candidate = base.clone();
        let mut n = 2;
        while self.game_profile(&candidate).is_some() {
            candidate = format!("{base}-{n}");
            n += 1;
        }
        candidate
    }

    /// Deletes a Game Profile by id.
    pub fn remove_game_profile(&mut self, id: &str) {
        self.game_profiles.retain(|p| p.id != id);
    }

    /// Renames a Game Profile by id.
    pub fn rename_game_profile(&mut self, id: &str, name: impl Into<String>) {
        let trimmed = name.into().trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        if let Some(profile) = self.game_profiles.iter_mut().find(|p| p.id == id) {
            profile.name = trimmed;
        }
    }

    /// Whether a failed switch may have left `device`'s keyboard between two presets, see
    /// [`DeviceSoftwareProfiles::is_unconfirmed`].
    pub fn is_switch_unconfirmed(&self, device: &DeviceId) -> bool {
        self.software_profiles
            .get(device.as_str())
            .is_some_and(|profiles| profiles.is_unconfirmed)
    }

    /// Finds the first enabled game profile whose executable is present in `running_exes`.
    pub fn match_running_game<'a>(
        &'a self,
        running_exes: &HashSet<String>,
    ) -> Option<&'a GameProfile> {
        if !self.auto_switch_enabled {
            return None;
        }
        self.game_profiles
            .iter()
            .find(|profile| profile.enabled && running_exes.contains(&profile.normalized_exe()))
    }

    /// The Game Profile whose presets apply now, or `None` for the desktop presets.
    ///
    /// Normally that is the first enabled game that is running. With
    /// [`Self::focus_switch_enabled`] it is the game in the foreground instead, so switching
    /// to another window applies that window's game, or the desktop presets. While the
    /// foreground is [`Focus::Unknown`], the `current` game stays as long as it runs.
    pub fn match_active_game<'a>(
        &'a self,
        running_exes: &HashSet<String>,
        focus: Focus<'_>,
        current: Option<&str>,
    ) -> Option<&'a GameProfile> {
        if !self.focus_switch_enabled {
            return self.match_running_game(running_exes);
        }
        if !self.auto_switch_enabled {
            return None;
        }
        match focus {
            // The window's own process first, then the processes that started it.
            Focus::App(lineage) => lineage.iter().find_map(|exe| {
                self.game_profiles
                    .iter()
                    .find(|profile| profile.enabled && profile.normalized_exe() == *exe)
            }),
            Focus::Unknown => current
                .and_then(|id| self.game_profile(id))
                .filter(|profile| {
                    profile.enabled && running_exes.contains(&profile.normalized_exe())
                }),
        }
    }
}

/// What was in the foreground at the last process check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Focus<'a> {
    /// No window had the foreground, the shell's window switcher (Alt+Tab) or AgnoPeriph's
    /// own window had it, or its process was not in the list. The active game stays.
    #[default]
    Unknown,
    /// Lowercased executable file names: the process that owns the foreground window, then
    /// the process that started it, and so on up (see [`MAX_FOCUS_LINEAGE`]). A game whose
    /// window belongs to a process its configured executable started, as with a launcher
    /// stub, still counts as in front.
    App(&'a [String]),
}

/// How many processes [`Focus::App`] names, the window's own included. Enough for a game
/// started through a launcher stub by a store client, short enough that a reused process id
/// rarely leads it astray.
pub const MAX_FOCUS_LINEAGE: usize = 5;

/// Normalizes an executable path or filename to a lowercased `.exe` filename.
pub fn normalize_exe_name(input: &str) -> String {
    let trimmed = input.trim().trim_matches('"');
    let leaf = Path::new(trimmed)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(trimmed);
    leaf.to_ascii_lowercase()
}

/// Watches the running processes without opening them, reusing its buffers between polls.
#[derive(Debug, Default)]
pub struct ActiveProcessWatcher {
    processes: ProcessNames,
    exes: HashSet<String>,
    /// The set from the poll before, whose strings the next one takes over.
    previous: HashSet<String>,
    lowercased: String,
    /// Every process from the last read as `(id, parent id, lowercased name)`; only the
    /// first `table_len` entries are current, so their strings are reused.
    table: Vec<(u32, u32, String)>,
    table_len: usize,
    /// The foreground window's process and its ancestors, see [`Focus::App`]; only the
    /// first `lineage_len` are current. Empty while the foreground is unknown.
    lineage: Vec<String>,
    lineage_len: usize,
}

impl ActiveProcessWatcher {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads the running processes and the foreground window again. A failed read leaves
    /// no executables and an unknown foreground.
    pub fn refresh(&mut self) {
        std::mem::swap(&mut self.exes, &mut self.previous);
        let own_id = std::process::id();
        // The switcher only holds the foreground while the user picks the next window, and
        // AgnoPeriph's own window keeps the preset that is being tuned in it.
        let foreground_id = foreground_window()
            .filter(|window| !window.is_window_switcher && window.process_id != own_id)
            .map(|window| window.process_id);
        let Self {
            processes,
            exes,
            previous,
            lowercased,
            table,
            table_len,
            lineage,
            lineage_len,
        } = self;
        *table_len = 0;
        *lineage_len = 0;
        let read = processes.for_each_with_ids(|id, parent, name| {
            lowercased.clear();
            lowercased.push_str(name);
            lowercased.make_ascii_lowercase();
            if foreground_id.is_some() {
                overwrite(table, *table_len, (id, parent, lowercased.as_str()));
                *table_len += 1;
            }
            if !exes.contains(lowercased.as_str()) {
                let exe = previous.take(lowercased.as_str());
                exes.insert(exe.unwrap_or_else(|| lowercased.clone()));
            }
        });
        previous.clear();
        if read.is_err() {
            exes.clear();
            return;
        }
        if let Some(id) = foreground_id {
            *lineage_len = write_lineage(&table[..*table_len], id, lineage);
        }
    }

    /// The foreground window's process and its ancestors as the last [`Self::refresh`]
    /// saw them.
    pub fn focus(&self) -> Focus<'_> {
        if self.lineage_len == 0 {
            Focus::Unknown
        } else {
            Focus::App(&self.lineage[..self.lineage_len])
        }
    }

    /// Lowercased executable filenames seen by the last [`Self::refresh`].
    pub fn running_exes(&self) -> &HashSet<String> {
        &self.exes
    }
}

/// Writes the names of process `id` and of the processes that started it, nearest first,
/// over the start of `lineage`, and returns how many it wrote: at most
/// [`MAX_FOCUS_LINEAGE`], stopping at a process that is not in `processes`.
fn write_lineage(processes: &[(u32, u32, String)], id: u32, lineage: &mut Vec<String>) -> usize {
    let mut len = 0;
    let mut next = Some(id);
    while let Some(id) = next
        && len < MAX_FOCUS_LINEAGE
        && let Some((_, parent, name)) = processes.iter().find(|entry| entry.0 == id)
    {
        if lineage.len() == len {
            lineage.push(String::new());
        }
        lineage[len].clone_from(name);
        len += 1;
        next = (*parent != 0 && *parent != id).then_some(*parent);
    }
    len
}

/// Writes `(id, parent, name)` over `table[index]`, reusing its string, or appends it.
fn overwrite(
    table: &mut Vec<(u32, u32, String)>,
    index: usize,
    (id, parent, name): (u32, u32, &str),
) {
    if let Some(entry) = table.get_mut(index) {
        entry.0 = id;
        entry.1 = parent;
        entry.2.clear();
        entry.2.push_str(name);
    } else {
        table.push((id, parent, name.to_owned()));
    }
}

/// Discovers installed Windows games across Steam, Epic Games, Riot Games, HoYoPlay /
/// HoYoverse, GOG, Xbox, Windows GameConfigStore, Uninstall registry, and common game folders.
///
/// Mirrors the multi-source local discovery strategy used by NVIDIA App without requiring
/// administrator elevation.
pub fn discover_installed_games() -> Vec<DetectedGame> {
    let mut found: Vec<DetectedGame> = Vec::new();
    let mut seen_exes: HashSet<String> = HashSet::new();

    let mut push_unique = |game: DetectedGame| {
        let key = normalize_exe_name(&game.exe_name);
        let is_exe = Path::new(&key)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
        if !key.is_empty() && is_exe && !is_helper_exe(&key) && seen_exes.insert(key) {
            found.push(game);
        }
    };

    for game in discover_steam_games() {
        push_unique(game);
    }
    for game in discover_epic_games() {
        push_unique(game);
    }
    for game in discover_riot_games() {
        push_unique(game);
    }
    let drives = present_drive_roots();
    for game in discover_hoyoplay_games(&drives) {
        push_unique(game);
    }
    for game in discover_gog_games() {
        push_unique(game);
    }
    for game in discover_xbox_games(&drives) {
        push_unique(game);
    }
    for game in discover_game_config_store_games() {
        push_unique(game);
    }
    for game in discover_registry_games() {
        push_unique(game);
    }
    for game in discover_common_game_folders(&drives) {
        push_unique(game);
    }

    found.sort_by_key(|a| a.name.to_lowercase());
    found
}

fn is_helper_exe(file_name_lower: &str) -> bool {
    const IGNORED_SUBSTRINGS: &[&str] = &[
        "unins",
        "uninstall",
        "crash",
        "report",
        "redist",
        "vcredist",
        "dxsetup",
        "easyanticheat",
        "battleye",
        "updater",
        "setup",
        "installer",
        "cefprocess",
        "webhelper",
        "vc_redist",
        "ue4prereq",
        "ueprereq",
        "touchup",
        "activation",
        "launcher",
        "zfgamebrowser",
        "hyp_",
        "unitycrashhandler",
        "qtwebengine",
        "bootstrapper",
        "benchmark",
        "configtool",
        "settings",
        "helper",
        "service",
        "agent",
        "daemon",
        "overlay",
    ];
    const IGNORED_EXACT: &[&str] = &[
        "explorer.exe",
        "cmd.exe",
        "powershell.exe",
        "pwsh.exe",
        "conhost.exe",
        "chrome.exe",
        "msedge.exe",
        "firefox.exe",
        "brave.exe",
        "opera.exe",
        "discord.exe",
        "spotify.exe",
        "steam.exe",
        "epicgameslauncher.exe",
        "riotclientservices.exe",
        "riotclientux.exe",
        "hyp.exe",
        "agnoperiph.exe",
        "obs64.exe",
        "code.exe",
        "notepad.exe",
        "taskmgr.exe",
    ];
    IGNORED_EXACT.contains(&file_name_lower)
        || IGNORED_SUBSTRINGS
            .iter()
            .any(|needle| file_name_lower.contains(needle))
}

fn present_drive_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for letter in b'C'..=b'Z' {
        let root = PathBuf::from(format!("{}:\\", letter as char));
        if root.exists() {
            roots.push(root);
        }
    }
    roots
}

/// Maps well-known game executable names or install paths to clean display titles.
pub fn friendly_game_name(exe_path: &Path) -> String {
    let exe_lower = exe_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let full_lower = exe_path.to_string_lossy().to_ascii_lowercase();

    match exe_lower.as_str() {
        "genshinimpact.exe" | "yuanshen.exe" => return "Genshin Impact".to_owned(),
        "starrail.exe" => return "Honkai: Star Rail".to_owned(),
        "zenlesszonezero.exe" => return "Zenless Zone Zero".to_owned(),
        "bh3.exe" => return "Honkai Impact 3rd".to_owned(),
        "valorant-win64-shipping.exe" => return "VALORANT".to_owned(),
        "league of legends.exe" => return "League of Legends".to_owned(),
        "cs2.exe" => return "Counter-Strike 2".to_owned(),
        "r5apex.exe" | "r5apex_dx12.exe" => return "Apex Legends".to_owned(),
        "overwatch.exe" => return "Overwatch 2".to_owned(),
        "fortniteclient-win64-shipping.exe" => return "Fortnite".to_owned(),
        "minecraft.windows.exe" => return "Minecraft".to_owned(),
        "eldenring.exe" => return "ELDEN RING".to_owned(),
        "cyberpunk2077.exe" => return "Cyberpunk 2077".to_owned(),
        "osu!.exe" => return "osu!".to_owned(),
        _ => {}
    }

    if full_lower.contains("wuthering waves") {
        return "Wuthering Waves".to_owned();
    }
    if full_lower.contains("genshin impact") {
        return "Genshin Impact".to_owned();
    }
    if full_lower.contains("star rail") {
        return "Honkai: Star Rail".to_owned();
    }
    if full_lower.contains("zenless") {
        return "Zenless Zone Zero".to_owned();
    }

    // For Unreal Engine binaries (`*-Win64-Shipping.exe`) or generic `game.exe`/`client.exe`,
    // climb past `Win64`/`Binaries`/`Client`/`Games` to find the real game folder name.
    let generic_exe = exe_lower.ends_with("-win64-shipping.exe")
        || exe_lower.ends_with("-win64-test.exe")
        || matches!(
            exe_lower.as_str(),
            "client.exe" | "game.exe" | "main.exe" | "start.exe" | "app.exe" | "shipping.exe"
        );
    if generic_exe {
        for ancestor in exe_path.ancestors().skip(1) {
            let Some(dir_name) = ancestor.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let lower = dir_name.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "win64"
                    | "win32"
                    | "binaries"
                    | "bin"
                    | "client"
                    | "game"
                    | "games"
                    | "live"
                    | "shipping"
                    | "x64"
                    | "x86"
                    | "program files"
                    | "program files (x86)"
                    | "steamapps"
                    | "common"
                    | "epic games"
                    | "riot games"
                    | "xboxgames"
                    | "content"
            ) {
                continue;
            }
            if !dir_name.trim().is_empty() {
                return dir_name.trim().to_owned();
            }
        }
    }

    exe_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Game")
        .replace(['_', '-'], " ")
        .trim()
        .to_owned()
}

fn discover_hoyoplay_games(roots: &[PathBuf]) -> Vec<DetectedGame> {
    let mut games = Vec::new();
    let known: &[(&str, &str, &[&str])] = &[
        (
            "Genshin Impact",
            "GenshinImpact.exe",
            &[
                r"Program Files\Genshin Impact\Genshin Impact game\GenshinImpact.exe",
                r"Program Files\HoYoPlay\games\Genshin Impact game\GenshinImpact.exe",
                r"HoYoPlay\games\Genshin Impact game\GenshinImpact.exe",
                r"Games\Genshin Impact\Genshin Impact game\GenshinImpact.exe",
                r"Genshin Impact\Genshin Impact game\GenshinImpact.exe",
            ],
        ),
        (
            "Honkai: Star Rail",
            "StarRail.exe",
            &[
                r"Program Files\Star Rail\Games\StarRail.exe",
                r"Program Files\Star Rail\Game\StarRail.exe",
                r"Program Files\HoYoPlay\games\Star Rail Games\StarRail.exe",
                r"HoYoPlay\games\Star Rail Games\StarRail.exe",
                r"Games\Star Rail\Games\StarRail.exe",
                r"Star Rail\Games\StarRail.exe",
            ],
        ),
        (
            "Zenless Zone Zero",
            "ZenlessZoneZero.exe",
            &[
                r"Program Files\ZenlessZoneZero Game\ZenlessZoneZero.exe",
                r"Program Files\HoYoPlay\games\ZenlessZoneZero Game\ZenlessZoneZero.exe",
                r"HoYoPlay\games\ZenlessZoneZero Game\ZenlessZoneZero.exe",
                r"Games\ZenlessZoneZero Game\ZenlessZoneZero.exe",
                r"ZenlessZoneZero Game\ZenlessZoneZero.exe",
            ],
        ),
        (
            "Honkai Impact 3rd",
            "BH3.exe",
            &[
                r"Program Files\Honkai Impact 3rd\Games\BH3.exe",
                r"Program Files\HoYoPlay\games\Honkai Impact 3rd\Games\BH3.exe",
                r"HoYoPlay\games\Honkai Impact 3rd\Games\BH3.exe",
                r"Games\Honkai Impact 3rd\Games\BH3.exe",
            ],
        ),
    ];

    for &(name, exe_name, rel_paths) in known {
        'next_game: for root in roots {
            for rel in rel_paths {
                let candidate = root.join(rel);
                if candidate.is_file() {
                    games.push(DetectedGame::new(
                        name,
                        exe_name,
                        candidate.to_string_lossy().into_owned(),
                        GameSource::HoyoPlay,
                    ));
                    break 'next_game;
                }
            }
        }
    }

    // Also scan any `HoYoPlay\games` directory across drives for additional titles/custom folders.
    for root in roots {
        for sub in [r"Program Files\HoYoPlay\games", r"HoYoPlay\games"] {
            let dir = root.join(sub);
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir()
                    && let Some(exe) = find_primary_exe(&path)
                    && let Some(exe_name) = exe.file_name().and_then(|s| s.to_str())
                {
                    games.push(DetectedGame::new(
                        friendly_game_name(&exe),
                        exe_name,
                        exe.to_string_lossy().into_owned(),
                        GameSource::HoyoPlay,
                    ));
                }
            }
        }
    }

    games
}

fn discover_gog_games() -> Vec<DetectedGame> {
    let mut games = Vec::new();
    #[cfg(windows)]
    {
        use winreg::RegKey;
        use winreg::enums::HKEY_LOCAL_MACHINE;
        for path in [
            r"SOFTWARE\WOW6432Node\GOG.com\Games",
            r"SOFTWARE\GOG.com\Games",
        ] {
            let Ok(root) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(path) else {
                continue;
            };
            for key_name in root.enum_keys().flatten() {
                let Ok(sub) = root.open_subkey(&key_name) else {
                    continue;
                };
                let name = sub
                    .get_value::<String, _>("gameName")
                    .or_else(|_| sub.get_value::<String, _>("GAMENAME"));
                let exe = sub.get_value::<String, _>("exe");
                if let (Ok(name), Ok(exe)) = (name, exe) {
                    let p = PathBuf::from(&exe);
                    if p.is_file()
                        && let Some(exe_name) = p.file_name().and_then(|s| s.to_str())
                    {
                        games.push(DetectedGame::new(name, exe_name, exe, GameSource::Gog));
                    }
                }
            }
        }
    }
    games
}

fn discover_xbox_games(roots: &[PathBuf]) -> Vec<DetectedGame> {
    let mut games = Vec::new();
    for root in roots {
        let xbox_dir = root.join("XboxGames");
        let Ok(entries) = fs::read_dir(&xbox_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let name = dir
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("Xbox Game")
                .to_owned();
            let content = dir.join("Content");
            let search_root = if content.is_dir() { content } else { dir };
            if let Some(exe) = find_primary_exe(&search_root)
                && let Some(exe_name) = exe.file_name().and_then(|s| s.to_str())
            {
                games.push(DetectedGame::new(
                    name,
                    exe_name,
                    exe.to_string_lossy().into_owned(),
                    GameSource::Xbox,
                ));
            }
        }
    }
    games
}

/// Reads Windows' `GameConfigStore` (`HKCU\System\GameConfigStore\Children`), which automatically
/// records every DirectX/Vulkan game executable launched on the machine (including HoYoverse,
/// Kuro Games, indie, and standalone installs that don't register through Steam/Epic).
fn discover_game_config_store_games() -> Vec<DetectedGame> {
    let mut games = Vec::new();
    #[cfg(windows)]
    {
        use winreg::RegKey;
        use winreg::enums::HKEY_CURRENT_USER;

        let Ok(root) =
            RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"System\GameConfigStore\Children")
        else {
            return games;
        };
        for key_name in root.enum_keys().flatten() {
            let Ok(sub) = root.open_subkey(&key_name) else {
                continue;
            };
            let Ok(raw_path) = sub.get_value::<String, _>("MatchedExeFullPath") else {
                continue;
            };
            let clean = raw_path.trim().trim_matches('"');
            let path = Path::new(clean);
            if !path.is_file() {
                continue;
            }
            let lower = clean.to_ascii_lowercase();
            // Skip Windows system binaries and standard desktop app directories.
            if lower.contains("\\windows\\")
                || lower.contains("\\appdata\\")
                || lower.contains("\\programdata\\")
                || lower.contains("\\nvidia corporation\\")
                || lower.contains("\\amd\\")
                || lower.contains("\\microsoft ")
            {
                continue;
            }
            let Some(exe_name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if is_helper_exe(&exe_name.to_ascii_lowercase()) {
                continue;
            }
            let source = if lower.contains("genshin")
                || lower.contains("star rail")
                || lower.contains("zenless")
                || lower.contains("hoyoplay")
                || lower.contains("mihoyo")
            {
                GameSource::HoyoPlay
            } else {
                GameSource::GameBar
            };
            games.push(DetectedGame::new(
                friendly_game_name(path),
                exe_name,
                clean,
                source,
            ));
        }
    }
    games
}

/// Scans standard NVIDIA-App-style game library folders across all fixed drives.
fn discover_common_game_folders(roots: &[PathBuf]) -> Vec<DetectedGame> {
    let mut games = Vec::new();
    let library_subs = [
        "Games",
        "Epic Games",
        "Riot Games",
        r"GOG Galaxy\Games",
        r"Ubisoft\Ubisoft Game Launcher\games",
        "EA Games",
        "Origin Games",
    ];
    for root in roots {
        for sub in library_subs {
            let dir = root.join(sub);
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let game_dir = entry.path();
                if !game_dir.is_dir() {
                    continue;
                }
                let Some(folder_name) = game_dir.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                let folder_lower = folder_name.to_ascii_lowercase();
                if folder_lower.contains("riot client") || folder_lower.contains("launcher") {
                    continue;
                }
                if let Some(exe) = find_primary_exe(&game_dir)
                    && let Some(exe_name) = exe.file_name().and_then(|s| s.to_str())
                {
                    let name = friendly_game_name(&exe);
                    let display = if name.eq_ignore_ascii_case("client") || name.is_empty() {
                        folder_name.to_owned()
                    } else {
                        name
                    };
                    games.push(DetectedGame::new(
                        display,
                        exe_name,
                        exe.to_string_lossy().into_owned(),
                        GameSource::Installed,
                    ));
                }
            }
        }
    }
    games
}

fn find_primary_exe(dir: &Path) -> Option<PathBuf> {
    let mut largest = None;
    find_largest_exe(dir, 3, &mut largest);
    largest.map(|(_, path)| path)
}

fn find_largest_exe(dir: &Path, depth_left: usize, largest: &mut Option<(u64, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        // Windows supplies the type and size in the directory listing. Only links need
        // a separate lookup to preserve the existing traversal of directory junctions.
        let is_dir = match entry.file_type() {
            Ok(kind) if !kind.is_symlink() => kind.is_dir(),
            _ => entry.path().is_dir(),
        };
        let name = entry.file_name();
        if is_dir {
            let excluded = [
                "_commonredist",
                "directx",
                "redist",
                "support",
                "__installer",
                "engine",
            ];
            if depth_left > 0
                && !excluded
                    .iter()
                    .any(|ignored| name.eq_ignore_ascii_case(ignored))
            {
                find_largest_exe(&entry.path(), depth_left - 1, largest);
            }
        } else if Path::new(&name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            && let Some(name) = name.to_str()
            && !is_helper_exe(&name.to_ascii_lowercase())
            && let Ok(meta) = entry.metadata()
            && largest.as_ref().is_none_or(|(size, _)| meta.len() > *size)
        {
            *largest = Some((meta.len(), entry.path()));
        }
    }
}

/// Parses Steam `libraryfolders.vdf` to extract all Steam library root paths.
pub fn parse_steam_library_paths(vdf_content: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for line in vdf_content.lines() {
        let tokens: Vec<&str> = line.split('"').collect();
        if tokens.len() >= 4 && tokens[1].eq_ignore_ascii_case("path") {
            let unescaped = tokens[3].replace("\\\\", "\\");
            if !unescaped.is_empty() {
                paths.push(PathBuf::from(unescaped));
            }
        }
    }
    paths
}

/// Parses a Steam `appmanifest_*.acf` file into `(display_name, installdir)`.
pub fn parse_steam_appmanifest(acf_content: &str) -> Option<(String, String)> {
    let mut name = None;
    let mut installdir = None;
    for line in acf_content.lines() {
        let tokens: Vec<&str> = line.split('"').collect();
        if tokens.len() >= 4 {
            if tokens[1].eq_ignore_ascii_case("name") {
                name = Some(tokens[3].to_owned());
            } else if tokens[1].eq_ignore_ascii_case("installdir") {
                installdir = Some(tokens[3].to_owned());
            }
        }
    }
    Some((name?, installdir?))
}

fn discover_steam_games() -> Vec<DetectedGame> {
    let mut steam_roots = Vec::new();
    #[cfg(windows)]
    {
        use winreg::RegKey;
        use winreg::enums::HKEY_CURRENT_USER;
        if let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey("Software\\Valve\\Steam")
            && let Ok(path) = key.get_value::<String, _>("SteamPath")
        {
            steam_roots.push(PathBuf::from(path));
        }
    }
    for fallback in [
        r"C:\Program Files (x86)\Steam",
        r"C:\Program Files\Steam",
        r"D:\Steam",
        r"D:\SteamLibrary",
    ] {
        let p = PathBuf::from(fallback);
        if p.exists() && !steam_roots.contains(&p) {
            steam_roots.push(p);
        }
    }

    let mut libraries = steam_roots.clone();
    for root in &steam_roots {
        let vdf = root.join("steamapps").join("libraryfolders.vdf");
        if let Ok(content) = fs::read_to_string(vdf) {
            for lib in parse_steam_library_paths(&content) {
                if !libraries.contains(&lib) {
                    libraries.push(lib);
                }
            }
        }
    }

    let mut games = Vec::new();
    for lib in libraries {
        let steamapps = lib.join("steamapps");
        let Ok(entries) = fs::read_dir(&steamapps) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let is_acf = Path::new(fname)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("acf"));
            if !(fname.starts_with("appmanifest_") && is_acf) {
                continue;
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let Some((name, installdir)) = parse_steam_appmanifest(&content) else {
                continue;
            };
            if name
                .to_ascii_lowercase()
                .contains("steamworks common redist")
                || name.to_ascii_lowercase().contains("proton")
            {
                continue;
            }
            let game_dir = steamapps.join("common").join(&installdir);
            if let Some(exe) = find_primary_exe(&game_dir)
                && let Some(exe_name) = exe.file_name().and_then(|s| s.to_str())
            {
                games.push(DetectedGame::new(
                    name,
                    exe_name,
                    exe.to_string_lossy().into_owned(),
                    GameSource::Steam,
                ));
            }
        }
    }
    games
}

#[derive(Deserialize)]
struct EpicManifest {
    #[serde(rename = "DisplayName")]
    display_name: Option<String>,
    #[serde(rename = "InstallLocation")]
    install_location: Option<String>,
    #[serde(rename = "LaunchExecutable")]
    launch_executable: Option<String>,
}

/// Parses an Epic Games Launcher `.item` manifest JSON into a [`DetectedGame`].
pub fn parse_epic_manifest(json_str: &str) -> Option<DetectedGame> {
    let item: EpicManifest = serde_json::from_str(json_str).ok()?;
    let name = item.display_name?;
    let install = PathBuf::from(item.install_location?);
    let launch = item.launch_executable?;
    let full = install.join(&launch);
    let exe_name = full.file_name()?.to_str()?.to_owned();
    Some(DetectedGame::new(
        name,
        exe_name,
        full.to_string_lossy().into_owned(),
        GameSource::Epic,
    ))
}

fn discover_epic_games() -> Vec<DetectedGame> {
    let mut games = Vec::new();
    let Some(program_data) = std::env::var_os("ProgramData") else {
        return games;
    };
    let manifests = PathBuf::from(program_data)
        .join("Epic")
        .join("EpicGamesLauncher")
        .join("Data")
        .join("Manifests");
    let Ok(entries) = fs::read_dir(manifests) else {
        return games;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) == Some("item")
            && let Ok(raw) = fs::read_to_string(&path)
            && let Some(game) = parse_epic_manifest(&raw)
        {
            games.push(game);
        }
    }
    games
}

fn discover_riot_games() -> Vec<DetectedGame> {
    let mut games = Vec::new();
    let roots = present_drive_roots();
    let known: &[(&str, &str, &str)] = &[
        (
            "VALORANT",
            "VALORANT-Win64-Shipping.exe",
            r"Riot Games\VALORANT\live\ShooterGame\Binaries\Win64\VALORANT-Win64-Shipping.exe",
        ),
        (
            "League of Legends",
            "League of Legends.exe",
            r"Riot Games\League of Legends\Game\League of Legends.exe",
        ),
    ];
    for &(name, exe_name, rel) in known {
        for root in &roots {
            let p = root.join(rel);
            if p.is_file() {
                games.push(DetectedGame::new(
                    name,
                    exe_name,
                    p.to_string_lossy().into_owned(),
                    GameSource::Riot,
                ));
                break;
            }
        }
    }
    games
}

fn discover_registry_games() -> Vec<DetectedGame> {
    let mut games = Vec::new();
    #[cfg(windows)]
    {
        use winreg::RegKey;
        use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

        let hives = [
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
            (
                HKEY_CURRENT_USER,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
        ];

        for (hive, subkey_path) in hives {
            let Ok(root) = RegKey::predef(hive).open_subkey(subkey_path) else {
                continue;
            };
            for key_name in root.enum_keys().flatten() {
                let Ok(sub) = root.open_subkey(&key_name) else {
                    continue;
                };
                let Ok(icon) = sub.get_value::<String, _>("DisplayIcon") else {
                    continue;
                };
                let clean_icon = icon
                    .split(',')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_matches('"');
                let icon_path = Path::new(clean_icon);
                if !icon_path
                    .extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
                {
                    continue;
                }
                let lower_path = clean_icon.to_ascii_lowercase();
                // Keep discovery focused on games/launchers rather than OS/driver utilities.
                let looks_like_game = lower_path.contains("\\games\\")
                    || lower_path.contains("\\riot games\\")
                    || lower_path.contains("\\gog galaxy\\games\\")
                    || lower_path.contains("\\ubisoft\\")
                    || lower_path.contains("\\ea games\\")
                    || lower_path.contains("\\blizzard\\")
                    || lower_path.contains("\\xboxgames\\");
                if !looks_like_game || !icon_path.exists() {
                    continue;
                }
                if let Some(exe_name) = icon_path.file_name().and_then(|s| s.to_str())
                    && !is_helper_exe(&exe_name.to_ascii_lowercase())
                    && let Ok(display_name) = sub.get_value::<String, _>("DisplayName")
                {
                    games.push(DetectedGame::new(
                        display_name,
                        exe_name,
                        clean_icon,
                        GameSource::Installed,
                    ));
                }
            }
        }
    }
    games
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watcher_matches_a_running_game_and_reuses_its_names() {
        let own = std::env::current_exe().unwrap();
        let own = own.to_str().unwrap();
        let name = normalize_exe_name(own);
        let mut config = AppConfig::default();
        config.upsert_game_profile(GameProfile::new("self", "Self", name.to_uppercase(), own));
        let mut watcher = ActiveProcessWatcher::new();

        watcher.refresh();
        let first = watcher.running_exes().get(&name).unwrap().as_ptr();
        assert!(config.match_running_game(watcher.running_exes()).is_some());

        // The string moves between the two sets instead of being allocated again.
        watcher.refresh();
        assert_eq!(watcher.running_exes().get(&name).unwrap().as_ptr(), first);
    }

    fn focus_config() -> AppConfig {
        let mut config = AppConfig {
            focus_switch_enabled: true,
            ..AppConfig::default()
        };
        config.upsert_game_profile(GameProfile::new("cs2", "Counter-Strike 2", "cs2.exe", ""));
        config.upsert_game_profile(GameProfile::new(
            "valorant",
            "VALORANT",
            "VALORANT-Win64-Shipping.exe",
            "",
        ));
        config
    }

    fn running(exes: &[&str]) -> HashSet<String> {
        exes.iter().map(|exe| (*exe).to_owned()).collect()
    }

    fn names(exes: &[&str]) -> Vec<String> {
        exes.iter().map(|exe| (*exe).to_owned()).collect()
    }

    fn active<'a>(
        config: &'a AppConfig,
        exes: &HashSet<String>,
        focus: Focus<'_>,
        current: Option<&str>,
    ) -> Option<&'a str> {
        config
            .match_active_game(exes, focus, current)
            .map(|profile| profile.id.as_str())
    }

    #[test]
    fn without_focus_switching_the_running_game_stays_active_in_the_background() {
        let mut config = focus_config();
        config.focus_switch_enabled = false;
        let exes = running(&["explorer.exe", "cs2.exe"]);

        assert_eq!(
            active(&config, &exes, Focus::App(&names(&["explorer.exe"])), None),
            Some("cs2")
        );
        assert_eq!(active(&config, &exes, Focus::Unknown, None), Some("cs2"));
    }

    #[test]
    fn focus_switching_follows_the_foreground_window() {
        let config = focus_config();
        let exes = running(&["explorer.exe", "cs2.exe", "valorant-win64-shipping.exe"]);

        // The game in front applies, even while another configured game runs behind it.
        assert_eq!(
            active(&config, &exes, Focus::App(&names(&["cs2.exe"])), None),
            Some("cs2")
        );
        assert_eq!(
            active(
                &config,
                &exes,
                Focus::App(&names(&["valorant-win64-shipping.exe"])),
                Some("cs2")
            ),
            Some("valorant")
        );
        // Alt-tabbing to a window without a Game Profile restores the desktop presets.
        assert_eq!(
            active(
                &config,
                &exes,
                Focus::App(&names(&["explorer.exe"])),
                Some("cs2")
            ),
            None
        );
        assert_eq!(
            active(
                &config,
                &exes,
                Focus::App(&names(&["agnoperiph.exe"])),
                Some("cs2")
            ),
            None
        );
    }

    #[test]
    fn focus_switching_counts_a_window_started_by_a_configured_game() {
        let config = focus_config();
        let exes = running(&["steam.exe", "cs2.exe", "cs2-render.exe"]);

        // A launcher stub configured as the game started the process that owns the window.
        let lineage = names(&["cs2-render.exe", "cs2.exe", "steam.exe", "explorer.exe"]);
        assert_eq!(
            active(&config, &exes, Focus::App(&lineage), None),
            Some("cs2")
        );
        // The nearest configured process wins over one further up.
        let lineage = names(&["valorant-win64-shipping.exe", "cs2.exe"]);
        assert_eq!(
            active(&config, &exes, Focus::App(&lineage), Some("cs2")),
            Some("valorant")
        );
    }

    #[test]
    fn the_lineage_follows_parents_and_stops_at_a_gap_a_loop_or_its_limit() {
        let table: Vec<(u32, u32, String)> = [
            (4, 0, "system"),
            (100, 4, "explorer.exe"),
            (200, 100, "steam.exe"),
            (300, 200, "game.exe"),
            (310, 300, "game-win64-shipping.exe"),
            (400, 999, "orphan.exe"),
            (500, 501, "a.exe"),
            (501, 500, "b.exe"),
        ]
        .into_iter()
        .map(|(id, parent, name)| (id, parent, name.to_owned()))
        .collect();
        let mut lineage = vec!["stale".to_owned(); 8];

        let len = write_lineage(&table, 310, &mut lineage);
        assert_eq!(
            lineage[..len],
            names(&[
                "game-win64-shipping.exe",
                "game.exe",
                "steam.exe",
                "explorer.exe",
                "system"
            ])
        );
        // A parent that has exited ends it.
        let len = write_lineage(&table, 400, &mut lineage);
        assert_eq!(lineage[..len], names(&["orphan.exe"]));
        // Reused ids can form a loop, which the limit ends.
        assert_eq!(write_lineage(&table, 500, &mut lineage), MAX_FOCUS_LINEAGE);
        // A process that is not listed has no lineage.
        assert_eq!(write_lineage(&table, 42, &mut Vec::new()), 0);
    }

    #[test]
    fn focus_switching_keeps_the_game_while_the_foreground_is_unknown() {
        let config = focus_config();
        let exes = running(&["cs2.exe"]);

        assert_eq!(
            active(&config, &exes, Focus::Unknown, Some("cs2")),
            Some("cs2")
        );
        // Nothing was active, so nothing becomes active.
        assert_eq!(active(&config, &exes, Focus::Unknown, None), None);
        // A game that has exited does not stay, whatever the foreground.
        assert_eq!(
            active(&config, &running(&[]), Focus::Unknown, Some("cs2")),
            None
        );
    }

    #[test]
    fn focus_switching_skips_disabled_games_and_respects_the_master_switch() {
        let mut config = focus_config();
        config.game_profile_mut("cs2").unwrap().enabled = false;
        let exes = running(&["cs2.exe"]);
        assert_eq!(
            active(&config, &exes, Focus::App(&names(&["cs2.exe"])), None),
            None
        );
        assert_eq!(active(&config, &exes, Focus::Unknown, Some("cs2")), None);

        let mut config = focus_config();
        config.auto_switch_enabled = false;
        assert_eq!(
            active(&config, &exes, Focus::App(&names(&["cs2.exe"])), None),
            None
        );
    }

    #[test]
    fn focus_switching_is_off_in_older_configs() {
        let config: AppConfig =
            serde_json::from_str(r#"{"auto_switch_enabled": true, "game_profiles": []}"#).unwrap();
        assert!(!config.focus_switch_enabled);
        assert!(!AppConfig::default().focus_switch_enabled);
    }

    #[test]
    fn parses_steam_vdf_and_acf_and_epic_manifest() {
        let vdf = r#"
"libraryfolders"
{
    "0"
    {
        "path"		"C:\\Program Files (x86)\\Steam"
    }
    "1"
    {
        "path"		"D:\\SteamLibrary"
    }
}
"#;
        let libs = parse_steam_library_paths(vdf);
        assert_eq!(libs.len(), 2);
        assert_eq!(libs[1], PathBuf::from(r"D:\SteamLibrary"));

        let acf = r#"
"AppState"
{
    "appid"		"730"
    "name"		"Counter-Strike 2"
    "installdir"		"Counter-Strike Global Offensive"
}
"#;
        assert_eq!(
            parse_steam_appmanifest(acf),
            Some((
                "Counter-Strike 2".to_owned(),
                "Counter-Strike Global Offensive".to_owned()
            ))
        );

        let epic = r#"{
            "DisplayName": "Fortnite",
            "InstallLocation": "C:\\Program Files\\Epic Games\\Fortnite",
            "LaunchExecutable": "FortniteGame/Binaries/Win64/FortniteClient-Win64-Shipping.exe"
        }"#;
        let parsed = parse_epic_manifest(epic).unwrap();
        assert_eq!(parsed.name, "Fortnite");
        assert_eq!(parsed.exe_name, "FortniteClient-Win64-Shipping.exe");
        assert_eq!(parsed.source, GameSource::Epic);
    }

    /// A new empty directory for one test.
    fn test_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("agnoperiph-config-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn config_with_a_game() -> AppConfig {
        let mut config = AppConfig::default();
        config.upsert_game_profile(GameProfile::new("cs2", "CS2", "cs2.exe", "cs2.exe"));
        config
    }

    fn file_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn primary_game_exe_obeys_depth_exclusions_and_size() {
        let dir = test_dir("primary-exe");
        let bin = dir.join("Game/Binaries/Win64");
        fs::create_dir_all(bin.join("deeper")).unwrap();
        fs::create_dir_all(dir.join("EnGiNe")).unwrap();
        let winner = bin.join("Play.EXE");
        fs::write(&winner, [0; 12]).unwrap();
        fs::write(dir.join("small.exe"), [0; 2]).unwrap();
        for excluded in [
            bin.join("deeper/large.exe"),
            dir.join("EnGiNe/large.exe"),
            dir.join("Setup.exe"),
        ] {
            fs::write(excluded, [0; 64]).unwrap();
        }
        assert_eq!(find_primary_exe(&dir), Some(winner));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saved_config_loads_back_and_leaves_no_temporary_file() {
        let dir = test_dir("roundtrip");
        let path = dir.join("config.json");
        AppConfig::default().save_to(&path).unwrap();
        config_with_a_game().save_to(&path).unwrap();

        assert_eq!(AppConfig::load(Some(&path)), Ok(config_with_a_game()));
        assert_eq!(file_names(&dir), ["config.json"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_config_loads_the_defaults_without_a_backup() {
        let dir = test_dir("missing");

        assert_eq!(
            AppConfig::load(Some(&dir.join("config.json"))),
            Ok(AppConfig::default())
        );
        assert_eq!(AppConfig::load(None), Ok(AppConfig::default()));
        assert_eq!(file_names(&dir), Vec::<String>::new());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn truncated_config_keeps_its_original_bytes() {
        let dir = test_dir("truncated");
        let path = dir.join("config.json");
        config_with_a_game().save_to(&path).unwrap();
        let mut truncated = fs::read(&path).unwrap();
        truncated.truncate(truncated.len() / 2);
        fs::write(&path, &truncated).unwrap();

        let error = AppConfig::load(Some(&path)).unwrap_err();
        assert!(error.has_backup());
        let ConfigLoadError::Damaged {
            backup: Ok(backup), ..
        } = &error
        else {
            panic!("expected a damaged config with a backup, got {error:?}");
        };
        assert_eq!(*backup, dir.join("config.json.bak"));
        assert_eq!(fs::read(&path).unwrap(), truncated);
        assert_eq!(fs::read(backup).unwrap(), truncated);

        AppConfig::default().save_to(&path).unwrap();
        assert_eq!(fs::read(backup).unwrap(), truncated);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn earlier_config_backup_is_never_replaced() {
        let dir = test_dir("backups");
        let path = dir.join("config.json");
        fs::write(dir.join("config.json.bak"), "earlier").unwrap();
        fs::write(&path, "").unwrap();

        // The second start finds the same bad file and reuses its copy.
        for _ in 0..2 {
            assert!(AppConfig::load(Some(&path)).unwrap_err().has_backup());
        }

        assert_eq!(
            file_names(&dir),
            ["config.json", "config.json.bak", "config.json.bak1"]
        );
        assert_eq!(fs::read(dir.join("config.json.bak")).unwrap(), b"earlier");
        assert_eq!(fs::read(dir.join("config.json.bak1")).unwrap(), b"");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn unreadable_config_is_not_mistaken_for_a_missing_one() {
        let dir = test_dir("unreadable");
        // A directory in the file's place exists but cannot be read as a file.
        let path = dir.join("config.json");
        fs::create_dir(&path).unwrap();

        let error = AppConfig::load(Some(&path)).unwrap_err();
        assert!(matches!(error, ConfigLoadError::Unreadable { .. }));
        assert!(!error.has_backup());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn failed_write_leaves_the_previous_config_intact() {
        let dir = test_dir("failed-write");
        let path = dir.join("config.json");
        config_with_a_game().save_to(&path).unwrap();
        let previous = fs::read(&path).unwrap();
        // A directory in the temporary file's place makes the write fail.
        fs::create_dir(temporary_path(&path)).unwrap();

        assert!(AppConfig::default().save_to(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), previous);
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn failed_rename_leaves_the_previous_config_intact() {
        use std::os::windows::fs::OpenOptionsExt as _;

        let dir = test_dir("failed-rename");
        let path = dir.join("config.json");
        config_with_a_game().save_to(&path).unwrap();
        let previous = fs::read(&path).unwrap();
        // Holding the file without sharing it stops anything from renaming over it.
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();

        assert!(AppConfig::default().save_to(&path).is_err());
        drop(held);
        assert_eq!(fs::read(&path).unwrap(), previous);
        assert_eq!(file_names(&dir), ["config.json"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn config_renames_presets_and_matches_running_games() {
        let mut cfg = AppConfig::default();
        let mouse = DeviceId::new("lamzu:3554:F50D:mock");
        let kb = DeviceId::new("atk:373B:1044:ATK RS HE");

        cfg.set_preset_name(&mouse, ProfileSlot::new(1), "Valorant 1600");
        cfg.set_preset_name(&kb, ProfileSlot::new(2), "Valorant RT");
        assert_eq!(
            cfg.preset_name(&mouse, ProfileSlot::new(1)),
            "Valorant 1600"
        );
        assert_eq!(cfg.preset_name(&kb, ProfileSlot::new(2)), "Valorant RT");

        let mut gp = GameProfile::new(
            "valorant",
            "VALORANT",
            "VALORANT-Win64-Shipping.exe",
            r"C:\Riot Games\VALORANT\live\ShooterGame\Binaries\Win64\VALORANT-Win64-Shipping.exe",
        );
        gp.device_targets.insert(mouse.as_str().to_owned(), 1);
        gp.device_targets.insert(kb.as_str().to_owned(), 2);
        cfg.upsert_game_profile(gp);

        cfg.rename_game_profile("valorant", "Valorant Ranked");
        assert_eq!(cfg.game_profiles[0].name, "Valorant Ranked");

        let running = HashSet::from(["valorant-win64-shipping.exe".to_owned()]);
        let matched = cfg.match_running_game(&running).unwrap();
        assert_eq!(matched.id, "valorant");
        assert_eq!(matched.device_targets.get(mouse.as_str()), Some(&1));
        assert_eq!(matched.device_targets.get(kb.as_str()), Some(&2));

        // JSON roundtrip
        let json = serde_json::to_string(&cfg).unwrap();
        let roundtrip: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip, cfg);
    }
}
