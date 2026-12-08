//! Tracks Windows HID interface arrivals and removals without opening devices.

use std::ffi::c_void;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_NOTIFY_ACTION, CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL,
    CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL, CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER,
    CM_NOTIFY_FILTER_0_0, CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE, CM_Register_Notification,
    CR_SUCCESS, HCMNOTIFICATION,
};
use windows_sys::Win32::Devices::HumanInterfaceDevice::GUID_DEVINTERFACE_HID;

static REVISION: AtomicU64 = AtomicU64::new(0);
static REGISTERED: OnceLock<bool> = OnceLock::new();

/// A process-wide change counter. Sample it **before** taking an inventory so changes
/// during enumeration cause another check. If registration fails, callers must poll.
pub fn revision() -> Option<u64> {
    REGISTERED
        .get_or_init(register)
        .then(|| REVISION.load(Ordering::Acquire))
}

fn register() -> bool {
    let mut filter = CM_NOTIFY_FILTER {
        cbSize: u32::try_from(size_of::<CM_NOTIFY_FILTER>())
            .expect("Windows filter size fits DWORD"),
        FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
        ..Default::default()
    };
    filter.u.DeviceInterface = CM_NOTIFY_FILTER_0_0 {
        ClassGuid: GUID_DEVINTERFACE_HID,
    };
    let mut handle = ptr::null_mut();
    // SAFETY: Windows copies the filter and writes one handle. This single registration
    // lives until process exit. The callback uses only static storage, even at shutdown.
    unsafe {
        CM_Register_Notification(
            &raw const filter,
            ptr::null(),
            Some(changed),
            &raw mut handle,
        ) == CR_SUCCESS
    }
}

unsafe extern "system" fn changed(
    _: HCMNOTIFICATION,
    _: *const c_void,
    action: CM_NOTIFY_ACTION,
    _: *const CM_NOTIFY_EVENT_DATA,
    _: u32,
) -> u32 {
    if matches!(
        action,
        CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL | CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL
    ) {
        REVISION.fetch_add(1, Ordering::Release);
    }
    0
}
