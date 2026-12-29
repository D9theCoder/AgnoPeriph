//! Export and import of the profile files that the app also reads and writes.

use std::fs;
use std::path::Path;

use agnoperiph_core::{
    CoreResult, ExportedHallEffectProfile, ExportedProfile, HallEffectKeyboard, KeyCode, KeyIndex,
    KeyboardConfigController, KeymapSnapshot, MacroSlot, Peripheral, PointerCapabilities,
    PointerDevice, PointerSnapshot, RgbController,
};
use anyhow::{Context, Result, bail};

use crate::settings;

/// Key codes that hand a key to a DKS slot: class `0x7E`, id `5 + slot`.
const DKS_KEY_CLASS: u8 = 0x7E;
const DKS_KEY_ID_BASE: u8 = 5;

/// Reads every setting that a profile file can hold.
pub fn collect(peripheral: &mut dyn Peripheral, name: Option<&str>) -> Result<ExportedProfile> {
    let info = peripheral.info().clone();
    let mut profile = ExportedProfile::new(name.unwrap_or(&info.model_name))
        .with_device_hint(info.vendor, &info.model_name);
    if let Some(pointer) = peripheral.as_pointer_mut() {
        profile = profile.with_pointer(pointer.read_pointer_state()?);
    }
    if let Some(buttons) = peripheral.as_buttons_mut() {
        profile = profile.with_buttons(buttons.read_buttons()?);
    }
    if let Some(keymap) = peripheral.as_keymap_mut() {
        profile = profile.with_keymap(keymap.read_keymap()?);
    }
    if peripheral.as_hall_effect().is_some() {
        let base_layer = profile
            .keymap
            .as_ref()
            .and_then(|keymap| keymap.layers.first());
        let section = read_hall_effect(peripheral, base_layer)?;
        profile = profile.with_hall_effect(section);
    }
    if let Some(rgb) = peripheral.as_rgb_mut() {
        profile = profile.with_rgb_zones(rgb.read_rgb_state()?.zones);
    }
    if let Some(macros) = peripheral.as_macros_mut() {
        profile = profile.with_macros(macros.read_macros()?);
    }
    if let Some(config) = peripheral.as_keyboard_config_mut() {
        profile = profile.with_keyboard_config(config.read_keyboard_config()?);
    }
    Ok(profile)
}

fn read_hall_effect(
    peripheral: &mut dyn Peripheral,
    base_layer: Option<&Vec<KeyCode>>,
) -> Result<ExportedHallEffectProfile> {
    let he = peripheral
        .as_hall_effect_mut()
        .context("the keyboard has no Hall Effect settings")?;
    let state = he.read_hall_effect_state()?;
    let mut section = ExportedHallEffectProfile::default();
    if let Some(first) = state.keys.first() {
        section.top_deadzone = first.top_deadzone;
        section.bottom_deadzone = first.bottom_deadzone;
    }
    if let Some(layer) = base_layer {
        (section.mod_tap_bindings, section.toggle_bindings) = he.read_tap_dance_bindings(layer)?;
        for binding in &state.dks_bindings {
            let slot = binding.key.value();
            let code = u8::try_from(slot)
                .map(|slot| KeyCode::new(DKS_KEY_CLASS, DKS_KEY_ID_BASE.saturating_add(slot)));
            if let Some(key) = code
                .ok()
                .and_then(|code| layer.iter().position(|bound| *bound == code))
                .and_then(|key| u16::try_from(key).ok())
            {
                section.dks_keys.insert(slot, KeyIndex::new(key));
            }
        }
    }
    section.keys = state.keys;
    section.socd_pairs = state.socd_pairs;
    section.rapid_switch_pairs = state.rapid_switch_pairs;
    section.dks_bindings = state.dks_bindings;
    Ok(section)
}

pub fn export(
    peripheral: &mut dyn Peripheral,
    name: Option<&str>,
    output: Option<&Path>,
) -> Result<()> {
    let json = serde_json::to_string_pretty(&collect(peripheral, name)?)?;
    let Some(path) = output else {
        println!("{json}");
        return Ok(());
    };
    fs::write(path, json).with_context(|| format!("couldn't write {}", path.display()))?;
    eprintln!("Exported to {}.", path.display());
    Ok(())
}

pub fn read(path: &Path) -> Result<ExportedProfile> {
    let text =
        fs::read_to_string(path).with_context(|| format!("couldn't read {}", path.display()))?;
    serde_json::from_str(&text)
        .with_context(|| format!("{} is not an AgnoPeriph profile", path.display()))
}

/// Writes every section of `profile` that the device supports, and returns their names.
///
/// The whole file is checked first, so a file for another device fails before any write.
pub fn import(
    peripheral: &mut dyn Peripheral,
    profile: &ExportedProfile,
    dry_run: bool,
) -> Result<Vec<&'static str>> {
    let pointer_caps = peripheral
        .as_pointer()
        .map(PointerDevice::pointer_capabilities);
    let he_caps = peripheral
        .as_hall_effect()
        .map(HallEffectKeyboard::hall_effect_capabilities);
    let rgb_caps = peripheral.as_rgb().map(RgbController::rgb_capabilities);
    let config_caps = peripheral
        .as_keyboard_config()
        .map(KeyboardConfigController::keyboard_config_capabilities);
    profile.validate(
        pointer_caps.as_ref(),
        he_caps.as_ref(),
        rgb_caps.as_ref(),
        config_caps.as_ref(),
    )?;
    let model = peripheral.info().model_name.clone();
    let is_same_model = profile
        .model_name
        .as_ref()
        .is_none_or(|made| *made == model);
    if !is_same_model && (profile.hall_effect.is_some() || profile.keymap.is_some()) {
        bail!(
            "this file is for {}, and keyboard settings only fit the same model",
            profile.model_name.as_deref().unwrap_or("another device")
        );
    }

    if let (Some(buttons), Some(controller)) = (&profile.buttons, peripheral.as_buttons_mut()) {
        let current = controller.read_buttons()?;
        controller
            .button_capabilities()
            .changes_between(&current, buttons)?;
    }
    if let (Some(wanted), Some(controller)) = (&profile.keymap, peripheral.as_keymap_mut()) {
        let shape =
            |keymap: &KeymapSnapshot| keymap.layers.iter().map(Vec::len).collect::<Vec<_>>();
        if shape(&controller.read_keymap()?) != shape(wanted) {
            bail!("the key bindings in this file are for another keyboard layout");
        }
    }

    let mut written = Vec::new();
    if let (Some(wanted), Some(caps)) = (&profile.pointer, &pointer_caps) {
        let wanted = wanted.clone().limited_to(caps);
        let pointer = peripheral
            .as_pointer_mut()
            .context("the mouse's sensor settings are not available")?;
        write_pointer(pointer, &wanted, caps)?;
        written.push("sensor");
    }
    if let Some(buttons) = &profile.buttons
        && let Some(controller) = peripheral.as_buttons_mut()
    {
        let current = controller.read_buttons()?;
        let caps = controller.button_capabilities();
        for change in caps.changes_between(&current, buttons)? {
            controller.set_button(change.button, change.action)?;
        }
        written.push("buttons");
    }
    if let Some(section) = &profile.hall_effect {
        write_hall_effect(peripheral, section, profile.keymap.as_ref())?;
        written.push("triggers and paired keys");
    }
    if let Some(keymap) = &profile.keymap
        && write_keymap(peripheral, keymap, dry_run)?
    {
        written.push("key bindings");
    }
    if let Some(slots) = &profile.macros
        && let Some(macros) = peripheral.as_macros_mut()
    {
        let held = macros.read_macros()?;
        let merged = merge_macros(&held, slots);
        if merged != held {
            macros.write_macros(&merged)?;
        }
        written.push("macros");
    }
    let mut zones = 0;
    for zone in &profile.rgb_zones {
        zones += usize::from(settings::apply_zone(
            peripheral,
            zone.zone,
            zone.effect,
            zone.brightness,
        )?);
    }
    if zones > 0 {
        written.push("lighting");
    }
    if let Some(config) = &profile.keyboard_config
        && let Some(controller) = peripheral.as_keyboard_config_mut()
        && is_same_model
    {
        // A new polling rate restarts the USB connection, so this goes last.
        if controller.read_keyboard_config()? != *config {
            controller.set_keyboard_config(config)?;
        }
        written.push("keyboard settings");
    }
    Ok(written)
}

fn write_pointer(
    pointer: &mut dyn PointerDevice,
    wanted: &PointerSnapshot,
    caps: &PointerCapabilities,
) -> CoreResult<()> {
    let current = pointer.read_pointer_state()?;
    let mut stages = wanted.dpi_stages.clone();
    for stage in &mut stages {
        // The light colour of a stage belongs to the mouse, not to the profile.
        stage.indicator_color = current
            .dpi_stages
            .iter()
            .find(|own| own.index == stage.index)
            .and_then(|own| own.indicator_color);
    }
    if stages != current.dpi_stages || wanted.active_dpi_stage != current.active_dpi_stage {
        pointer.set_dpi_stages(&stages, wanted.active_dpi_stage)?;
    }
    if let Some(lod) = wanted.lod.filter(|_| wanted.lod != current.lod) {
        pointer.set_lod(lod)?;
    }
    if let Some(ms) = wanted
        .debounce_ms
        .filter(|_| wanted.debounce_ms != current.debounce_ms)
    {
        pointer.set_debounce_ms(ms)?;
    }
    if let Some(on) = wanted
        .motion_sync
        .filter(|_| wanted.motion_sync != current.motion_sync)
    {
        pointer.set_motion_sync(on)?;
    }
    if let Some(on) = wanted
        .angle_snapping
        .filter(|_| wanted.angle_snapping != current.angle_snapping)
    {
        pointer.set_angle_snapping(on)?;
    }
    if let Some(on) = wanted
        .ripple_control
        .filter(|_| wanted.ripple_control != current.ripple_control)
    {
        pointer.set_ripple_control(on)?;
    }
    if let Some(seconds) = wanted
        .sleep_timeout_s
        .filter(|_| wanted.sleep_timeout_s != current.sleep_timeout_s)
    {
        pointer.set_sleep_timeout(seconds)?;
    }
    if let Some(degrees) = wanted
        .angle_tuning_deg
        .filter(|_| wanted.angle_tuning_deg != current.angle_tuning_deg)
    {
        pointer.set_angle_tuning(degrees)?;
    }
    if wanted.polling_rate != current.polling_rate
        && caps.supported_polling_rates.contains(&wanted.polling_rate)
    {
        pointer.set_polling_rate(wanted.polling_rate)?;
    }
    Ok(())
}

/// `wanted`, with the paired keys of the keyboard when the file does not mention any.
fn with_unmentioned_functions(
    wanted: &ExportedHallEffectProfile,
    current: &ExportedHallEffectProfile,
) -> ExportedHallEffectProfile {
    let mut target = wanted.clone();
    let has_functions = !(wanted.socd_pairs.is_empty()
        && wanted.rapid_switch_pairs.is_empty()
        && wanted.dks_bindings.is_empty()
        && wanted.mod_tap_bindings.is_empty()
        && wanted.toggle_bindings.is_empty());
    if wanted.keys.is_empty() && !has_functions {
        // A short file written by hand says nothing about the paired keys, so they stay.
        target.socd_pairs.clone_from(&current.socd_pairs);
        target
            .rapid_switch_pairs
            .clone_from(&current.rapid_switch_pairs);
        target.dks_bindings.clone_from(&current.dks_bindings);
        target
            .mod_tap_bindings
            .clone_from(&current.mod_tap_bindings);
        target.toggle_bindings.clone_from(&current.toggle_bindings);
    }
    target
}

fn write_travel(
    he: &mut dyn HallEffectKeyboard,
    current: &ExportedHallEffectProfile,
    wanted: &ExportedHallEffectProfile,
) -> CoreResult<()> {
    if let (Some(top), Some(bottom)) = (wanted.top_deadzone, wanted.bottom_deadzone)
        && (current.top_deadzone, current.bottom_deadzone) != (Some(top), Some(bottom))
    {
        he.set_deadzones(top, bottom)?;
    }
    if wanted.keys.is_empty()
        && let Some(point) = wanted.global_actuation
    {
        he.set_global_actuation(point)?;
    }
    let has_rapid_trigger = he.hall_effect_capabilities().has_rapid_trigger();
    for config in &wanted.keys {
        let held = current.keys.iter().find(|held| held.key == config.key);
        let Some(held) = held else { continue };
        if held.actuation != config.actuation {
            he.set_key_actuation(config.key, config.actuation)?;
        }
        if has_rapid_trigger && held.rapid_trigger != config.rapid_trigger {
            he.set_rapid_trigger(config.key, config.rapid_trigger)?;
        }
    }
    Ok(())
}

/// Replaces the travel settings and all paired keys. Old functions go first, so that no key
/// ever has two.
fn write_hall_effect(
    peripheral: &mut dyn Peripheral,
    wanted: &ExportedHallEffectProfile,
    keymap: Option<&KeymapSnapshot>,
) -> Result<()> {
    let base_layer = match peripheral.as_keymap_mut() {
        Some(controller) => controller.read_keymap()?.layers.into_iter().next(),
        None => None,
    };
    let current = read_hall_effect(peripheral, base_layer.as_ref())?;
    let target = with_unmentioned_functions(wanted, &current);
    let wanted = &target;
    let stale_dks: Vec<_> = current
        .dks_bindings
        .iter()
        .filter(|binding| !wanted.dks_bindings.contains(binding))
        .collect();
    let stale_mod_taps: Vec<_> = current
        .mod_tap_bindings
        .iter()
        .filter(|binding| !wanted.mod_tap_bindings.contains(binding))
        .collect();
    let stale_toggles: Vec<_> = current
        .toggle_bindings
        .iter()
        .filter(|binding| !wanted.toggle_bindings.contains(binding))
        .collect();
    let frees_keys =
        !stale_dks.is_empty() || !stale_mod_taps.is_empty() || !stale_toggles.is_empty();
    if frees_keys && keymap.is_none() {
        bail!(
            "this file has no key bindings, so the keys that lose a DKS, Mod-tap or Toggle function would send nothing; import it in the app instead"
        );
    }

    let he = peripheral
        .as_hall_effect_mut()
        .context("this device has no Hall Effect settings")?;
    if current.socd_pairs != wanted.socd_pairs && !current.socd_pairs.is_empty() {
        he.set_socd_pairs(&[])?;
    }
    if current.rapid_switch_pairs != wanted.rapid_switch_pairs
        && !current.rapid_switch_pairs.is_empty()
    {
        he.set_rapid_switch_pairs(&[])?;
    }
    for binding in stale_dks {
        he.clear_dks_binding(binding.key)?;
    }
    for binding in stale_mod_taps {
        he.clear_mod_tap_binding(binding.slot, binding.key)?;
    }
    for binding in stale_toggles {
        he.clear_toggle_binding(binding.slot, binding.key)?;
    }

    write_travel(he, &current, wanted)?;

    if current.socd_pairs != wanted.socd_pairs && !wanted.socd_pairs.is_empty() {
        he.set_socd_pairs(&wanted.socd_pairs)?;
    }
    if current.rapid_switch_pairs != wanted.rapid_switch_pairs
        && !wanted.rapid_switch_pairs.is_empty()
    {
        he.set_rapid_switch_pairs(&wanted.rapid_switch_pairs)?;
    }
    for binding in &wanted.dks_bindings {
        if !current.dks_bindings.contains(binding) {
            he.set_dks_binding(binding.clone())?;
        }
    }
    for binding in &wanted.mod_tap_bindings {
        if !current.mod_tap_bindings.contains(binding) {
            he.set_mod_tap_binding(*binding)?;
        }
    }
    for binding in &wanted.toggle_bindings {
        if !current.toggle_bindings.contains(binding) {
            he.set_toggle_binding(*binding)?;
        }
    }
    Ok(())
}

/// Writes the key bindings that differ. Returns `false` when the device has none.
fn write_keymap(
    peripheral: &mut dyn Peripheral,
    wanted: &KeymapSnapshot,
    dry_run: bool,
) -> Result<bool> {
    let Some(controller) = peripheral.as_keymap_mut() else {
        return Ok(false);
    };
    let held = controller.read_keymap()?;
    let mut count = 0_usize;
    for (layer, (wanted, held)) in (0u8..).zip(wanted.layers.iter().zip(&held.layers)) {
        for (key, (code, _)) in (0u16..)
            .zip(wanted.iter().zip(held))
            .filter(|(_, (code, held))| code != held)
        {
            controller.set_key_binding(layer, KeyIndex::new(key), *code)?;
            count += 1;
        }
    }
    eprintln!("{count} key binding(s) changed (dry_run={dry_run}).");
    Ok(true)
}

/// The file's macros in the device's slots. A slot that this app can't edit stays as it is.
fn merge_macros(held: &[MacroSlot], wanted: &[MacroSlot]) -> Vec<MacroSlot> {
    held.iter()
        .map(|held| {
            let incoming = wanted.iter().find(|slot| slot.index == held.index);
            match incoming {
                Some(slot) if !held.is_readonly && !slot.is_readonly => slot.clone(),
                _ => held.clone(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use agnoperiph_core::{
        ButtonAction, ButtonBinding, ButtonCapabilities, ButtonController, ButtonId,
        ButtonSnapshot, CalibrationStatus, Capabilities, ConnectionKind, DeviceId, DeviceInfo,
        HallEffectCapabilities, HallEffectSnapshot, KeyHallEffectConfig, KeymapCapabilities,
        KeymapController, RapidTriggerConfig, SocdMode, SocdPair, ToggleKeyBinding,
        TravelHundredthsMm, VendorKind,
    };

    use super::*;

    const TOGGLE_CODE: KeyCode = KeyCode::new(0x71, 0);

    /// A keyboard in memory that records every write in order.
    struct FakeKeyboard {
        info: DeviceInfo,
        he: HallEffectSnapshot,
        layers: Vec<Vec<KeyCode>>,
        buttons: ButtonSnapshot,
        writes: Vec<String>,
    }

    fn travel(value: u16) -> TravelHundredthsMm {
        TravelHundredthsMm::from_hundredths(value)
    }

    impl FakeKeyboard {
        fn new(model: &str) -> Self {
            let keys = (0..4)
                .map(|key| {
                    KeyHallEffectConfig::new(
                        KeyIndex::new(key),
                        travel(150),
                        RapidTriggerConfig::disabled(),
                    )
                })
                .collect();
            Self {
                info: DeviceInfo::new(
                    DeviceId::new("fake"),
                    VendorKind::Atk,
                    model,
                    ConnectionKind::WiredUsb,
                    1,
                    2,
                ),
                he: HallEffectSnapshot::new(
                    keys,
                    Vec::new(),
                    Vec::new(),
                    CalibrationStatus::Unknown,
                ),
                layers: vec![(4..8).map(KeyCode::standard).collect()],
                buttons: ButtonSnapshot::new(vec![
                    ButtonBinding::new(ButtonId::Left, ButtonId::Left.default_action()),
                    ButtonBinding::new(ButtonId::Back, ButtonId::Back.default_action()),
                ]),
                writes: Vec::new(),
            }
        }
    }

    impl Peripheral for FakeKeyboard {
        fn info(&self) -> &DeviceInfo {
            &self.info
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::empty()
                .with_hall_effect(true)
                .with_keymap(true)
                .with_buttons(true)
        }
        fn refresh(&mut self) -> CoreResult<()> {
            Ok(())
        }
        fn as_hall_effect(&self) -> Option<&dyn HallEffectKeyboard> {
            Some(self)
        }
        fn as_hall_effect_mut(&mut self) -> Option<&mut dyn HallEffectKeyboard> {
            Some(self)
        }
        fn as_keymap_mut(&mut self) -> Option<&mut dyn KeymapController> {
            Some(self)
        }
        fn as_buttons_mut(&mut self) -> Option<&mut dyn ButtonController> {
            Some(self)
        }
    }

    impl HallEffectKeyboard for FakeKeyboard {
        fn hall_effect_capabilities(&self) -> HallEffectCapabilities {
            HallEffectCapabilities::new(4, travel(10), travel(350), travel(1))
                .with_max_socd_pairs(4)
        }
        fn read_hall_effect_state(&mut self) -> CoreResult<HallEffectSnapshot> {
            Ok(self.he.clone())
        }
        fn read_calibration_status(&mut self) -> CoreResult<CalibrationStatus> {
            Ok(CalibrationStatus::Unknown)
        }
        fn set_key_actuation(
            &mut self,
            key: KeyIndex,
            point: TravelHundredthsMm,
        ) -> CoreResult<()> {
            self.writes.push(format!("travel {}", key.value()));
            self.he.keys[usize::from(key.value())].actuation = point;
            Ok(())
        }
        fn set_global_actuation(&mut self, _: TravelHundredthsMm) -> CoreResult<()> {
            self.writes.push("travel all".to_owned());
            Ok(())
        }
        fn set_rapid_trigger(&mut self, _: KeyIndex, _: RapidTriggerConfig) -> CoreResult<()> {
            unreachable!("this keyboard has no Rapid Trigger")
        }
        fn set_socd_pairs(&mut self, pairs: &[SocdPair]) -> CoreResult<()> {
            self.writes.push(format!("socd {}", pairs.len()));
            self.he.socd_pairs = pairs.to_vec();
            Ok(())
        }
        fn set_toggle_binding(&mut self, binding: ToggleKeyBinding) -> CoreResult<()> {
            self.writes.push("toggle set".to_owned());
            self.he.toggle_bindings.push(binding);
            self.layers[0][usize::from(binding.key.value())] = TOGGLE_CODE;
            Ok(())
        }
        fn clear_toggle_binding(&mut self, slot: u8, key: KeyIndex) -> CoreResult<()> {
            self.writes.push("toggle clear".to_owned());
            self.he.toggle_bindings.retain(|held| held.slot != slot);
            self.layers[0][usize::from(key.value())] = KeyCode::new(0, 0);
            Ok(())
        }
        fn read_tap_dance_bindings(
            &mut self,
            _: &[KeyCode],
        ) -> CoreResult<(Vec<agnoperiph_core::ModTapBinding>, Vec<ToggleKeyBinding>)> {
            Ok((Vec::new(), self.he.toggle_bindings.clone()))
        }
    }

    impl KeymapController for FakeKeyboard {
        fn keymap_capabilities(&self) -> KeymapCapabilities {
            KeymapCapabilities::new(vec!["Base".to_owned()], 1, 4, false)
        }
        fn read_keymap(&mut self) -> CoreResult<KeymapSnapshot> {
            Ok(KeymapSnapshot::new(self.layers.clone(), 0))
        }
        fn set_key_binding(&mut self, layer: u8, key: KeyIndex, code: KeyCode) -> CoreResult<()> {
            self.writes.push(format!("bind {}", key.value()));
            self.layers[usize::from(layer)][usize::from(key.value())] = code;
            Ok(())
        }
    }

    impl ButtonController for FakeKeyboard {
        fn button_capabilities(&self) -> ButtonCapabilities {
            ButtonCapabilities::new(
                vec![ButtonId::Left, ButtonId::Back],
                ButtonAction::BASIC.to_vec(),
            )
        }
        fn read_buttons(&mut self) -> CoreResult<ButtonSnapshot> {
            Ok(self.buttons.clone())
        }
        fn set_button(&mut self, button: ButtonId, action: ButtonAction) -> CoreResult<()> {
            self.writes.push(format!("{}={action}", button.slug()));
            self.buttons.set(button, action);
            Ok(())
        }
    }

    #[test]
    fn a_profile_file_restores_the_whole_device() {
        let mut device = FakeKeyboard::new("RS7");
        device.he.socd_pairs = vec![
            SocdPair::new(
                KeyIndex::new(0),
                KeyIndex::new(1),
                SocdMode::LastInputPriority,
            )
            .unwrap(),
        ];
        let saved = collect(&mut device, None).unwrap();
        let json = serde_json::to_string(&saved).unwrap();

        device.he.socd_pairs.clear();
        device.he.keys[2].actuation = travel(80);
        device
            .set_toggle_binding(ToggleKeyBinding::new(0, KeyIndex::new(3), (0, 7), 200))
            .unwrap();
        device.buttons.set(ButtonId::Back, ButtonAction::Disabled);
        device.writes.clear();

        let profile: ExportedProfile = serde_json::from_str(&json).unwrap();
        import(&mut device, &profile, false).unwrap();
        // The old function goes before anything new, and its key gets its own code back.
        assert_eq!(
            device.writes[1..],
            ["toggle clear", "travel 2", "socd 1", "bind 3"]
        );
        assert_eq!(collect(&mut device, None).unwrap(), saved);

        device.writes.clear();
        import(&mut device, &profile, false).unwrap();
        assert!(device.writes.is_empty(), "nothing differs any more");
    }

    #[test]
    fn a_file_for_another_keyboard_is_refused_before_any_write() {
        let mut other = FakeKeyboard::new("ATK68");
        other.he.keys[0].actuation = travel(50);
        let profile = collect(&mut other, None).unwrap();
        let mut device = FakeKeyboard::new("RS7");
        assert!(import(&mut device, &profile, false).is_err());
        assert_eq!(device.writes, [""; 0]);
    }

    #[test]
    fn a_short_file_leaves_paired_keys_alone() {
        let mut device = FakeKeyboard::new("RS7");
        device
            .set_toggle_binding(ToggleKeyBinding::new(0, KeyIndex::new(3), (0, 7), 200))
            .unwrap();
        device.writes.clear();
        let mut section = ExportedHallEffectProfile::default();
        section.global_actuation = Some(travel(100));
        let profile = ExportedProfile::new("Short").with_hall_effect(section);
        import(&mut device, &profile, false).unwrap();
        assert_eq!(device.writes, ["travel all"]);
    }

    #[test]
    fn functions_stay_when_the_file_has_no_key_bindings() {
        let mut device = FakeKeyboard::new("RS7");
        let mut profile = collect(&mut device, None).unwrap();
        profile.keymap = None;
        device
            .set_toggle_binding(ToggleKeyBinding::new(0, KeyIndex::new(3), (0, 7), 200))
            .unwrap();
        device.writes.clear();
        assert!(import(&mut device, &profile, false).is_err());
        assert_eq!(device.writes, [""; 0]);
    }
}
