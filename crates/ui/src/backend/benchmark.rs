//! Read-only timings for the desktop's background work. Run the ignored test in release mode.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::hint::black_box;
use std::time::Instant;

use super::{LiveHidService, PeripheralService, lock};
use crate::game_profiles::{ActiveProcessWatcher, discover_installed_games};

fn measure(operation: &str, iterations: u32, mut work: impl FnMut()) {
    work();
    for sample in 1..=9 {
        let start = Instant::now();
        for _ in 0..iterations {
            work();
        }
        println!(
            "BENCH,{operation},{sample},{iterations},{}",
            start.elapsed().as_nanos()
        );
    }
}

#[test]
#[ignore = "benchmarks the host's HID inventory, process list, and installed games"]
fn desktop_background_work() {
    let service = LiveHidService::new();
    // Seed the same reference set as identify(), without opening a peripheral or sending reports.
    let attached = service.changed_interfaces().unwrap().unwrap_or_default();
    println!("supported_interfaces={}", attached.len());
    lock(&service.state).attached = attached;
    measure("unchanged_hid_poll", 32, || {
        assert!(black_box(&service).changed_interfaces().unwrap().is_none());
    });

    let mut watcher = ActiveProcessWatcher::new();
    measure("process_snapshot", 8, || {
        watcher.refresh();
        assert!(!black_box(watcher.running_exes()).is_empty());
    });

    let games = discover_installed_games();
    let mut digest = DefaultHasher::new();
    for game in &games {
        (&game.name, &game.exe_name, &game.exe_path).hash(&mut digest);
    }
    println!(
        "game_count={} game_digest={:016x}",
        games.len(),
        digest.finish()
    );
    measure("discover_games", 1, || {
        assert_eq!(black_box(discover_installed_games()), games);
    });
}
