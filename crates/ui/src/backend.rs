//! Peripheral service seam between the GPUI frontend and the HID drivers.
//!
//! Every call on [`PeripheralService`] may block on USB HID I/O, so the UI only
//! invokes it from a background executor. Both implementations route every
//! outgoing frame through `GuardedTransport`, so validation, dry-run
//! suppression and packet tracing behave identically.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use agnoperiph_core::{
    BatteryStatus, Brightness, ButtonBinding, ButtonCapabilities, ButtonSnapshot, Capabilities,
    ConnectionKind, CoreError, CoreResult, DebounceMs, DeviceId, DeviceInfo, DeviceRegistry,
    DksBinding, DpiStage, HallEffectCapabilities, HallEffectSnapshot, KeyCode, KeyHallEffectConfig,
    KeyIndex, KeyTravelSample, KeyboardConfigCapabilities, KeyboardConfigSnapshot,
    KeymapCapabilities, KeymapSnapshot, LiftOffDistance, MacroCapabilities, MacroSlot,
    ModTapBinding, Peripheral, PointerCapabilities, PointerSnapshot, PollingRateHz,
    ProfileCapabilities, ProfileSlot, ProfileSnapshot, RapidSwitchPair, RapidTriggerConfig,
    RgbCapabilities, RgbEffect, RgbSnapshot, RgbZoneId, SocdPair, ToggleKeyBinding,
    TravelHundredthsMm,
};
use agnoperiph_driver_asus::AsusDevice;
use agnoperiph_driver_atk::{AtkDevice, protocol as atk_protocol};
use agnoperiph_driver_compx::CompxDevice;
use agnoperiph_driver_endgame_gear::EndgameGearDevice;
use agnoperiph_driver_finalmouse::FinalmouseDevice;
use agnoperiph_driver_hyperx::HyperxDevice;
use agnoperiph_driver_lamzu::LamzuAtlantisDevice;
use agnoperiph_driver_logitech::LogitechHidppDevice;
use agnoperiph_driver_mchose::MchoseDevice;
use agnoperiph_driver_pulsar::PulsarDevice;
use agnoperiph_driver_pulsar::xs1::PulsarXs1Device;
use agnoperiph_driver_razer::RazerDevice;
use agnoperiph_driver_vaxee::VaxeeDevice;
use agnoperiph_driver_via::ViaKeyboardDevice;
use agnoperiph_driver_wlmouse::WLmouseDevice;
use agnoperiph_driver_wooting::WootingDevice;
use agnoperiph_driver_xvi::XviDevice;
use agnoperiph_transport::{
    HidDeviceDescriptor, HidEnumerator, HidTransport, HidapiEnumerator, MemoryPacketSink,
    PacketSink, PacketTraceEntry, TransportResult,
};

mod mock;

use crate::timing::{FrameCounts, Millis, Span, TimingLog};

pub use mock::{
    MOCK_HITSCAN_ID, MOCK_KEYBOARD_ID, MOCK_MOUSE_ID, MOCK_PULSAR_ID, MOCK_RAZER_ID, MOCK_VIA_ID,
    MOCK_WOOTING_ID, MockPeripheralService,
};

/// Packet frames retained by the live HID packet inspector.
pub const PACKET_LOG_CAPACITY: usize = 500;

// Reconcile occasionally even without a PnP event: firmware or a waking device can
// become identifiable on an interface path that Windows kept present throughout.
const HID_RECHECK_INTERVAL: Duration = Duration::from_secs(60);

/// Pointer capability limits paired with the device's current pointer configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PointerState {
    pub capabilities: PointerCapabilities,
    pub snapshot: PointerSnapshot,
}

/// Remappable mouse buttons paired with their current actions.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ButtonState {
    pub capabilities: ButtonCapabilities,
    pub snapshot: ButtonSnapshot,
}

/// Hall Effect capability limits paired with the keyboard's current per-key configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HallEffectState {
    pub capabilities: HallEffectCapabilities,
    pub snapshot: HallEffectSnapshot,
}

impl HallEffectState {
    /// Returns the configuration of one key, when the device reported it.
    pub fn key(&self, key: KeyIndex) -> Option<&KeyHallEffectConfig> {
        self.snapshot.keys.iter().find(|config| config.key == key)
    }
}

/// RGB capability limits paired with the current lighting state.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RgbState {
    pub capabilities: RgbCapabilities,
    pub snapshot: RgbSnapshot,
}

/// Onboard profile capability limits paired with the active profile.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ProfileState {
    pub capabilities: ProfileCapabilities,
    pub snapshot: ProfileSnapshot,
}

/// Dynamic keymap capability limits paired with the keyboard's active layers.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct KeymapState {
    pub capabilities: KeymapCapabilities,
    pub snapshot: KeymapSnapshot,
}

/// Onboard macro capability limits paired with the keyboard's macro slots.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MacroState {
    pub capabilities: MacroCapabilities,
    pub slots: Vec<MacroSlot>,
}

/// Bytes `slots` take in the device's shared macro memory, where the driver's encoding is
/// known.
pub fn macro_bytes_used(info: &DeviceInfo, slots: &[MacroSlot]) -> Option<usize> {
    (info.vid == atk_protocol::ATK_VID && info.pid == atk_protocol::ATK_RS7_PID)
        .then(|| atk_protocol::encode_macros(slots).len())
}

/// Whether the device's firmware understands ATK's vendor keycodes.
pub fn offers_atk_keycodes(info: &DeviceInfo) -> bool {
    info.vid == atk_protocol::ATK_VID
}

/// Advanced keyboard system configuration capability limits and active toggles.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct KeyboardConfigState {
    pub capabilities: KeyboardConfigCapabilities,
    pub snapshot: KeyboardConfigSnapshot,
}

/// Per-capability read warning that did not prevent the device from loading.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeviceWarning {
    pub capability: &'static str,
    pub message: String,
}

impl DeviceWarning {
    pub fn new(capability: &'static str, message: impl Into<String>) -> Self {
        Self {
            capability,
            message: message.into(),
        }
    }
}

/// Capability name of the warning left by a full read that couldn't run.
const UNREAD: &str = "Settings";

/// Failure returned by [`PeripheralService::apply`], distinguishing pre-send validation errors
/// from mid-flight transport errors and carrying a best-effort live re-read when available.
#[derive(Debug)]
#[non_exhaustive]
pub struct ApplyError {
    pub error: CoreError,
    /// `true` when validation rejected the change before any HID report was sent.
    pub rejected_before_send: bool,
    /// Best-effort snapshot re-read from hardware after a failed live write.
    pub refreshed_snapshot: Option<Box<DeviceSnapshot>>,
}

impl ApplyError {
    pub fn rejected(error: CoreError) -> Self {
        Self {
            error,
            rejected_before_send: true,
            refreshed_snapshot: None,
        }
    }

    pub fn failed_after_send(error: CoreError, refreshed_snapshot: Option<DeviceSnapshot>) -> Self {
        Self {
            error,
            rejected_before_send: false,
            refreshed_snapshot: refreshed_snapshot.map(Box::new),
        }
    }
}

/// Readonly presentation of one connected peripheral, prepared for rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeviceSnapshot {
    pub info: DeviceInfo,
    pub capabilities: Capabilities,
    pub pointer: Option<PointerState>,
    pub buttons: Option<ButtonState>,
    pub hall_effect: Option<HallEffectState>,
    pub rgb: Option<RgbState>,
    pub battery: Option<BatteryStatus>,
    pub profiles: Option<ProfileState>,
    pub keymap: Option<KeymapState>,
    pub macros: Option<MacroState>,
    pub keyboard_config: Option<KeyboardConfigState>,
    /// Per-capability read failures that did not prevent the device from loading.
    pub warnings: Vec<DeviceWarning>,
    /// `true` when values include dry-run edits that were validated and logged but never
    /// written to the device. Cleared by the next refresh.
    pub is_preview: bool,
    /// `true` from identification until the full read finishes. Settings that are missing
    /// or left over from an earlier read must not be acted on, and nothing may be written.
    pub is_loading: bool,
    /// `true` while the values are what a profile switch should have left on the device,
    /// until [`PeripheralService::read_back`] replaces them with what it holds.
    pub is_unconfirmed: bool,
}

impl DeviceSnapshot {
    pub fn id(&self) -> &DeviceId {
        &self.info.id
    }

    /// A device that is identified but not read yet.
    pub(crate) fn identified(info: DeviceInfo, capabilities: Capabilities) -> Self {
        Self {
            info,
            capabilities,
            pointer: None,
            buttons: None,
            hall_effect: None,
            rgb: None,
            battery: None,
            profiles: None,
            keymap: None,
            macros: None,
            keyboard_config: None,
            warnings: Vec::new(),
            is_preview: false,
            is_loading: true,
            is_unconfirmed: false,
        }
    }

    /// Ends loading for a device whose full read couldn't run: no settings, one warning.
    pub(crate) fn failed_to_load(&self, message: impl Into<String>) -> Self {
        let mut failed = Self::identified(self.info.clone(), self.capabilities);
        failed.is_loading = false;
        failed.warnings = vec![DeviceWarning::new(UNREAD, message)];
        failed
    }

    /// The warning of a full read that couldn't run at all.
    pub(crate) fn failed_read(&self) -> Option<&DeviceWarning> {
        self.warnings.iter().find(|w| w.capability == UNREAD)
    }

    /// Whether settings are missing because the device is loading, was lost mid-read or
    /// couldn't be read at all. Unsaved edits must not be compared against such a snapshot.
    pub(crate) fn is_partial(&self) -> bool {
        self.is_loading || self.failed_read().is_some() || has_disconnect_warning(self)
    }

    /// Whether enough was read to work out a preset switch, or to save a software preset.
    /// Without it a switch would write nothing, or save an empty preset over a good one.
    pub(crate) fn has_preset_data(&self) -> bool {
        if self.is_loading {
            return false;
        }
        if self.profiles.is_some() {
            return true;
        }
        !self.capabilities.has_profiles()
            && (!self.capabilities.has_hall_effect() || self.hall_effect.is_some())
            && (!self.capabilities.has_pointer() || self.pointer.is_some())
    }

    /// Whether AgnoPeriph keeps this device's presets, because it has no onboard profiles.
    pub fn has_software_presets(&self) -> bool {
        self.profiles.is_none()
            && !self.capabilities.has_profiles()
            && (self.capabilities.has_hall_effect() || self.capabilities.has_pointer())
    }
}

/// Pointer configuration change requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PointerChange {
    ActiveDpiStage(u8),
    DpiStages {
        stages: Vec<DpiStage>,
        active: u8,
    },
    PollingRate(PollingRateHz),
    LiftOffDistance(LiftOffDistance),
    Debounce(DebounceMs),
    MotionSync(bool),
    AngleSnapping(bool),
    RippleControl(bool),
    /// Idle seconds before the mouse sleeps; `0` means never.
    SleepTimeout(u16),
    AngleTuning(i8),
}

/// Scope of an actuation point change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActuationTarget {
    Key(KeyIndex),
    AllKeys,
}

/// One validated configuration change a service can apply to a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingChange {
    Pointer(PointerChange),
    Button(ButtonBinding),
    Actuation {
        target: ActuationTarget,
        point: TravelHundredthsMm,
    },
    ActuationMany {
        keys: Vec<KeyIndex>,
        point: TravelHundredthsMm,
    },
    RapidTrigger {
        key: KeyIndex,
        config: RapidTriggerConfig,
    },
    RapidTriggerMany {
        keys: Vec<KeyIndex>,
        config: RapidTriggerConfig,
    },
    Deadzones {
        top: TravelHundredthsMm,
        bottom: TravelHundredthsMm,
    },
    /// Writes a DKS binding into the hardware slot `binding.key` (`0..max_dks_bindings`).
    Dks(DksBinding),
    ClearDks {
        slot: KeyIndex,
    },
    Socd(Vec<SocdPair>),
    RapidSwitch(Vec<RapidSwitchPair>),
    ModTap(ModTapBinding),
    ClearModTap {
        slot: u8,
        key: KeyIndex,
    },
    ToggleKey(ToggleKeyBinding),
    ClearToggleKey {
        slot: u8,
        key: KeyIndex,
    },
    KeyBinding {
        layer: u8,
        key: KeyIndex,
        code: KeyCode,
    },
    ResetKeymap,
    Macros(Vec<MacroSlot>),
    KeyboardConfig(KeyboardConfigSnapshot),
    StartCalibration,
    FinishCalibration,
    PollCalibrationProgress,
    Rgb {
        zone: RgbZoneId,
        effect: RgbEffect,
        brightness: Brightness,
    },
    Profile(ProfileSlot),
}

/// A recognized peripheral that couldn't be opened, typically because it is asleep or
/// another app holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct UnavailableDevice {
    /// Stable per physical device, for element identities.
    pub key: String,
    pub name: String,
    pub connection: ConnectionKind,
}

impl UnavailableDevice {
    pub fn new(
        key: impl Into<String>,
        name: impl Into<String>,
        connection: ConnectionKind,
    ) -> Self {
        Self {
            key: key.into(),
            name: name.into(),
            connection,
        }
    }
}

/// Blocking peripheral backend used by the frontend.
///
/// Implementations own the HID transports. Each call may block, so callers run it on
/// a background executor.
pub trait PeripheralService: Send + Sync {
    /// Returns whether mutating writes are validated and logged without reaching hardware.
    fn is_dry_run(&self) -> bool;

    /// Switches dry-run mode. Open device handles are closed; call [`Self::refresh`] next.
    fn set_dry_run(&self, dry_run: bool);

    /// Re-enumerates devices and reads their current state with readonly queries.
    fn refresh(&self) -> CoreResult<Vec<DeviceSnapshot>>;

    /// Like [`Self::refresh`], but returns once the devices are identified, which may be
    /// before they are read: such a snapshot has [`DeviceSnapshot::is_loading`] set and is
    /// completed by [`Self::load_device`]. `found` is called for each device as soon as it
    /// is identified, ahead of the full list. By default this is a whole refresh.
    fn identify(&self, found: &mut dyn FnMut(&DeviceSnapshot)) -> CoreResult<Vec<DeviceSnapshot>> {
        let _ = found;
        self.refresh()
    }

    /// Reads everything from a device [`Self::identify`] returned as loading. Devices may be
    /// read in parallel. `Ok(None)` means the read can't run yet; ask again shortly.
    fn load_device(&self, device: &DeviceId) -> CoreResult<Option<DeviceSnapshot>> {
        Err(CoreError::DeviceNotFound(device.to_string()))
    }

    /// Recognized peripherals the last [`Self::refresh`] could not open.
    fn unavailable_devices(&self) -> Vec<UnavailableDevice> {
        Vec::new()
    }

    /// Lists the attached supported interfaces, without opening any, and returns them only
    /// when they differ from what the last [`Self::refresh`] saw.
    fn changed_interfaces(&self) -> CoreResult<Option<BTreeSet<String>>> {
        Ok(None)
    }

    /// Whether any of [`Self::unavailable_devices`] opens now; follow with a refresh.
    fn can_open_unavailable(&self) -> bool {
        false
    }

    /// Readonly battery query for one device.
    fn read_battery(&self, device: &DeviceId) -> CoreResult<BatteryStatus> {
        let _ = device;
        Err(CoreError::UnsupportedCapability("battery"))
    }

    /// Validates and applies one change, returning the device's resulting snapshot.
    fn apply(&self, device: &DeviceId, change: SettingChange)
    -> Result<DeviceSnapshot, ApplyError>;

    /// Validates and applies a sequence of changes, stopping at the first failure.
    ///
    /// Returns the latest confirmed snapshot (when at least one step succeeded) and any
    /// `(failed_step_index, total_steps, error)`.
    #[allow(clippy::type_complexity)]
    fn apply_batch(
        &self,
        device: &DeviceId,
        changes: Vec<SettingChange>,
    ) -> (Option<DeviceSnapshot>, Option<(usize, usize, ApplyError)>) {
        let total = changes.len();
        let mut last = None;
        for (ix, change) in changes.into_iter().enumerate() {
            match self.apply(device, change) {
                Ok(snapshot) => last = Some(snapshot),
                Err(err) => return (last, Some((ix, total, err))),
            }
        }
        (last, None)
    }

    /// [`Self::apply_batch`] for a profile switch, which may leave out the full read-back so
    /// that a switch queued behind it needn't wait. The returned snapshot then has
    /// [`DeviceSnapshot::is_unconfirmed`] set. A failed switch reads back at once.
    #[allow(clippy::type_complexity)]
    fn apply_switch(
        &self,
        device: &DeviceId,
        changes: Vec<SettingChange>,
    ) -> (Option<DeviceSnapshot>, Option<(usize, usize, ApplyError)>) {
        self.apply_batch(device, changes)
    }

    /// Reads everything back from a device [`Self::apply_switch`] left unconfirmed. A read
    /// that fails is reported in the snapshot's warnings.
    fn read_back(&self, device: &DeviceId) -> CoreResult<DeviceSnapshot> {
        Err(CoreError::DeviceNotFound(device.to_string()))
    }

    /// Returns a copy of the most recent traced HID frames, oldest first. The UI thread calls
    /// this, so it must not wait for device I/O.
    fn packet_log(&self) -> Vec<PacketTraceEntry>;

    fn clear_packet_log(&self);

    /// Reads currently depressed keys and their live travel depth for Hall Effect boards
    /// advertising [`HallEffectCapabilities::supports_live_travel`].
    fn read_live_key_travel(&self, device: &DeviceId) -> CoreResult<Vec<KeyTravelSample>> {
        let _ = device;
        Err(CoreError::UnsupportedCapability("live_key_travel"))
    }

    /// Reads live analog travel with focus key hints for high-rate key tester polling.
    /// Defaults to [`Self::read_live_key_travel`].
    fn read_live_key_travel_focused(
        &self,
        device: &DeviceId,
        focus_keys: &[KeyIndex],
    ) -> CoreResult<Vec<KeyTravelSample>> {
        let _ = focus_keys;
        self.read_live_key_travel(device)
    }

    /// Lightweight read-only sync for settings users can change directly on hardware
    /// (RGB lighting, keyboard toggles like Win Lock / Mac mode, and active onboard profile).
    ///
    /// Returns `Ok(Some(snapshot))` only when hardware state changed from the cached snapshot,
    /// and an error when the handle had gone stale and was dropped.
    fn sync_hardware_state(&self, device: &DeviceId) -> CoreResult<Option<DeviceSnapshot>> {
        let _ = device;
        Ok(None)
    }

    /// Like [`Self::sync_hardware_state`], but returns the synced snapshot even when it did
    /// not change, for a caller that may have missed an earlier change.
    fn read_hardware_state(&self, device: &DeviceId) -> CoreResult<Option<DeviceSnapshot>> {
        self.sync_hardware_state(device)
    }

    fn apply_pointer_settings(
        &self,
        device: &DeviceId,
        change: PointerChange,
    ) -> Result<DeviceSnapshot, ApplyError> {
        self.apply(device, SettingChange::Pointer(change))
    }

    fn apply_actuation(
        &self,
        device: &DeviceId,
        target: ActuationTarget,
        point: TravelHundredthsMm,
    ) -> Result<DeviceSnapshot, ApplyError> {
        self.apply(device, SettingChange::Actuation { target, point })
    }

    fn apply_rapid_trigger(
        &self,
        device: &DeviceId,
        key: KeyIndex,
        config: RapidTriggerConfig,
    ) -> Result<DeviceSnapshot, ApplyError> {
        self.apply(device, SettingChange::RapidTrigger { key, config })
    }

    fn apply_socd(
        &self,
        device: &DeviceId,
        pairs: Vec<SocdPair>,
    ) -> Result<DeviceSnapshot, ApplyError> {
        self.apply(device, SettingChange::Socd(pairs))
    }

    fn apply_dks(
        &self,
        device: &DeviceId,
        binding: DksBinding,
    ) -> Result<DeviceSnapshot, ApplyError> {
        self.apply(device, SettingChange::Dks(binding))
    }

    fn apply_rgb(
        &self,
        device: &DeviceId,
        zone: RgbZoneId,
        effect: RgbEffect,
        brightness: Brightness,
    ) -> Result<DeviceSnapshot, ApplyError> {
        self.apply(
            device,
            SettingChange::Rgb {
                zone,
                effect,
                brightness,
            },
        )
    }

    fn switch_profile(
        &self,
        device: &DeviceId,
        slot: ProfileSlot,
    ) -> Result<DeviceSnapshot, ApplyError> {
        self.apply(device, SettingChange::Profile(slot))
    }
}

/// Renumbers frames from every per-device `GuardedTransport` into one monotonic sequence.
///
/// Each guarded transport counts from 1, so without this the inspector would show
/// colliding sequence numbers across devices and after every reopen.
#[derive(Debug)]
struct SequencedSink {
    log: MemoryPacketSink,
    /// Held while a frame is numbered and stored, so parallel devices keep the log in order.
    next: Mutex<u64>,
    frames: FrameCounts,
}

impl SequencedSink {
    fn new() -> Self {
        Self {
            log: MemoryPacketSink::bounded(PACKET_LOG_CAPACITY),
            next: Mutex::new(1),
            frames: FrameCounts::default(),
        }
    }
}

impl PacketSink for SequencedSink {
    fn record(&self, mut entry: PacketTraceEntry) {
        self.frames.observe(&entry);
        let mut next = lock(&self.next);
        entry.sequence = *next;
        *next += 1;
        self.log.record(entry);
    }
}

/// The sink of one device's handles. It also counts that device's own frames, so work on
/// other devices at the same time is not counted with them.
#[derive(Debug)]
struct DeviceSink {
    shared: Arc<SequencedSink>,
    frames: FrameCounts,
    recorded: AtomicU64,
}

impl DeviceSink {
    fn new(shared: Arc<SequencedSink>) -> Arc<Self> {
        Arc::new(Self {
            shared,
            frames: FrameCounts::default(),
            recorded: AtomicU64::new(0),
        })
    }

    fn recorded(&self) -> u64 {
        self.recorded.load(Ordering::Relaxed)
    }
}

impl PacketSink for DeviceSink {
    fn record(&self, entry: PacketTraceEntry) {
        self.recorded.fetch_add(1, Ordering::Relaxed);
        self.frames.observe(&entry);
        self.shared.record(entry);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Displays only the variant name of a change, without its payload.
struct ChangeKind<'a>(&'a SettingChange);

impl fmt::Display for ChangeKind<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let debug = format!("{:?}", self.0);
        f.write_str(
            debug
                .split(|c: char| !c.is_alphanumeric())
                .next()
                .unwrap_or_default(),
        )
    }
}

fn require<T>(value: Option<T>, capability: &'static str) -> CoreResult<T> {
    value.ok_or(CoreError::UnsupportedCapability(capability))
}

/// Returns every key currently claimed by any paired or advanced key binding (RS, SOCD,
/// DKS, MT, or TGL) along with the short label of the binding that owns it.
///
/// Enforced across both UI pickers and [`validate_change`] so one physical key cannot be
/// double-bound to conflicting advanced triggers.
pub fn occupied_advanced_keys(
    snapshot: &DeviceSnapshot,
) -> std::collections::BTreeMap<KeyIndex, &'static str> {
    let mut map = std::collections::BTreeMap::new();
    let Some(he) = snapshot.hall_effect.as_ref() else {
        return map;
    };
    for pair in &he.snapshot.rapid_switch_pairs {
        map.insert(pair.key_a, "RS");
        map.insert(pair.key_b, "RS");
    }
    for pair in &he.snapshot.socd_pairs {
        map.insert(pair.key_a, "SOCD");
        map.insert(pair.key_b, "SOCD");
    }
    if let Some(layer0) = snapshot
        .keymap
        .as_ref()
        .and_then(|km| km.snapshot.layers.first())
    {
        for binding in &he.snapshot.dks_bindings {
            if let Ok(slot_u8) = u8::try_from(binding.key.value()) {
                let code_id = 5u8.saturating_add(slot_u8);
                if let Some(ix) = layer0
                    .iter()
                    .position(|c| c.class == 0x7E && c.id == code_id)
                    && let Ok(key_ix) = u16::try_from(ix)
                {
                    map.insert(KeyIndex::new(key_ix), "DKS");
                }
            }
        }
    }
    for binding in &he.snapshot.mod_tap_bindings {
        map.insert(binding.key, "MT");
    }
    for binding in &he.snapshot.toggle_bindings {
        map.insert(binding.key, "TGL");
    }
    map
}

/// Key-class `0x7E` ids `5..=24` bind a key to DKS slot `0..=19` (`docs/protocols/atk-rs7.md`).
pub(crate) const DKS_KEY_CLASS: u8 = 0x7E;
pub(crate) const DKS_KEY_ID_BASE: u8 = 5;
/// Key-class `0x57` ids `0..=19` bind a key to a Mod-tap slot, `20..=39` to a Toggle slot.
pub(crate) const TAP_DANCE_KEY_CLASS: u8 = 0x57;
pub(crate) const TOGGLE_KEY_ID_BASE: u8 = 20;
/// Names a failed read of the Mod-tap and Toggle slots in [`DeviceSnapshot::warnings`].
pub(crate) const TAP_DANCE_READ: &str = "Mod-tap and Toggle";

/// Whether `code` hands its key to a DKS, Mod-tap or Toggle slot.
pub(crate) fn is_key_function_code(code: KeyCode) -> bool {
    code.class == TAP_DANCE_KEY_CLASS
        || (code.class == DKS_KEY_CLASS
            && (DKS_KEY_ID_BASE..DKS_KEY_ID_BASE + 20).contains(&code.id))
}

/// The key bound to a DKS slot on the base layer.
pub(crate) fn dks_key(snapshot: &DeviceSnapshot, slot: KeyIndex) -> Option<KeyIndex> {
    let id = DKS_KEY_ID_BASE.checked_add(u8::try_from(slot.value()).ok()?)?;
    let layer = snapshot.keymap.as_ref()?.snapshot.layers.first()?;
    let at = layer
        .iter()
        .position(|code| *code == KeyCode::new(DKS_KEY_CLASS, id))?;
    Some(KeyIndex::new(u16::try_from(at).ok()?))
}

fn set_base_code(snapshot: &mut DeviceSnapshot, key: KeyIndex, code: KeyCode) {
    if let Some(slot) = snapshot
        .keymap
        .as_mut()
        .and_then(|km| km.snapshot.layers.first_mut())
        .and_then(|layer| layer.get_mut(usize::from(key.value())))
    {
        *slot = code;
    }
}

fn check_key_exclusive(
    snapshot: &DeviceSnapshot,
    key: KeyIndex,
    ignore_kind: &'static str,
    ignore_slot: Option<u8>,
) -> CoreResult<()> {
    let Some(he) = snapshot.hall_effect.as_ref() else {
        return Ok(());
    };
    let conflict = |owner: &'static str| {
        Err(CoreError::Validation(format!(
            "key #{} is already assigned to {owner}; remove it there first",
            key.value()
        )))
    };
    if ignore_kind != "RS"
        && he
            .snapshot
            .rapid_switch_pairs
            .iter()
            .any(|p| p.key_a == key || p.key_b == key)
    {
        return conflict("RS");
    }
    if ignore_kind != "SOCD"
        && he
            .snapshot
            .socd_pairs
            .iter()
            .any(|p| p.key_a == key || p.key_b == key)
    {
        return conflict("SOCD");
    }
    if let Some(layer0) = snapshot
        .keymap
        .as_ref()
        .and_then(|km| km.snapshot.layers.first())
    {
        for binding in &he.snapshot.dks_bindings {
            if let Ok(slot_u8) = u8::try_from(binding.key.value()) {
                if ignore_kind == "DKS" && ignore_slot == Some(slot_u8) {
                    continue;
                }
                if layer0
                    .get(usize::from(key.value()))
                    .is_some_and(|c| c.class == 0x7E && c.id == 5u8.saturating_add(slot_u8))
                {
                    return conflict("DKS");
                }
            }
        }
    }
    if he
        .snapshot
        .mod_tap_bindings
        .iter()
        .any(|b| b.key == key && !(ignore_kind == "MT" && ignore_slot == Some(b.slot)))
    {
        return conflict("MT");
    }
    if he
        .snapshot
        .toggle_bindings
        .iter()
        .any(|b| b.key == key && !(ignore_kind == "TGL" && ignore_slot == Some(b.slot)))
    {
        return conflict("TGL");
    }
    Ok(())
}

/// Validates a change against the capability limits reported in `snapshot`.
///
/// Drivers validate again before encoding; validating here keeps dry-run previews
/// from ever showing values the device would reject.
#[allow(clippy::too_many_lines)]
pub fn validate_change(snapshot: &DeviceSnapshot, change: &SettingChange) -> CoreResult<()> {
    if snapshot.is_loading {
        return Err(CoreError::Validation(format!(
            "{} is still loading",
            snapshot.info.model_name
        )));
    }
    match change {
        SettingChange::Pointer(change) => {
            let pointer = require(snapshot.pointer.as_ref(), "pointer")?;
            validate_pointer_change(pointer, change)
        }
        SettingChange::Button(ButtonBinding { button, action, .. }) => {
            let buttons = require(snapshot.buttons.as_ref(), "buttons")?;
            buttons
                .capabilities
                .validate_change(&buttons.snapshot, *button, *action)
        }
        SettingChange::Actuation { target, point } => {
            let he = require(snapshot.hall_effect.as_ref(), "hall_effect")?;
            if let ActuationTarget::Key(key) = target {
                he.capabilities.validate_key(*key)?;
            }
            he.capabilities.validate_actuation(*point)
        }
        SettingChange::ActuationMany { keys, point } => {
            let he = require(snapshot.hall_effect.as_ref(), "hall_effect")?;
            for &key in keys {
                he.capabilities.validate_key(key)?;
            }
            he.capabilities.validate_actuation(*point)
        }
        SettingChange::RapidTrigger { key, config } => {
            let he = require(snapshot.hall_effect.as_ref(), "hall_effect")?;
            he.capabilities.validate_key(*key)?;
            he.capabilities.validate_rapid_trigger(config)
        }
        SettingChange::RapidTriggerMany { keys, config } => {
            let he = require(snapshot.hall_effect.as_ref(), "hall_effect")?;
            for &key in keys {
                he.capabilities.validate_key(key)?;
            }
            he.capabilities.validate_rapid_trigger(config)
        }
        SettingChange::Deadzones { top, bottom } => {
            let _ = require(snapshot.hall_effect.as_ref(), "hall_effect")?;
            if top.as_hundredths() > 100 {
                return Err(CoreError::OutOfRange {
                    field: "top_deadzone",
                    actual: top.to_string(),
                    expected: "0.00..=1.00 mm".to_owned(),
                });
            }
            if bottom.as_hundredths() > 100 {
                return Err(CoreError::OutOfRange {
                    field: "bottom_deadzone",
                    actual: bottom.to_string(),
                    expected: "0.00..=1.00 mm".to_owned(),
                });
            }
            Ok(())
        }
        SettingChange::Dks(DksBinding { key: slot, .. }) | SettingChange::ClearDks { slot } => {
            let he = require(snapshot.hall_effect.as_ref(), "hall_effect")?;
            if !he.capabilities.has_dks() {
                return Err(CoreError::UnsupportedCapability("dks"));
            }
            if slot.value() >= u16::from(he.capabilities.max_dks_bindings) {
                return Err(CoreError::OutOfRange {
                    field: "dks_slot",
                    actual: slot.value().to_string(),
                    expected: format!("0..{}", he.capabilities.max_dks_bindings),
                });
            }
            Ok(())
        }
        SettingChange::Socd(pairs) => {
            let he = require(snapshot.hall_effect.as_ref(), "hall_effect")?;
            he.capabilities.validate_socd_pairs(pairs)?;
            let mut seen = std::collections::BTreeSet::new();
            for pair in pairs {
                if !seen.insert(pair.key_a) || !seen.insert(pair.key_b) {
                    return Err(CoreError::Validation(
                        "a key cannot appear in more than one SOCD pair".to_owned(),
                    ));
                }
                check_key_exclusive(snapshot, pair.key_a, "SOCD", None)?;
                check_key_exclusive(snapshot, pair.key_b, "SOCD", None)?;
            }
            Ok(())
        }
        SettingChange::RapidSwitch(pairs) => {
            let he = require(snapshot.hall_effect.as_ref(), "hall_effect")?;
            he.capabilities.validate_rapid_switch_pairs(pairs)?;
            let mut seen = std::collections::BTreeSet::new();
            for pair in pairs {
                if !seen.insert(pair.key_a) || !seen.insert(pair.key_b) {
                    return Err(CoreError::Validation(
                        "a key cannot appear in more than one RS pair".to_owned(),
                    ));
                }
                check_key_exclusive(snapshot, pair.key_a, "RS", None)?;
                check_key_exclusive(snapshot, pair.key_b, "RS", None)?;
            }
            Ok(())
        }
        SettingChange::ModTap(binding) => {
            let he = require(snapshot.hall_effect.as_ref(), "hall_effect")?;
            he.capabilities.validate_key(binding.key)?;
            check_key_exclusive(snapshot, binding.key, "MT", Some(binding.slot))
        }
        SettingChange::ClearModTap { key, .. } | SettingChange::ClearToggleKey { key, .. } => {
            let he = require(snapshot.hall_effect.as_ref(), "hall_effect")?;
            he.capabilities.validate_key(*key)
        }
        SettingChange::ToggleKey(binding) => {
            let he = require(snapshot.hall_effect.as_ref(), "hall_effect")?;
            he.capabilities.validate_key(binding.key)?;
            check_key_exclusive(snapshot, binding.key, "TGL", Some(binding.slot))
        }
        SettingChange::KeyBinding { layer, key, code } => {
            let km = require(snapshot.keymap.as_ref(), "keymap")?;
            km.capabilities.validate_layer(*layer)?;
            let max_keys = u16::from(km.capabilities.rows) * u16::from(km.capabilities.cols);
            if key.value() >= max_keys {
                return Err(CoreError::OutOfRange {
                    field: "key_index",
                    actual: key.value().to_string(),
                    expected: format!("0..{max_keys}"),
                });
            }
            if *layer == 0 && code.class == 0x7E && (5..25).contains(&code.id) {
                check_key_exclusive(snapshot, *key, "DKS", Some(code.id - 5))?;
            }
            Ok(())
        }
        SettingChange::ResetKeymap => {
            let _ = require(snapshot.keymap.as_ref(), "keymap")?;
            Ok(())
        }
        SettingChange::Macros(slots) => {
            let mac = require(snapshot.macros.as_ref(), "macros")?;
            if slots.len() > usize::from(mac.capabilities.max_slots) {
                return Err(CoreError::OutOfRange {
                    field: "macros",
                    actual: slots.len().to_string(),
                    expected: format!("0..={}", mac.capabilities.max_slots),
                });
            }
            let expected_repeat = if mac.capabilities.supports_repeat {
                "1..=255"
            } else {
                "1"
            };
            if let Some(slot) = slots.iter().find(|slot| {
                slot.repeat == 0 || (!mac.capabilities.supports_repeat && slot.repeat != 1)
            }) {
                return Err(CoreError::OutOfRange {
                    field: "macro_repeat",
                    actual: slot.repeat.to_string(),
                    expected: expected_repeat.to_owned(),
                });
            }
            let edits_readonly_slot = slots.iter().any(|slot| {
                mac.slots
                    .iter()
                    .find(|stored| stored.index == slot.index)
                    .is_some_and(|stored| stored.is_readonly && stored != slot)
            });
            if edits_readonly_slot {
                return Err(CoreError::UnsupportedCapability("macro_readonly_slot"));
            }
            for slot in slots {
                if slot.is_readonly {
                    continue;
                }
                for step in &slot.steps {
                    if step.kind.is_mouse_button() {
                        if !mac.capabilities.supports_mouse_buttons {
                            return Err(CoreError::UnsupportedCapability("macro_mouse_buttons"));
                        }
                        if step.mouse_button.is_none() {
                            return Err(CoreError::Validation(
                                "mouse macro step is missing a target button".to_owned(),
                            ));
                        }
                    } else if step.kind.is_media() && !mac.capabilities.supports_media_keys {
                        return Err(CoreError::UnsupportedCapability("macro_media_keys"));
                    } else if step.kind.is_pointer_move() && !mac.capabilities.supports_pointer_move
                    {
                        return Err(CoreError::UnsupportedCapability("macro_pointer_move"));
                    }
                }
            }
            Ok(())
        }
        SettingChange::KeyboardConfig(cfg) => {
            let kc = require(snapshot.keyboard_config.as_ref(), "keyboard_config")?;
            if !kc.capabilities.supported_polling_rates.is_empty()
                && !kc
                    .capabilities
                    .supported_polling_rates
                    .contains(&cfg.polling_rate)
            {
                return Err(CoreError::OutOfRange {
                    field: "polling_rate",
                    actual: cfg.polling_rate.to_string(),
                    expected: "a polling rate supported by the keyboard".to_owned(),
                });
            }
            Ok(())
        }
        SettingChange::StartCalibration
        | SettingChange::FinishCalibration
        | SettingChange::PollCalibrationProgress => {
            let _ = require(snapshot.hall_effect.as_ref(), "hall_effect")?;
            Ok(())
        }
        SettingChange::Rgb { zone, effect, .. } => {
            let rgb = require(snapshot.rgb.as_ref(), "rgb")?;
            if !rgb.capabilities.zones.iter().any(|info| info.id == *zone) {
                return Err(CoreError::OutOfRange {
                    field: "rgb_zone",
                    actual: zone.value().to_string(),
                    expected: "a zone reported by the device".to_owned(),
                });
            }
            if !rgb.capabilities.supported_effects.contains(&effect.kind()) {
                return Err(CoreError::UnsupportedCapability("rgb_effect"));
            }
            Ok(())
        }
        SettingChange::Profile(slot) => {
            let profiles = require(snapshot.profiles.as_ref(), "profiles")?;
            profiles.capabilities.validate_slot(*slot)?;
            if profiles
                .snapshot
                .profiles
                .iter()
                .find(|info| info.slot == *slot)
                .is_some_and(|info| !info.is_enabled())
            {
                return Err(CoreError::Validation(format!(
                    "{slot} is disabled in onboard memory"
                )));
            }
            Ok(())
        }
    }
}

fn validate_pointer_change(pointer: &PointerState, change: &PointerChange) -> CoreResult<()> {
    let caps = &pointer.capabilities;
    match change {
        PointerChange::ActiveDpiStage(stage_ix) => {
            if usize::from(*stage_ix) >= pointer.snapshot.dpi_stages.len() {
                return Err(CoreError::OutOfRange {
                    field: "active_dpi_stage",
                    actual: stage_ix.to_string(),
                    expected: format!("0..{}", pointer.snapshot.dpi_stages.len()),
                });
            }
            Ok(())
        }
        PointerChange::DpiStages { stages, active } => caps.validate_dpi_stages(stages, *active),
        PointerChange::PollingRate(rate) => caps.validate_polling_rate(*rate),
        PointerChange::LiftOffDistance(lod) => caps.validate_lod(*lod),
        PointerChange::Debounce(debounce) => caps.validate_debounce(*debounce),
        PointerChange::MotionSync(_) => {
            if caps.supports_motion_sync {
                Ok(())
            } else {
                Err(CoreError::UnsupportedCapability("motion_sync"))
            }
        }
        PointerChange::AngleSnapping(_) => {
            if caps.supports_angle_snapping {
                Ok(())
            } else {
                Err(CoreError::UnsupportedCapability("angle_snapping"))
            }
        }
        PointerChange::RippleControl(_) => {
            if caps.supports_ripple_control {
                Ok(())
            } else {
                Err(CoreError::UnsupportedCapability("ripple_control"))
            }
        }
        PointerChange::SleepTimeout(seconds) => caps.validate_sleep_timeout(*seconds),
        PointerChange::AngleTuning(degrees) => caps.validate_angle_tuning(*degrees),
    }
}

/// Applies an already validated change to a snapshot without touching hardware.
#[allow(clippy::too_many_lines)]
pub fn apply_change_to_snapshot(snapshot: &mut DeviceSnapshot, change: &SettingChange) {
    match change {
        SettingChange::Pointer(change) => {
            if let Some(pointer) = snapshot.pointer.as_mut() {
                apply_pointer_change(&mut pointer.snapshot, change);
            }
        }
        SettingChange::Button(ButtonBinding { button, action, .. }) => {
            if let Some(buttons) = snapshot.buttons.as_mut() {
                buttons.snapshot.set(*button, *action);
            }
        }
        SettingChange::Actuation { target, point } => {
            if let Some(he) = snapshot.hall_effect.as_mut() {
                for config in &mut he.snapshot.keys {
                    if matches!(target, ActuationTarget::AllKeys)
                        || *target == ActuationTarget::Key(config.key)
                    {
                        config.actuation = *point;
                    }
                }
            }
        }
        SettingChange::ActuationMany { keys, point } => {
            if let Some(he) = snapshot.hall_effect.as_mut() {
                for config in &mut he.snapshot.keys {
                    if keys.contains(&config.key) {
                        config.actuation = *point;
                    }
                }
            }
        }
        SettingChange::RapidTrigger { key, config } => {
            if let Some(entry) = snapshot
                .hall_effect
                .as_mut()
                .and_then(|he| he.snapshot.keys.iter_mut().find(|k| k.key == *key))
            {
                entry.rapid_trigger = *config;
            }
        }
        SettingChange::RapidTriggerMany { keys, config } => {
            if let Some(he) = snapshot.hall_effect.as_mut() {
                for entry in &mut he.snapshot.keys {
                    if keys.contains(&entry.key) {
                        entry.rapid_trigger = *config;
                    }
                }
            }
        }
        SettingChange::Deadzones { top, bottom } => {
            if let Some(he) = snapshot.hall_effect.as_mut() {
                for entry in &mut he.snapshot.keys {
                    entry.top_deadzone = Some(*top);
                    entry.bottom_deadzone = Some(*bottom);
                }
            }
        }
        SettingChange::Dks(binding) => {
            if let Some(he) = snapshot.hall_effect.as_mut() {
                let bindings = &mut he.snapshot.dks_bindings;
                bindings.retain(|existing| existing.key != binding.key);
                if binding.stages.iter().any(Option::is_some) {
                    bindings.push(binding.clone());
                    bindings.sort_by_key(|existing| existing.key);
                }
            }
        }
        SettingChange::ClearDks { slot } => {
            if let Some(he) = snapshot.hall_effect.as_mut() {
                he.snapshot.dks_bindings.retain(|b| b.key != *slot);
            }
        }
        SettingChange::Socd(pairs) => {
            if let Some(he) = snapshot.hall_effect.as_mut() {
                he.snapshot.socd_pairs.clone_from(pairs);
            }
        }
        SettingChange::RapidSwitch(pairs) => {
            if let Some(he) = snapshot.hall_effect.as_mut() {
                he.snapshot.rapid_switch_pairs.clone_from(pairs);
            }
        }
        SettingChange::ModTap(binding) => {
            if let Some(he) = snapshot.hall_effect.as_mut() {
                he.snapshot
                    .mod_tap_bindings
                    .retain(|b| b.slot != binding.slot);
                he.snapshot.mod_tap_bindings.push(*binding);
            }
            let code = KeyCode::new(TAP_DANCE_KEY_CLASS, binding.slot);
            set_base_code(snapshot, binding.key, code);
        }
        SettingChange::ClearModTap { slot, .. } => {
            if let Some(he) = snapshot.hall_effect.as_mut() {
                he.snapshot.mod_tap_bindings.retain(|b| b.slot != *slot);
            }
        }
        SettingChange::ToggleKey(binding) => {
            if let Some(he) = snapshot.hall_effect.as_mut() {
                he.snapshot
                    .toggle_bindings
                    .retain(|b| b.slot != binding.slot);
                he.snapshot.toggle_bindings.push(*binding);
            }
            let code = KeyCode::new(TAP_DANCE_KEY_CLASS, TOGGLE_KEY_ID_BASE + binding.slot);
            set_base_code(snapshot, binding.key, code);
        }
        SettingChange::ClearToggleKey { slot, .. } => {
            if let Some(he) = snapshot.hall_effect.as_mut() {
                he.snapshot.toggle_bindings.retain(|b| b.slot != *slot);
            }
        }
        SettingChange::KeyBinding { layer, key, code } => {
            if let Some(km) = snapshot.keymap.as_mut()
                && let Some(layer_vec) = km.snapshot.layers.get_mut(usize::from(*layer))
                && let Some(slot) = layer_vec.get_mut(usize::from(key.value()))
            {
                *slot = *code;
            }
            // A key that no longer points to its slot has left the function.
            if *layer == 0
                && code.class != TAP_DANCE_KEY_CLASS
                && let Some(he) = snapshot.hall_effect.as_mut()
            {
                he.snapshot.mod_tap_bindings.retain(|b| b.key != *key);
                he.snapshot.toggle_bindings.retain(|b| b.key != *key);
            }
        }
        SettingChange::ResetKeymap => {
            if let Some(he) = snapshot.hall_effect.as_mut() {
                he.snapshot.mod_tap_bindings.clear();
                he.snapshot.toggle_bindings.clear();
            }
        }
        SettingChange::StartCalibration
        | SettingChange::FinishCalibration
        | SettingChange::PollCalibrationProgress => {}
        SettingChange::Macros(slots) => {
            if let Some(mac) = snapshot.macros.as_mut() {
                mac.slots.clone_from(slots);
            }
        }
        SettingChange::KeyboardConfig(cfg) => {
            if let Some(kc) = snapshot.keyboard_config.as_mut() {
                kc.snapshot = *cfg;
            }
        }
        SettingChange::Rgb {
            zone,
            effect,
            brightness,
        } => {
            if let Some(state) = snapshot
                .rgb
                .as_mut()
                .and_then(|rgb| rgb.snapshot.zones.iter_mut().find(|z| z.zone == *zone))
            {
                state.effect = *effect;
                state.brightness = *brightness;
            }
        }
        SettingChange::Profile(slot) => {
            if let Some(profiles) = snapshot.profiles.as_mut() {
                profiles.snapshot.active_slot = *slot;
            }
        }
    }
}

fn apply_pointer_change(snapshot: &mut PointerSnapshot, change: &PointerChange) {
    match change {
        PointerChange::ActiveDpiStage(stage_ix) => snapshot.active_dpi_stage = *stage_ix,
        PointerChange::DpiStages { stages, active } => {
            snapshot.dpi_stages.clone_from(stages);
            snapshot.active_dpi_stage = *active;
        }
        PointerChange::PollingRate(rate) => snapshot.polling_rate = *rate,
        PointerChange::LiftOffDistance(lod) => snapshot.lod = Some(*lod),
        PointerChange::Debounce(debounce) => snapshot.debounce_ms = Some(*debounce),
        PointerChange::MotionSync(enabled) => snapshot.motion_sync = Some(*enabled),
        PointerChange::AngleSnapping(enabled) => snapshot.angle_snapping = Some(*enabled),
        PointerChange::RippleControl(enabled) => snapshot.ripple_control = Some(*enabled),
        PointerChange::SleepTimeout(seconds) => snapshot.sleep_timeout_s = Some(*seconds),
        PointerChange::AngleTuning(degrees) => snapshot.angle_tuning_deg = Some(*degrees),
    }
}

/// Reads every advertised capability with readonly queries, mirroring `agnoperiph-cli probe`.
fn collect_snapshot(peripheral: &mut dyn Peripheral) -> DeviceSnapshot {
    let mut warnings = Vec::new();
    let mut record = |capability: &'static str, err: CoreError| {
        warnings.push(DeviceWarning::new(capability, err.to_string()));
    };

    let battery = peripheral
        .as_battery_mut()
        .and_then(|b| b.read_battery().map_err(|err| record("Battery", err)).ok());
    let pointer = peripheral.as_pointer_mut().and_then(|p| {
        let capabilities = p.pointer_capabilities();
        p.read_pointer_state()
            .map(|snapshot| PointerState {
                capabilities,
                snapshot,
            })
            .map_err(|err| record("Pointer", err))
            .ok()
    });
    let buttons = peripheral.as_buttons_mut().and_then(|b| {
        let capabilities = b.button_capabilities();
        b.read_buttons()
            .map(|snapshot| ButtonState {
                capabilities,
                snapshot,
            })
            .map_err(|err| record("Buttons", err))
            .ok()
    });
    let mut hall_effect = peripheral.as_hall_effect_mut().and_then(|he| {
        let capabilities = he.hall_effect_capabilities();
        he.read_hall_effect_state()
            .map(|snapshot| HallEffectState {
                capabilities,
                snapshot,
            })
            .map_err(|err| record("Hall Effect", err))
            .ok()
    });
    let rgb = peripheral.as_rgb_mut().and_then(|rgb| {
        let capabilities = rgb.rgb_capabilities();
        rgb.read_rgb_state()
            .map(|snapshot| RgbState {
                capabilities,
                snapshot,
            })
            .map_err(|err| record("Lighting", err))
            .ok()
    });
    let profiles = peripheral.as_profiles_mut().and_then(|pr| {
        let capabilities = pr.profile_capabilities();
        pr.read_profile_state()
            .map(|snapshot| ProfileState {
                capabilities,
                snapshot,
            })
            .map_err(|err| record("Profiles", err))
            .ok()
    });
    let keymap = peripheral.as_keymap_mut().and_then(|km| {
        let capabilities = km.keymap_capabilities();
        km.read_keymap()
            .map(|snapshot| KeymapState {
                capabilities,
                snapshot,
            })
            .map_err(|err| record("Keymap", err))
            .ok()
    });
    if let (Some(state), Some(base_layer), Some(he)) = (
        hall_effect.as_mut(),
        keymap.as_ref().and_then(|km| km.snapshot.layers.first()),
        peripheral.as_hall_effect_mut(),
    ) {
        match he.read_tap_dance_bindings(base_layer) {
            Ok((mod_taps, toggles)) => {
                state.snapshot.mod_tap_bindings = mod_taps;
                state.snapshot.toggle_bindings = toggles;
            }
            Err(err) => record(TAP_DANCE_READ, err),
        }
    }
    let macros = peripheral.as_macros_mut().and_then(|mac| {
        mac.read_macros()
            .map(|slots| MacroState {
                capabilities: mac.macro_capabilities(),
                slots,
            })
            .map_err(|err| record("Macros", err))
            .ok()
    });
    let keyboard_config = peripheral.as_keyboard_config_mut().and_then(|kc| {
        let capabilities = kc.keyboard_config_capabilities();
        kc.read_keyboard_config()
            .map(|snapshot| KeyboardConfigState {
                capabilities,
                snapshot,
            })
            .map_err(|err| record("Keyboard Config", err))
            .ok()
    });

    DeviceSnapshot {
        info: peripheral.info().clone(),
        capabilities: peripheral.capabilities(),
        pointer,
        buttons,
        hall_effect,
        rgb,
        battery,
        profiles,
        keymap,
        macros,
        keyboard_config,
        warnings,
        is_preview: false,
        is_loading: false,
        is_unconfirmed: false,
    }
}

/// Reads back what a successful write left on the device.
///
/// A full read of a mouse is dozens of round trips, most of them macro slots, which made
/// every sensor change pause. A pointer or button write can't alter those, so only the
/// written part is read again, unless that isn't enough to trust the rest.
fn read_back(
    peripheral: &mut dyn Peripheral,
    previous: &DeviceSnapshot,
    scope: ReadBackScope,
) -> DeviceSnapshot {
    match scope {
        ReadBackScope::Everything => None,
        ReadBackScope::Pointer => reread_pointer(peripheral, previous),
        ReadBackScope::PointerAndButtons => {
            reread_pointer(peripheral, previous).and_then(|next| reread_buttons(peripheral, next))
        }
    }
    .unwrap_or_else(|| collect_snapshot(peripheral))
}

/// What a set of writes can have altered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadBackScope {
    Pointer,
    PointerAndButtons,
    Everything,
}

impl ReadBackScope {
    fn of(changes: &[SettingChange]) -> Self {
        let mut scope = Self::Pointer;
        for change in changes {
            match change {
                SettingChange::Pointer(_) => {}
                SettingChange::Button(_) => scope = Self::PointerAndButtons,
                _ => return Self::Everything,
            }
        }
        scope
    }
}

fn reread_buttons(
    peripheral: &mut dyn Peripheral,
    mut next: DeviceSnapshot,
) -> Option<DeviceSnapshot> {
    let buttons = peripheral.as_buttons_mut()?;
    next.buttons = Some(ButtonState {
        capabilities: buttons.button_capabilities(),
        snapshot: buttons.read_buttons().ok()?,
    });
    Some(next)
}

/// `previous` with a fresh pointer state. `None` when something was already missing, a
/// read fails, or the active profile moved (a button on the mouse), which changes more.
fn reread_pointer(
    peripheral: &mut dyn Peripheral,
    previous: &DeviceSnapshot,
) -> Option<DeviceSnapshot> {
    if !previous.warnings.is_empty() || previous.is_unconfirmed {
        return None;
    }
    let profiles = match peripheral.as_profiles_mut() {
        Some(profiles) => Some(profiles.read_profile_state().ok()?),
        None => None,
    };
    if profiles.as_ref() != previous.profiles.as_ref().map(|state| &state.snapshot) {
        return None;
    }
    let pointer = peripheral.as_pointer_mut()?;
    let state = PointerState {
        capabilities: pointer.pointer_capabilities(),
        snapshot: pointer.read_pointer_state().ok()?,
    };
    let mut next = previous.clone();
    next.pointer = Some(state);
    next.is_preview = false;
    Some(next)
}

/// Whether the read-back after `change` can't wait: a new USB polling rate resets the
/// interface, and extreme mode moves the travel limits the next write is validated against.
fn must_read_back_now(snapshot: &DeviceSnapshot, change: &SettingChange) -> bool {
    let SettingChange::KeyboardConfig(next) = change else {
        return false;
    };
    snapshot.keyboard_config.as_ref().is_none_or(|current| {
        next.polling_rate != current.snapshot.polling_rate
            || next.extreme_mode != current.snapshot.extreme_mode
    })
}

fn apply_to_peripheral(peripheral: &mut dyn Peripheral, change: &SettingChange) -> CoreResult<()> {
    match change {
        SettingChange::Pointer(change) => {
            let pointer = require(peripheral.as_pointer_mut(), "pointer")?;
            match change {
                PointerChange::ActiveDpiStage(stage_ix) => pointer.set_active_dpi_stage(*stage_ix),
                PointerChange::DpiStages { stages, active } => {
                    pointer.set_dpi_stages(stages, *active)
                }
                PointerChange::PollingRate(rate) => pointer.set_polling_rate(*rate),
                PointerChange::LiftOffDistance(lod) => pointer.set_lod(*lod),
                PointerChange::Debounce(debounce) => pointer.set_debounce_ms(*debounce),
                PointerChange::MotionSync(enabled) => pointer.set_motion_sync(*enabled),
                PointerChange::AngleSnapping(enabled) => pointer.set_angle_snapping(*enabled),
                PointerChange::RippleControl(enabled) => pointer.set_ripple_control(*enabled),
                PointerChange::SleepTimeout(seconds) => pointer.set_sleep_timeout(*seconds),
                PointerChange::AngleTuning(degrees) => pointer.set_angle_tuning(*degrees),
            }
        }
        SettingChange::Button(ButtonBinding { button, action, .. }) => {
            require(peripheral.as_buttons_mut(), "buttons")?.set_button(*button, *action)
        }
        SettingChange::Actuation { target, point } => {
            let he = require(peripheral.as_hall_effect_mut(), "hall_effect")?;
            match target {
                ActuationTarget::Key(key) => he.set_key_actuation(*key, *point),
                ActuationTarget::AllKeys => he.set_global_actuation(*point),
            }
        }
        SettingChange::ActuationMany { keys, point } => {
            require(peripheral.as_hall_effect_mut(), "hall_effect")?
                .set_keys_actuation(keys, *point)
        }
        SettingChange::RapidTrigger { key, config } => {
            require(peripheral.as_hall_effect_mut(), "hall_effect")?
                .set_rapid_trigger(*key, *config)
        }
        SettingChange::RapidTriggerMany { keys, config } => {
            require(peripheral.as_hall_effect_mut(), "hall_effect")?
                .set_keys_rapid_trigger(keys, *config)
        }
        SettingChange::Deadzones { top, bottom } => {
            require(peripheral.as_hall_effect_mut(), "hall_effect")?.set_deadzones(*top, *bottom)
        }
        SettingChange::Dks(binding) => require(peripheral.as_hall_effect_mut(), "hall_effect")?
            .set_dks_binding(binding.clone()),
        SettingChange::ClearDks { slot } => {
            require(peripheral.as_hall_effect_mut(), "hall_effect")?.clear_dks_binding(*slot)
        }
        SettingChange::Socd(pairs) => {
            require(peripheral.as_hall_effect_mut(), "hall_effect")?.set_socd_pairs(pairs)
        }
        SettingChange::RapidSwitch(pairs) => {
            require(peripheral.as_hall_effect_mut(), "hall_effect")?.set_rapid_switch_pairs(pairs)
        }
        SettingChange::ModTap(binding) => {
            require(peripheral.as_hall_effect_mut(), "hall_effect")?.set_mod_tap_binding(*binding)
        }
        SettingChange::ClearModTap { slot, key } => {
            require(peripheral.as_hall_effect_mut(), "hall_effect")?
                .clear_mod_tap_binding(*slot, *key)
        }
        SettingChange::ToggleKey(binding) => {
            require(peripheral.as_hall_effect_mut(), "hall_effect")?.set_toggle_binding(*binding)
        }
        SettingChange::ClearToggleKey { slot, key } => {
            require(peripheral.as_hall_effect_mut(), "hall_effect")?
                .clear_toggle_binding(*slot, *key)
        }
        SettingChange::KeyBinding { layer, key, code } => {
            require(peripheral.as_keymap_mut(), "keymap")?.set_key_binding(*layer, *key, *code)
        }
        SettingChange::ResetKeymap => require(peripheral.as_keymap_mut(), "keymap")?.reset_keymap(),
        SettingChange::Macros(slots) => {
            require(peripheral.as_macros_mut(), "macros")?.write_macros(slots)
        }
        SettingChange::KeyboardConfig(cfg) => {
            require(peripheral.as_keyboard_config_mut(), "keyboard_config")?
                .set_keyboard_config(cfg)
        }
        SettingChange::StartCalibration => {
            require(peripheral.as_hall_effect_mut(), "hall_effect")?.start_calibration()
        }
        SettingChange::FinishCalibration => {
            require(peripheral.as_hall_effect_mut(), "hall_effect")?.finish_calibration()
        }
        SettingChange::PollCalibrationProgress => {
            let _ = require(peripheral.as_hall_effect_mut(), "hall_effect")?
                .read_calibration_key_progress()?;
            Ok(())
        }
        SettingChange::Rgb {
            zone,
            effect,
            brightness,
        } => require(peripheral.as_rgb_mut(), "rgb")?.set_zone_effect(*zone, *effect, *brightness),
        SettingChange::Profile(slot) => {
            require(peripheral.as_profiles_mut(), "profiles")?.set_active_profile(*slot)
        }
    }
}

/// Lets a boxed enumerator transport satisfy the drivers' `T: HidTransport` bound.
struct BoxedTransport(Box<dyn HidTransport>);

impl HidTransport for BoxedTransport {
    fn descriptor(&self) -> &HidDeviceDescriptor {
        self.0.descriptor()
    }

    fn send_output_report(&mut self, report: &[u8]) -> TransportResult<usize> {
        self.0.send_output_report(report)
    }

    fn read_input_report(
        &mut self,
        buf: &mut [u8],
        timeout: std::time::Duration,
    ) -> TransportResult<usize> {
        self.0.read_input_report(buf, timeout)
    }

    fn drain_input_reports(&mut self) -> TransportResult<usize> {
        self.0.drain_input_reports()
    }

    fn send_feature_report(&mut self, report: &[u8]) -> TransportResult<()> {
        self.0.send_feature_report(report)
    }

    fn get_feature_report(&mut self, buf: &mut [u8]) -> TransportResult<usize> {
        self.0.get_feature_report(buf)
    }
}

fn build_registry() -> DeviceRegistry {
    let mut registry = DeviceRegistry::new();
    registry.register_driver(agnoperiph_driver_logitech::driver_descriptor());
    registry.register_driver(agnoperiph_driver_lamzu::driver_descriptor());
    registry.register_driver(agnoperiph_driver_atk::driver_descriptor());
    registry.register_driver(agnoperiph_driver_mchose::driver_descriptor());
    registry.register_driver(agnoperiph_driver_razer::driver_descriptor());
    registry.register_driver(agnoperiph_driver_pulsar::driver_descriptor());
    registry.register_driver(agnoperiph_driver_finalmouse::driver_descriptor());
    registry.register_driver(agnoperiph_driver_wlmouse::driver_descriptor());
    registry.register_driver(agnoperiph_driver_endgame_gear::driver_descriptor());
    registry.register_driver(agnoperiph_driver_wooting::driver_descriptor());
    registry.register_driver(agnoperiph_driver_via::driver_descriptor());
    registry.register_driver(agnoperiph_driver_pulsar::xs1::driver_descriptor());
    registry.register_driver(agnoperiph_driver_compx::driver_descriptor());
    registry.register_driver(agnoperiph_driver_xvi::driver_descriptor());
    registry.register_driver(agnoperiph_driver_asus::driver_descriptor());
    registry.register_driver(agnoperiph_driver_hyperx::driver_descriptor());
    registry.register_driver(agnoperiph_driver_vaxee::driver_descriptor());
    registry
}

fn open_driver(
    driver_id: &str,
    transport: Box<dyn HidTransport>,
    dry_run: bool,
    sink: Arc<dyn PacketSink>,
) -> CoreResult<Box<dyn Peripheral>> {
    let wrapped = BoxedTransport(transport);
    match driver_id {
        "logitech-hidpp" => Ok(Box::new(LogitechHidppDevice::open(
            wrapped,
            None,
            dry_run,
            Some(sink),
        )?)),
        "lamzu-atlantis" => Ok(Box::new(LamzuAtlantisDevice::open(
            wrapped,
            dry_run,
            Some(sink),
        )?)),
        "atk-rs7" => Ok(Box::new(AtkDevice::open(wrapped, dry_run, Some(sink))?)),
        "mchose-hid" => Ok(Box::new(MchoseDevice::open(wrapped, dry_run, Some(sink))?)),
        "razer-hid" => Ok(Box::new(RazerDevice::open(wrapped, dry_run, Some(sink))?)),
        "pulsar-hid" => Ok(Box::new(PulsarDevice::open(wrapped, dry_run, Some(sink))?)),
        "finalmouse-hid" => Ok(Box::new(FinalmouseDevice::open(
            wrapped,
            dry_run,
            Some(sink),
        )?)),
        "wlmouse-hid" => Ok(Box::new(WLmouseDevice::open(wrapped, dry_run, Some(sink))?)),
        "endgame-gear-hid" => Ok(Box::new(EndgameGearDevice::open(
            wrapped,
            dry_run,
            Some(sink),
        )?)),
        "wooting-he" => Ok(Box::new(WootingDevice::open(wrapped, dry_run, Some(sink))?)),
        "qmk-via" => Ok(Box::new(ViaKeyboardDevice::open(
            wrapped,
            dry_run,
            Some(sink),
        )?)),
        agnoperiph_driver_asus::DRIVER_ID => {
            Ok(Box::new(AsusDevice::open(wrapped, dry_run, Some(sink))?))
        }
        agnoperiph_driver_compx::DRIVER_ID => {
            Ok(Box::new(CompxDevice::open(wrapped, dry_run, Some(sink))?))
        }
        agnoperiph_driver_hyperx::DRIVER_ID => {
            Ok(Box::new(HyperxDevice::open(wrapped, dry_run, Some(sink))?))
        }
        agnoperiph_driver_vaxee::DRIVER_ID => {
            Ok(Box::new(VaxeeDevice::open(wrapped, dry_run, Some(sink))?))
        }
        agnoperiph_driver_xvi::DRIVER_ID => {
            Ok(Box::new(XviDevice::open(wrapped, dry_run, Some(sink))?))
        }
        agnoperiph_driver_pulsar::xs1::DRIVER_ID => Ok(Box::new(PulsarXs1Device::open(
            wrapped,
            dry_run,
            Some(sink),
        )?)),
        other => Err(CoreError::DeviceNotFound(format!(
            "no driver registered as '{other}'"
        ))),
    }
}

struct LiveDevice {
    /// Active HID handle, or `None` after a transient disconnect while awaiting auto-reopen.
    peripheral: Option<Box<dyn Peripheral>>,
    snapshot: DeviceSnapshot,
    sink: Arc<DeviceSink>,
}

type SharedDevice = Arc<Mutex<LiveDevice>>;

struct LiveState {
    dry_run: bool,
    devices: BTreeMap<DeviceId, SharedDevice>,
    /// Which device each interface path opened as, so a reconnect leaves the others alone.
    owners: BTreeMap<String, DeviceId>,
    /// Supported interface paths attached at the last refresh.
    attached: BTreeSet<String>,
    /// Native HID notification counter from the last check that agreed with `attached`.
    hid_revision: Option<(u64, Instant)>,
    /// Counts the refreshes that replaced [`Self::attached`].
    scans: u64,
    unavailable: Vec<Unopened>,
}

/// A matched interface that failed to open, kept so it can be retried on its own.
struct Unopened {
    descriptor: HidDeviceDescriptor,
    driver_id: String,
    listing: UnavailableDevice,
}

/// Real Windows HID backend driving every registered peripheral driver through `hidapi`.
///
/// Starts in dry-run mode. Because each driver fixes dry-run at `open()`, changing the
/// mode waits for all device work and closes every handle, so a write can never reach a
/// handle opened in the other mode.
///
/// # Lock order
///
/// Locks are taken in this order only, and never two device locks at once:
///
/// 1. `bus`: shared by work on one device, exclusive while
///    [`identify`](PeripheralService::identify) or a dry-run change replaces the handles.
///    The full reads that follow ([`load_device`](PeripheralService::load_device)) are
///    ordinary work on one device, so they run in parallel and a newer refresh waits for them.
/// 2. One device's own lock, held for as long as that device is being talked to.
/// 3. `state`: the device map. Only held to look up or replace entries, never during HID
///    I/O, enumeration or a sleep.
///
/// `last_paths`, the packet log and the enumerator's own lock are leaves: nothing else is
/// locked while one of them is held.
pub struct LiveHidService {
    enumerator: Arc<dyn HidEnumerator>,
    interface_revision: fn() -> Option<u64>,
    bus: RwLock<()>,
    state: Mutex<LiveState>,
    /// The wait between reconnect attempts; tests replace it.
    backoff: Box<dyn Fn(Duration) + Send + Sync>,
    sink: Arc<SequencedSink>,
    timing: TimingLog,
    registry: DeviceRegistry,
    /// The interface path each device last opened on, tried first when it reconnects.
    last_paths: Mutex<BTreeMap<DeviceId, String>>,
}

impl fmt::Debug for LiveHidService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = lock(&self.state);
        f.debug_struct("LiveHidService")
            .field("dry_run", &state.dry_run)
            .field("devices", &state.devices.len())
            .finish_non_exhaustive()
    }
}

impl Default for LiveHidService {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveHidService {
    pub fn new() -> Self {
        Self::new_with_dry_run(true)
    }

    /// Creates a [`LiveHidService`] starting in the requested dry-run mode.
    pub fn new_with_dry_run(dry_run: bool) -> Self {
        let mut service =
            Self::with_enumerator_and_mode(Arc::new(HidapiEnumerator::new()), dry_run);
        service.interface_revision = agnoperiph_winsys::hid_changes::revision;
        service
    }

    /// Creates a [`LiveHidService`] backed by a custom [`HidEnumerator`] (used by real-driver
    /// integration tests with scripted `MockHidTransport` replies).
    pub fn with_enumerator(enumerator: Arc<dyn HidEnumerator>) -> Self {
        Self::with_enumerator_and_mode(enumerator, true)
    }

    fn with_enumerator_and_mode(enumerator: Arc<dyn HidEnumerator>, dry_run: bool) -> Self {
        Self {
            enumerator,
            interface_revision: || None,
            bus: RwLock::new(()),
            state: Mutex::new(LiveState {
                dry_run,
                devices: BTreeMap::new(),
                owners: BTreeMap::new(),
                attached: BTreeSet::new(),
                hid_revision: None,
                scans: 0,
                unavailable: Vec::new(),
            }),
            backoff: Box::new(std::thread::sleep),
            sink: Arc::new(SequencedSink::new()),
            timing: TimingLog::default(),
            registry: build_registry(),
            last_paths: Mutex::default(),
        }
    }

    /// Records the duration and round trips of device operations in `log`.
    pub fn with_timing_log(mut self, log: TimingLog) -> Self {
        self.timing = log;
        self
    }

    /// Times an operation that already holds its locks. `frames` must count only its own
    /// traffic, and `queued` is when it began waiting for those locks.
    fn timed<'a>(
        &self,
        op: &'static str,
        frames: &'a FrameCounts,
        queued: Instant,
        dry_run: bool,
    ) -> Span<'a> {
        let waited = queued.elapsed();
        let mut span = self.timing.span(op).with_frames(frames);
        span.field("wait_ms", &Millis(waited));
        span.field("dry_run", &dry_run);
        span
    }

    /// Held while working on one device; see the lock order on [`LiveHidService`].
    fn share_bus(&self) -> RwLockReadGuard<'_, ()> {
        self.bus.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for all device work to finish and holds new work back.
    fn claim_bus(&self) -> RwLockWriteGuard<'_, ()> {
        self.bus.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// The device's handle and the dry-run mode it was opened in. Call with the bus held.
    fn lookup(&self, device: &DeviceId) -> CoreResult<(SharedDevice, bool)> {
        let state = lock(&self.state);
        let slot = state
            .devices
            .get(device)
            .ok_or_else(|| CoreError::DeviceNotFound(device.to_string()))?;
        Ok((Arc::clone(slot), state.dry_run))
    }

    /// Immediately enumerates and opens a fresh driver handle for `device_id` without sleeping,
    /// trying the path it last opened on before any other. Interfaces of other devices are
    /// not opened, as they may be in use.
    fn open_matching_peripheral(
        &self,
        current: &LiveDevice,
        dry_run: bool,
    ) -> Option<Box<dyn Peripheral>> {
        let info = &current.snapshot.info;
        let device_id = &info.id;
        let sink: Arc<dyn PacketSink> = current.sink.clone();
        let Ok(mut descriptors) = self.enumerator.enumerate() else {
            return None;
        };
        {
            let state = lock(&self.state);
            descriptors.retain(|d| {
                (d.vid, d.pid) == (info.vid, info.pid)
                    && state
                        .owners
                        .get(&d.path)
                        .is_none_or(|owner| owner == device_id)
            });
        }
        let last_path = lock(&self.last_paths).get(device_id).cloned();
        descriptors.sort_by_key(|d| Some(d.path.as_str()) != last_path.as_deref());
        for descriptor in &descriptors {
            let Some(matched) = self
                .registry
                .match_interface(&descriptor.to_match_descriptor())
            else {
                continue;
            };
            let Ok(transport) = self.enumerator.open_path(descriptor) else {
                continue;
            };
            let Ok(peripheral) = open_driver(&matched.driver_id, transport, dry_run, sink.clone())
            else {
                continue;
            };
            if peripheral.info().id == *device_id {
                lock(&self.state)
                    .owners
                    .insert(descriptor.path.clone(), device_id.clone());
                lock(&self.last_paths).insert(device_id.clone(), descriptor.path.clone());
                return Some(peripheral);
            }
        }
        None
    }

    /// Re-enumerates and reopens `current` after a brief USB reset (such as changing
    /// polling rate on an ATK RS7 keyboard) or a stale/suspended HID handle. Retries with
    /// short backoff so the OS HID interface has time to come back online.
    fn reopen_device(
        &self,
        current: &LiveDevice,
        dry_run: bool,
        wait_for_usb_reset: bool,
    ) -> Option<LiveDevice> {
        let delays: &[u64] = if wait_for_usb_reset {
            &[350, 450, 550, 650, 750, 850]
        } else {
            &[0, 150, 350, 600]
        };
        let sink = Arc::clone(&current.sink);
        let mut span = self.timing.span("reopen_device").with_frames(&sink.frames);
        span.field("usb_reset", &wait_for_usb_reset);
        for (attempt, &delay_ms) in delays.iter().enumerate() {
            if delay_ms > 0 {
                (self.backoff)(Duration::from_millis(delay_ms));
            }
            let Some(mut peripheral) = self.open_matching_peripheral(current, dry_run) else {
                continue;
            };
            let snapshot = collect_snapshot(peripheral.as_mut());
            if !has_disconnect_warning(&snapshot) {
                span.text("device", &snapshot.info.model_name);
                span.field("attempts", &(attempt + 1));
                span.field("ok", &true);
                return Some(LiveDevice {
                    peripheral: Some(peripheral),
                    snapshot,
                    sink: Arc::clone(&sink),
                });
            }
        }
        span.field("attempts", &delays.len());
        span.field("ok", &false);
        None
    }

    fn read_live_key_travel_inner(
        &self,
        device: &DeviceId,
        focus_keys: Option<&[KeyIndex]>,
    ) -> CoreResult<Vec<KeyTravelSample>> {
        let _bus = self.share_bus();
        let (slot, dry_run) = self.lookup(device)?;
        let mut guard = lock(&slot);
        let target = &mut *guard;

        if target.peripheral.is_none() {
            let Some(fresh) = self.open_matching_peripheral(target, dry_run) else {
                return Err(CoreError::NotConnected(device.to_string()));
            };
            target.peripheral = Some(fresh);
        }

        let read_once = |peripheral: &mut dyn Peripheral| -> CoreResult<Vec<KeyTravelSample>> {
            let he = require(peripheral.as_hall_effect_mut(), "hall_effect")?;
            match focus_keys {
                Some(keys) => he.read_live_key_travel_focused(keys),
                None => he.read_live_key_travel(),
            }
        };

        let attempt = read_once(
            target
                .peripheral
                .as_deref_mut()
                .expect("checked Some above"),
        );
        match attempt {
            Ok(samples) => Ok(samples),
            Err(err) if is_recoverable_live_error(&err) => {
                // Close the stale/suspended Windows HID handle before reopening so the OS
                // releases it cleanly, keeping the device entry intact for automatic retries.
                target.peripheral = None;
                if let Some(mut fresh) = self.open_matching_peripheral(target, dry_run) {
                    let retry = read_once(fresh.as_mut());
                    if let Err(ref retry_err) = retry
                        && is_recoverable_live_error(retry_err)
                    {
                        return retry;
                    }
                    target.peripheral = Some(fresh);
                    return retry;
                }
                Err(err)
            }
            Err(err) => Err(err),
        }
    }

    /// Syncs the cached snapshot with the device's onboard settings and returns it with
    /// whether it changed. `None` when there is nothing to read from. `for_switch`
    /// reads all that a preset holds, and records the read in the timing log.
    fn sync_onboard_state(
        &self,
        device: &DeviceId,
        for_switch: bool,
    ) -> CoreResult<Option<(DeviceSnapshot, bool)>> {
        let queued = Instant::now();
        let _bus = self.share_bus();
        let (slot, dry_run) = self.lookup(device)?;
        let mut guard = lock(&slot);
        let target = &mut *guard;
        // A device that was never read has nothing to compare against until a refresh.
        if target.snapshot.is_preview
            || target.snapshot.is_loading
            || target.snapshot.failed_read().is_some()
        {
            return Ok(None);
        }
        if target.peripheral.is_none() {
            let Some(fresh) = self.open_matching_peripheral(target, dry_run) else {
                return Ok(None);
            };
            target.peripheral = Some(fresh);
        }

        let sink = Arc::clone(&target.sink);
        let mut span = for_switch.then(|| self.timed("switch_read", &sink.frames, queued, dry_run));
        if let Some(span) = span.as_mut() {
            span.text("device", &target.snapshot.info.model_name);
        }
        let peripheral = target
            .peripheral
            .as_deref_mut()
            .expect("checked Some above");
        // Committed only as a whole, so a change read before a failure is reported again.
        let mut next = target.snapshot.clone();
        if let Err(err) = read_onboard_state(peripheral, &mut next, for_switch) {
            // Drop the stale handle so the next check reopens it.
            target.peripheral = None;
            return Err(err);
        }
        let has_changed = next != target.snapshot;
        target.snapshot.clone_from(&next);
        Ok(Some((next, has_changed)))
    }
}

/// Returns `true` when an error message indicates the USB HID handle disconnected
/// (for example Windows `ERROR_DEVICE_NOT_CONNECTED` `0x0000048F` during a polling-rate reset
/// or after USB selective suspend).
pub fn is_disconnect_message(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("0x0000048f")
        || lower.contains("0x0000001f")
        || lower.contains("not connected")
        || lower.contains("disconnected")
        || lower.contains("not functioning")
        || lower.contains("writefile")
        || lower.contains("readfile")
        || lower.contains("getoverlappedresult")
}

/// Whether a driver that failed to open may succeed later. A rejection means the interface
/// was never a supported device, and a match without a product or usage ID is too broad to
/// say it is one (any Logitech vendor collection, for example).
fn is_temporary_open_failure(err: &CoreError, specificity: u8) -> bool {
    specificity >= 4
        && !matches!(
            err,
            CoreError::Validation(_) | CoreError::UnsupportedCapability(_)
        )
}

fn is_recoverable_live_error(err: &CoreError) -> bool {
    matches!(err, CoreError::NotConnected(_)) || is_disconnect_message(&err.to_string())
}

/// Keeps a successful read and skips a failed feature, but passes on the error of a stale
/// handle.
fn unless_stale<T>(read: CoreResult<T>) -> CoreResult<Option<T>> {
    match read {
        Err(err) if is_recoverable_live_error(&err) => Err(err),
        read => Ok(read.ok()),
    }
}

/// Reads into `next` the settings users can change on the device itself.
///
/// `for_switch` also reads the sensor of a mouse whose presets AgnoPeriph keeps, because its
/// own buttons change the DPI stage. The regular check leaves that out to let the mouse sleep.
fn read_onboard_state(
    peripheral: &mut dyn Peripheral,
    next: &mut DeviceSnapshot,
    for_switch: bool,
) -> CoreResult<()> {
    if let Some(rgb) = peripheral.as_rgb_mut() {
        let capabilities = rgb.rgb_capabilities();
        if let Some(snapshot) = unless_stale(rgb.read_rgb_state())? {
            next.rgb = Some(RgbState {
                capabilities,
                snapshot,
            });
        }
    }

    if let Some(kc) = peripheral.as_keyboard_config_mut() {
        let capabilities = kc.keyboard_config_capabilities();
        if let Some(snapshot) = unless_stale(kc.read_keyboard_config())? {
            next.keyboard_config = Some(KeyboardConfigState {
                capabilities,
                snapshot,
            });
        }
    }

    let previous_profiles = next.profiles.clone();
    if let Some(pr) = peripheral.as_profiles_mut() {
        let capabilities = pr.profile_capabilities();
        if let Some(snapshot) = unless_stale(pr.read_profile_state())? {
            next.profiles = Some(ProfileState {
                capabilities,
                snapshot,
            });
        }
    }
    let has_switched = next.profiles != previous_profiles;
    if !(has_switched || for_switch && next.has_software_presets()) {
        return Ok(());
    }

    if let Some(pointer) = peripheral.as_pointer_mut() {
        let capabilities = pointer.pointer_capabilities();
        if let Some(snapshot) = unless_stale(pointer.read_pointer_state())? {
            next.pointer = Some(PointerState {
                capabilities,
                snapshot,
            });
        }
    }

    if !has_switched {
        return Ok(());
    }

    if let Some(buttons) = peripheral.as_buttons_mut() {
        let capabilities = buttons.button_capabilities();
        if let Some(snapshot) = unless_stale(buttons.read_buttons())? {
            next.buttons = Some(ButtonState {
                capabilities,
                snapshot,
            });
        }
    }

    // Macros may be stored per profile, and a pointer write no longer reads them back.
    if let Some(macros) = peripheral.as_macros_mut()
        && let Some(slots) = unless_stale(macros.read_macros())?
    {
        next.macros = Some(MacroState {
            capabilities: macros.macro_capabilities(),
            slots,
        });
    }
    Ok(())
}

fn has_disconnect_warning(snapshot: &DeviceSnapshot) -> bool {
    snapshot
        .warnings
        .iter()
        .any(|w| is_disconnect_message(&w.message))
}

impl PeripheralService for LiveHidService {
    fn is_dry_run(&self) -> bool {
        lock(&self.state).dry_run
    }

    fn set_dry_run(&self, dry_run: bool) {
        let _bus = self.claim_bus();
        let closed = {
            let mut state = lock(&self.state);
            state.dry_run = dry_run;
            state.owners.clear();
            state.unavailable.clear();
            std::mem::take(&mut state.devices)
        };
        drop(closed);
    }

    fn refresh(&self) -> CoreResult<Vec<DeviceSnapshot>> {
        Ok(self
            .identify(&mut |_| {})?
            .into_iter()
            .map(|found| self.load_device(found.id()).ok().flatten().unwrap_or(found))
            .collect())
    }

    fn identify(&self, found: &mut dyn FnMut(&DeviceSnapshot)) -> CoreResult<Vec<DeviceSnapshot>> {
        let queued = Instant::now();
        let _bus = self.claim_bus();
        let (closed, dry_run) = {
            let mut state = lock(&self.state);
            state.owners.clear();
            state.unavailable.clear();
            (std::mem::take(&mut state.devices), state.dry_run)
        };
        // The old handles close before the new ones open.
        drop(closed);
        // Nothing else talks to a device while the bus is claimed, so the shared counts are
        // this refresh's own.
        let mut span = self.timed("refresh", &self.sink.frames, queued, dry_run);

        let hid_revision = (self.interface_revision)();
        let descriptors = match self.enumerator.enumerate() {
            Ok(descriptors) => descriptors,
            Err(err) => {
                let mut state = lock(&self.state);
                state.attached.clear();
                state.hid_revision = None;
                state.scans += 1;
                return Err(err.into());
            }
        };
        let matched: Vec<_> = descriptors
            .iter()
            .filter_map(|descriptor| {
                let matched = self
                    .registry
                    .match_interface(&descriptor.to_match_descriptor())?;
                Some((descriptor, matched))
            })
            .collect();
        {
            let mut state = lock(&self.state);
            state.attached = matched.iter().map(|(d, _)| d.path.clone()).collect();
            state.hid_revision = hid_revision.map(|revision| (revision, Instant::now()));
            state.scans += 1;
        }

        let mut devices: Vec<LiveDevice> = Vec::new();
        let mut owners = BTreeMap::new();
        let mut unopened = Vec::new();
        for (descriptor, matched) in matched {
            let sink = DeviceSink::new(Arc::clone(&self.sink));
            // A device that fails to open (busy, asleep, vendor app holding it) is listed
            // as unavailable so one unresponsive interface does not hide every other device.
            let opened = match self.enumerator.open_path(descriptor) {
                Ok(transport) => open_driver(&matched.driver_id, transport, dry_run, sink.clone())
                    .map_err(|err| is_temporary_open_failure(&err, matched.specificity)),
                Err(_) => Err(true),
            };
            let peripheral = match opened {
                Ok(peripheral) => peripheral,
                Err(false) => continue,
                Err(true) => {
                    let name = descriptor
                        .product
                        .clone()
                        .filter(|product| !product.trim().is_empty())
                        .unwrap_or_else(|| matched.model_hint.clone());
                    let key = format!("{:04x}-{:04x}", descriptor.vid, descriptor.pid);
                    unopened.push(Unopened {
                        descriptor: descriptor.clone(),
                        driver_id: matched.driver_id.clone(),
                        listing: UnavailableDevice::new(key, name, matched.connection),
                    });
                    continue;
                }
            };
            let id = peripheral.info().id.clone();
            owners.insert(descriptor.path.clone(), id.clone());
            if devices.iter().any(|device| device.snapshot.info.id == id) {
                continue;
            }
            lock(&self.last_paths).insert(id, descriptor.path.clone());
            let snapshot =
                DeviceSnapshot::identified(peripheral.info().clone(), peripheral.capabilities());
            found(&snapshot);
            devices.push(LiveDevice {
                peripheral: Some(peripheral),
                snapshot,
                sink,
            });
        }

        // One device exposes several interfaces: a failed sibling of a working device is
        // not a missing device.
        unopened.retain(|failed| {
            !devices.iter().any(|device| {
                device.snapshot.info.vid == failed.descriptor.vid
                    && device.snapshot.info.pid == failed.descriptor.pid
            })
        });
        span.field("devices", &devices.len());
        span.field("unavailable", &unopened.len());

        let snapshots = devices.iter().map(|d| d.snapshot.clone()).collect();
        let mut state = lock(&self.state);
        state.owners = owners;
        state.unavailable = unopened;
        state.devices = devices
            .into_iter()
            .map(|d| (d.snapshot.info.id.clone(), Arc::new(Mutex::new(d))))
            .collect();
        Ok(snapshots)
    }

    fn load_device(&self, device: &DeviceId) -> CoreResult<Option<DeviceSnapshot>> {
        let queued = Instant::now();
        let _bus = self.share_bus();
        let (slot, dry_run) = self.lookup(device)?;
        let mut guard = lock(&slot);
        let target = &mut *guard;
        // Already read: reading again would replace a dry-run preview.
        if !target.snapshot.is_loading {
            return Ok(Some(target.snapshot.clone()));
        }
        let sink = Arc::clone(&target.sink);
        let mut span = self.timed("load_device", &sink.frames, queued, dry_run);
        span.text("device", &target.snapshot.info.model_name);

        if target.peripheral.is_none() {
            target.peripheral = self.open_matching_peripheral(target, dry_run);
        }
        let snapshot = match target.peripheral.as_deref_mut() {
            Some(peripheral) => collect_snapshot(peripheral),
            None => target
                .snapshot
                .failed_to_load(CoreError::NotConnected(device.to_string()).to_string()),
        };
        // A handle lost mid-read is kept: the next operation sees its error and reopens it.
        span.field("warnings", &snapshot.warnings.len());
        target.snapshot = snapshot.clone();
        Ok(Some(snapshot))
    }

    fn unavailable_devices(&self) -> Vec<UnavailableDevice> {
        let state = lock(&self.state);
        let mut listed: Vec<UnavailableDevice> = Vec::new();
        for failed in &state.unavailable {
            if !listed.iter().any(|d| d.key == failed.listing.key) {
                listed.push(failed.listing.clone());
            }
        }
        listed
    }

    fn changed_interfaces(&self) -> CoreResult<Option<BTreeSet<String>>> {
        let revision = (self.interface_revision)();
        let scans = {
            let state = lock(&self.state);
            if let (Some(current), Some((seen, checked))) = (revision, state.hid_revision)
                && seen == current
                && checked.elapsed() < HID_RECHECK_INTERVAL
            {
                return Ok(None);
            }
            state.scans
        };
        let attached: BTreeSet<String> = self
            .enumerator
            .enumerate()?
            .into_iter()
            .filter(|d| {
                self.registry
                    .match_interface(&d.to_match_descriptor())
                    .is_some()
            })
            .map(|d| d.path)
            .collect();
        let mut state = lock(&self.state);
        // A refresh that landed meanwhile has seen newer interfaces than this scan.
        if state.scans == scans {
            if attached != state.attached {
                // Keep scanning until the UI confirms the change on its next tick.
                return Ok(Some(attached));
            }
            state.hid_revision = revision.map(|seen| (seen, Instant::now()));
        }
        Ok(None)
    }

    fn can_open_unavailable(&self) -> bool {
        let _bus = self.share_bus();
        let (candidates, dry_run): (Vec<_>, bool) = {
            let state = lock(&self.state);
            let candidates = state
                .unavailable
                .iter()
                .map(|failed| (failed.descriptor.clone(), failed.driver_id.clone()))
                .collect();
            (candidates, state.dry_run)
        };
        let sink: Arc<dyn PacketSink> = DeviceSink::new(Arc::clone(&self.sink));
        candidates.iter().any(|(descriptor, driver_id)| {
            self.enumerator
                .open_path(descriptor)
                .ok()
                .and_then(|transport| open_driver(driver_id, transport, dry_run, sink.clone()).ok())
                .is_some()
        })
    }

    fn read_battery(&self, device: &DeviceId) -> CoreResult<BatteryStatus> {
        let _bus = self.share_bus();
        let (slot, dry_run) = self.lookup(device)?;
        let mut guard = lock(&slot);
        let target = &mut *guard;
        if target.peripheral.is_none() {
            target.peripheral = self.open_matching_peripheral(target, dry_run);
        }
        let Some(peripheral) = target.peripheral.as_deref_mut() else {
            return Err(CoreError::NotConnected(device.to_string()));
        };
        let reading = require(peripheral.as_battery_mut(), "battery")?.read_battery();
        match &reading {
            Ok(battery) => target.snapshot.battery = Some(*battery),
            // Drop a stale handle so the next check reopens it.
            Err(err) if is_recoverable_live_error(err) => target.peripheral = None,
            Err(_) => {}
        }
        reading
    }

    fn apply(
        &self,
        device: &DeviceId,
        change: SettingChange,
    ) -> Result<DeviceSnapshot, ApplyError> {
        self.apply_one(device, &change, false)
    }

    fn apply_batch(
        &self,
        device: &DeviceId,
        changes: Vec<SettingChange>,
    ) -> (Option<DeviceSnapshot>, Option<(usize, usize, ApplyError)>) {
        self.run_batch(device, changes, false)
    }

    fn apply_switch(
        &self,
        device: &DeviceId,
        changes: Vec<SettingChange>,
    ) -> (Option<DeviceSnapshot>, Option<(usize, usize, ApplyError)>) {
        self.run_batch(device, changes, true)
    }

    fn read_back(&self, device: &DeviceId) -> CoreResult<DeviceSnapshot> {
        let queued = Instant::now();
        let _bus = self.share_bus();
        let (slot, dry_run) = self.lookup(device)?;
        let mut guard = lock(&slot);
        let target = &mut *guard;
        // A failed switch or a reopen has read the device since.
        if !target.snapshot.is_unconfirmed {
            return Ok(target.snapshot.clone());
        }
        let sink = Arc::clone(&target.sink);
        let mut span = self.timed("read_back", &sink.frames, queued, dry_run);
        span.text("device", &target.snapshot.info.model_name);

        if target.peripheral.is_none() {
            target.peripheral = self.open_matching_peripheral(target, dry_run);
        }
        let Some(peripheral) = target.peripheral.as_deref_mut() else {
            let message = CoreError::NotConnected(device.to_string()).to_string();
            target.snapshot = target.snapshot.failed_to_load(message);
            return Ok(target.snapshot.clone());
        };
        let snapshot = collect_snapshot(peripheral);
        if has_disconnect_warning(&snapshot) {
            target.peripheral = None;
            if let Some(reopened) = self.reopen_device(target, dry_run, false) {
                *target = reopened;
                return Ok(target.snapshot.clone());
            }
        }
        target.snapshot = snapshot.clone();
        Ok(snapshot)
    }

    fn packet_log(&self) -> Vec<PacketTraceEntry> {
        self.sink.log.snapshot()
    }

    fn clear_packet_log(&self) {
        self.sink.log.clear();
    }

    fn read_live_key_travel(&self, device: &DeviceId) -> CoreResult<Vec<KeyTravelSample>> {
        self.read_live_key_travel_inner(device, None)
    }

    fn read_live_key_travel_focused(
        &self,
        device: &DeviceId,
        focus_keys: &[KeyIndex],
    ) -> CoreResult<Vec<KeyTravelSample>> {
        self.read_live_key_travel_inner(device, Some(focus_keys))
    }

    fn sync_hardware_state(&self, device: &DeviceId) -> CoreResult<Option<DeviceSnapshot>> {
        Ok(self
            .sync_onboard_state(device, false)?
            .and_then(|(snapshot, has_changed)| has_changed.then_some(snapshot)))
    }

    fn read_hardware_state(&self, device: &DeviceId) -> CoreResult<Option<DeviceSnapshot>> {
        // Only a software profile switch asks for this, right before its writes.
        Ok(self
            .sync_onboard_state(device, true)?
            .map(|(snapshot, _)| snapshot))
    }
}

/// The write paths behind [`PeripheralService`].
impl LiveHidService {
    fn apply_one(
        &self,
        device: &DeviceId,
        change: &SettingChange,
        defer_read_back: bool,
    ) -> Result<DeviceSnapshot, ApplyError> {
        let queued = Instant::now();
        let _bus = self.share_bus();
        let (slot, dry_run) = self.lookup(device).map_err(ApplyError::rejected)?;
        let mut guard = lock(&slot);
        let target = &mut *guard;
        let sink = Arc::clone(&target.sink);
        let mut span = self.timed("apply", &sink.frames, queued, dry_run);
        span.field("change", &ChangeKind(change));
        span.text("device", &target.snapshot.info.model_name);

        if let Err(err) = validate_change(&target.snapshot, change) {
            return Err(ApplyError::rejected(err));
        }

        let is_polling_rate_change = matches!(
            (change, &target.snapshot.keyboard_config),
            (SettingChange::KeyboardConfig(next), Some(current))
                if next.polling_rate != current.snapshot.polling_rate
        );
        let defer_read_back = defer_read_back
            && !must_read_back_now(&target.snapshot, change)
            && !has_disconnect_warning(&target.snapshot);

        if target.peripheral.is_none() {
            if let Some(fresh) = self.open_matching_peripheral(target, dry_run) {
                target.peripheral = Some(fresh);
            } else {
                return Err(ApplyError::failed_after_send(
                    CoreError::NotConnected(device.to_string()),
                    None,
                ));
            }
        }

        if matches!(change, SettingChange::PollCalibrationProgress) {
            let peripheral = target
                .peripheral
                .as_deref_mut()
                .expect("checked Some above");
            let flags = require(peripheral.as_hall_effect_mut(), "hall_effect")
                .map_err(ApplyError::rejected)?
                .read_calibration_key_progress()
                .map_err(|err| ApplyError::failed_after_send(err, None))?;
            if let Some(he) = target.snapshot.hall_effect.as_mut() {
                he.snapshot.calibrated_keys = flags;
            }
            return Ok(target.snapshot.clone());
        }

        let sequence_before = target.sink.recorded();
        if let Err(err) = apply_to_peripheral(
            target
                .peripheral
                .as_deref_mut()
                .expect("checked Some above"),
            change,
        ) {
            // A driver that refuses a write it cannot express (e.g. Wooting's readonly actuation
            // table) fails before tracing any frame; only then is it safe to skip the re-read.
            let nothing_sent = target.sink.recorded() == sequence_before;
            if dry_run || nothing_sent {
                return Err(ApplyError::rejected(err));
            }
            // Changing USB polling rate resets the keyboard's USB interface immediately; drop the
            // stale handle and reopen it automatically once Windows re-enumerates the device.
            if is_polling_rate_change && is_disconnect_message(&err.to_string()) {
                target.peripheral = None;
                if let Some(reopened) = self.reopen_device(target, dry_run, true) {
                    let snap = reopened.snapshot.clone();
                    *target = reopened;
                    return Ok(snap);
                }
                return Err(ApplyError::failed_after_send(err, None));
            }
            // A stale/suspended HID handle (e.g. after hours idle in a game) can fail with a
            // disconnect error; reopen cleanly and retry this write once on the fresh handle.
            if is_disconnect_message(&err.to_string()) {
                target.peripheral = None;
                if let Some(mut reopened) = self.reopen_device(target, dry_run, false) {
                    let peripheral = reopened
                        .peripheral
                        .as_deref_mut()
                        .expect("reopened device always has a live peripheral");
                    if apply_to_peripheral(peripheral, change).is_ok() {
                        let snapshot = collect_snapshot(peripheral);
                        reopened.snapshot = snapshot.clone();
                        *target = reopened;
                        return Ok(snapshot);
                    }
                    let refreshed = collect_snapshot(peripheral);
                    reopened.snapshot = refreshed.clone();
                    *target = reopened;
                    return Err(ApplyError::failed_after_send(err, Some(refreshed)));
                }
                return Err(ApplyError::failed_after_send(err, None));
            }
            // Frames may have already reached hardware before the failure (e.g. a timeout
            // mid-chunk during a global actuation write); re-read best-effort live state.
            let refreshed = collect_snapshot(
                target
                    .peripheral
                    .as_deref_mut()
                    .expect("checked Some above"),
            );
            target.snapshot = refreshed.clone();
            return Err(ApplyError::failed_after_send(err, Some(refreshed)));
        }

        if dry_run {
            apply_change_to_snapshot(&mut target.snapshot, change);
            target.snapshot.is_preview = true;
            return Ok(target.snapshot.clone());
        }

        if defer_read_back {
            apply_change_to_snapshot(&mut target.snapshot, change);
            target.snapshot.is_unconfirmed = true;
            return Ok(target.snapshot.clone());
        }

        let snapshot = read_back(
            target
                .peripheral
                .as_deref_mut()
                .expect("checked Some above"),
            &target.snapshot,
            ReadBackScope::of(std::slice::from_ref(change)),
        );
        if is_polling_rate_change || has_disconnect_warning(&snapshot) {
            // Device briefly disconnected / re-enumerated (e.g. polling rate change): close the
            // stale HID handle and reopen cleanly so the UI never shows disconnect errors.
            target.peripheral = None;
            if let Some(reopened) = self.reopen_device(target, dry_run, is_polling_rate_change) {
                let snap = reopened.snapshot.clone();
                *target = reopened;
                return Ok(snap);
            }
            return Err(ApplyError::failed_after_send(
                CoreError::NotConnected(device.to_string()),
                Some(snapshot),
            ));
        }

        target.snapshot = snapshot.clone();
        Ok(snapshot)
    }

    #[allow(clippy::type_complexity)]
    fn run_batch(
        &self,
        device: &DeviceId,
        changes: Vec<SettingChange>,
        mut defer_read_back: bool,
    ) -> (Option<DeviceSnapshot>, Option<(usize, usize, ApplyError)>) {
        if changes.is_empty() {
            return (None, None);
        }
        if changes.len() == 1 {
            let change = changes.into_iter().next().expect("checked non-empty");
            return match self.apply_one(device, &change, defer_read_back) {
                Ok(snapshot) => (Some(snapshot), None),
                Err(err) => (None, Some((0, 1, err))),
            };
        }

        let total = changes.len();
        let read_back_scope = ReadBackScope::of(&changes);
        let queued = Instant::now();
        let _bus = self.share_bus();
        let (slot, dry_run) = match self.lookup(device) {
            Ok(found) => found,
            Err(err) => return (None, Some((0, total, ApplyError::rejected(err)))),
        };
        let mut guard = lock(&slot);
        let target = &mut *guard;
        let sink = Arc::clone(&target.sink);
        let mut span = self.timed("apply_batch", &sink.frames, queued, dry_run);
        span.field("changes", &total);
        span.text("device", &target.snapshot.info.model_name);

        let mut applied_any = false;
        let mut polling_rate_changed = false;

        if target.peripheral.is_none() {
            if let Some(fresh) = self.open_matching_peripheral(target, dry_run) {
                target.peripheral = Some(fresh);
            } else {
                return (
                    None,
                    Some((
                        0,
                        total,
                        ApplyError::failed_after_send(
                            CoreError::NotConnected(device.to_string()),
                            None,
                        ),
                    )),
                );
            }
        }

        defer_read_back &= !has_disconnect_warning(&target.snapshot);

        for (ix, change) in changes.into_iter().enumerate() {
            if let Err(err) = validate_change(&target.snapshot, &change) {
                let last = if applied_any {
                    if dry_run {
                        Some(target.snapshot.clone())
                    } else if let Some(peripheral) = target.peripheral.as_deref_mut() {
                        let refreshed = collect_snapshot(peripheral);
                        target.snapshot = refreshed.clone();
                        Some(refreshed)
                    } else {
                        None
                    }
                } else {
                    None
                };
                return (last, Some((ix, total, ApplyError::rejected(err))));
            }

            let is_polling_rate_change = matches!(
                (&change, &target.snapshot.keyboard_config),
                (SettingChange::KeyboardConfig(next), Some(current))
                    if next.polling_rate != current.snapshot.polling_rate
            );
            defer_read_back &= !must_read_back_now(&target.snapshot, &change);

            if matches!(change, SettingChange::PollCalibrationProgress) {
                let peripheral = target
                    .peripheral
                    .as_deref_mut()
                    .expect("checked Some above");
                let flags = match require(peripheral.as_hall_effect_mut(), "hall_effect")
                    .and_then(agnoperiph_core::HallEffectKeyboard::read_calibration_key_progress)
                {
                    Ok(flags) => flags,
                    Err(err) => {
                        let last = applied_any.then(|| target.snapshot.clone());
                        return (
                            last,
                            Some((ix, total, ApplyError::failed_after_send(err, None))),
                        );
                    }
                };
                if let Some(he) = target.snapshot.hall_effect.as_mut() {
                    he.snapshot.calibrated_keys = flags;
                }
                applied_any = true;
                continue;
            }

            let sequence_before = target.sink.recorded();
            if let Err(err) = apply_to_peripheral(
                target
                    .peripheral
                    .as_deref_mut()
                    .expect("checked Some above"),
                &change,
            ) {
                let nothing_sent = target.sink.recorded() == sequence_before;
                if dry_run || nothing_sent {
                    let last = if applied_any {
                        if dry_run {
                            Some(target.snapshot.clone())
                        } else if let Some(peripheral) = target.peripheral.as_deref_mut() {
                            let refreshed = collect_snapshot(peripheral);
                            target.snapshot = refreshed.clone();
                            Some(refreshed)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    return (last, Some((ix, total, ApplyError::rejected(err))));
                }
                if is_polling_rate_change && is_disconnect_message(&err.to_string()) {
                    target.peripheral = None;
                    if let Some(reopened) = self.reopen_device(target, dry_run, true) {
                        *target = reopened;
                        applied_any = true;
                        polling_rate_changed = true;
                        continue;
                    }
                    return (
                        None,
                        Some((ix, total, ApplyError::failed_after_send(err, None))),
                    );
                }
                if is_disconnect_message(&err.to_string()) {
                    target.peripheral = None;
                    if let Some(mut reopened) = self.reopen_device(target, dry_run, false) {
                        let peripheral = reopened
                            .peripheral
                            .as_deref_mut()
                            .expect("reopened device always has a live peripheral");
                        if apply_to_peripheral(peripheral, &change).is_ok() {
                            apply_change_to_snapshot(&mut reopened.snapshot, &change);
                            *target = reopened;
                            applied_any = true;
                            // The reopened handle has been read once; confirm the rest now.
                            defer_read_back = false;
                            continue;
                        }
                        let refreshed = collect_snapshot(peripheral);
                        reopened.snapshot = refreshed.clone();
                        *target = reopened;
                        return (
                            None,
                            Some((
                                ix,
                                total,
                                ApplyError::failed_after_send(err, Some(refreshed)),
                            )),
                        );
                    }
                    return (
                        None,
                        Some((ix, total, ApplyError::failed_after_send(err, None))),
                    );
                }
                let refreshed = collect_snapshot(
                    target
                        .peripheral
                        .as_deref_mut()
                        .expect("checked Some above"),
                );
                target.snapshot = refreshed.clone();
                return (
                    None,
                    Some((
                        ix,
                        total,
                        ApplyError::failed_after_send(err, Some(refreshed)),
                    )),
                );
            }

            applied_any = true;
            apply_change_to_snapshot(&mut target.snapshot, &change);
            if dry_run {
                target.snapshot.is_preview = true;
            } else if is_polling_rate_change {
                polling_rate_changed = true;
                if ix + 1 < total {
                    target.peripheral = None;
                    if let Some(reopened) = self.reopen_device(target, dry_run, true) {
                        *target = reopened;
                    } else {
                        return (
                            None,
                            Some((
                                ix,
                                total,
                                ApplyError::failed_after_send(
                                    CoreError::NotConnected(device.to_string()),
                                    None,
                                ),
                            )),
                        );
                    }
                }
            }
        }

        if dry_run {
            return (Some(target.snapshot.clone()), None);
        }

        if defer_read_back {
            target.snapshot.is_unconfirmed = true;
            return (Some(target.snapshot.clone()), None);
        }

        let snapshot = read_back(
            target
                .peripheral
                .as_deref_mut()
                .expect("checked Some above"),
            &target.snapshot,
            read_back_scope,
        );
        if polling_rate_changed || has_disconnect_warning(&snapshot) {
            target.peripheral = None;
            if let Some(reopened) = self.reopen_device(target, dry_run, polling_rate_changed) {
                let snap = reopened.snapshot.clone();
                *target = reopened;
                return (Some(snap), None);
            }
            return (
                None,
                Some((
                    total - 1,
                    total,
                    ApplyError::failed_after_send(
                        CoreError::NotConnected(device.to_string()),
                        Some(snapshot),
                    ),
                )),
            );
        }

        target.snapshot = snapshot.clone();
        (Some(snapshot), None)
    }
}

#[cfg(test)]
mod benchmark;

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;

    use agnoperiph_core::{ButtonAction, ButtonBinding, ButtonId};
    use agnoperiph_core::{DpiValue, RgbColor, TravelHundredthsMm};
    use agnoperiph_driver_atk::protocol as atk;
    use agnoperiph_driver_lamzu::{atlantis, crystall};
    use agnoperiph_transport::{MockHidTransport, PacketDirection, PacketOutcome, TransportError};

    use super::*;

    struct ScriptedEnumerator {
        descriptor: HidDeviceDescriptor,
        transports: Mutex<VecDeque<MockHidTransport>>,
    }

    impl ScriptedEnumerator {
        fn new(descriptor: HidDeviceDescriptor, transports: Vec<MockHidTransport>) -> Self {
            Self {
                descriptor,
                transports: Mutex::new(VecDeque::from(transports)),
            }
        }
    }

    impl HidEnumerator for ScriptedEnumerator {
        fn enumerate(&self) -> TransportResult<Vec<HidDeviceDescriptor>> {
            Ok(vec![self.descriptor.clone()])
        }

        fn open_path(
            &self,
            _descriptor: &HidDeviceDescriptor,
        ) -> TransportResult<Box<dyn HidTransport>> {
            lock(&self.transports)
                .pop_front()
                .map(|t| Box::new(t) as Box<dyn HidTransport>)
                .ok_or_else(|| TransportError::OpenFailed {
                    path: self.descriptor.path.clone(),
                    reason: "no scripted transport remaining".to_owned(),
                })
        }
    }

    fn rs7_descriptor() -> HidDeviceDescriptor {
        HidDeviceDescriptor::new(
            atk::ATK_VID,
            atk::ATK_RS7_PID,
            atk::ATK_RS7_USAGE_PAGE,
            atk::ATK_RS7_USAGE_ID,
            1,
            "mock://live/atk-rs7",
        )
        .with_strings(
            Some("Shenzhen Yizhita Technology".to_owned()),
            Some("ATK RS7 RGB".to_owned()),
            Some("ATK-LIVE-TEST".to_owned()),
        )
    }

    fn push_rs7_open(mock: &mut MockHidTransport) {
        let mut fw = vec![0u8; atk::RS7_PAYLOAD_LEN];
        fw[0] = atk::cmd::GET_KEYBOARD_VALUE;
        fw[1] = atk::sub::CUSTOM_ID;
        fw[5] = 0x01;
        fw[6] = 0x07;
        mock.push_input_response(fw);

        let mut gm = vec![0u8; atk::RS7_PAYLOAD_LEN];
        gm[0] = atk::cmd::GET_KEYBOARD_VALUE;
        gm[1] = atk::sub::CUSTOM_ID;
        gm[2] = atk::sub::GAME_MODE;
        mock.push_input_response(gm);

        let mut rr = vec![0u8; atk::RS7_PAYLOAD_LEN];
        rr[0] = atk::cmd::GET_KEYBOARD_VALUE;
        rr[1] = atk::sub::CUSTOM_ID;
        rr[2] = atk::sub::REPORT_RATE;
        rr[3] = 4;
        mock.push_input_response(rr);
    }

    fn push_rs7_snapshot(mock: &mut MockHidTransport, actuation_hundredths: u16) {
        let mut dz = vec![0u8; atk::RS7_PAYLOAD_LEN];
        dz[0] = atk::cmd::GET_KEYBOARD_VALUE;
        dz[3..5].copy_from_slice(&10u16.to_be_bytes());
        dz[5..7].copy_from_slice(&10u16.to_be_bytes());
        mock.push_input_response(dz);

        for _ in 0..8 {
            let mut chunk = vec![0u8; atk::RS7_PAYLOAD_LEN];
            chunk[0] = atk::cmd::GET_KEYBOARD_VALUE;
            for k in 0..12 {
                chunk[8 + k * 2..10 + k * 2].copy_from_slice(&actuation_hundredths.to_be_bytes());
            }
            mock.push_input_response(chunk);
        }

        for _ in 0..24 {
            let mut chunk = vec![0u8; atk::RS7_PAYLOAD_LEN];
            chunk[0] = atk::cmd::GET_KEYBOARD_VALUE;
            mock.push_input_response(chunk);
        }

        for _ in 0..20 {
            let mut s = vec![0u8; atk::RS7_PAYLOAD_LEN];
            s[0] = atk::cmd::GET_KEYBOARD_VALUE;
            mock.push_input_response(s);
        }

        for _ in 0..20 {
            let mut d = vec![0u8; atk::RS7_PAYLOAD_LEN];
            d[0] = atk::cmd::GET_KEYBOARD_VALUE;
            mock.push_input_response(d);
        }

        for _ in 0..4 {
            let mut c = vec![0u8; atk::RS7_PAYLOAD_LEN];
            c[0] = atk::cmd::GET_KEYBOARD_VALUE;
            for k in 0..24 {
                c[8 + k] = 1;
            }
            mock.push_input_response(c);
        }

        let mut rgb = vec![0u8; atk::RS7_PAYLOAD_LEN];
        rgb[0] = atk::cmd::LIGHTING_GET_VALUE;
        rgb[2] = 2;
        rgb[5] = RgbColor::WHITE.r;
        rgb[6] = RgbColor::WHITE.g;
        rgb[7] = RgbColor::WHITE.b;
        rgb[8] = 80;
        mock.push_input_response(rgb);

        // Logo Light (zone 1)
        let mut logo = vec![0u8; atk::RS7_PAYLOAD_LEN];
        logo[0] = atk::cmd::GET_KEYBOARD_VALUE;
        logo[3] = 3; // Always On
        logo[5] = 120; // 75%
        logo[7] = RgbColor::WHITE.r;
        logo[8] = RgbColor::WHITE.g;
        logo[9] = RgbColor::WHITE.b;
        mock.push_input_response(logo);

        // Keymap: 768 bytes in 28-byte chunks = 28 reads + active layer read
        for _ in 0..28 {
            let mut km = vec![0u8; atk::RS7_PAYLOAD_LEN];
            km[0] = atk::cmd::DYNAMIC_KEYMAP_GET_BUFFER;
            mock.push_input_response(km);
        }
        let mut layer = vec![0u8; atk::RS7_PAYLOAD_LEN];
        layer[0] = atk::cmd::GET_KEYBOARD_VALUE;
        layer[3] = 1;
        mock.push_input_response(layer);

        // Macros: buffer size = 0 (no chunk reads needed)
        let mut mac_sz = vec![0u8; atk::RS7_PAYLOAD_LEN];
        mac_sz[0] = atk::cmd::MACRO_GET_BUFFER_SIZE;
        mock.push_input_response(mac_sz);

        // Keyboard Config: feature flags, anti-accidental touch, game mode, polling rate
        let mut feat = vec![0u8; atk::RS7_PAYLOAD_LEN];
        feat[0] = atk::cmd::GET_KEYBOARD_VALUE;
        feat[7] = 1; // NKRO
        mock.push_input_response(feat);

        let mut anti = vec![0u8; atk::RS7_PAYLOAD_LEN];
        anti[0] = atk::cmd::GET_KEYBOARD_VALUE;
        mock.push_input_response(anti);

        let mut gm = vec![0u8; atk::RS7_PAYLOAD_LEN];
        gm[0] = atk::cmd::GET_KEYBOARD_VALUE;
        mock.push_input_response(gm);

        let mut rr = vec![0u8; atk::RS7_PAYLOAD_LEN];
        rr[0] = atk::cmd::GET_KEYBOARD_VALUE;
        rr[3] = 8; // 8000 Hz
        mock.push_input_response(rr);
    }

    #[test]
    fn live_service_exercises_real_driver_and_rereads_after_failed_live_write() {
        let desc = rs7_descriptor();
        let mut dry_transport = MockHidTransport::new(desc.clone());
        push_rs7_open(&mut dry_transport);
        push_rs7_snapshot(&mut dry_transport, 120);

        let mut live_transport = MockHidTransport::new(desc.clone());
        push_rs7_open(&mut live_transport);
        push_rs7_snapshot(&mut live_transport, 120);
        // Live single-key actuation write succeeds on the driver, then re-read returns 140.
        let mut ack = vec![0u8; atk::RS7_PAYLOAD_LEN];
        ack[0] = atk::cmd::SET_KEYBOARD_VALUE;
        live_transport.push_input_response(ack);
        push_rs7_snapshot(&mut live_transport, 140);
        // Next live write sends a frame, gets NO matching reply (timeout -> NotConnected),
        // and the post-failure re-read reports 160 so the UI gets the actual live device state.
        // Push a wrong-command byte RS7_MAX_READ_ATTEMPTS times to trigger Protocol failure after send, then fresh snapshot.
        for _ in 0..agnoperiph_driver_atk::RS7_MAX_READ_ATTEMPTS {
            let mut bogus = vec![0u8; atk::RS7_PAYLOAD_LEN];
            bogus[0] = 0xFE;
            live_transport.push_input_response(bogus);
        }
        push_rs7_snapshot(&mut live_transport, 160);

        let enumerator = Arc::new(ScriptedEnumerator::new(
            desc,
            vec![dry_transport, live_transport],
        ));
        let service = LiveHidService::with_enumerator(enumerator);

        // 1. Starts in dry-run: real driver opens, reads, validates, and suppresses writes.
        let devices = service.refresh().unwrap();
        assert_eq!(devices.len(), 1);
        let id = devices[0].id().clone();
        assert_eq!(
            devices[0].hall_effect.as_ref().unwrap().snapshot.keys[0].actuation,
            TravelHundredthsMm::from_hundredths(120)
        );

        let preview = service
            .apply_actuation(
                &id,
                ActuationTarget::Key(KeyIndex::new(0)),
                TravelHundredthsMm::from_hundredths(140),
            )
            .unwrap();
        assert!(preview.is_preview);
        assert!(
            service
                .packet_log()
                .iter()
                .any(|e| e.outcome == PacketOutcome::DryRunSuppressed)
        );

        // 2. Switch to live mode: handle reopens, real driver transmits and re-reads 140.
        service.set_dry_run(false);
        service.refresh().unwrap();
        let updated = service
            .apply_actuation(
                &id,
                ActuationTarget::Key(KeyIndex::new(0)),
                TravelHundredthsMm::from_hundredths(140),
            )
            .unwrap();
        assert!(!updated.is_preview);
        assert_eq!(
            updated.hall_effect.as_ref().unwrap().snapshot.keys[0].actuation,
            TravelHundredthsMm::from_hundredths(140)
        );

        // 3. Mid-flight live failure: rejected_before_send is false AND refreshed_snapshot carries 160.
        let failure = service
            .apply_actuation(
                &id,
                ActuationTarget::Key(KeyIndex::new(0)),
                TravelHundredthsMm::from_hundredths(180),
            )
            .unwrap_err();
        assert!(!failure.rejected_before_send);
        let refreshed = failure
            .refreshed_snapshot
            .expect("failed live write must re-read live device state");
        assert_eq!(
            refreshed.hall_effect.as_ref().unwrap().snapshot.keys[0].actuation,
            TravelHundredthsMm::from_hundredths(160)
        );
    }

    #[test]
    fn readonly_macro_slots_only_pass_unchanged() {
        let devices = MockPeripheralService::new().refresh().unwrap();
        let mouse = devices
            .iter()
            .find(|d| {
                d.macros
                    .as_ref()
                    .is_some_and(|m| m.slots.iter().any(|s| s.is_readonly))
            })
            .unwrap();
        let slots = mouse.macros.as_ref().unwrap().slots.clone();
        assert!(validate_change(mouse, &SettingChange::Macros(slots.clone())).is_ok());

        let mut edited = slots;
        let readonly = edited.iter_mut().find(|s| s.is_readonly).unwrap();
        readonly.name = "renamed".to_owned();
        assert!(matches!(
            validate_change(mouse, &SettingChange::Macros(edited)),
            Err(CoreError::UnsupportedCapability("macro_readonly_slot"))
        ));
    }

    #[test]
    fn live_service_apply_batch_drains_stale_reports_and_rereads_once() {
        let desc = rs7_descriptor();
        let mut live_transport = MockHidTransport::new(desc.clone());
        push_rs7_open(&mut live_transport);
        push_rs7_snapshot(&mut live_transport, 120);

        // Simulate 16 unread unsolicited frames queued while playing a game, followed by ACKs
        // for 3 batched writes and ONLY ONE post-batch snapshot re-read.
        for _ in 0..16 {
            let mut unsolicited = vec![0u8; atk::RS7_PAYLOAD_LEN];
            unsolicited[0] = atk::cmd::LIGHTING_GET_VALUE;
            live_transport.push_stale_input_report(unsolicited);
        }
        for _ in 0..3 {
            let mut ack = vec![0u8; atk::RS7_PAYLOAD_LEN];
            ack[0] = atk::cmd::SET_KEYBOARD_VALUE;
            live_transport.push_input_response(ack);
        }
        push_rs7_snapshot(&mut live_transport, 150);

        let enumerator = Arc::new(ScriptedEnumerator::new(desc, vec![live_transport]));
        let timing = TimingLog::in_memory();
        let service = LiveHidService::with_enumerator_and_mode(enumerator, false)
            .with_timing_log(timing.clone());
        let devices = service.refresh().unwrap();
        let id = devices[0].id().clone();
        // A full log may have evicted frames, which would make the count below too low.
        assert!(service.packet_log().len() < PACKET_LOG_CAPACITY);
        let refresh_tx = service
            .packet_log()
            .iter()
            .filter(|e| {
                e.direction == PacketDirection::HostToDevice
                    && e.outcome == PacketOutcome::Transmitted
            })
            .count();
        assert!(refresh_tx > 0);

        let (snapshot, failure) = service.apply_batch(
            &id,
            vec![
                SettingChange::Actuation {
                    target: ActuationTarget::Key(KeyIndex::new(0)),
                    point: TravelHundredthsMm::from_hundredths(150),
                },
                SettingChange::Actuation {
                    target: ActuationTarget::Key(KeyIndex::new(1)),
                    point: TravelHundredthsMm::from_hundredths(150),
                },
                SettingChange::Deadzones {
                    top: TravelHundredthsMm::from_hundredths(10),
                    bottom: TravelHundredthsMm::from_hundredths(10),
                },
            ],
        );
        assert!(failure.is_none(), "batch should succeed without error");
        let snapshot = snapshot.expect("batch should return final snapshot");
        assert_eq!(
            snapshot.hall_effect.as_ref().unwrap().snapshot.keys[0].actuation,
            TravelHundredthsMm::from_hundredths(150)
        );

        let lines = timing.lines();
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[0].contains(" op=refresh "), "{}", lines[0]);
        // The three open queries identify the keyboard; the rest are its full read.
        assert!(lines[0].contains(" tx=3 "), "{}", lines[0]);
        assert!(lines[1].contains(" op=load_device "), "{}", lines[1]);
        assert!(
            lines[1].contains(&format!(" tx={} ", refresh_tx - 3)),
            "{}",
            lines[1]
        );
        assert!(lines[2].contains(" op=apply_batch "), "{}", lines[2]);
        assert!(lines[2].contains(" changes=3 "), "{}", lines[2]);
        assert!(!lines[2].contains(" tx=0 "), "{}", lines[2]);
    }

    /// The two replies of one RS7 lighting read.
    fn push_rs7_lighting(mock: &mut MockHidTransport, color: RgbColor, brightness: u8) {
        // 1. Backlight RGB (0x08 0x41)
        let mut rgb = vec![0u8; atk::RS7_PAYLOAD_LEN];
        rgb[0] = atk::cmd::LIGHTING_GET_VALUE;
        rgb[2] = 2;
        rgb[5] = color.r;
        rgb[6] = color.g;
        rgb[7] = color.b;
        rgb[8] = brightness;
        mock.push_input_response(rgb);

        // 2. Logo Light (0x02 0x96 0x21)
        let mut logo = vec![0u8; atk::RS7_PAYLOAD_LEN];
        logo[0] = atk::cmd::GET_KEYBOARD_VALUE;
        logo[3] = 3;
        logo[5] = 120;
        logo[7] = RgbColor::WHITE.r;
        logo[8] = RgbColor::WHITE.g;
        logo[9] = RgbColor::WHITE.b;
        mock.push_input_response(logo);
    }

    /// The four replies of one RS7 keyboard config read: feature flags, anti-accidental,
    /// game mode and report rate.
    fn push_rs7_keyboard_config(mock: &mut MockHidTransport) {
        let mut feat = vec![0u8; atk::RS7_PAYLOAD_LEN];
        feat[0] = atk::cmd::GET_KEYBOARD_VALUE;
        feat[7] = 1;
        mock.push_input_response(feat);
        for _ in 0..2 {
            let mut cfg = vec![0u8; atk::RS7_PAYLOAD_LEN];
            cfg[0] = atk::cmd::GET_KEYBOARD_VALUE;
            mock.push_input_response(cfg);
        }
        let mut rr = vec![0u8; atk::RS7_PAYLOAD_LEN];
        rr[0] = atk::cmd::GET_KEYBOARD_VALUE;
        rr[3] = 8;
        mock.push_input_response(rr);
    }

    fn has_open_handle(service: &LiveHidService, id: &DeviceId) -> bool {
        let (slot, _) = service.lookup(id).unwrap();
        let device = lock(&slot);
        device.peripheral.is_some()
    }

    #[test]
    fn live_service_sync_drops_a_timed_out_handle_and_reopens_it_later() {
        let desc = rs7_descriptor();
        let red = RgbColor::new(0xFF, 0x10, 0x20);
        let mut stalling = MockHidTransport::new(desc.clone());
        push_rs7_open(&mut stalling);
        push_rs7_snapshot(&mut stalling, 120);
        // The lighting answers with a change, then the keyboard goes quiet.
        push_rs7_lighting(&mut stalling, red, 60);
        let mut reopened = MockHidTransport::new(desc.clone());
        push_rs7_open(&mut reopened);
        push_rs7_lighting(&mut reopened, red, 60);
        push_rs7_keyboard_config(&mut reopened);

        let enumerator = Arc::new(ScriptedEnumerator::new(desc, vec![stalling, reopened]));
        let service = LiveHidService::with_enumerator_and_mode(enumerator, false);
        let id = service.refresh().unwrap()[0].id().clone();

        assert!(matches!(
            service.sync_hardware_state(&id),
            Err(CoreError::NotConnected(_))
        ));
        assert!(!has_open_handle(&service, &id));

        // The change read before the timeout was not committed, so it is still reported.
        let updated = service
            .sync_hardware_state(&id)
            .unwrap()
            .expect("the reopened handle must report the lighting change");
        let zone0 = &updated.rgb.as_ref().unwrap().snapshot.zones[0];
        assert_eq!(zone0.brightness.percent(), 60);
        assert!(has_open_handle(&service, &id));
    }

    #[test]
    fn live_service_sync_hardware_state_detects_onboard_rgb_change_with_lightweight_queries() {
        let desc = rs7_descriptor();
        let mut live_transport = MockHidTransport::new(desc.clone());
        push_rs7_open(&mut live_transport);
        push_rs7_snapshot(&mut live_transport, 120);

        // First sync: unchanged (still white @ 80%) -> returns Ok(None).
        push_rs7_lighting(&mut live_transport, RgbColor::WHITE, 80);
        push_rs7_keyboard_config(&mut live_transport);
        // Second sync: user pressed Fn+RGB directly on keyboard -> red @ 60% -> returns Ok(Some).
        push_rs7_lighting(&mut live_transport, RgbColor::new(0xFF, 0x10, 0x20), 60);
        push_rs7_keyboard_config(&mut live_transport);

        let enumerator = Arc::new(ScriptedEnumerator::new(desc, vec![live_transport]));
        let service = LiveHidService::with_enumerator_and_mode(enumerator, false);
        let devices = service.refresh().unwrap();
        let id = devices[0].id().clone();

        assert!(service.sync_hardware_state(&id).unwrap().is_none());
        let updated = service
            .sync_hardware_state(&id)
            .unwrap()
            .expect("onboard RGB edit must be detected");
        let zone0 = &updated.rgb.as_ref().unwrap().snapshot.zones[0];
        assert_eq!(zone0.brightness.percent(), 60);
        assert_eq!(
            zone0.effect,
            RgbEffect::Preset {
                id: 2,
                color: RgbColor::new(0xFF, 0x10, 0x20),
                speed: 0,
                colorful: false,
            }
        );
    }

    #[test]
    fn validate_change_rejects_disabled_onboard_profile_slot() {
        let mock = MockPeripheralService::new();
        let mut mouse = mock
            .refresh()
            .unwrap()
            .into_iter()
            .find(|d| d.profiles.is_some())
            .unwrap();
        let profiles = mouse.profiles.as_mut().unwrap();
        profiles.snapshot.profiles = vec![
            agnoperiph_core::ProfileInfo::new(ProfileSlot::new(0), true),
            agnoperiph_core::ProfileInfo::new(ProfileSlot::new(1), false),
            agnoperiph_core::ProfileInfo::new(ProfileSlot::new(2), false),
        ];

        assert!(validate_change(&mouse, &SettingChange::Profile(ProfileSlot::new(0))).is_ok());
        assert!(matches!(
            validate_change(&mouse, &SettingChange::Profile(ProfileSlot::new(1))),
            Err(CoreError::Validation(_))
        ));
    }

    struct DisconnectOnceTransport {
        inner: MockHidTransport,
        fail_writes: bool,
    }

    impl HidTransport for DisconnectOnceTransport {
        fn descriptor(&self) -> &HidDeviceDescriptor {
            self.inner.descriptor()
        }

        fn send_output_report(&mut self, report: &[u8]) -> TransportResult<usize> {
            if self.fail_writes {
                return Err(TransportError::Io(
                    "hidapi error: WriteFile: (0x0000048F) The device is not connected.".to_owned(),
                ));
            }
            self.inner.send_output_report(report)
        }

        fn read_input_report(
            &mut self,
            buf: &mut [u8],
            timeout: std::time::Duration,
        ) -> TransportResult<usize> {
            self.inner.read_input_report(buf, timeout)
        }

        fn drain_input_reports(&mut self) -> TransportResult<usize> {
            self.inner.drain_input_reports()
        }

        fn send_feature_report(&mut self, report: &[u8]) -> TransportResult<()> {
            self.inner.send_feature_report(report)
        }

        fn get_feature_report(&mut self, buf: &mut [u8]) -> TransportResult<usize> {
            self.inner.get_feature_report(buf)
        }
    }

    struct DisconnectAfterOpenTransport {
        inner: MockHidTransport,
        remaining_ok_writes: usize,
    }

    impl HidTransport for DisconnectAfterOpenTransport {
        fn descriptor(&self) -> &HidDeviceDescriptor {
            self.inner.descriptor()
        }

        fn send_output_report(&mut self, report: &[u8]) -> TransportResult<usize> {
            if self.remaining_ok_writes == 0 {
                return Err(TransportError::Io(
                    "hidapi error: WriteFile: (0x0000048F) The device is not connected.".to_owned(),
                ));
            }
            self.remaining_ok_writes -= 1;
            self.inner.send_output_report(report)
        }

        fn read_input_report(
            &mut self,
            buf: &mut [u8],
            timeout: std::time::Duration,
        ) -> TransportResult<usize> {
            self.inner.read_input_report(buf, timeout)
        }

        fn drain_input_reports(&mut self) -> TransportResult<usize> {
            self.inner.drain_input_reports()
        }

        fn send_feature_report(&mut self, report: &[u8]) -> TransportResult<()> {
            self.inner.send_feature_report(report)
        }

        fn get_feature_report(&mut self, buf: &mut [u8]) -> TransportResult<usize> {
            self.inner.get_feature_report(buf)
        }
    }

    struct BoxedScriptedEnumerator {
        descriptor: HidDeviceDescriptor,
        transports: Mutex<VecDeque<Option<Box<dyn HidTransport>>>>,
    }

    impl HidEnumerator for BoxedScriptedEnumerator {
        fn enumerate(&self) -> TransportResult<Vec<HidDeviceDescriptor>> {
            Ok(vec![self.descriptor.clone()])
        }

        fn open_path(
            &self,
            _descriptor: &HidDeviceDescriptor,
        ) -> TransportResult<Box<dyn HidTransport>> {
            match lock(&self.transports).pop_front() {
                Some(Some(transport)) => Ok(transport),
                _ => Err(TransportError::OpenFailed {
                    path: self.descriptor.path.clone(),
                    reason: "device temporarily unavailable".to_owned(),
                }),
            }
        }
    }

    #[test]
    fn live_travel_recovers_automatically_from_windows_0x48f_disconnect() {
        let desc = rs7_descriptor();

        // 1. Initial transport succeeds through open + snapshot, then fails with 0x0000048F.
        let mut stale = MockHidTransport::new(desc.clone());
        push_rs7_open(&mut stale);
        push_rs7_snapshot(&mut stale, 120);
        // Count the exact writes consumed by open + snapshot:
        // open(3) + deadzone(1) + actuation(8) + rt(24) + socd(20) + dks(20) + calib(4)
        // + rgb(1) + logo(1) + keymap(28) + layer(1) + macro_sz(1) + config(4) = 116 writes.
        let stale_transport: Box<dyn HidTransport> = Box::new(DisconnectAfterOpenTransport {
            inner: stale,
            remaining_ok_writes: 116,
        });

        // 2. First reopen attempt fails (e.g. keyboard mid-reset); second reopen succeeds
        //    and returns live travel for key 33 (chunk 8, k = 1, 1.90 mm).
        let mut recovered = MockHidTransport::new(desc.clone());
        push_rs7_open(&mut recovered);
        let mut focus_resp = vec![0u8; atk::RS7_PAYLOAD_LEN];
        focus_resp[0] = atk::cmd::GET_KEYBOARD_VALUE;
        focus_resp[8 + 5 + 2..8 + 5 + 4].copy_from_slice(&190u16.to_be_bytes());
        recovered.push_input_response(focus_resp);
        let mut scan_resp = vec![0u8; atk::RS7_PAYLOAD_LEN];
        scan_resp[0] = atk::cmd::GET_KEYBOARD_VALUE;
        recovered.push_input_response(scan_resp);
        let recovered_transport: Box<dyn HidTransport> = Box::new(DisconnectOnceTransport {
            inner: recovered,
            fail_writes: false,
        });

        let enumerator = Arc::new(BoxedScriptedEnumerator {
            descriptor: desc,
            transports: Mutex::new(VecDeque::from([
                Some(stale_transport),
                None,
                Some(recovered_transport),
            ])),
        });
        let service = LiveHidService::with_enumerator_and_mode(enumerator, false);
        let devices = service.refresh().unwrap();
        let id = devices[0].id().clone();

        // First call hits 0x0000048F, drops dead handle, and immediate reopen fails while device
        // is still unavailable.
        let first_err = service
            .read_live_key_travel_focused(&id, &[KeyIndex::new(33)])
            .unwrap_err();
        assert!(is_disconnect_message(&first_err.to_string()));

        // Next call reopens automatically without calling `refresh()` and returns the sample.
        let samples = service
            .read_live_key_travel_focused(&id, &[KeyIndex::new(33)])
            .expect("live travel must self-recover without manual refresh");
        assert_eq!(
            samples,
            vec![KeyTravelSample::new(
                KeyIndex::new(33),
                TravelHundredthsMm::from_hundredths(190),
            )]
        );
    }
    /// An enumerator whose attached interfaces and openable handles change during a test.
    #[derive(Default)]
    struct HotplugEnumerator {
        attached: Mutex<Vec<HidDeviceDescriptor>>,
        transports: Mutex<VecDeque<MockHidTransport>>,
        scans: AtomicU64,
        opened: Mutex<Vec<String>>,
        /// Parks the next enumeration after it has read the attached interfaces.
        stall_next: Mutex<Option<Arc<Stall>>>,
    }

    impl HotplugEnumerator {
        fn attach(&self, descriptors: &[&HidDeviceDescriptor]) {
            *lock(&self.attached) = descriptors.iter().map(|d| (*d).clone()).collect();
        }

        fn push_handle(&self, transport: MockHidTransport) {
            lock(&self.transports).push_back(transport);
        }

        /// Paths opened, or attempted, since the last call.
        fn take_opened(&self) -> Vec<String> {
            std::mem::take(&mut *lock(&self.opened))
        }
    }

    impl HidEnumerator for HotplugEnumerator {
        fn enumerate(&self) -> TransportResult<Vec<HidDeviceDescriptor>> {
            self.scans.fetch_add(1, Ordering::Relaxed);
            let attached = lock(&self.attached).clone();
            let stall = lock(&self.stall_next).take();
            if let Some(stall) = stall {
                stall.wait();
            }
            Ok(attached)
        }

        fn open_path(
            &self,
            descriptor: &HidDeviceDescriptor,
        ) -> TransportResult<Box<dyn HidTransport>> {
            lock(&self.opened).push(descriptor.path.clone());
            lock(&self.transports)
                .pop_front()
                .map(|t| Box::new(t) as Box<dyn HidTransport>)
                .ok_or_else(|| TransportError::OpenFailed {
                    path: descriptor.path.clone(),
                    reason: "held by another application".to_owned(),
                })
        }
    }

    fn lamzu_descriptor() -> HidDeviceDescriptor {
        HidDeviceDescriptor::new(
            atlantis::LAMZU_ATLANTIS_VID,
            0xF50D,
            atlantis::LAMZU_ATLANTIS_USAGE_PAGE,
            atlantis::LAMZU_ATLANTIS_USAGE_ID,
            1,
            "mock://live/lamzu",
        )
        .with_strings(None, Some("LAMZU Atlantis".to_owned()), None)
    }

    /// A second Lamzu interface that sorts ahead of [`lamzu_descriptor`] in these tests.
    fn other_lamzu_descriptor() -> HidDeviceDescriptor {
        let mut descriptor = lamzu_descriptor();
        descriptor.path = "mock://live/another-lamzu".to_owned();
        descriptor
    }

    #[test]
    fn live_service_refresh_enumerates_once_for_every_interface_it_opens() {
        let enumerator = Arc::new(HotplugEnumerator::default());
        enumerator.attach(&[&other_lamzu_descriptor(), &lamzu_descriptor()]);
        let service = LiveHidService::with_enumerator(enumerator.clone());

        service.refresh().unwrap();

        assert_eq!(enumerator.take_opened().len(), 2);
        assert_eq!(enumerator.scans.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn live_service_reconnect_tries_the_previous_path_before_any_other() {
        let desc = lamzu_descriptor();
        let other = other_lamzu_descriptor();
        let enumerator = Arc::new(HotplugEnumerator::default());
        enumerator.attach(&[&desc]);
        enumerator.push_handle(MockHidTransport::new(desc.clone()));
        let service = LiveHidService::with_enumerator(enumerator.clone());
        service.set_dry_run(false);
        let id = service.refresh().unwrap()[0].id().clone();
        // The handle stops answering, so it is dropped and the next read reopens.
        assert!(service.read_battery(&id).is_err());
        enumerator.attach(&[&other, &desc]);
        enumerator.take_opened();

        // Nothing opens: the previous path goes first, then the rest are still tried.
        assert!(service.read_battery(&id).is_err());
        assert_eq!(
            enumerator.take_opened(),
            [desc.path.clone(), other.path.clone()]
        );

        // The previous path answers, so no other interface is touched.
        let mut awake = MockHidTransport::new(desc.clone());
        for (command, payload) in [
            (atlantis::Command::ReadFirmwareVersion, [1, 0, 0, 0]),
            (atlantis::Command::ReadBattery, [73, 0, 0x0F, 0xA0]),
        ] {
            push_lamzu_reply(&mut awake, command, &payload);
        }
        enumerator.push_handle(awake);
        assert_eq!(service.read_battery(&id).unwrap().percentage, Some(73));
        assert_eq!(enumerator.take_opened(), [desc.path]);
    }

    #[test]
    fn live_service_lists_a_device_that_will_not_open_and_retries_it() {
        let desc = lamzu_descriptor();
        let enumerator = Arc::new(HotplugEnumerator::default());
        enumerator.attach(&[&desc]);
        let service = LiveHidService::with_enumerator(enumerator.clone());

        assert_eq!(service.refresh().unwrap().len(), 0);
        let unavailable = service.unavailable_devices();
        assert_eq!(unavailable.len(), 1);
        assert_eq!(unavailable[0].name, "LAMZU Atlantis");
        assert!(!service.can_open_unavailable());

        enumerator.push_handle(MockHidTransport::new(desc.clone()));
        assert!(service.can_open_unavailable());
        enumerator.push_handle(MockHidTransport::new(desc));
        assert_eq!(service.refresh().unwrap().len(), 1);
        assert_eq!(service.unavailable_devices().len(), 0);
    }

    #[test]
    fn live_service_does_not_list_interfaces_a_driver_rejects() {
        // A Logitech webcam shares the vendor page the HID++ rule matches.
        let webcam = HidDeviceDescriptor::new(0x046D, 0x085C, 0xFF00, 0x0001, 1, "mock://cam");
        let enumerator = Arc::new(HotplugEnumerator::default());
        enumerator.attach(&[&webcam]);
        enumerator.push_handle(MockHidTransport::new(webcam.clone()));
        let service = LiveHidService::with_enumerator(enumerator);

        assert_eq!(service.refresh().unwrap().len(), 0);
        assert_eq!(service.unavailable_devices().len(), 0);
    }

    #[test]
    fn open_failures_are_listed_only_when_they_can_clear_up() {
        let timeout = CoreError::NotConnected("timed out".to_owned());
        let rejected = CoreError::Validation("not a mouse".to_owned());
        assert!(is_temporary_open_failure(&timeout, 4));
        assert!(!is_temporary_open_failure(&timeout, 3));
        assert!(!is_temporary_open_failure(&rejected, 8));
    }

    #[test]
    fn unchanged_hid_revision_skips_enumeration_but_keeps_debouncing_real_changes() {
        static REVISION: AtomicU64 = AtomicU64::new(0);
        let enumerator = Arc::new(HotplugEnumerator::default());
        let mut service = LiveHidService::with_enumerator(enumerator.clone());
        service.interface_revision = || Some(REVISION.load(Ordering::Relaxed));
        service.identify(&mut |_| {}).unwrap();
        let scans = || enumerator.scans.load(Ordering::Relaxed);
        assert_eq!(service.changed_interfaces().unwrap(), None);
        assert_eq!(scans(), 1);

        // An unrelated interface event costs one scan, then the watcher is quiet again.
        REVISION.fetch_add(1, Ordering::Relaxed);
        assert_eq!(service.changed_interfaces().unwrap(), None);
        assert_eq!(service.changed_interfaces().unwrap(), None);
        assert_eq!(scans(), 2);

        let mouse = lamzu_descriptor();
        enumerator.attach(&[&mouse]);
        REVISION.fetch_add(1, Ordering::Relaxed);
        let expected = Some(BTreeSet::from([mouse.path.clone()]));
        assert_eq!(service.changed_interfaces().unwrap(), expected);
        assert_eq!(service.changed_interfaces().unwrap(), expected);
        assert_eq!(scans(), 4);
        service.identify(&mut |_| {}).unwrap();
        assert_eq!(service.changed_interfaces().unwrap(), None);
        assert_eq!(scans(), 5);

        enumerator.attach(&[]);
        // A missed notification must also recover; advance the last scan's age.
        lock(&service.state).hid_revision.as_mut().unwrap().1 -= HID_RECHECK_INTERVAL;
        assert_eq!(service.changed_interfaces().unwrap(), Some(BTreeSet::new()));
    }

    #[test]
    fn live_service_reports_only_supported_interface_changes() {
        let desc = lamzu_descriptor();
        let unsupported =
            HidDeviceDescriptor::new(0x1234, 0x5678, 0x0001, 0x0006, 0, "mock://live/other");
        let enumerator = Arc::new(HotplugEnumerator::default());
        let service = LiveHidService::with_enumerator(enumerator.clone());
        service.refresh().unwrap();

        enumerator.attach(&[&unsupported]);
        assert_eq!(service.changed_interfaces().unwrap(), None);

        enumerator.attach(&[&unsupported, &desc]);
        let changed = service.changed_interfaces().unwrap().unwrap();
        assert_eq!(changed, BTreeSet::from([desc.path.clone()]));

        enumerator.push_handle(MockHidTransport::new(desc));
        service.refresh().unwrap();
        assert_eq!(service.changed_interfaces().unwrap(), None);

        enumerator.attach(&[]);
        assert!(service.changed_interfaces().unwrap().unwrap().is_empty());
    }

    #[test]
    fn live_service_battery_read_sends_only_the_readonly_query() {
        let desc = lamzu_descriptor();
        let enumerator = Arc::new(HotplugEnumerator::default());
        enumerator.attach(&[&desc]);
        enumerator.push_handle(MockHidTransport::new(desc.clone()));
        let service = LiveHidService::with_enumerator(enumerator.clone());
        service.set_dry_run(false);
        let id = service.refresh().unwrap()[0].id().clone();
        service.clear_packet_log();

        // The handle stops answering, as a sleeping mouse does, so it is dropped.
        assert!(service.read_battery(&id).is_err());

        let mut awake = MockHidTransport::new(desc);
        // Reopening asks for the firmware version before the battery is read again.
        for (command, payload) in [
            (atlantis::Command::ReadFirmwareVersion, [1, 0, 0, 0]),
            (atlantis::Command::ReadBattery, [73, 0, 0x0F, 0xA0]),
        ] {
            let reply = atlantis::encode_request(command, 0, &payload).unwrap();
            awake.push_input_response(reply.to_vec());
        }
        enumerator.push_handle(awake);
        assert_eq!(service.read_battery(&id).unwrap().percentage, Some(73));

        let sent: Vec<u8> = service
            .packet_log()
            .iter()
            .filter(|e| e.direction == PacketDirection::HostToDevice)
            .map(|e| e.bytes[1])
            .collect();
        assert_eq!(
            sent,
            [
                atlantis::Command::ReadBattery as u8,
                atlantis::Command::ReadFirmwareVersion as u8,
                atlantis::Command::ReadBattery as u8,
            ]
        );
    }
    /// Queues the replies of one `read_pointer_state` with two DPI stages.
    fn push_lamzu_pointer(mock: &mut MockHidTransport, motion_sync: u8) {
        let mut read = |address: u16, field: &[u8]| {
            let reply = atlantis::encode_request(atlantis::Command::ReadFlash, address, field);
            mock.push_input_response(reply.unwrap().to_vec());
        };
        let byte = |value: u8| atlantis::seal_field(&[value]);
        read(atlantis::flash::POLL_RATE, &byte(1));
        read(atlantis::flash::DPI_STAGE_COUNT, &byte(2));
        read(atlantis::flash::ACTIVE_DPI_STAGE, &byte(0));
        for (index, dpi) in [(0u8, 400), (1, 800)] {
            let stage = DpiStage::new(index, DpiValue::new(dpi).unwrap());
            let offset = u16::from(index) * atlantis::flash::DPI_STAGE_STRIDE;
            read(
                atlantis::flash::DPI_STAGES + offset,
                &atlantis::encode_dpi_stage(&stage).unwrap(),
            );
            read(
                atlantis::flash::DPI_COLORS + offset,
                &atlantis::seal_field(&[255, 0, 0]),
            );
        }
        read(atlantis::flash::LIFT_OFF_DISTANCE, &byte(1));
        read(atlantis::flash::DEBOUNCE_MS, &byte(2));
        read(atlantis::flash::MOTION_SYNC, &byte(motion_sync));
        read(atlantis::flash::ANGLE_SNAPPING, &byte(0));
        read(atlantis::flash::RIPPLE_CONTROL, &byte(0));
        read(atlantis::flash::SLEEP, &byte(6));
    }

    /// Queues the replies of one `read_buttons`: the factory assignments except for `back`.
    fn push_lamzu_buttons(mock: &mut MockHidTransport, back: [u8; 2]) {
        let table = [[1, 1], [1, 2], [1, 4], back, [1, 0x10], [2, 1]];
        for (address, [class, value]) in (0x60u16..).step_by(4).zip(table) {
            let record = atlantis::seal_field(&[class, value, 0]);
            let reply = atlantis::encode_request(atlantis::Command::ReadFlash, address, &record);
            mock.push_input_response(reply.unwrap().to_vec());
        }
    }

    fn push_lamzu_reply(mock: &mut MockHidTransport, command: atlantis::Command, payload: &[u8]) {
        let reply = atlantis::encode_request(command, 0, payload).unwrap();
        mock.push_input_response(reply.to_vec());
    }

    /// Queues a full read of a mouse on macro-capable firmware with sixteen empty slots.
    fn push_lamzu_full_read(mock: &mut MockHidTransport, profile: u8, motion_sync: u8) {
        push_lamzu_reply(mock, atlantis::Command::ReadBattery, &[73, 0, 0x0F, 0xA0]);
        push_lamzu_pointer(mock, motion_sync);
        push_lamzu_buttons(mock, [1, 8]);
        push_lamzu_reply(mock, atlantis::Command::ReadActiveProfile, &[profile]);
        push_lamzu_empty_macros(mock);
    }

    fn push_lamzu_empty_macros(mock: &mut MockHidTransport) {
        for slot in 0..crystall::layout::MACRO_SLOT_COUNT {
            let binding = crystall::key_slot_address(slot).unwrap();
            let record = crystall::macro_slot_address(slot).unwrap();
            for (address, field) in [
                (binding, atlantis::seal_field(&[0, 0, 0])),
                (record, vec![0]),
                (record + crystall::layout::CONTEXT_COUNT_OFFSET, vec![0]),
            ] {
                let reply = atlantis::encode_request(atlantis::Command::ReadFlash, address, &field);
                mock.push_input_response(reply.unwrap().to_vec());
            }
        }
    }

    /// A live service on a Lamzu whose one handle answers the first read, then whatever
    /// `script` queues.
    fn lamzu_service(script: impl FnOnce(&mut MockHidTransport)) -> (LiveHidService, DeviceId) {
        let desc = lamzu_descriptor();
        let mut mock = MockHidTransport::new(desc.clone());
        push_lamzu_reply(&mut mock, atlantis::Command::ReadFirmwareVersion, &[2, 0]);
        push_lamzu_full_read(&mut mock, 0, 0);
        script(&mut mock);

        let enumerator = Arc::new(HotplugEnumerator::default());
        enumerator.attach(&[&desc]);
        enumerator.push_handle(mock);
        let service = LiveHidService::with_enumerator(enumerator);
        service.set_dry_run(false);
        let devices = service.refresh().unwrap();
        assert_eq!(
            devices[0].warnings,
            [],
            "the scripted first read is complete"
        );
        assert_eq!(devices[0].macros.as_ref().unwrap().slots.len(), 16);
        service.clear_packet_log();
        (service, devices[0].id().clone())
    }

    /// The device's reply to a one-byte flash write.
    fn push_lamzu_ack(mock: &mut MockHidTransport, address: u16, value: u8) {
        let ack = atlantis::encode_request(
            atlantis::Command::WriteFlash,
            address,
            &atlantis::seal_field(&[value]),
        );
        mock.push_input_response(ack.unwrap().to_vec());
    }

    /// `(command, address)` of every frame sent.
    fn sent_frames(service: &LiveHidService) -> Vec<(u8, u16)> {
        service
            .packet_log()
            .iter()
            .filter(|e| e.direction == PacketDirection::HostToDevice)
            .map(|e| (e.bytes[1], u16::from_be_bytes([e.bytes[3], e.bytes[4]])))
            .collect()
    }

    fn macro_reads(service: &LiveHidService) -> usize {
        sent_frames(service)
            .iter()
            .filter(|&&(_, address)| address >= crystall::layout::MACRO_SLOTS)
            .count()
    }

    fn turn_on_motion_sync(service: &LiveHidService, id: &DeviceId) -> DeviceSnapshot {
        service
            .apply(id, SettingChange::Pointer(PointerChange::MotionSync(true)))
            .unwrap()
    }

    #[test]
    fn a_pointer_write_reads_back_only_the_profile_and_pointer() {
        let (service, id) = lamzu_service(|mock| {
            push_lamzu_ack(mock, atlantis::flash::MOTION_SYNC, 1);
            push_lamzu_reply(mock, atlantis::Command::ReadActiveProfile, &[0]);
            push_lamzu_pointer(mock, 1);
        });

        let snapshot = turn_on_motion_sync(&service, &id);

        assert_eq!(snapshot.pointer.unwrap().snapshot.motion_sync, Some(true));
        assert_eq!(snapshot.macros.unwrap().slots.len(), 16);
        assert_eq!(snapshot.battery.unwrap().percentage, Some(73));
        assert_eq!(snapshot.warnings, []);
        let sent = sent_frames(&service);
        // One write, the profile number and thirteen pointer fields.
        assert_eq!(sent.len(), 15, "{sent:?}");
        let key_map = crystall::layout::KEY_FUN_MAP..0xA0;
        assert!(
            sent.iter().all(|&(command, address)| {
                command != atlantis::Command::ReadBattery as u8
                    && !key_map.contains(&address)
                    && address < crystall::layout::MACRO_SLOTS
            }),
            "{sent:?}"
        );
    }

    #[test]
    fn a_profile_changed_on_the_mouse_still_reads_everything_back() {
        let (service, id) = lamzu_service(|mock| {
            push_lamzu_ack(mock, atlantis::flash::MOTION_SYNC, 1);
            push_lamzu_reply(mock, atlantis::Command::ReadActiveProfile, &[1]);
            push_lamzu_full_read(mock, 1, 1);
        });

        let snapshot = turn_on_motion_sync(&service, &id);

        assert_eq!(snapshot.profiles.unwrap().snapshot.active_slot.index(), 1);
        assert_eq!(macro_reads(&service), 32);
    }

    #[test]
    fn a_button_write_reads_back_the_buttons_and_skips_the_macros() {
        let (service, id) = lamzu_service(|mock| {
            let disabled = atlantis::seal_field(&[0, 0, 0]);
            let push = |mock: &mut MockHidTransport, command| {
                let frame = atlantis::encode_request(command, 0x6C, &disabled).unwrap();
                mock.push_input_response(frame.to_vec());
            };
            // The driver checks the table, writes one record and reads that record back.
            push_lamzu_buttons(mock, [1, 8]);
            push(mock, atlantis::Command::WriteFlash);
            push(mock, atlantis::Command::ReadFlash);
            push_lamzu_reply(mock, atlantis::Command::ReadActiveProfile, &[0]);
            push_lamzu_pointer(mock, 0);
            push_lamzu_buttons(mock, [0, 0]);
        });

        let binding = ButtonBinding::new(ButtonId::Back, ButtonAction::Disabled);
        let snapshot = service.apply(&id, SettingChange::Button(binding)).unwrap();

        assert_eq!(snapshot.warnings, []);
        assert_eq!(
            snapshot.buttons.unwrap().snapshot.action(ButtonId::Back),
            Some(ButtonAction::Disabled)
        );
        assert_eq!(macro_reads(&service), 0);
    }

    #[test]
    fn a_batch_of_pointer_writes_skips_the_macros() {
        let (service, id) = lamzu_service(|mock| {
            push_lamzu_ack(mock, atlantis::flash::MOTION_SYNC, 1);
            push_lamzu_ack(mock, atlantis::flash::ANGLE_SNAPPING, 1);
            push_lamzu_reply(mock, atlantis::Command::ReadActiveProfile, &[0]);
            push_lamzu_pointer(mock, 1);
        });

        let (snapshot, failure) = service.apply_batch(
            &id,
            vec![
                SettingChange::Pointer(PointerChange::MotionSync(true)),
                SettingChange::Pointer(PointerChange::AngleSnapping(true)),
            ],
        );

        assert!(failure.is_none());
        assert_eq!(snapshot.unwrap().warnings, []);
        assert_eq!(macro_reads(&service), 0);
    }

    #[test]
    fn a_batch_with_anything_else_reads_everything_back() {
        let (service, id) = lamzu_service(|mock| {
            push_lamzu_ack(mock, atlantis::flash::MOTION_SYNC, 1);
            push_lamzu_reply(mock, atlantis::Command::WriteActiveProfile, &[1]);
            push_lamzu_full_read(mock, 1, 1);
        });

        let (_, failure) = service.apply_batch(
            &id,
            vec![
                SettingChange::Pointer(PointerChange::MotionSync(true)),
                SettingChange::Profile(ProfileSlot::new(1)),
            ],
        );

        assert!(failure.is_none());
        assert_eq!(macro_reads(&service), 32);
    }

    #[test]
    fn a_refused_pointer_write_reads_everything_back() {
        let (service, id) = lamzu_service(|mock| {
            let mut refusal = atlantis::encode_request(
                atlantis::Command::WriteFlash,
                atlantis::flash::MOTION_SYNC,
                &atlantis::seal_field(&[1]),
            )
            .unwrap();
            refusal[2] = 1;
            refusal[16] = atlantis::compute_checksum(&refusal[..16]);
            mock.push_input_response(refusal.to_vec());
            push_lamzu_full_read(mock, 0, 0);
        });

        let failure = service
            .apply(&id, SettingChange::Pointer(PointerChange::MotionSync(true)))
            .unwrap_err();

        assert!(failure.refreshed_snapshot.is_some());
        assert_eq!(macro_reads(&service), 32);
    }

    #[test]
    fn a_profile_changed_on_the_mouse_syncs_its_macros_too() {
        let (service, id) = lamzu_service(|mock| {
            push_lamzu_reply(mock, atlantis::Command::ReadActiveProfile, &[1]);
            push_lamzu_pointer(mock, 0);
            push_lamzu_buttons(mock, [1, 8]);
            push_lamzu_empty_macros(mock);
        });

        let snapshot = service.sync_hardware_state(&id).unwrap().unwrap();

        assert_eq!(snapshot.profiles.unwrap().snapshot.active_slot.index(), 1);
        assert_eq!(macro_reads(&service), 32);
    }

    fn switch_to(service: &LiveHidService, id: &DeviceId, slot: u8) -> DeviceSnapshot {
        let change = SettingChange::Profile(ProfileSlot::new(slot));
        let (snapshot, failure) = service.apply_switch(id, vec![change]);
        assert!(failure.is_none(), "{failure:?}");
        snapshot.unwrap()
    }

    #[test]
    fn queued_switches_are_followed_by_one_full_read() {
        let (service, id) = lamzu_service(|mock| {
            push_lamzu_reply(mock, atlantis::Command::WriteActiveProfile, &[1]);
            push_lamzu_reply(mock, atlantis::Command::WriteActiveProfile, &[0]);
            push_lamzu_full_read(mock, 0, 1);
        });

        let first = switch_to(&service, &id, 1);
        assert!(first.is_unconfirmed);
        assert_eq!(first.profiles.unwrap().snapshot.active_slot.index(), 1);
        let second = switch_to(&service, &id, 0);
        assert!(second.is_unconfirmed);
        assert_eq!(sent_frames(&service).len(), 2, "writes only");

        let confirmed = service.read_back(&id).unwrap();
        assert!(!confirmed.is_unconfirmed);
        assert_eq!(confirmed.pointer.unwrap().snapshot.motion_sync, Some(true));
        assert_eq!(macro_reads(&service), 32);
        let sent = sent_frames(&service).len();
        service.read_back(&id).unwrap();
        assert_eq!(sent_frames(&service).len(), sent, "nothing is owed");
    }

    #[test]
    fn a_pointer_write_on_an_unconfirmed_device_reads_everything_back() {
        let (service, id) = lamzu_service(|mock| {
            push_lamzu_reply(mock, atlantis::Command::WriteActiveProfile, &[1]);
            push_lamzu_ack(mock, atlantis::flash::MOTION_SYNC, 1);
            push_lamzu_full_read(mock, 1, 1);
        });
        switch_to(&service, &id, 1);

        let snapshot = turn_on_motion_sync(&service, &id);

        assert!(!snapshot.is_unconfirmed);
        assert_eq!(macro_reads(&service), 32);
    }

    #[test]
    fn a_refused_switch_reads_everything_back_at_once() {
        let (service, id) = lamzu_service(|mock| {
            let mut refusal = atlantis::encode_request(
                atlantis::Command::WriteFlash,
                atlantis::flash::MOTION_SYNC,
                &atlantis::seal_field(&[1]),
            )
            .unwrap();
            refusal[2] = 1;
            refusal[16] = atlantis::compute_checksum(&refusal[..16]);
            mock.push_input_response(refusal.to_vec());
            push_lamzu_full_read(mock, 0, 0);
        });
        let change = SettingChange::Pointer(PointerChange::MotionSync(true));

        let (_, failure) = service.apply_switch(&id, vec![change]);

        let refreshed = failure.expect("refused").2.refreshed_snapshot.unwrap();
        assert!(!refreshed.is_unconfirmed);
        assert_eq!(macro_reads(&service), 32);
    }

    #[test]
    fn a_silent_read_back_does_not_delay_another_devices_switch() {
        let (stall, has_stalled, release) = Stall::new();
        let scripted = |descriptor: &HidDeviceDescriptor| {
            let mut mock = MockHidTransport::new(descriptor.clone());
            push_lamzu_reply(&mut mock, atlantis::Command::ReadFirmwareVersion, &[2, 0]);
            push_lamzu_full_read(&mut mock, 0, 0);
            push_lamzu_reply(&mut mock, atlantis::Command::WriteActiveProfile, &[1]);
            mock
        };
        let first = lamzu_descriptor();
        let second = other_lamzu_descriptor();
        let is_broken = Arc::new(AtomicBool::new(false));
        let broken = BrokenTransport {
            inner: scripted(&first),
            is_broken: Arc::clone(&is_broken),
            stall: Some(Arc::clone(&stall)),
        };
        let healthy = scripted(&second);
        let ports: Vec<Port> = vec![
            (first, Some(Box::new(broken))),
            (second, Some(Box::new(healthy))),
        ];
        let enumerator = Arc::new(PortEnumerator {
            ports: Mutex::new(ports),
            opened: Mutex::default(),
        });
        let service = LiveHidService::with_enumerator_and_mode(enumerator, false);
        let devices = service.refresh().unwrap();
        switch_to(&service, devices[0].id(), 1);
        is_broken.store(true, Ordering::SeqCst);

        std::thread::scope(|scope| {
            let reading = scope.spawn(|| service.read_back(devices[0].id()));
            has_stalled
                .recv_timeout(STALL_LIMIT)
                .expect("the first mouse is being read back");

            let switched = switch_to(&service, devices[1].id(), 1);

            assert!(
                !stall.has_timed_out(),
                "the switch waited for the other mouse's read"
            );
            assert!(switched.is_unconfirmed);
            drop(release);
            assert!(!reading.join().unwrap().unwrap().is_unconfirmed);
        });
    }

    /// How long a parked thread waits before giving up, so a failing test still ends.
    const STALL_LIMIT: Duration = Duration::from_secs(10);

    /// Parks threads until the test drops the release handle.
    struct Stall {
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
        has_timed_out: AtomicBool,
    }

    impl Stall {
        /// The stall, a signal that a thread has parked, and the release handle.
        fn new() -> (Arc<Self>, mpsc::Receiver<()>, mpsc::Sender<()>) {
            let (entered, has_entered) = mpsc::channel();
            let (release, released) = mpsc::channel();
            let stall = Self {
                entered,
                release: Mutex::new(released),
                has_timed_out: AtomicBool::new(false),
            };
            (Arc::new(stall), has_entered, release)
        }

        fn wait(&self) {
            if self.has_timed_out() {
                return;
            }
            let _ = self.entered.send(());
            let outcome = lock(&self.release).recv_timeout(STALL_LIMIT);
            if outcome == Err(mpsc::RecvTimeoutError::Timeout) {
                self.has_timed_out.store(true, Ordering::SeqCst);
            }
        }

        fn has_timed_out(&self) -> bool {
            self.has_timed_out.load(Ordering::SeqCst)
        }
    }

    /// A mouse that stops replying once `is_broken` is set: its reads park on `stall`, or
    /// without one fail as a disconnected handle does.
    struct BrokenTransport {
        inner: MockHidTransport,
        is_broken: Arc<AtomicBool>,
        stall: Option<Arc<Stall>>,
    }

    impl HidTransport for BrokenTransport {
        fn descriptor(&self) -> &HidDeviceDescriptor {
            self.inner.descriptor()
        }

        fn send_output_report(&mut self, report: &[u8]) -> TransportResult<usize> {
            self.inner.send_output_report(report)
        }

        fn read_input_report(
            &mut self,
            buf: &mut [u8],
            timeout: Duration,
        ) -> TransportResult<usize> {
            if !self.is_broken.load(Ordering::SeqCst) {
                return self.inner.read_input_report(buf, timeout);
            }
            let Some(stall) = &self.stall else {
                return Err(TransportError::Io(
                    "hidapi error: ReadFile: (0x0000048F) The device is not connected.".to_owned(),
                ));
            };
            stall.wait();
            Err(TransportError::Timeout { timeout_ms: 0 })
        }

        fn drain_input_reports(&mut self) -> TransportResult<usize> {
            self.inner.drain_input_reports()
        }

        fn send_feature_report(&mut self, report: &[u8]) -> TransportResult<()> {
            self.inner.send_feature_report(report)
        }

        fn get_feature_report(&mut self, buf: &mut [u8]) -> TransportResult<usize> {
            self.inner.get_feature_report(buf)
        }
    }

    type Port = (HidDeviceDescriptor, Option<Box<dyn HidTransport>>);

    /// One transport per interface, each handed out once.
    struct PortEnumerator {
        ports: Mutex<Vec<Port>>,
        opened: Mutex<Vec<String>>,
    }

    impl HidEnumerator for PortEnumerator {
        fn enumerate(&self) -> TransportResult<Vec<HidDeviceDescriptor>> {
            Ok(lock(&self.ports).iter().map(|(d, _)| d.clone()).collect())
        }

        fn open_path(
            &self,
            descriptor: &HidDeviceDescriptor,
        ) -> TransportResult<Box<dyn HidTransport>> {
            lock(&self.opened).push(descriptor.path.clone());
            lock(&self.ports)
                .iter_mut()
                .find(|(d, _)| d.path == descriptor.path)
                .and_then(|(_, transport)| transport.take())
                .ok_or_else(|| TransportError::OpenFailed {
                    path: descriptor.path.clone(),
                    reason: "unplugged".to_owned(),
                })
        }
    }

    struct TwoMice {
        service: LiveHidService,
        enumerator: Arc<PortEnumerator>,
        /// The mouse that breaks, then the one that keeps working.
        ids: [DeviceId; 2],
        is_broken: Arc<AtomicBool>,
    }

    /// Two live mice. The second also answers one motion sync write.
    fn two_mice(stall: Option<Arc<Stall>>) -> TwoMice {
        let first = lamzu_descriptor();
        let second = other_lamzu_descriptor();
        let scripted = |descriptor: &HidDeviceDescriptor| {
            let mut mock = MockHidTransport::new(descriptor.clone());
            push_lamzu_reply(&mut mock, atlantis::Command::ReadFirmwareVersion, &[2, 0]);
            push_lamzu_full_read(&mut mock, 0, 0);
            mock
        };
        let is_broken = Arc::new(AtomicBool::new(false));
        let broken = BrokenTransport {
            inner: scripted(&first),
            is_broken: Arc::clone(&is_broken),
            stall,
        };
        let mut healthy = scripted(&second);
        push_lamzu_ack(&mut healthy, atlantis::flash::MOTION_SYNC, 1);
        push_lamzu_reply(&mut healthy, atlantis::Command::ReadActiveProfile, &[0]);
        push_lamzu_pointer(&mut healthy, 1);

        let ports: Vec<Port> = vec![
            (first, Some(Box::new(broken))),
            (second, Some(Box::new(healthy))),
        ];
        let enumerator = Arc::new(PortEnumerator {
            ports: Mutex::new(ports),
            opened: Mutex::default(),
        });
        let service = LiveHidService::with_enumerator_and_mode(enumerator.clone(), false);
        let devices = service.refresh().unwrap();
        let ids = [devices[0].id().clone(), devices[1].id().clone()];
        lock(&enumerator.opened).clear();
        TwoMice {
            service,
            enumerator,
            ids,
            is_broken,
        }
    }

    #[test]
    fn a_silent_device_does_not_delay_a_write_to_another() {
        let (stall, has_stalled, release) = Stall::new();
        let mice = two_mice(Some(Arc::clone(&stall)));
        let [silent, other] = &mice.ids;
        mice.is_broken.store(true, Ordering::SeqCst);

        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| mice.service.read_battery(silent));
            has_stalled
                .recv_timeout(STALL_LIMIT)
                .expect("the first mouse is being read");

            let snapshot = turn_on_motion_sync(&mice.service, other);

            assert!(
                !stall.has_timed_out(),
                "the write waited for the silent mouse"
            );
            assert_eq!(snapshot.pointer.unwrap().snapshot.motion_sync, Some(true));
            // A refresh, which would replace the handle in use, has to wait.
            assert!(mice.service.bus.try_write().is_err());
            drop(release);
            assert!(waiting.join().unwrap().is_err());
        });
    }

    #[test]
    fn reconnect_waits_hold_no_shared_lock_and_leave_other_devices_alone() {
        let (stall, has_stalled, release) = Stall::new();
        let mut mice = two_mice(None);
        let backoff = Arc::clone(&stall);
        mice.service.backoff = Box::new(move |_| backoff.wait());
        let [unplugged, other] = &mice.ids;
        mice.is_broken.store(true, Ordering::SeqCst);

        std::thread::scope(|scope| {
            let reconnecting = scope.spawn(|| {
                let change = SettingChange::Pointer(PointerChange::MotionSync(true));
                mice.service.apply(unplugged, change)
            });
            has_stalled
                .recv_timeout(STALL_LIMIT)
                .expect("waiting between reconnect attempts");

            assert!(mice.service.state.try_lock().is_ok());
            turn_on_motion_sync(&mice.service, other);

            assert!(!stall.has_timed_out(), "the write waited for the reconnect");
            drop(release);
            assert!(reconnecting.join().unwrap().is_err());
        });

        let opened = lock(&mice.enumerator.opened);
        assert!(
            opened.iter().all(|path| *path == lamzu_descriptor().path),
            "{opened:?}"
        );
    }

    #[test]
    fn interfaces_are_listed_without_the_state_lock_and_never_go_back_in_time() {
        let (stall, has_stalled, release) = Stall::new();
        let enumerator = Arc::new(HotplugEnumerator::default());
        let service = LiveHidService::with_enumerator(enumerator.clone());
        service.refresh().unwrap();
        enumerator.attach(&[&lamzu_descriptor()]);
        *lock(&enumerator.stall_next) = Some(stall);

        std::thread::scope(|scope| {
            let listing = scope.spawn(|| service.changed_interfaces());
            has_stalled
                .recv_timeout(STALL_LIMIT)
                .expect("the scan is enumerating");
            assert!(service.state.try_lock().is_ok());

            // The mouse leaves and a refresh sees that before the older scan reports it.
            enumerator.attach(&[]);
            service.refresh().unwrap();
            drop(release);

            assert_eq!(listing.join().unwrap().unwrap(), None);
        });
    }

    #[test]
    fn identify_publishes_the_device_before_any_of_its_settings_are_read() {
        let desc = rs7_descriptor();
        let mut mock = MockHidTransport::new(desc.clone());
        push_rs7_open(&mut mock);
        push_rs7_snapshot(&mut mock, 120);
        let enumerator = Arc::new(ScriptedEnumerator::new(desc, vec![mock]));
        let service = LiveHidService::with_enumerator_and_mode(enumerator, false);
        let sent = || {
            service
                .packet_log()
                .iter()
                .filter(|e| e.direction == PacketDirection::HostToDevice)
                .count()
        };

        let mut published = Vec::new();
        let devices = service
            .identify(&mut |found| published.push(found.clone()))
            .unwrap();

        assert_eq!(published, devices);
        assert!(devices[0].is_loading);
        assert!(devices[0].capabilities.has_hall_effect());
        assert!(devices[0].hall_effect.is_none() && devices[0].keymap.is_none());
        let identification = sent();
        assert_eq!(identification, 3, "only the open queries so far");

        // Nothing is written to, or synced from, a device that hasn't been read.
        let id = devices[0].id().clone();
        let change = SettingChange::Actuation {
            target: ActuationTarget::AllKeys,
            point: TravelHundredthsMm::from_hundredths(150),
        };
        let refused = service.apply(&id, change.clone()).unwrap_err();
        assert!(refused.rejected_before_send, "{}", refused.error);
        let (_, failure) = service.apply_batch(&id, vec![change.clone(), change]);
        assert!(failure.expect("refused").2.rejected_before_send);
        assert!(service.sync_hardware_state(&id).unwrap().is_none());
        assert_eq!(sent(), identification);

        let loaded = service.load_device(&id).unwrap().unwrap();
        assert!(!loaded.is_loading);
        assert_eq!(loaded.warnings, []);
        assert!(loaded.hall_effect.is_some() && loaded.keymap.is_some());
        // A second request answers from what was read.
        let total = sent();
        assert_eq!(service.load_device(&id).unwrap().unwrap(), loaded);
        assert_eq!(sent(), total);
    }

    #[test]
    fn a_device_lost_during_its_full_read_ends_loaded_with_warnings() {
        let desc = rs7_descriptor();
        let mut mock = MockHidTransport::new(desc.clone());
        push_rs7_open(&mut mock);
        let lost: Box<dyn HidTransport> = Box::new(DisconnectAfterOpenTransport {
            inner: mock,
            remaining_ok_writes: 3,
        });
        let enumerator = Arc::new(BoxedScriptedEnumerator {
            descriptor: desc,
            transports: Mutex::new(VecDeque::from([Some(lost)])),
        });
        let service = LiveHidService::with_enumerator_and_mode(enumerator, false);
        let id = service.identify(&mut |_| {}).unwrap()[0].id().clone();

        let loaded = service.load_device(&id).unwrap().unwrap();

        assert!(!loaded.is_loading);
        assert!(has_disconnect_warning(&loaded), "{:?}", loaded.warnings);
        assert!(loaded.is_partial() && !loaded.has_preset_data());
    }

    #[test]
    fn a_silent_full_read_does_not_delay_another_devices() {
        let (stall, has_stalled, release) = Stall::new();
        let first = lamzu_descriptor();
        let second = other_lamzu_descriptor();
        let mut quiet = MockHidTransport::new(first.clone());
        push_lamzu_reply(&mut quiet, atlantis::Command::ReadFirmwareVersion, &[2, 0]);
        let is_broken = Arc::new(AtomicBool::new(false));
        let broken = BrokenTransport {
            inner: quiet,
            is_broken: Arc::clone(&is_broken),
            stall: Some(Arc::clone(&stall)),
        };
        let mut healthy = MockHidTransport::new(second.clone());
        push_lamzu_reply(
            &mut healthy,
            atlantis::Command::ReadFirmwareVersion,
            &[2, 0],
        );
        push_lamzu_full_read(&mut healthy, 0, 0);
        let ports: Vec<Port> = vec![
            (first, Some(Box::new(broken))),
            (second, Some(Box::new(healthy))),
        ];
        let enumerator = Arc::new(PortEnumerator {
            ports: Mutex::new(ports),
            opened: Mutex::default(),
        });
        let service = LiveHidService::with_enumerator_and_mode(enumerator, false);
        let devices = service.identify(&mut |_| {}).unwrap();
        is_broken.store(true, Ordering::SeqCst);

        std::thread::scope(|scope| {
            let silent = scope.spawn(|| service.load_device(devices[0].id()));
            has_stalled
                .recv_timeout(STALL_LIMIT)
                .expect("the first mouse is being read");

            let loaded = service.load_device(devices[1].id()).unwrap().unwrap();

            assert!(
                !stall.has_timed_out(),
                "the read waited for the silent mouse"
            );
            assert!(!loaded.is_loading && loaded.pointer.is_some());
            drop(release);
            assert!(!silent.join().unwrap().unwrap().unwrap().is_loading);
        });
    }

    #[test]
    fn each_device_counts_only_its_own_frames_in_one_ordered_log() {
        let shared = Arc::new(SequencedSink::new());
        let first = DeviceSink::new(Arc::clone(&shared));
        let second = DeviceSink::new(Arc::clone(&shared));
        let frame = PacketTraceEntry::new(
            0,
            "test",
            agnoperiph_transport::ReportKind::Output,
            PacketDirection::HostToDevice,
            PacketOutcome::Transmitted,
            vec![0],
        );

        first.record(frame.clone());
        second.record(frame.clone());
        first.record(frame);

        assert_eq!((first.recorded(), second.recorded()), (2, 1));
        let sequences: Vec<u64> = shared.log.snapshot().iter().map(|e| e.sequence).collect();
        assert_eq!(sequences, [1, 2, 3]);
    }
}
