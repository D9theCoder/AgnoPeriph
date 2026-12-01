//! Kept alone in its own test binary, so no other test opens handles while it counts.

use agnoperiph_winsys::processes::ProcessNames;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

fn handle_count() -> u32 {
    let mut count = 0;
    // SAFETY: the pseudo handle is always valid and `count` is writable.
    let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &raw mut count) };
    assert_ne!(ok, 0);
    count
}

#[test]
fn polling_keeps_no_handle_per_process() {
    // Far below the number of processes on any Windows install.
    const SLACK: u32 = 10;
    let mut processes = ProcessNames::default();
    let mut running = 0;
    let before = handle_count();

    for _ in 0..50 {
        running = 0;
        processes.for_each(|_| running += 1).unwrap();
    }

    let after = handle_count();
    assert!(running > 2 * SLACK, "only {running} processes");
    assert!(
        after <= before + SLACK,
        "handles grew from {before} to {after} with {running} processes"
    );
}
