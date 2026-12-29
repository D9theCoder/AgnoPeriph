//! Shared CompX Report-8 mouse driver (Attack Shark, Scyrox, Zaopin, Redragon, GravaStar,
//! Teevolution, Fantech, Pulsar Nordic/Areson, Cherry Xtrfy and G-Wolves).

#![forbid(unsafe_code)]

pub mod buttons;
pub mod catalog;
pub mod protocol;
#[cfg(test)]
mod tests;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use agnoperiph_core::{
    BatteryMonitor, BatteryStatus, ButtonAction, ButtonCapabilities, ButtonController, ButtonId,
    ButtonSnapshot, Capabilities, CoreError, CoreResult, DebounceMs, DeviceId, DeviceInfo,
    DeviceMatchRule, DpiStage, DriverDescriptor, LiftOffDistance, Peripheral, PointerCapabilities,
    PointerDevice, PointerSnapshot, PollingRateHz, VendorKind,
};
use agnoperiph_transport::{GuardedTransport, HidTransport, PacketSink, ReadMatch};

use crate::buttons::{KeyTable, RECORD_LEN};
use crate::catalog::{
    ARESON_VID, CompxInterface, CompxModel, INTERFACES, Identity, lookup_interface,
    model_for_identity,
};
use crate::protocol::{
    MAX_ANGLE_DEG, MAX_PAYLOAD, PACKET_LEN, Reply, SLEEP_UNIT_S, command, decode_battery,
    decode_dpi_stage, decode_firmware, decode_polling_rate, decode_reply, encode_dpi_stage,
    encode_frame, encode_polling_rate, flash, is_checksum_valid, seal_field, sleep_options_s,
    supported_rates, validator,
};

pub const DRIVER_ID: &str = "compx-report8";

const USAGE_PAGE: u16 = 0xFF02;
const READ_TIMEOUT: Duration = Duration::from_millis(600);
const MAX_READ_ATTEMPTS: usize = 64;
const MAX_ONLINE_POLLS: usize = 10;
const HANDSHAKE_ATTEMPTS: usize = 3;
/// Fixed challenge: only the identity half of the answer is used.
const HANDSHAKE_CHALLENGE: [u8; 8] = [0x11, 0x22, 0x33, 0x44, 0, 0, 0, 0];

pub fn driver_descriptor() -> DriverDescriptor {
    let rules = INTERFACES
        .iter()
        .map(|entry| {
            DeviceMatchRule::new(entry.vid, entry.connection, entry.label)
                .with_pid(entry.pid)
                .with_usage_page(USAGE_PAGE)
        })
        .collect();
    DriverDescriptor::new(DRIVER_ID, VendorKind::Unknown(catalog::COMPX_VID), rules)
}

/// One CompX mouse, wired or behind its receiver.
pub struct CompxDevice<T: HidTransport> {
    transport: GuardedTransport<T>,
    interface: CompxInterface,
    model: CompxModel,
    info: DeviceInfo,
    pointer_caps: PointerCapabilities,
}

impl<T: HidTransport> fmt::Debug for CompxDevice<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompxDevice")
            .field("model", &self.model)
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

/// Sends one frame and waits for the reply that echoes its command, address and length.
fn exchange<T: HidTransport>(
    transport: &mut GuardedTransport<T>,
    via_feature: bool,
    frame: &[u8; PACKET_LEN],
) -> CoreResult<Option<Reply>> {
    let cmd = frame[1];
    let is_write = matches!(cmd, command::WRITE_FLASH | command::SET_PROFILE);
    if is_write && transport.is_dry_run() {
        if via_feature {
            transport.send_feature_report(frame)?;
        } else {
            transport.send_output_report(frame)?;
        }
        return Ok(None);
    }

    let _ = transport.drain_input_reports();
    match (is_write, via_feature) {
        (true, true) => transport.send_feature_report(frame)?,
        (true, false) => {
            transport.send_output_report(frame)?;
        }
        (false, true) => transport.send_query_feature_report(frame)?,
        (false, false) => {
            transport.send_query_output_report(frame)?;
        }
    }

    let is_flash = matches!(cmd, command::WRITE_FLASH | command::READ_FLASH);
    let address = u16::from_be_bytes([frame[3], frame[4]]);
    let mut buf = [0u8; 64];
    let matched = transport.try_read_matching_input(
        &mut buf,
        READ_TIMEOUT,
        MAX_READ_ATTEMPTS,
        |raw| -> CoreResult<Option<Reply>> {
            let Some(reply) = decode_reply(raw).filter(|reply| reply.command == cmd) else {
                return Ok(None);
            };
            if is_flash && (reply.address != address || reply.declared_len != frame[5]) {
                return Ok(None);
            }
            if reply.status != 0 {
                return Err(CoreError::Protocol(format!(
                    "CompX status 0x{:02X} for command 0x{cmd:02X}",
                    reply.status
                )));
            }
            Ok(Some(reply))
        },
    )?;
    match matched {
        ReadMatch::Matched(reply) => Ok(Some(reply)),
        ReadMatch::TimedOut => Err(CoreError::NotConnected(format!(
            "the mouse did not answer CompX command 0x{cmd:02X}"
        ))),
        ReadMatch::WindowExhausted => Err(CoreError::Protocol(format!(
            "no matching CompX reply for command 0x{cmd:02X}"
        ))),
    }
}

/// Asks the mouse for its company and model id. The receiver answers `0/0` while no mouse is awake.
fn identify<T: HidTransport>(
    transport: &mut GuardedTransport<T>,
    interface: CompxInterface,
) -> CoreResult<(CompxModel, u16)> {
    let via_feature = interface.vid == ARESON_VID;
    let frame = encode_frame(command::HANDSHAKE, 0, 8, &HANDSHAKE_CHALLENGE)?;
    let mut last_error = None;
    for _ in 0..HANDSHAKE_ATTEMPTS {
        match exchange(transport, via_feature, &frame) {
            Ok(Some(reply)) => {
                let [cid, mid, device_type] =
                    [reply.payload[4], reply.payload[5], reply.payload[6]];
                if let Some(model) = model_for_identity(interface.vid, cid, mid) {
                    return Ok((model, max_hz_for_type(device_type)));
                }
                last_error = Some(if cid == 0 && mid == 0 {
                    CoreError::NotConnected("the receiver has no awake mouse".to_owned())
                } else {
                    CoreError::Validation(format!(
                        "unknown CompX mouse CID 0x{cid:02X} MID 0x{mid:02X}; its DPI format is \
                         not documented, so it stays closed"
                    ))
                });
            }
            Ok(None) => {}
            Err(err) => last_error = Some(err),
        }
    }
    Err(last_error.unwrap_or(CoreError::UnsupportedCapability("compx_handshake")))
}

const fn max_hz_for_type(device_type: u8) -> u16 {
    match device_type {
        1 => 4000,
        3 | 5 => 8000,
        4 => 2000,
        _ => 1000,
    }
}

impl<T: HidTransport> CompxDevice<T> {
    /// Identifies the mouse and refuses any model whose flash format is not in the catalogue.
    pub fn open(
        transport: T,
        dry_run: bool,
        sink: Option<Arc<dyn PacketSink>>,
    ) -> CoreResult<Self> {
        let desc = transport.descriptor().clone();
        let interface = lookup_interface(desc.vid, desc.pid).ok_or_else(|| {
            CoreError::Validation(format!(
                "unsupported CompX interface {:04X}:{:04X}",
                desc.vid, desc.pid
            ))
        })?;
        let mut transport = GuardedTransport::new(transport)
            .with_validator(Arc::new(validator()))
            .with_dry_run(dry_run);
        if let Some(sink) = sink {
            transport = transport.with_sink(sink);
        }

        let (model, max_hz) = match interface.identity {
            Identity::Fixed(model) => (model, interface.max_hz),
            Identity::Handshake => {
                let (model, type_hz) = identify(&mut transport, interface)?;
                // G-Wolves uses the type byte only to mark its 4K receiver.
                let type_hz = match (interface.vid, type_hz) {
                    (catalog::GWOLVES_VID, 4000) => 4000,
                    (catalog::GWOLVES_VID, _) => interface.max_hz,
                    (_, hz) => hz,
                };
                (model, type_hz.min(interface.max_hz))
            }
        };

        let id = DeviceId::new(format!(
            "compx:{:04X}:{:04X}:{}",
            desc.vid,
            desc.pid,
            desc.serial_number.as_deref().unwrap_or(&desc.path)
        ));
        let mut info = DeviceInfo::new(
            id,
            model.vendor,
            model.name,
            interface.connection,
            desc.vid,
            desc.pid,
        );
        if let Some(serial) = desc.serial_number {
            info = info.with_serial_number(serial);
        }
        let mut device = Self {
            transport,
            interface,
            model,
            info,
            pointer_caps: pointer_capabilities(&model, max_hz),
        };
        let _ = device.refresh();
        Ok(device)
    }

    pub const fn transport(&self) -> &GuardedTransport<T> {
        &self.transport
    }

    pub const fn model(&self) -> &CompxModel {
        &self.model
    }

    fn send(&mut self, cmd: u8, address: u16, len: u8, data: &[u8]) -> CoreResult<Reply> {
        let frame = encode_frame(cmd, address, len, data)?;
        let via_feature = self.interface.vid == ARESON_VID;
        Ok(
            exchange(&mut self.transport, via_feature, &frame)?.unwrap_or(Reply {
                command: cmd,
                status: 0,
                address,
                declared_len: len,
                payload: [0; MAX_PAYLOAD],
            }),
        )
    }

    fn set_host_control(&mut self, enabled: bool) -> CoreResult<()> {
        for _ in 0..MAX_ONLINE_POLLS {
            let reply = self.send(command::DEVICE_ONLINE, 0, 1, &[u8::from(enabled)])?;
            let is_receiver_busy = reply.payload[4] == 1;
            if is_receiver_busy {
                continue;
            }
            if enabled && reply.payload[0] != 1 {
                return Err(CoreError::NotConnected(
                    "the mouse is asleep or out of range".to_owned(),
                ));
            }
            return Ok(());
        }
        Err(CoreError::NotConnected(
            "the receiver stayed busy".to_owned(),
        ))
    }

    /// Runs `op` under host control when the interface needs it, and always releases control.
    ///
    /// Host control is a session flag, not a stored setting. A dry run sends it too, because these
    /// mice refuse flash reads without it.
    fn with_host_control<R>(
        &mut self,
        op: impl FnOnce(&mut Self) -> CoreResult<R>,
    ) -> CoreResult<R> {
        if !self.interface.needs_host_control {
            return op(self);
        }
        self.set_host_control(true)?;
        let result = op(self);
        let _ = self.set_host_control(false);
        result
    }

    fn read_flash(&mut self, address: u16, len: u8) -> CoreResult<Vec<u8>> {
        let reply = self.send(command::READ_FLASH, address, len, &[])?;
        let field = reply.payload[..usize::from(len)].to_vec();
        if !is_checksum_valid(&field) {
            return Err(CoreError::Protocol(format!(
                "CompX flash field at {address} has a bad checksum"
            )));
        }
        Ok(field)
    }

    fn write_flash(&mut self, address: u16, field: &[u8]) -> CoreResult<()> {
        let len = u8::try_from(field.len()).unwrap_or(u8::MAX);
        self.send(command::WRITE_FLASH, address, len, field)?;
        Ok(())
    }

    fn write_setting(&mut self, address: u16, value: u8) -> CoreResult<()> {
        self.with_host_control(|this| this.write_flash(address, &seal_field(&[value])))
    }

    fn read_scalar(&mut self, address: u16) -> CoreResult<u8> {
        Ok(self.read_flash(address, 2)?[0])
    }

    fn stage_address(&self, ix: u8) -> u16 {
        let encoding = self.model.encoding;
        encoding.stages_address() + u16::from(ix) * encoding.stride()
    }

    fn read_stage_count(&mut self) -> CoreResult<u8> {
        let count = self.read_scalar(flash::DPI_STAGE_COUNT)?;
        if count == 0 || count > self.model.max_stages {
            return Err(CoreError::Protocol(format!(
                "the mouse reports {count} DPI stages, expected 1..={}",
                self.model.max_stages
            )));
        }
        Ok(count)
    }

    fn read_state(&mut self) -> CoreResult<PointerSnapshot> {
        let polling_rate = decode_polling_rate(self.read_scalar(flash::POLL_RATE)?)?;
        let count = self.read_stage_count()?;
        let active = self.read_scalar(flash::ACTIVE_DPI_STAGE)?.min(count - 1);
        let encoding = self.model.encoding;
        let stride = u8::try_from(encoding.stride()).unwrap_or(4);
        let mut stages = Vec::with_capacity(usize::from(count));
        for ix in 0..count {
            let field = self.read_flash(self.stage_address(ix), stride)?;
            stages.push(decode_dpi_stage(encoding, ix, &field)?);
        }

        let mut state = PointerSnapshot::new(active, stages, polling_rate);
        if !self.model.lods.is_empty()
            && let Ok(code) = self.read_scalar(flash::LIFT_OFF_DISTANCE)
            && let Some((lod, _)) = self.model.lods.iter().find(|(_, known)| *known == code)
        {
            state = state.with_lod(*lod);
        }
        if let Ok(ms) = self.read_scalar(flash::DEBOUNCE_MS) {
            state = state.with_debounce_ms(DebounceMs::new(ms));
        }
        if let Ok(raw) = self.read_scalar(flash::MOTION_SYNC) {
            state = state.with_motion_sync(raw != 0);
        }
        if let Ok(raw) = self.read_scalar(flash::ANGLE_SNAPPING) {
            state = state.with_angle_snapping(raw != 0);
        }
        if let Ok(raw) = self.read_scalar(flash::RIPPLE_CONTROL) {
            state = state.with_ripple_control(raw != 0);
        }
        if let Some(sleep) = self.model.sleep
            && let Ok(units) = self.read_scalar(sleep.addresses[0])
        {
            state = state.with_sleep_timeout_s(u16::from(units) * SLEEP_UNIT_S);
        }
        if self.model.has_angle_tuning
            && let Ok(raw) = self.read_scalar(flash::ANGLE_TUNING)
        {
            state = state.with_angle_tuning_deg(i8::from_le_bytes([raw]));
        }
        Ok(state)
    }
}

fn pointer_capabilities(model: &CompxModel, max_hz: u16) -> PointerCapabilities {
    let capabilities = PointerCapabilities::new(
        model.dpi_min,
        model.dpi_max,
        model.dpi_step,
        model.max_stages,
    )
    .with_xy_independent_dpi(true)
    .with_polling_rates(supported_rates(max_hz))
    .with_lods(model.lods.iter().map(|(lod, _)| *lod).collect())
    .with_debounce_range_ms(0, model.max_debounce_ms)
    .with_motion_sync(true)
    .with_angle_snapping(true)
    .with_ripple_control(true)
    .with_sleep_options_s(
        model
            .sleep
            .map_or_default(|sleep| sleep_options_s(sleep.units)),
    );
    if model.has_angle_tuning {
        capabilities.with_angle_tuning_range(-MAX_ANGLE_DEG, MAX_ANGLE_DEG)
    } else {
        capabilities
    }
}

impl<T: HidTransport> Peripheral for CompxDevice<T> {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::empty()
            .with_pointer(true)
            .with_battery(true)
            .with_buttons(!self.model.buttons.is_empty())
    }

    fn refresh(&mut self) -> CoreResult<()> {
        let reply = self.send(command::FIRMWARE, 0, 0, &[])?;
        if let Some(version) = decode_firmware(&reply.payload) {
            self.info.firmware_version = Some(version);
        }
        Ok(())
    }

    fn as_pointer(&self) -> Option<&dyn PointerDevice> {
        Some(self)
    }

    fn as_pointer_mut(&mut self) -> Option<&mut dyn PointerDevice> {
        Some(self)
    }

    fn as_battery(&self) -> Option<&dyn BatteryMonitor> {
        Some(self)
    }

    fn as_battery_mut(&mut self) -> Option<&mut dyn BatteryMonitor> {
        Some(self)
    }

    fn as_buttons(&self) -> Option<&dyn ButtonController> {
        self.capabilities()
            .has_buttons()
            .then_some(self as &dyn ButtonController)
    }

    fn as_buttons_mut(&mut self) -> Option<&mut dyn ButtonController> {
        self.capabilities()
            .has_buttons()
            .then_some(self as &mut dyn ButtonController)
    }
}

impl<T: HidTransport> KeyTable for CompxDevice<T> {
    fn read_record(&mut self, address: u16) -> CoreResult<Vec<u8>> {
        self.read_flash(address, 4)
    }

    fn write_record(&mut self, address: u16, record: &[u8; RECORD_LEN]) -> CoreResult<()> {
        self.write_flash(address, record)
    }

    fn is_dry_run(&self) -> bool {
        self.transport.is_dry_run()
    }
}

impl<T: HidTransport> ButtonController for CompxDevice<T> {
    fn button_capabilities(&self) -> ButtonCapabilities {
        let mut actions = ButtonAction::BASIC.to_vec();
        if self.model.has_tilt_actions {
            actions.extend([ButtonAction::ScrollLeft, ButtonAction::ScrollRight]);
        }
        ButtonCapabilities::new(self.model.buttons.to_vec(), actions)
    }

    fn read_buttons(&mut self) -> CoreResult<ButtonSnapshot> {
        let capabilities = self.button_capabilities();
        self.with_host_control(|this| buttons::read_buttons(this, &capabilities))
    }

    fn set_button(&mut self, button: ButtonId, action: ButtonAction) -> CoreResult<()> {
        let capabilities = self.button_capabilities();
        self.with_host_control(|this| buttons::set_button(this, &capabilities, button, action))
    }
}

impl<T: HidTransport> BatteryMonitor for CompxDevice<T> {
    fn read_battery(&mut self) -> CoreResult<BatteryStatus> {
        let reply = self.send(command::BATTERY, 0, 0, &[])?;
        Ok(decode_battery(&reply.payload))
    }
}

impl<T: HidTransport> PointerDevice for CompxDevice<T> {
    fn pointer_capabilities(&self) -> PointerCapabilities {
        self.pointer_caps.clone()
    }

    fn read_pointer_state(&mut self) -> CoreResult<PointerSnapshot> {
        self.with_host_control(Self::read_state)
    }

    fn set_dpi_stages(&mut self, stages: &[DpiStage], active_ix: u8) -> CoreResult<()> {
        self.pointer_caps.validate_dpi_stages(stages, active_ix)?;
        // Every record is encoded before the first write, so a bad value cannot leave half a table.
        let records = stages
            .iter()
            .map(|stage| encode_dpi_stage(self.model.encoding, stage))
            .collect::<CoreResult<Vec<_>>>()?;
        self.with_host_control(|this| {
            for (ix, record) in (0u8..).zip(&records) {
                this.write_flash(this.stage_address(ix), record)?;
            }
            let count = u8::try_from(records.len()).unwrap_or(1);
            this.write_flash(flash::DPI_STAGE_COUNT, &seal_field(&[count]))?;
            this.write_flash(flash::ACTIVE_DPI_STAGE, &seal_field(&[active_ix]))
        })
    }

    fn set_active_dpi_stage(&mut self, stage_ix: u8) -> CoreResult<()> {
        self.with_host_control(|this| {
            let count = this.read_stage_count()?;
            if stage_ix >= count {
                return Err(CoreError::OutOfRange {
                    field: "active_dpi_stage",
                    actual: stage_ix.to_string(),
                    expected: format!("0..{count}"),
                });
            }
            this.write_flash(flash::ACTIVE_DPI_STAGE, &seal_field(&[stage_ix]))
        })
    }

    fn set_polling_rate(&mut self, rate: PollingRateHz) -> CoreResult<()> {
        self.pointer_caps.validate_polling_rate(rate)?;
        self.write_setting(flash::POLL_RATE, encode_polling_rate(rate))
    }

    fn set_lod(&mut self, lod: LiftOffDistance) -> CoreResult<()> {
        self.pointer_caps.validate_lod(lod)?;
        let code = self
            .model
            .lods
            .iter()
            .find(|(known, _)| *known == lod)
            .map(|(_, code)| *code)
            .ok_or(CoreError::UnsupportedCapability("lift_off_distance"))?;
        self.write_setting(flash::LIFT_OFF_DISTANCE, code)
    }

    fn set_debounce_ms(&mut self, debounce: DebounceMs) -> CoreResult<()> {
        self.pointer_caps.validate_debounce(debounce)?;
        self.write_setting(flash::DEBOUNCE_MS, debounce.value())
    }

    fn set_motion_sync(&mut self, enabled: bool) -> CoreResult<()> {
        self.write_setting(flash::MOTION_SYNC, u8::from(enabled))
    }

    fn set_angle_snapping(&mut self, enabled: bool) -> CoreResult<()> {
        self.write_setting(flash::ANGLE_SNAPPING, u8::from(enabled))
    }

    fn set_ripple_control(&mut self, enabled: bool) -> CoreResult<()> {
        self.write_setting(flash::RIPPLE_CONTROL, u8::from(enabled))
    }

    fn set_sleep_timeout(&mut self, seconds: u16) -> CoreResult<()> {
        self.pointer_caps.validate_sleep_timeout(seconds)?;
        let sleep = self
            .model
            .sleep
            .ok_or(CoreError::UnsupportedCapability("sleep_timeout"))?;
        let units = u8::try_from(seconds / SLEEP_UNIT_S).unwrap_or(u8::MAX);
        self.with_host_control(|this| {
            for &address in sleep.addresses {
                this.write_flash(address, &seal_field(&[units]))?;
            }
            Ok(())
        })
    }

    fn set_angle_tuning(&mut self, degrees: i8) -> CoreResult<()> {
        self.pointer_caps.validate_angle_tuning(degrees)?;
        self.with_host_control(|this| {
            if this.read_scalar(flash::ANGLE_TUNING_ENABLED)? != 1 {
                this.write_flash(flash::ANGLE_TUNING_ENABLED, &seal_field(&[1]))?;
            }
            let [raw] = degrees.to_le_bytes();
            this.write_flash(flash::ANGLE_TUNING, &seal_field(&[raw]))
        })
    }
}
