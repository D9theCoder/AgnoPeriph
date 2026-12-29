//! Shared XVI page/command mouse driver (Lamzu Aurora, CRDRAKO, LunaFury, Attack Shark, Vancer,
//! Unius, RAWM, G-Wolves, Hitscan, Pwnage, and battery status for Glorious core2).

#![forbid(unsafe_code)]

pub mod buttons;
pub mod catalog;
pub mod protocol;
#[cfg(test)]
mod tests;

use std::fmt;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use agnoperiph_core::{
    BatteryMonitor, BatteryStatus, ButtonAction, ButtonCapabilities, ButtonController, ButtonId,
    ButtonSnapshot, Capabilities, CoreError, CoreResult, DebounceMs, DeviceId, DeviceInfo,
    DeviceMatchRule, DpiStage, DriverDescriptor, LiftOffDistance, Peripheral, PointerCapabilities,
    PointerDevice, PointerSnapshot, PollingRateHz, VendorKind,
};
use agnoperiph_transport::{GuardedTransport, HidTransport, PacketSink};

use crate::buttons::PageAccess;
use crate::catalog::{Dialect, PRODUCTS, XviProduct, lookup_product};
use crate::protocol::{
    BUFFER_LEN, HEADER_LEN, MAX_ANGLE_DEG, Reply, cmd, decode_battery, decode_dpi_stages,
    decode_firmware, decode_polling_rate, decode_reply, decode_sleep, encode_dpi_stages,
    encode_frame, encode_polling_rate, encode_short_frame, encode_sleep, page, short_cmd,
    supported_rates, validator,
};

pub const DRIVER_ID: &str = "xvi-page-command";

const DPI_MIN: u32 = 50;
const DPI_STEP: u32 = 50;
/// Vendor tools poll every 20-30 ms and send again after about half a second of silence.
const POLL_DELAY: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_millis(20)
};
const POLLS_PER_SEND: usize = 25;
const SENDS: usize = 3;
/// Byte offset of the first data byte in a short G-Wolves reply.
const SHORT_DATA: usize = 4;
/// The reference driver only reads the active stage on the older G-Wolves firmware.
const STAGE_SELECTION_UNDOCUMENTED: CoreError =
    CoreError::UnsupportedCapability("active_dpi_stage");

pub fn driver_descriptor() -> DriverDescriptor {
    let rules = PRODUCTS
        .iter()
        .flat_map(|product| {
            // Firmware builds differ in the vendor page they use for the same report. `open`
            // needs an answer, so a second vendor collection of the same mouse is not kept.
            [0xFF00, 0xFFFF].map(|usage_page| {
                DeviceMatchRule::new(product.vid, product.connection, product.name)
                    .with_pid(product.pid)
                    .with_usage_page(usage_page)
            })
        })
        .collect();
    DriverDescriptor::new(DRIVER_ID, VendorKind::Unknown(0x373E), rules)
}

/// One setting, addressed in both frame formats.
#[derive(Clone, Copy)]
struct Setting {
    page: u8,
    command: u8,
    short_command: u8,
}

const POLLING_RATE: Setting = Setting {
    page: page::PROFILE,
    command: cmd::POLLING_RATE,
    short_command: short_cmd::POLLING_RATE,
};
const LIFT_OFF: Setting = Setting {
    page: page::PROFILE,
    command: cmd::LIFT_OFF,
    short_command: short_cmd::LIFT_OFF,
};
const DEBOUNCE: Setting = Setting {
    page: page::DEVICE,
    command: cmd::DEBOUNCE,
    short_command: short_cmd::DEBOUNCE,
};
const MOTION_SYNC: Setting = Setting {
    page: page::PROFILE,
    command: cmd::MOTION_SYNC,
    short_command: short_cmd::MOTION_SYNC,
};
const ANGLE_SNAPPING: Setting = Setting {
    page: page::PROFILE,
    command: cmd::ANGLE_SNAPPING,
    short_command: short_cmd::ANGLE_SNAPPING,
};

pub struct XviDevice<T: HidTransport> {
    transport: GuardedTransport<T>,
    product: XviProduct,
    info: DeviceInfo,
    pointer_caps: PointerCapabilities,
    /// One-based onboard profile that every setting command addresses.
    profile: u8,
}

impl<T: HidTransport> fmt::Debug for XviDevice<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XviDevice")
            .field("product", &self.product)
            .field("info", &self.info)
            .field("profile", &self.profile)
            .finish_non_exhaustive()
    }
}

impl<T: HidTransport> XviDevice<T> {
    pub fn open(
        transport: T,
        dry_run: bool,
        sink: Option<Arc<dyn PacketSink>>,
    ) -> CoreResult<Self> {
        let desc = transport.descriptor().clone();
        let product = lookup_product(desc.vid, desc.pid).ok_or_else(|| {
            CoreError::Validation(format!(
                "unsupported XVI interface {:04X}:{:04X}",
                desc.vid, desc.pid
            ))
        })?;
        let mut transport = GuardedTransport::new(transport)
            .with_validator(Arc::new(validator()))
            .with_dry_run(dry_run);
        if let Some(sink) = sink {
            transport = transport.with_sink(sink);
        }
        let id = DeviceId::new(format!(
            "xvi:{:04X}:{:04X}:{}",
            desc.vid,
            desc.pid,
            desc.serial_number.as_deref().unwrap_or(&desc.path)
        ));
        let mut info = DeviceInfo::new(
            id,
            product.vendor,
            product.name,
            product.connection,
            desc.vid,
            desc.pid,
        );
        if let Some(serial) = desc.serial_number {
            info = info.with_serial_number(serial);
        }
        let mut device = Self {
            transport,
            product,
            info,
            pointer_caps: pointer_capabilities(&product),
            profile: 1,
        };
        device.refresh()?;
        Ok(device)
    }

    pub const fn transport(&self) -> &GuardedTransport<T> {
        &self.transport
    }

    /// Returns the reply packet from its status byte on, or an empty one for a dry-run write.
    fn transact(&mut self, request: &[u8; BUFFER_LEN], is_read: bool) -> CoreResult<Vec<u8>> {
        if !is_read && self.transport.is_dry_run() {
            self.transport.send_feature_report(request)?;
            return Ok(Vec::new());
        }
        for _ in 0..SENDS {
            if is_read {
                self.transport.send_query_feature_report(request)?;
            } else {
                self.transport.send_feature_report(request)?;
            }
            for _ in 0..POLLS_PER_SEND {
                thread::sleep(POLL_DELAY);
                let mut buf = [0u8; BUFFER_LEN];
                let len = self.transport.get_feature_report(&mut buf)?;
                match decode_reply(&buf[..len], request) {
                    Reply::Ok(packet) => return Ok(packet),
                    Reply::Asleep => {
                        return Err(CoreError::NotConnected(
                            "the mouse is asleep or out of range".to_owned(),
                        ));
                    }
                    Reply::Unsupported => {
                        return Err(CoreError::UnsupportedCapability("xvi_command"));
                    }
                    Reply::Pending | Reply::NoMatch => {}
                }
            }
        }
        Err(CoreError::NotConnected(
            "the mouse did not answer an XVI command".to_owned(),
        ))
    }

    /// Reads a paged command and returns its data bytes.
    fn read_page(&mut self, length: u8, page: u8, command: u8, args: &[u8]) -> CoreResult<Vec<u8>> {
        let request = encode_frame(self.product.target, length, page, command, args)?;
        Ok(self.transact(&request, true)?.split_off(HEADER_LEN))
    }

    fn write_page(&mut self, length: u8, page: u8, command: u8, args: &[u8]) -> CoreResult<()> {
        let request = encode_frame(self.product.target, length, page, command, args)?;
        self.transact(&request, false)?;
        Ok(())
    }

    fn read_short(&mut self, length: u8, command: u8) -> CoreResult<Vec<u8>> {
        let is_wireless = self.is_wireless();
        let request = encode_short_frame(length, command | cmd::READ, is_wireless, &[])?;
        Ok(self.transact(&request, true)?.split_off(SHORT_DATA))
    }

    fn write_short(&mut self, length: u8, command: u8, args: &[u8]) -> CoreResult<()> {
        let request = encode_short_frame(length, command, self.is_wireless(), args)?;
        self.transact(&request, false)?;
        Ok(())
    }

    fn is_wireless(&self) -> bool {
        self.product.connection == agnoperiph_core::ConnectionKind::WirelessDongle24Ghz
    }

    fn read_setting(&mut self, setting: Setting) -> CoreResult<u8> {
        if self.product.dialect == Dialect::GWolves {
            let length = short_length(setting.short_command);
            return Ok(self.read_short(length, setting.short_command)?[0]);
        }
        let args = [self.profile];
        Ok(self.read_page(2, setting.page, setting.command | cmd::READ, &args)?[1])
    }

    fn write_setting(&mut self, setting: Setting, value: u8) -> CoreResult<()> {
        if self.product.dialect != Dialect::GWolves {
            let args = [self.profile, value];
            return self.write_page(2, setting.page, setting.command, &args);
        }
        let length = short_length(setting.short_command);
        if setting.short_command == short_cmd::DEBOUNCE {
            // One record holds the press and release timings, so the other three are kept.
            let mut timings = self.read_short(length, setting.short_command)?;
            timings.truncate(4);
            timings[0] = value;
            return self.write_short(length, setting.short_command, &timings);
        }
        self.write_short(length, setting.short_command, &[value])
    }

    fn read_stages(&mut self) -> CoreResult<Vec<DpiStage>> {
        let max_stages = self.product.max_stages;
        let args = [self.profile, max_stages];
        let command = cmd::DPI_STAGES | cmd::READ;
        let data = self.read_page(10, page::PROFILE, command, &args)?;
        decode_dpi_stages(&data, max_stages)
    }

    fn read_active_stage(&mut self, count: usize) -> CoreResult<u8> {
        let args = [self.profile];
        let command = cmd::ACTIVE_STAGE | cmd::READ;
        let one_based = self.read_page(2, page::PROFILE, command, &args)?[1];
        let last = u8::try_from(count).unwrap_or(1);
        Ok(one_based.clamp(1, last) - 1)
    }
}

/// The length byte that the vendor tool sends for each short command.
const fn short_length(command: u8) -> u8 {
    match command {
        short_cmd::DEBOUNCE => 5,
        short_cmd::POLLING_RATE | short_cmd::BATTERY => 2,
        _ => 1,
    }
}

fn pointer_capabilities(product: &XviProduct) -> PointerCapabilities {
    let (min_hz, max_hz) = product.polling_hz;
    let capabilities =
        PointerCapabilities::new(DPI_MIN, product.dpi_max, DPI_STEP, product.max_stages)
            .with_xy_independent_dpi(true)
            .with_polling_rates(supported_rates(min_hz, max_hz))
            .with_lods(product.lods.iter().map(|(lod, _)| *lod).collect())
            .with_debounce_range_ms(0, product.max_debounce_ms)
            .with_motion_sync(true)
            .with_angle_snapping(true)
            .with_ripple_control(product.dialect == Dialect::Paged)
            .with_sleep_options_s(product.sleep_options_s().to_vec());
    if product.has_angle_tuning() {
        capabilities.with_angle_tuning_range(-MAX_ANGLE_DEG, MAX_ANGLE_DEG)
    } else {
        capabilities
    }
}

impl<T: HidTransport> Peripheral for XviDevice<T> {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::empty()
            .with_pointer(self.product.dialect != Dialect::BatteryOnly)
            .with_battery(true)
            .with_buttons(!self.product.buttons().is_empty())
    }

    fn refresh(&mut self) -> CoreResult<()> {
        let length = if self.product.dialect == Dialect::BatteryOnly {
            3
        } else {
            16
        };
        let data = self.read_page(length, page::DEVICE, cmd::FIRMWARE, &[])?;
        if let Some(version) = decode_firmware(&data) {
            self.info.firmware_version = Some(version);
        }
        if self.product.dialect == Dialect::Paged
            && let Ok(data) = self.read_page(1, page::DEVICE, cmd::ACTIVE_PROFILE, &[])
        {
            self.profile = data[0].max(1);
        }
        Ok(())
    }

    fn as_pointer(&self) -> Option<&dyn PointerDevice> {
        self.capabilities()
            .has_pointer()
            .then_some(self as &dyn PointerDevice)
    }

    fn as_pointer_mut(&mut self) -> Option<&mut dyn PointerDevice> {
        self.capabilities()
            .has_pointer()
            .then_some(self as &mut dyn PointerDevice)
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

impl<T: HidTransport> PageAccess for XviDevice<T> {
    fn read(&mut self, length: u8, page: u8, command: u8, args: &[u8]) -> CoreResult<Vec<u8>> {
        self.read_page(length, page, command, args)
    }

    fn write(&mut self, length: u8, page: u8, command: u8, args: &[u8]) -> CoreResult<()> {
        self.write_page(length, page, command, args)
    }

    fn is_dry_run(&self) -> bool {
        self.transport.is_dry_run()
    }
}

impl<T: HidTransport> ButtonController for XviDevice<T> {
    fn button_capabilities(&self) -> ButtonCapabilities {
        buttons::capabilities(self.product.buttons())
    }

    fn read_buttons(&mut self) -> CoreResult<ButtonSnapshot> {
        let capabilities = self.button_capabilities();
        let profile = self.profile;
        buttons::read_buttons(self, profile, &capabilities)
    }

    fn set_button(&mut self, button: ButtonId, action: ButtonAction) -> CoreResult<()> {
        let capabilities = self.button_capabilities();
        let profile = self.profile;
        buttons::set_button(self, profile, &capabilities, button, action)
    }
}

impl<T: HidTransport> BatteryMonitor for XviDevice<T> {
    fn read_battery(&mut self) -> CoreResult<BatteryStatus> {
        let data = if self.product.dialect == Dialect::GWolves {
            self.read_short(short_length(short_cmd::BATTERY), short_cmd::BATTERY)?
        } else {
            self.read_page(2, page::DEVICE, cmd::BATTERY, &[])?
        };
        Ok(decode_battery(&data))
    }
}

impl<T: HidTransport> PointerDevice for XviDevice<T> {
    fn pointer_capabilities(&self) -> PointerCapabilities {
        self.pointer_caps.clone()
    }

    fn read_pointer_state(&mut self) -> CoreResult<PointerSnapshot> {
        let stages = self.read_stages()?;
        let active = self.read_active_stage(stages.len())?;
        let mut polling_code = self.read_setting(POLLING_RATE)?;
        // Wired G-Wolves mice store the receiver's 4000 Hz code but run at 1000 Hz.
        if self.product.dialect == Dialect::GWolves && !self.is_wireless() && polling_code == 0x40 {
            polling_code = 0x01;
        }
        let mut state = PointerSnapshot::new(active, stages, decode_polling_rate(polling_code)?);
        if let Ok(code) = self.read_setting(LIFT_OFF)
            && let Some((lod, _)) = self.product.lods.iter().find(|(_, known)| *known == code)
        {
            state = state.with_lod(*lod);
        }
        if let Ok(ms) = self.read_setting(DEBOUNCE) {
            state = state.with_debounce_ms(DebounceMs::new(ms));
        }
        if let Ok(raw) = self.read_setting(MOTION_SYNC) {
            state = state.with_motion_sync(raw == 1);
        }
        if let Ok(raw) = self.read_setting(ANGLE_SNAPPING) {
            state = state.with_angle_snapping(raw == 1);
        }
        if self.pointer_caps.supports_ripple_control {
            let args = [self.profile];
            let command = cmd::RIPPLE_CONTROL | cmd::READ;
            if let Ok(data) = self.read_page(2, page::PROFILE, command, &args) {
                state = state.with_ripple_control(data[1] == 1);
            }
        }
        let args = [self.profile];
        if !self.pointer_caps.sleep_options_s.is_empty()
            && let Ok(data) = self.read_page(3, page::DEVICE, cmd::SLEEP | cmd::READ, &args)
            && let Some(seconds) = decode_sleep(&data)
        {
            state = state.with_sleep_timeout_s(seconds);
        }
        if self.pointer_caps.angle_tuning_range.is_some()
            && let Ok(data) = self.read_page(2, page::PROFILE, cmd::ANGLE_TUNING | cmd::READ, &args)
        {
            state = state.with_angle_tuning_deg(i8::from_le_bytes([data[1]]));
        }
        Ok(state)
    }

    fn set_dpi_stages(&mut self, stages: &[DpiStage], active_ix: u8) -> CoreResult<()> {
        self.pointer_caps.validate_dpi_stages(stages, active_ix)?;
        let args = encode_dpi_stages(self.profile, stages)?;
        if self.product.dialect == Dialect::GWolves {
            let count = self.read_stages()?.len();
            if self.read_active_stage(count)? != active_ix {
                return Err(STAGE_SELECTION_UNDOCUMENTED);
            }
        }
        let length = if self.product.dialect == Dialect::GWolves {
            30
        } else {
            u8::try_from(args.len()).unwrap_or(u8::MAX)
        };
        self.write_page(length, page::PROFILE, cmd::DPI_STAGES, &args)?;
        if self.product.dialect == Dialect::GWolves {
            return Ok(());
        }
        let args = [self.profile, active_ix + 1];
        self.write_page(2, page::PROFILE, cmd::ACTIVE_STAGE, &args)
    }

    fn set_active_dpi_stage(&mut self, stage_ix: u8) -> CoreResult<()> {
        if self.product.dialect == Dialect::GWolves {
            return Err(STAGE_SELECTION_UNDOCUMENTED);
        }
        let count = self.read_stages()?.len();
        if usize::from(stage_ix) >= count {
            return Err(CoreError::OutOfRange {
                field: "active_dpi_stage",
                actual: stage_ix.to_string(),
                expected: format!("0..{count}"),
            });
        }
        let args = [self.profile, stage_ix + 1];
        self.write_page(2, page::PROFILE, cmd::ACTIVE_STAGE, &args)
    }

    fn set_polling_rate(&mut self, rate: PollingRateHz) -> CoreResult<()> {
        self.pointer_caps.validate_polling_rate(rate)?;
        self.write_setting(POLLING_RATE, encode_polling_rate(rate))
    }

    fn set_lod(&mut self, lod: LiftOffDistance) -> CoreResult<()> {
        self.pointer_caps.validate_lod(lod)?;
        let code = self
            .product
            .lods
            .iter()
            .find(|(known, _)| *known == lod)
            .map(|(_, code)| *code)
            .ok_or(CoreError::UnsupportedCapability("lift_off_distance"))?;
        self.write_setting(LIFT_OFF, code)
    }

    fn set_debounce_ms(&mut self, debounce: DebounceMs) -> CoreResult<()> {
        self.pointer_caps.validate_debounce(debounce)?;
        self.write_setting(DEBOUNCE, debounce.value())
    }

    fn set_motion_sync(&mut self, enabled: bool) -> CoreResult<()> {
        self.write_setting(MOTION_SYNC, u8::from(enabled))
    }

    fn set_angle_snapping(&mut self, enabled: bool) -> CoreResult<()> {
        self.write_setting(ANGLE_SNAPPING, u8::from(enabled))
    }

    fn set_ripple_control(&mut self, enabled: bool) -> CoreResult<()> {
        if !self.pointer_caps.supports_ripple_control {
            return Err(CoreError::UnsupportedCapability("ripple_control"));
        }
        let args = [self.profile, u8::from(enabled)];
        self.write_page(2, page::PROFILE, cmd::RIPPLE_CONTROL, &args)
    }

    fn set_sleep_timeout(&mut self, seconds: u16) -> CoreResult<()> {
        self.pointer_caps.validate_sleep_timeout(seconds)?;
        let args = encode_sleep(self.profile, seconds);
        self.write_page(3, page::DEVICE, cmd::SLEEP, &args)
    }

    fn set_angle_tuning(&mut self, degrees: i8) -> CoreResult<()> {
        self.pointer_caps.validate_angle_tuning(degrees)?;
        let [raw] = degrees.to_le_bytes();
        let args = [self.profile, raw];
        self.write_page(2, page::PROFILE, cmd::ANGLE_TUNING, &args)
    }
}
