//! Paired and advanced keys (SOCD, Rapid Switch, DKS, Mod-tap, Toggle) as one set, for
//! presets and profile files that replace all of them together.

use std::collections::BTreeMap;

use agnoperiph_core::{
    DksBinding, KeyCode, KeyIndex, ModTapBinding, RapidSwitchPair, SocdPair, ToggleKeyBinding,
};

use crate::backend::{DKS_KEY_CLASS, DKS_KEY_ID_BASE, DeviceSnapshot, SettingChange, dks_key};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct KeyFunctions {
    pub(crate) socd_pairs: Vec<SocdPair>,
    pub(crate) rapid_switch_pairs: Vec<RapidSwitchPair>,
    pub(crate) dks_bindings: Vec<DksBinding>,
    /// The key that triggers each DKS slot. A slot without one keeps the key it has.
    pub(crate) dks_keys: BTreeMap<u16, KeyIndex>,
    pub(crate) mod_tap_bindings: Vec<ModTapBinding>,
    pub(crate) toggle_bindings: Vec<ToggleKeyBinding>,
}

impl KeyFunctions {
    pub(crate) fn of(device: &DeviceSnapshot) -> Self {
        let Some(he) = &device.hall_effect else {
            return Self::default();
        };
        Self {
            socd_pairs: he.snapshot.socd_pairs.clone(),
            rapid_switch_pairs: he.snapshot.rapid_switch_pairs.clone(),
            dks_bindings: he.snapshot.dks_bindings.clone(),
            dks_keys: he
                .snapshot
                .dks_bindings
                .iter()
                .filter_map(|b| Some((b.key.value(), dks_key(device, b.key)?)))
                .collect(),
            mod_tap_bindings: he.snapshot.mod_tap_bindings.clone(),
            toggle_bindings: he.snapshot.toggle_bindings.clone(),
        }
    }

    pub(crate) fn count(&self) -> usize {
        self.socd_pairs.len()
            + self.rapid_switch_pairs.len()
            + self.dks_bindings.len()
            + self.mod_tap_bindings.len()
            + self.toggle_bindings.len()
    }

    /// Counts per kind, e.g. `1 SOCD, 2 DKS`.
    pub(crate) fn summary(&self) -> String {
        let parts: Vec<String> = [
            (self.socd_pairs.len(), "SOCD"),
            (self.rapid_switch_pairs.len(), "Rapid Switch"),
            (self.dks_bindings.len(), "DKS"),
            (self.mod_tap_bindings.len(), "Mod-tap"),
            (self.toggle_bindings.len(), "Toggle"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, name)| format!("{count} {name}"))
        .collect();
        if parts.is_empty() {
            "none".to_owned()
        } else {
            parts.join(", ")
        }
    }

    /// Whether `device` holds exactly these functions.
    pub(crate) fn is_held_by(&self, device: &DeviceSnapshot) -> bool {
        self.clearing_changes(device, |_| None).is_empty()
            && self.writing_changes(device).is_empty()
    }

    fn keeps_dks(&self, device: &DeviceSnapshot, binding: &DksBinding) -> bool {
        let wanted = self.dks_keys.get(&binding.key.value()).copied();
        self.dks_bindings.contains(binding)
            && (wanted.is_none() || wanted == dks_key(device, binding.key))
    }

    /// Removes from `device` the functions that do not belong to this set.
    ///
    /// These writes go before all others, so that a key which changes from one function to
    /// another never has two. `own_code` gives what a freed key sends: left pointing to a
    /// cleared slot it would send nothing.
    pub(crate) fn clearing_changes(
        &self,
        device: &DeviceSnapshot,
        own_code: impl Fn(KeyIndex) -> Option<KeyCode>,
    ) -> Vec<SettingChange> {
        let mut changes = Vec::new();
        let Some(he) = &device.hall_effect else {
            return changes;
        };
        let current = &he.snapshot;
        let free_key = |changes: &mut Vec<SettingChange>, key: KeyIndex| {
            if let Some(code) = own_code(key) {
                changes.push(SettingChange::KeyBinding {
                    layer: 0,
                    key,
                    code,
                });
            }
        };
        if !current.socd_pairs.is_empty() && current.socd_pairs != self.socd_pairs {
            changes.push(SettingChange::Socd(Vec::new()));
        }
        if !current.rapid_switch_pairs.is_empty()
            && current.rapid_switch_pairs != self.rapid_switch_pairs
        {
            changes.push(SettingChange::RapidSwitch(Vec::new()));
        }
        for existing in &current.dks_bindings {
            if !self.keeps_dks(device, existing) {
                if let Some(key) = dks_key(device, existing.key) {
                    free_key(&mut changes, key);
                }
                changes.push(SettingChange::ClearDks { slot: existing.key });
            }
        }
        for existing in &current.mod_tap_bindings {
            if !self.mod_tap_bindings.contains(existing) {
                free_key(&mut changes, existing.key);
                changes.push(SettingChange::ClearModTap {
                    slot: existing.slot,
                    key: existing.key,
                });
            }
        }
        for existing in &current.toggle_bindings {
            if !self.toggle_bindings.contains(existing) {
                free_key(&mut changes, existing.key);
                changes.push(SettingChange::ClearToggleKey {
                    slot: existing.slot,
                    key: existing.key,
                });
            }
        }
        changes
    }

    /// Adds the functions that `device` lacks, once [`Self::clearing_changes`] have run.
    pub(crate) fn writing_changes(&self, device: &DeviceSnapshot) -> Vec<SettingChange> {
        let mut changes = Vec::new();
        let Some(he) = &device.hall_effect else {
            return changes;
        };
        let current = &he.snapshot;
        if !self.socd_pairs.is_empty() && current.socd_pairs != self.socd_pairs {
            changes.push(SettingChange::Socd(self.socd_pairs.clone()));
        }
        if !self.rapid_switch_pairs.is_empty()
            && current.rapid_switch_pairs != self.rapid_switch_pairs
        {
            changes.push(SettingChange::RapidSwitch(self.rapid_switch_pairs.clone()));
        }
        for target in &self.dks_bindings {
            if !current.dks_bindings.contains(target) || !self.keeps_dks(device, target) {
                changes.push(SettingChange::Dks(target.clone()));
                if let Some(&key) = self.dks_keys.get(&target.key.value())
                    && let Ok(slot) = u8::try_from(target.key.value())
                    && device.keymap.is_some()
                {
                    changes.push(SettingChange::KeyBinding {
                        layer: 0,
                        key,
                        code: KeyCode::new(DKS_KEY_CLASS, DKS_KEY_ID_BASE.saturating_add(slot)),
                    });
                }
            }
        }
        for target in &self.mod_tap_bindings {
            if !current.mod_tap_bindings.contains(target) {
                changes.push(SettingChange::ModTap(*target));
            }
        }
        for target in &self.toggle_bindings {
            if !current.toggle_bindings.contains(target) {
                changes.push(SettingChange::ToggleKey(*target));
            }
        }
        changes
    }
}
