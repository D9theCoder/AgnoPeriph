//! Profile JSON export and import, backed by [`ExportedProfile`].
//!
//! Import never writes directly: a parsed file is validated against the selected device's
//! capabilities, previewed section by section, and its supported sections are staged as
//! unsaved edits.

use agnoperiph_core::{
    ExportedHallEffectProfile, ExportedProfile, KeyCode, KeyIndex, KeyboardConfigSnapshot,
    KeymapSnapshot, MacroSlot, TravelHundredthsMm,
};
use std::fmt::Write as _;

use crate::app::mm;
use crate::backend::{
    DeviceSnapshot, SettingChange, is_key_function_code, macro_bytes_used, validate_change,
};
use crate::draft::{DeviceDraft, ZoneDraft};
use crate::hall_effect_panel::snap_travel;
use crate::key_functions::KeyFunctions;

/// Builds an export of `device`'s values (already carrying any unsaved edits).
pub fn export_profile(device: &DeviceSnapshot, name: &str) -> ExportedProfile {
    let mut profile =
        ExportedProfile::new(name).with_device_hint(device.info.vendor, &device.info.model_name);
    if let Some(pointer) = &device.pointer {
        profile = profile.with_pointer(pointer.snapshot.clone());
    }
    if let Some(he) = &device.hall_effect {
        let mut section = ExportedHallEffectProfile::default();
        section.keys.clone_from(&he.snapshot.keys);
        if let Some(first) = he.snapshot.keys.first() {
            section.top_deadzone = first.top_deadzone;
            section.bottom_deadzone = first.bottom_deadzone;
        }
        section.socd_pairs.clone_from(&he.snapshot.socd_pairs);
        section
            .rapid_switch_pairs
            .clone_from(&he.snapshot.rapid_switch_pairs);
        section.dks_bindings.clone_from(&he.snapshot.dks_bindings);
        section.dks_keys = KeyFunctions::of(device).dks_keys;
        section
            .mod_tap_bindings
            .clone_from(&he.snapshot.mod_tap_bindings);
        section
            .toggle_bindings
            .clone_from(&he.snapshot.toggle_bindings);
        profile = profile.with_hall_effect(section);
    }
    if let Some(rgb) = &device.rgb {
        profile = profile.with_rgb_zones(rgb.snapshot.zones.clone());
    }
    if let Some(kc) = &device.keyboard_config {
        profile = profile.with_keyboard_config(kc.snapshot);
    }
    if let Some(buttons) = &device.buttons {
        profile = profile.with_buttons(buttons.snapshot.clone());
    }
    if let Some(keymap) = &device.keymap {
        profile = profile.with_keymap(keymap.snapshot.clone());
    }
    if let Some(macros) = &device.macros {
        profile = profile.with_macros(macros.slots.clone());
    }
    profile
}

/// Serializes an export as pretty JSON.
pub fn export_json(device: &DeviceSnapshot, name: &str) -> String {
    serde_json::to_string_pretty(&export_profile(device, name)).unwrap_or_default()
}

/// Suggested file name, e.g. `ATK RS7 - Default.json`.
pub fn export_file_name(device: &DeviceSnapshot, preset: Option<&str>) -> String {
    let raw = match preset {
        Some(preset) => format!("{} - {preset}", device.info.model_name),
        None => device.info.model_name.clone(),
    };
    let safe: String = raw
        .chars()
        .map(|c| if r#"<>:"/\|?*"#.contains(c) { '-' } else { c })
        .collect();
    format!("{safe}.json")
}

/// One section of an imported file and whether it loads on this device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportSection {
    pub name: &'static str,
    pub detail: String,
    pub loads: bool,
}

/// Parsed and validated import, as the preview dialog shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportPreview {
    pub file_name: String,
    pub profile: Option<ExportedProfile>,
    pub made_for: Option<String>,
    pub matches_model: bool,
    pub sections: Vec<ImportSection>,
    pub error: Option<String>,
}

impl ImportPreview {
    /// `true` when at least one section can be staged.
    pub fn can_import(&self) -> bool {
        self.error.is_none() && self.sections.iter().any(|s| s.loads)
    }

    pub fn parse(file_name: &str, text: &str, device: &DeviceSnapshot) -> Self {
        let mut preview = Self {
            file_name: file_name.to_owned(),
            profile: None,
            made_for: None,
            matches_model: true,
            sections: Vec::new(),
            error: None,
        };
        let profile: ExportedProfile = match serde_json::from_str(text) {
            Ok(profile) => profile,
            Err(err) => {
                preview.error = Some(format!("This file isn’t an AgnoPeriph profile ({err})."));
                return preview;
            }
        };
        preview.made_for.clone_from(&profile.model_name);
        preview.matches_model = is_made_for(&profile, device);

        if let Some(pointer) = &profile.pointer {
            let stages = pointer
                .dpi_stages
                .iter()
                .map(|s| s.x.value().to_string())
                .collect::<Vec<_>>()
                .join(" / ");
            preview.sections.push(ImportSection {
                name: "Sensor",
                detail: format!("{stages} DPI, {}", pointer.polling_rate),
                loads: device.pointer.is_some(),
            });
        }
        if let Some(buttons) = &profile.buttons {
            preview.sections.push(ImportSection {
                name: "Buttons",
                detail: format!("{} buttons", buttons.bindings.len()),
                loads: device.buttons.as_ref().is_some_and(|state| {
                    state
                        .capabilities
                        .changes_between(&state.snapshot, buttons)
                        .is_ok()
                }),
            });
        }
        if let Some(he) = &profile.hall_effect {
            let rt = he
                .keys
                .iter()
                .filter(|k| k.rapid_trigger.is_enabled())
                .count();
            let mut detail = format!("Actuation on {} keys, Rapid Trigger on {rt}", he.keys.len());
            if let (Some(top), Some(bottom)) = (he.top_deadzone, he.bottom_deadzone) {
                let _ = write!(detail, ", dead zones {} / {} mm", mm(top), mm(bottom));
            }
            preview.sections.push(ImportSection {
                name: "Triggers",
                detail,
                loads: device.hall_effect.is_some(),
            });
            preview
                .sections
                .extend(paired_keys_section(he, device, preview.matches_model));
        }
        if let Some(keymap) = &profile.keymap {
            let loads = preview.matches_model && has_same_shape(keymap, device);
            preview.sections.push(ImportSection {
                name: "Key bindings",
                detail: if loads {
                    format!("{} layers", keymap.layers.len())
                } else {
                    "Only for the keyboard model that they came from".to_owned()
                },
                loads,
            });
        }
        if let Some(slots) = &profile.macros {
            let count = slots.iter().filter(|s| !s.steps.is_empty()).count();
            let noun = if count == 1 { "macro" } else { "macros" };
            let loads = importable_macros(slots, device).is_some();
            preview.sections.push(ImportSection {
                name: "Macros",
                detail: if loads {
                    format!("{count} {noun}, in place of those on the device")
                } else {
                    format!("{count} {noun} that this device can’t hold")
                },
                loads,
            });
        }
        if !profile.rgb_zones.is_empty() {
            let supported = device.rgb.as_ref().is_some_and(|rgb| {
                profile
                    .rgb_zones
                    .iter()
                    .any(|z| rgb.capabilities.zones.iter().any(|info| info.id == z.zone))
            });
            preview.sections.push(ImportSection {
                name: "Lighting",
                detail: format!("{} zones", profile.rgb_zones.len()),
                loads: supported,
            });
        }
        if profile.keyboard_config.is_some() {
            preview.sections.push(ImportSection {
                name: "Keyboard settings",
                detail: "Layout, key conflict and polling options".to_owned(),
                loads: device.keyboard_config.is_some(),
            });
        }

        let validated = profile.validate(
            device.pointer.as_ref().map(|p| &p.capabilities),
            device.hall_effect.as_ref().map(|h| &h.capabilities),
            device.rgb.as_ref().map(|r| &r.capabilities),
            device.keyboard_config.as_ref().map(|k| &k.capabilities),
        );
        preview.error = match validated {
            Err(agnoperiph_core::CoreError::UnsupportedCapability(_)) => Some(format!(
                "{} doesn’t support the settings in this file.",
                device.info.model_name
            )),
            Err(err) => Some(format!(
                "This profile doesn’t fit {}: {err}.",
                device.info.model_name
            )),
            Ok(()) if !preview.sections.iter().any(|s| s.loads) => Some(format!(
                "Nothing in this file applies to {}.",
                device.info.model_name
            )),
            Ok(()) => None,
        };
        preview.profile = Some(profile);
        preview
    }
}

fn is_made_for(profile: &ExportedProfile, device: &DeviceSnapshot) -> bool {
    profile
        .model_name
        .as_deref()
        .is_none_or(|model| model == device.info.model_name)
}

/// Whether the file describes the paired keys, so that they replace those on the keyboard. A
/// short file written by hand with no keys and no pairs says nothing about them.
fn holds_key_functions(he: &ExportedHallEffectProfile) -> bool {
    !he.keys.is_empty() || file_functions(he).count() > 0
}

fn file_functions(he: &ExportedHallEffectProfile) -> KeyFunctions {
    KeyFunctions {
        socd_pairs: he.socd_pairs.clone(),
        rapid_switch_pairs: he.rapid_switch_pairs.clone(),
        dks_bindings: he.dks_bindings.clone(),
        dks_keys: he.dks_keys.clone(),
        mod_tap_bindings: he.mod_tap_bindings.clone(),
        toggle_bindings: he.toggle_bindings.clone(),
    }
}

fn paired_keys_section(
    he: &ExportedHallEffectProfile,
    device: &DeviceSnapshot,
    matches_model: bool,
) -> Option<ImportSection> {
    if !holds_key_functions(he) {
        return None;
    }
    let functions = file_functions(he);
    let held = KeyFunctions::of(device).count();
    if functions.count() == 0 && held == 0 {
        return None;
    }
    let loads = device.hall_effect.is_some() && matches_model;
    let detail = if !loads {
        format!(
            "{}, only for the keyboard model that they came from",
            functions.summary()
        )
    } else if functions.count() == 0 {
        format!("None. The {held} on the keyboard are removed.")
    } else {
        functions.summary()
    };
    Some(ImportSection {
        name: "Paired keys",
        detail,
        loads,
    })
}

fn has_same_shape(keymap: &KeymapSnapshot, device: &DeviceSnapshot) -> bool {
    device.keymap.as_ref().is_some_and(|state| {
        let held = &state.snapshot.layers;
        keymap.layers.len() == held.len()
            && keymap
                .layers
                .iter()
                .zip(held)
                .all(|(file, held)| file.len() == held.len())
    })
}

/// The file's macros in the device's slots, or `None` when the device can't hold them. Slots
/// that only the vendor's software can edit stay as they are.
fn importable_macros(slots: &[MacroSlot], device: &DeviceSnapshot) -> Option<Vec<MacroSlot>> {
    let state = device.macros.as_ref()?;
    let merged: Vec<MacroSlot> = state
        .slots
        .iter()
        .map(|held| {
            let incoming = slots.iter().find(|slot| slot.index == held.index);
            match incoming {
                Some(slot) if !held.is_readonly && !slot.is_readonly => slot.clone(),
                _ => held.clone(),
            }
        })
        .collect();
    let fits = slots
        .iter()
        .filter(|slot| !slot.steps.is_empty())
        .all(|slot| state.slots.iter().any(|held| held.index == slot.index))
        && macro_bytes_used(&device.info, &merged)
            .is_none_or(|used| used <= usize::from(state.capabilities.max_buffer_bytes));
    (fits && validate_change(device, &SettingChange::Macros(merged.clone())).is_ok())
        .then_some(merged)
}

/// Stages every supported section of `profile` onto `draft` for `device` (raw values).
///
/// `own_code` gives what a key sends without its DKS, Mod-tap or Toggle function.
pub(crate) fn stage_import(
    profile: &ExportedProfile,
    device: &DeviceSnapshot,
    own_code: &dyn Fn(KeyIndex) -> Option<KeyCode>,
    draft: &mut DeviceDraft,
) {
    if let (Some(pointer), Some(state)) = (&profile.pointer, &device.pointer) {
        draft.pointer.stage(pointer, state);
    }
    if let (Some(buttons), Some(state)) = (&profile.buttons, &device.buttons)
        && let Ok(changes) = state.capabilities.changes_between(&state.snapshot, buttons)
    {
        draft.buttons = changes
            .into_iter()
            .map(|change| (change.button, change.action))
            .collect();
    }
    if let (Some(he), Some(state)) = (&profile.hall_effect, &device.hall_effect) {
        let keys = &state.snapshot.keys;
        for config in &he.keys {
            if keys.iter().any(|k| k.key == config.key) {
                draft.actuation.insert(config.key, config.actuation);
                if state.capabilities.has_rapid_trigger() {
                    draft.rapid_trigger.insert(config.key, config.rapid_trigger);
                }
            }
        }
        if he.keys.is_empty()
            && let Some(point) = he.global_actuation
        {
            for key in keys {
                draft.actuation.insert(key.key, point);
            }
        }
        if let (Some(top), Some(bottom)) = (he.top_deadzone, he.bottom_deadzone) {
            let clamp = |v: TravelHundredthsMm| {
                snap_travel(
                    i32::from(v.as_hundredths()),
                    TravelHundredthsMm::from_hundredths(0),
                    TravelHundredthsMm::from_hundredths(100),
                    TravelHundredthsMm::from_hundredths(1),
                )
            };
            draft.deadzones = Some((clamp(top), clamp(bottom)));
        }
    }
    let matches_model = is_made_for(profile, device);
    if let Some(keymap) = &profile.keymap
        && matches_model
        && has_same_shape(keymap, device)
    {
        for (layer, codes) in (0u8..).zip(&keymap.layers) {
            for (key, code) in (0u16..).zip(codes) {
                draft.keymap.insert((layer, KeyIndex::new(key)), *code);
            }
        }
    }
    if let Some(he) = &profile.hall_effect
        && matches_model
        && holds_key_functions(he)
    {
        let functions = file_functions(he);
        // Files from older versions have no key bindings, so a key that loses its function
        // goes back to what it sent before.
        for change in functions.clearing_changes(device, own_code) {
            if let SettingChange::KeyBinding { layer, key, code } = change
                && !is_key_function_code(code)
            {
                draft.keymap.entry((layer, key)).or_insert(code);
            }
        }
        draft.key_functions = Some(functions);
    }
    if let Some(slots) = &profile.macros {
        draft.macros = importable_macros(slots, device);
    }
    if let Some(rgb) = &device.rgb {
        for zone in &profile.rgb_zones {
            if rgb
                .capabilities
                .zones
                .iter()
                .any(|info| info.id == zone.zone)
            {
                draft.rgb.insert(
                    zone.zone.value(),
                    ZoneDraft {
                        effect: zone.effect,
                        brightness: zone.brightness,
                    },
                );
            }
        }
    }
    if let (Some(cfg), Some(state)) = (profile.keyboard_config, &device.keyboard_config) {
        draft.keyboard_config = Some(merge_config(cfg, state.snapshot, &state.capabilities));
    }
    draft.normalize(device);
}

/// Takes `incoming` values only for options the keyboard supports.
fn merge_config(
    incoming: KeyboardConfigSnapshot,
    current: KeyboardConfigSnapshot,
    caps: &agnoperiph_core::KeyboardConfigCapabilities,
) -> KeyboardConfigSnapshot {
    let mut out = current;
    let pick = |supported: bool, new: bool, old: bool| if supported { new } else { old };
    out.mac_mode = pick(caps.supports_mac_mode, incoming.mac_mode, current.mac_mode);
    out.exchange_wasd = pick(
        caps.supports_wasd_swap,
        incoming.exchange_wasd,
        current.exchange_wasd,
    );
    out.win_lock = pick(caps.supports_win_lock, incoming.win_lock, current.win_lock);
    out.six_key_rollover = pick(
        caps.supports_six_key_rollover,
        incoming.six_key_rollover,
        current.six_key_rollover,
    );
    out.anti_accidental_touch = pick(
        caps.supports_anti_accidental_touch,
        incoming.anti_accidental_touch,
        current.anti_accidental_touch,
    );
    out.extreme_mode = pick(
        caps.supports_extreme_mode,
        incoming.extreme_mode,
        current.extreme_mode,
    );
    out.fn_inversion = pick(
        caps.supports_fn_inversion,
        incoming.fn_inversion,
        current.fn_inversion,
    );
    out.game_mode = pick(
        caps.supports_game_mode,
        incoming.game_mode,
        current.game_mode,
    );
    if caps
        .supported_polling_rates
        .contains(&incoming.polling_rate)
    {
        out.polling_rate = incoming.polling_rate;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{
        MOCK_KEYBOARD_ID, MOCK_MOUSE_ID, MockPeripheralService, PeripheralService,
    };
    use agnoperiph_core::{ButtonAction, ButtonBinding, ButtonId, DeviceId};

    fn device(id: &str) -> DeviceSnapshot {
        MockPeripheralService::new()
            .refresh()
            .unwrap()
            .into_iter()
            .find(|d| d.id() == &DeviceId::new(id))
            .unwrap()
    }

    #[test]
    fn export_round_trips_into_an_importable_preview() {
        let kb = device(MOCK_KEYBOARD_ID);
        let json = export_json(&kb, "Scrim night");
        let preview = ImportPreview::parse("scrim.json", &json, &kb);
        assert!(preview.can_import(), "{:?}", preview.error);
        assert!(preview.matches_model);
        assert!(
            preview
                .sections
                .iter()
                .any(|s| s.name == "Triggers" && s.loads)
        );

        // Importing the device's own values stages nothing.
        let mut draft = DeviceDraft::default();
        stage_import(
            preview.profile.as_ref().unwrap(),
            &kb,
            &|_| None,
            &mut draft,
        );
        assert!(draft.is_empty());
    }

    #[test]
    fn mouse_profile_is_refused_on_a_keyboard() {
        let kb = device(MOCK_KEYBOARD_ID);
        let mouse = device(MOCK_MOUSE_ID);
        let json = export_json(&mouse, "Atlantis FPS");
        let preview = ImportPreview::parse("atlantis-fps.json", &json, &kb);
        assert!(!preview.can_import());
        assert!(!preview.matches_model);
        assert!(preview.error.unwrap().contains("doesn’t support"));
    }

    #[test]
    fn invalid_json_and_wrong_schema_are_reported() {
        let kb = device(MOCK_KEYBOARD_ID);
        let preview = ImportPreview::parse("notes.json", "{ not json", &kb);
        assert!(
            preview
                .error
                .unwrap()
                .contains("isn’t an AgnoPeriph profile")
        );

        let mut value: serde_json::Value = serde_json::from_str(&export_json(&kb, "Old")).unwrap();
        value["schema_version"] = serde_json::json!(99);
        let preview = ImportPreview::parse("old.json", &value.to_string(), &kb);
        assert!(preview.error.unwrap().contains("schema_version"));
    }

    #[test]
    fn edited_values_stage_as_unsaved_changes() {
        let kb = device(MOCK_KEYBOARD_ID);
        let mut value: serde_json::Value =
            serde_json::from_str(&export_json(&kb, "Edited")).unwrap();
        value["hall_effect"]["keys"][0]["actuation"] = serde_json::json!(80);
        let preview = ImportPreview::parse("edited.json", &value.to_string(), &kb);
        assert!(preview.can_import(), "{:?}", preview.error);
        let mut draft = DeviceDraft::default();
        stage_import(
            preview.profile.as_ref().unwrap(),
            &kb,
            &|_| None,
            &mut draft,
        );
        assert_eq!(draft.actuation.len(), 1);
    }

    fn section<'a>(preview: &'a ImportPreview, name: &str) -> &'a ImportSection {
        preview.sections.iter().find(|s| s.name == name).unwrap()
    }

    #[test]
    fn a_file_without_the_new_parts_still_imports() {
        let kb = device(MOCK_KEYBOARD_ID);
        let mut value: serde_json::Value = serde_json::from_str(&export_json(&kb, "Old")).unwrap();
        let file = value.as_object_mut().unwrap();
        for part in ["keymap", "macros", "buttons"] {
            file.remove(part);
        }
        file["hall_effect"]
            .as_object_mut()
            .unwrap()
            .remove("dks_keys");
        let preview = ImportPreview::parse("old.json", &value.to_string(), &kb);
        assert!(preview.can_import(), "{:?}", preview.error);
        assert!(preview.sections.iter().all(|s| s.name != "Key bindings"));
    }

    #[test]
    fn key_bindings_only_load_on_the_same_model() {
        let kb = device(MOCK_KEYBOARD_ID);
        let mut profile = export_profile(&kb, "Other");
        profile.model_name = Some("Another keyboard".to_owned());
        profile.keymap.as_mut().unwrap().layers[0][3] = KeyCode::new(0, 0x05);
        profile.hall_effect.as_mut().unwrap().socd_pairs.clear();
        let json = serde_json::to_string(&profile).unwrap();
        let preview = ImportPreview::parse("other.json", &json, &kb);
        assert!(section(&preview, "Triggers").loads);
        assert!(!section(&preview, "Key bindings").loads);
        assert!(!section(&preview, "Paired keys").loads);
        let mut draft = DeviceDraft::default();
        stage_import(&profile, &kb, &|_| None, &mut draft);
        assert!(draft.keymap.is_empty());
        assert!(draft.key_functions.is_none());
    }

    #[test]
    fn a_file_cannot_take_away_the_last_left_click() {
        let mouse = device(MOCK_MOUSE_ID);
        let mut profile = export_profile(&mouse, "Buttons");
        let parse = |profile: &ExportedProfile| {
            let json = serde_json::to_string(profile).unwrap();
            ImportPreview::parse("buttons.json", &json, &mouse)
        };
        // A button that this mouse lacks is skipped.
        let buttons = profile.buttons.as_mut().unwrap();
        buttons.bindings.push(ButtonBinding::new(
            ButtonId::RightFront,
            ButtonAction::Disabled,
        ));
        assert!(section(&parse(&profile), "Buttons").loads);
        let mut draft = DeviceDraft::default();
        stage_import(&profile, &mouse, &|_| None, &mut draft);
        assert!(draft.is_empty());

        let buttons = profile.buttons.as_mut().unwrap();
        buttons.set(ButtonId::Left, ButtonAction::Disabled);
        assert!(!section(&parse(&profile), "Buttons").loads);
        stage_import(&profile, &mouse, &|_| None, &mut draft);
        assert!(draft.is_empty());
    }

    #[test]
    fn file_names_drop_reserved_characters() {
        let kb = device(MOCK_KEYBOARD_ID);
        let name = export_file_name(&kb, Some("FPS/Gaming"));
        assert!(name.ends_with("FPS-Gaming.json"));
    }
}
