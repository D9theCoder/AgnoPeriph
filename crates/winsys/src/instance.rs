//! One running instance per name, built on a named auto-reset event.
//!
//! The event is both the marker that an instance is running and the channel a later
//! launch uses to ask it to show itself. One kernel object for both leaves no gap in which
//! a later launch sees the marker before the channel exists. Windows removes it when the
//! owning process ends, however it ends.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

/// The outcome of [`claim`].
#[derive(Debug)]
pub enum Claim {
    /// This process now owns the name.
    Primary(PrimaryInstance),
    /// Another instance already owns the name.
    Running(RunningInstance),
}

/// Ownership of an instance name, released when dropped or when the process ends.
#[derive(Debug)]
pub struct PrimaryInstance {
    show_requested: OwnedHandle,
}

/// Another instance that owns the name.
#[derive(Debug)]
pub struct RunningInstance {
    /// `None` when that instance runs with higher privileges and denies access.
    show_requested: Option<OwnedHandle>,
}

/// Takes `name`, or reports the instance that already holds it.
///
/// A `Local\` prefix scopes the name to the current sign-in session.
///
/// # Errors
///
/// Returns the Windows error when the name can be neither created nor opened.
pub fn claim(name: &str) -> io::Result<Claim> {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call. Null security attributes
    // are allowed, and make the handle one that child processes do not inherit. An
    // inherited handle would let the update installer keep the name taken.
    let raw = unsafe { CreateEventW(std::ptr::null(), 0, 0, wide.as_ptr()) };
    // SAFETY: reads the calling thread's last error, before anything can overwrite it.
    let code = unsafe { GetLastError() };
    if raw.is_null() {
        if code == ERROR_ACCESS_DENIED {
            return Ok(Claim::Running(RunningInstance {
                show_requested: None,
            }));
        }
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a valid handle that this call opened and nothing else closes.
    let show_requested = unsafe { OwnedHandle::from_raw_handle(raw) };
    Ok(if code == ERROR_ALREADY_EXISTS {
        Claim::Running(RunningInstance {
            show_requested: Some(show_requested),
        })
    } else {
        Claim::Primary(PrimaryInstance { show_requested })
    })
}

impl PrimaryInstance {
    /// Blocks until another launch asks this instance to show itself, or `timeout`
    /// passes; `None` waits without limit. Returns whether a request arrived.
    ///
    /// A request made while nothing waits is kept for the next call.
    ///
    /// # Errors
    ///
    /// Returns the Windows error when the wait fails.
    pub fn wait_for_show_request(&self, timeout: Option<Duration>) -> io::Result<bool> {
        let millis = timeout.map_or(INFINITE, |timeout| {
            u32::try_from(timeout.as_millis()).unwrap_or(INFINITE - 1)
        });
        // SAFETY: the handle stays open for as long as `self` is borrowed.
        match unsafe { WaitForSingleObject(self.show_requested.as_raw_handle(), millis) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl RunningInstance {
    /// Asks the running instance to show itself.
    ///
    /// # Errors
    ///
    /// Returns an error when that instance cannot be signalled, as when it runs elevated
    /// and this process does not.
    pub fn request_show(&self) -> io::Result<()> {
        let Some(show_requested) = &self.show_requested else {
            return Err(io::ErrorKind::PermissionDenied.into());
        };
        // Windows lets a background process raise its window only when the process that
        // may take the foreground, here this new launch, allows it.
        // SAFETY: takes no pointers. A refusal only leaves the taskbar button flashing.
        unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        // SAFETY: the handle stays open for as long as `self` is borrowed.
        if unsafe { SetEvent(show_requested.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE_FLAG_INHERIT};

    use super::*;

    /// A name no other test and no running app uses.
    fn unique(label: &str) -> String {
        format!(
            r"Local\AgnoPeriph.WinsysTest.{}.{label}",
            std::process::id()
        )
    }

    fn primary(name: &str) -> PrimaryInstance {
        match claim(name).unwrap() {
            Claim::Primary(instance) => instance,
            Claim::Running(_) => panic!("{name} is already taken"),
        }
    }

    fn running(name: &str) -> RunningInstance {
        match claim(name).unwrap() {
            Claim::Running(instance) => instance,
            Claim::Primary(_) => panic!("{name} was free"),
        }
    }

    fn asked_to_show(instance: &PrimaryInstance) -> bool {
        instance
            .wait_for_show_request(Some(Duration::ZERO))
            .unwrap()
    }

    #[test]
    fn a_later_claim_finds_the_first_and_wakes_it_once_per_request() {
        let name = unique("request");
        let first = primary(&name);
        let second = running(&name);
        assert!(!asked_to_show(&first));

        second.request_show().unwrap();
        drop(second);

        assert!(asked_to_show(&first));
        assert!(!asked_to_show(&first));
    }

    #[test]
    fn dropping_the_owner_frees_the_name() {
        let name = unique("release");
        drop(primary(&name));
        let _again = primary(&name);
    }

    #[test]
    fn different_names_do_not_block_each_other() {
        let _first = primary(&unique("one"));
        let _second = primary(&unique("two"));
    }

    #[test]
    fn child_processes_do_not_inherit_the_name() {
        let instance = primary(&unique("inherit"));
        let mut flags = 0;
        // SAFETY: the handle is open and `flags` is a valid place for the result.
        let ok = unsafe {
            GetHandleInformation(instance.show_requested.as_raw_handle(), &raw mut flags)
        };
        assert_ne!(ok, 0);
        assert_eq!(flags & HANDLE_FLAG_INHERIT, 0);
    }

    #[test]
    fn an_instance_that_denies_access_cannot_be_asked_to_show() {
        let denied = RunningInstance {
            show_requested: None,
        };
        assert_eq!(
            denied.request_show().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }
}
