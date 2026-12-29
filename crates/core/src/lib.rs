//! Brand-agnostic hardware abstraction traits, strongly typed validation models,
//! and capability discovery for AgnoPeriph.
//!
//! This crate is pure Rust with zero OS, `hidapi`, or UI dependencies.

#![forbid(unsafe_code)]

pub mod battery;
pub mod buttons;
pub mod device;
pub mod error;
pub mod hall_effect;
pub mod keyboard;
pub mod pointer;
pub mod profile;
pub mod registry;
pub mod rgb;

pub use battery::{BatteryMonitor, BatteryStatus, ChargingState};
pub use buttons::{
    ButtonAction, ButtonBinding, ButtonCapabilities, ButtonController, ButtonId, ButtonSnapshot,
    is_key_usage, key_label,
};
pub use device::{
    Capabilities, ConnectionKind, DeviceId, DeviceInfo, Peripheral, TransportProfile, VendorKind,
};
pub use error::{CoreError, CoreResult};
pub use hall_effect::{
    CalibrationStatus, DEFAULT_PAIR_TRIGGER_POINT, DksBinding, DksStageAction, DksTriggerDirection,
    HallEffectCapabilities, HallEffectKeyboard, HallEffectSnapshot, KeyHallEffectConfig, KeyIndex,
    KeyTravelSample, ModTapBinding, RapidSwitchPair, RapidTriggerConfig, SocdMode, SocdPair,
    ToggleKeyBinding, TravelHundredthsMm,
};
pub use keyboard::{
    KeyCode, KeyboardConfigCapabilities, KeyboardConfigController, KeyboardConfigSnapshot,
    KeymapCapabilities, KeymapController, KeymapSnapshot, MacroActionKind, MacroCapabilities,
    MacroController, MacroSlot, MacroStep, MouseButton,
};
pub use pointer::{
    DebounceMs, DpiStage, DpiValue, LiftOffDistance, PointerCapabilities, PointerDevice,
    PointerSnapshot, PollingRateHz,
};
pub use profile::{
    EXPORTED_PROFILE_SCHEMA_VERSION, ExportedHallEffectProfile, ExportedProfile,
    ProfileCapabilities, ProfileInfo, ProfileManager, ProfileMode, ProfileSlot, ProfileSnapshot,
};
pub use registry::{
    DeviceMatchRule, DeviceRegistry, DriverDescriptor, DriverMatch, HidMatchDescriptor,
};
pub use rgb::{
    Brightness, RgbCapabilities, RgbColor, RgbController, RgbDirection, RgbEffect, RgbEffectKind,
    RgbPresetInfo, RgbSnapshot, RgbZoneId, RgbZoneInfo, RgbZoneState,
};
