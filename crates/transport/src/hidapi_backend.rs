//! Native Windows `hidapi` backend implementing [`HidEnumerator`] and [`HidTransport`].

use std::ffi::CString;
use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use hidapi::{BusType, DeviceInfo as HidapiDeviceInfo, HidApi, HidDevice};

use crate::descriptor::{HidBusType, HidDeviceDescriptor};
use crate::error::{TransportError, TransportResult};
use crate::traits::{HidEnumerator, HidTransport};

/// The parts of a `hidapi` context the enumerator uses, so tests can count bus scans.
trait HidContext: Sized {
    /// Creates a context, which scans the bus.
    fn create() -> TransportResult<Self>;
    fn rescan(&mut self) -> TransportResult<()>;
    fn descriptors(&self) -> Vec<HidDeviceDescriptor>;
    fn open_interface(
        &self,
        descriptor: &HidDeviceDescriptor,
    ) -> TransportResult<Box<dyn HidTransport>>;
}

impl HidContext for HidApi {
    fn create() -> TransportResult<Self> {
        Self::new().map_err(|err| TransportError::InitFailed(err.to_string()))
    }

    fn rescan(&mut self) -> TransportResult<()> {
        self.refresh_devices()
            .map_err(|err| TransportError::InitFailed(err.to_string()))
    }

    fn descriptors(&self) -> Vec<HidDeviceDescriptor> {
        self.device_list().map(descriptor_from_hidapi).collect()
    }

    fn open_interface(
        &self,
        descriptor: &HidDeviceDescriptor,
    ) -> TransportResult<Box<dyn HidTransport>> {
        let c_path =
            CString::new(descriptor.path.as_str()).map_err(|err| TransportError::OpenFailed {
                path: descriptor.path.clone(),
                reason: format!("path contains interior NUL byte: {err}"),
            })?;

        let device =
            self.open_path(c_path.as_c_str())
                .map_err(|err| TransportError::OpenFailed {
                    path: descriptor.path.clone(),
                    reason: err.to_string(),
                })?;

        Ok(Box::new(HidapiTransport::new(descriptor.clone(), device)))
    }
}

/// One context, created on first use and kept. Only [`Self::enumerate`] scans the bus after
/// that, because opening a path needs no device list.
struct SharedContext<C>(Mutex<Option<C>>);

impl<C: HidContext> SharedContext<C> {
    fn enumerate(&self) -> TransportResult<Vec<HidDeviceDescriptor>> {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut devices = if let Some(context) = slot.as_mut() {
            context.rescan()?;
            context.descriptors()
        } else {
            // A new context has just scanned, so it is not rescanned.
            slot.insert(C::create()?).descriptors()
        };

        // Sort deterministically by VID, PID, Interface #, Usage Page, Usage ID, Path.
        devices.sort_by(|a, b| {
            (
                a.vid,
                a.pid,
                a.interface_number,
                a.usage_page,
                a.usage_id,
                &a.path,
            )
                .cmp(&(
                    b.vid,
                    b.pid,
                    b.interface_number,
                    b.usage_page,
                    b.usage_id,
                    &b.path,
                ))
        });

        Ok(devices)
    }

    fn open_path(
        &self,
        descriptor: &HidDeviceDescriptor,
    ) -> TransportResult<Box<dyn HidTransport>> {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(context) = slot.as_ref() {
            context.open_interface(descriptor)
        } else {
            slot.insert(C::create()?).open_interface(descriptor)
        }
    }
}

/// Native OS HID enumerator backed by `hidapi`.
pub struct HidapiEnumerator {
    context: SharedContext<HidApi>,
}

impl fmt::Debug for HidapiEnumerator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HidapiEnumerator").finish_non_exhaustive()
    }
}

impl Default for HidapiEnumerator {
    fn default() -> Self {
        Self::new()
    }
}

impl HidapiEnumerator {
    pub const fn new() -> Self {
        Self {
            context: SharedContext(Mutex::new(None)),
        }
    }
}

impl HidEnumerator for HidapiEnumerator {
    fn enumerate(&self) -> TransportResult<Vec<HidDeviceDescriptor>> {
        self.context.enumerate()
    }

    fn open_path(
        &self,
        descriptor: &HidDeviceDescriptor,
    ) -> TransportResult<Box<dyn HidTransport>> {
        self.context.open_path(descriptor)
    }
}

/// Live USB HID transport wrapping an opened `hidapi::HidDevice`.
///
/// `Mutex<HidDevice>` provides `Sync` safely without `unsafe` because `hidapi::HidDevice` is `Send`.
pub struct HidapiTransport {
    descriptor: HidDeviceDescriptor,
    device: Mutex<HidDevice>,
}

impl fmt::Debug for HidapiTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HidapiTransport")
            .field("descriptor", &self.descriptor)
            .finish_non_exhaustive()
    }
}

impl HidapiTransport {
    pub fn new(descriptor: HidDeviceDescriptor, device: HidDevice) -> Self {
        Self {
            descriptor,
            device: Mutex::new(device),
        }
    }
}

impl HidTransport for HidapiTransport {
    fn descriptor(&self) -> &HidDeviceDescriptor {
        &self.descriptor
    }

    fn send_output_report(&mut self, report: &[u8]) -> TransportResult<usize> {
        let device = self
            .device
            .lock()
            .map_err(|_| TransportError::Io("HID device mutex poisoned".to_owned()))?;
        device
            .write(report)
            .map_err(|err| TransportError::Io(err.to_string()))
    }

    fn read_input_report(&mut self, buf: &mut [u8], timeout: Duration) -> TransportResult<usize> {
        let timeout_ms = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
        let device = self
            .device
            .lock()
            .map_err(|_| TransportError::Io("HID device mutex poisoned".to_owned()))?;
        let bytes_read = device
            .read_timeout(buf, timeout_ms)
            .map_err(|err| TransportError::Io(err.to_string()))?;
        if bytes_read == 0 {
            return Err(TransportError::Timeout {
                timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
            });
        }
        Ok(bytes_read)
    }

    fn drain_input_reports(&mut self) -> TransportResult<usize> {
        const MAX_DRAIN_REPORTS: usize = 512;
        let device = self
            .device
            .lock()
            .map_err(|_| TransportError::Io("HID device mutex poisoned".to_owned()))?;
        let mut discard = [0u8; 512];
        let mut drained = 0usize;
        for _ in 0..MAX_DRAIN_REPORTS {
            let bytes_read = device
                .read_timeout(&mut discard, 0)
                .map_err(|err| TransportError::Io(err.to_string()))?;
            if bytes_read == 0 {
                break;
            }
            drained += 1;
        }
        Ok(drained)
    }

    fn send_feature_report(&mut self, report: &[u8]) -> TransportResult<()> {
        let device = self
            .device
            .lock()
            .map_err(|_| TransportError::Io("HID device mutex poisoned".to_owned()))?;
        device
            .send_feature_report(report)
            .map_err(|err| TransportError::Io(err.to_string()))
    }

    fn get_feature_report(&mut self, buf: &mut [u8]) -> TransportResult<usize> {
        let device = self
            .device
            .lock()
            .map_err(|_| TransportError::Io("HID device mutex poisoned".to_owned()))?;
        device
            .get_feature_report(buf)
            .map_err(|err| TransportError::Io(err.to_string()))
    }
}

fn descriptor_from_hidapi(info: &HidapiDeviceInfo) -> HidDeviceDescriptor {
    let path = info.path().to_string_lossy().into_owned();
    let bus_type = match info.bus_type() {
        BusType::Usb => HidBusType::Usb,
        BusType::Bluetooth => HidBusType::Bluetooth,
        BusType::I2c => HidBusType::I2c,
        BusType::Spi => HidBusType::Spi,
        BusType::Unknown => HidBusType::Unknown,
    };

    HidDeviceDescriptor::new(
        info.vendor_id(),
        info.product_id(),
        info.usage_page(),
        info.usage(),
        info.interface_number(),
        path,
    )
    .with_release_number(info.release_number())
    .with_bus_type(bus_type)
    .with_strings(
        info.manufacturer_string().map(str::to_owned),
        info.product_string().map(str::to_owned),
        info.serial_number().map(str::to_owned),
    )
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::mock::MockHidTransport;

    thread_local! {
        static SCANS: Cell<usize> = const { Cell::new(0) };
    }

    struct CountingContext;

    impl HidContext for CountingContext {
        fn create() -> TransportResult<Self> {
            SCANS.set(SCANS.get() + 1);
            Ok(Self)
        }

        fn rescan(&mut self) -> TransportResult<()> {
            SCANS.set(SCANS.get() + 1);
            Ok(())
        }

        fn descriptors(&self) -> Vec<HidDeviceDescriptor> {
            [2, 1]
                .map(|pid| HidDeviceDescriptor::new(1, pid, 0xFF00, 1, 0, format!("mock://{pid}")))
                .to_vec()
        }

        fn open_interface(
            &self,
            descriptor: &HidDeviceDescriptor,
        ) -> TransportResult<Box<dyn HidTransport>> {
            Ok(Box::new(MockHidTransport::new(descriptor.clone())))
        }
    }

    #[test]
    fn each_enumeration_scans_once_however_many_interfaces_are_opened() {
        let shared = SharedContext::<CountingContext>(Mutex::new(None));

        for expected_scans in 1..=3 {
            let devices = shared.enumerate().unwrap();
            assert_eq!(devices.iter().map(|d| d.pid).collect::<Vec<_>>(), [1, 2]);
            for descriptor in &devices {
                shared.open_path(descriptor).unwrap();
            }
            assert_eq!(SCANS.get(), expected_scans);
        }
    }
}
