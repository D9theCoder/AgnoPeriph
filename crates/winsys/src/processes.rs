//! Names of the running processes, from a Toolhelp32 snapshot.
//!
//! The snapshot reads the system's process list without opening any process, so it also
//! names processes that deny access, and holds no handle between calls.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, GetLastError, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};

/// Lists process names, reusing its name buffer from one call to the next.
#[derive(Debug, Default)]
pub struct ProcessNames {
    name: String,
}

impl ProcessNames {
    /// Calls `visit` with the executable file name of every running process, without its
    /// directory. A name that is not valid UTF-16 is left out.
    ///
    /// # Errors
    ///
    /// Returns the Windows error when the process list cannot be read, possibly after
    /// `visit` has seen part of it.
    pub fn for_each(&mut self, mut visit: impl FnMut(&str)) -> io::Result<()> {
        self.for_each_with_ids(|_, _, name| visit(name))
    }

    /// Like [`Self::for_each`], with each process's id and the id of the process that
    /// started it before its name. That parent may have exited since, and Windows may have
    /// given its id to a newer process.
    ///
    /// # Errors
    ///
    /// As for [`Self::for_each`].
    pub fn for_each_with_ids(&mut self, mut visit: impl FnMut(u32, u32, &str)) -> io::Result<()> {
        // SAFETY: takes no pointers.
        let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a valid handle that this call opened and nothing else closes.
        let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut entry = PROCESSENTRY32W {
            dwSize: u32::try_from(size_of::<PROCESSENTRY32W>()).map_err(io::Error::other)?,
            ..PROCESSENTRY32W::default()
        };
        // SAFETY: the snapshot is open, and `entry` is writable and carries its size.
        let mut found = unsafe { Process32FirstW(snapshot.as_raw_handle(), &raw mut entry) };
        while found != 0 {
            if entry.th32ProcessID == 0 {
                // Toolhelp calls it "[System Process]"; this is the name matched before.
                visit(0, 0, "Idle");
            } else if self.decode(&entry.szExeFile) {
                visit(entry.th32ProcessID, entry.th32ParentProcessID, &self.name);
            }
            // SAFETY: as for `Process32FirstW`.
            found = unsafe { Process32NextW(snapshot.as_raw_handle(), &raw mut entry) };
        }
        // SAFETY: reads the calling thread's last error, set by the call that ended the loop.
        if unsafe { GetLastError() } == ERROR_NO_MORE_FILES {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Decodes the NUL-terminated `units` into `self.name`.
    fn decode(&mut self, units: &[u16]) -> bool {
        let units = units.split(|&unit| unit == 0).next().unwrap_or_default();
        self.name.clear();
        for decoded in char::decode_utf16(units.iter().copied()) {
            let Ok(character) = decoded else {
                return false;
            };
            self.name.push(character);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;
    use std::process::{Command, Stdio};

    use super::*;

    const CHILD: &str = "AGNOPERIPH_WINSYS_SNAPSHOT_CHILD";

    fn names() -> Vec<String> {
        let mut names = Vec::new();
        ProcessNames::default()
            .for_each(|name| names.push(name.to_owned()))
            .unwrap();
        names
    }

    /// Does nothing in a normal run. Started as a child, it stays alive until killed.
    #[test]
    fn waits_when_started_as_a_child() {
        if std::env::var_os(CHILD).is_some() {
            let _ = std::io::stdin().read_to_end(&mut Vec::new());
        }
    }

    #[test]
    fn lists_a_long_non_ascii_executable_name_in_full() {
        let directory =
            std::env::temp_dir().join(format!("agnoperiph-winsys-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let name = format!("Spiel-Ünï-游戏-🎮-{}.EXE", "x".repeat(100));
        let executable = directory.join(&name);
        std::fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
        let mut child = Command::new(&executable)
            .args(["--exact", "processes::tests::waits_when_started_as_a_child"])
            .env(CHILD, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();

        let names = names();

        child.kill().unwrap();
        child.wait().unwrap();
        let _ = std::fs::remove_dir_all(&directory);
        assert!(names.contains(&name), "{name} not in {names:?}");
    }

    #[test]
    fn lists_processes_that_cannot_be_opened() {
        let names = names();
        for expected in ["Idle", "System"] {
            assert!(names.iter().any(|name| name == expected), "{names:?}");
        }
    }

    #[test]
    fn names_this_process_and_its_child_with_their_ids() {
        let own_name = std::env::current_exe()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "processes::tests::waits_when_started_as_a_child"])
            .env(CHILD, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let (own_id, child_id) = (std::process::id(), child.id());
        let mut own = None;
        let mut child_parent = None;
        ProcessNames::default()
            .for_each_with_ids(|id, parent, name| {
                if id == own_id {
                    own = Some(name.to_owned());
                } else if id == child_id {
                    child_parent = Some(parent);
                }
            })
            .unwrap();

        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(own.as_deref(), Some(own_name.as_str()));
        assert_eq!(child_parent, Some(own_id));
    }

    #[test]
    fn leaves_out_a_name_that_is_not_utf16() {
        let mut processes = ProcessNames::default();
        assert!(!processes.decode(&[0xD800, 0]));
        assert!(processes.decode(&[u16::from(b'a'), 0, u16::from(b'b')]));
        assert_eq!(processes.name, "a");
    }
}
