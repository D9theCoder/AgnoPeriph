//! One `AgnoPeriph` per Windows sign-in session.
//!
//! A second launch hands over to the first and exits, so two processes never poll the
//! same devices, add two tray icons or overwrite each other's config.

use std::thread;

use agnoperiph_winsys::instance::{self, Claim};

pub use agnoperiph_winsys::instance::PrimaryInstance;

const INSTANCE_NAME: &str = r"Local\AgnoPeriph.Instance";
const MOCK_INSTANCE_NAME: &str = r"Local\AgnoPeriph.Instance.Mock";

/// What a new launch should do.
#[derive(Debug)]
pub enum Launch {
    /// Start the app. `None` when Windows could not set up the guard.
    Start(Option<PrimaryInstance>),
    /// Another `AgnoPeriph` is running: exit.
    HandedOver,
}

/// The name a launch claims. `--mock` runs touch no hardware, so they neither block the
/// real app nor are blocked by it.
pub fn instance_name(use_mock: bool) -> &'static str {
    if use_mock {
        MOCK_INSTANCE_NAME
    } else {
        INSTANCE_NAME
    }
}

/// Takes `name` for this launch, or hands over to the instance that holds it.
pub fn claim(name: &str, start_minimized: bool) -> Launch {
    match instance::claim(name) {
        Ok(Claim::Primary(primary)) => Launch::Start(Some(primary)),
        Ok(Claim::Running(running)) => {
            eprintln!("AgnoPeriph is already running");
            // A sign-in start must not pop up the window of an app that is already up.
            if !start_minimized && let Err(err) = running.request_show() {
                eprintln!("failed to show the running AgnoPeriph: {err}");
            }
            Launch::HandedOver
        }
        Err(err) => {
            eprintln!("failed to check for a running AgnoPeriph: {err}");
            Launch::Start(None)
        }
    }
}

/// Calls `show` on a background thread each time a later launch asks for the window,
/// until it returns `false`.
pub fn on_show_request(instance: PrimaryInstance, mut show: impl FnMut() -> bool + Send + 'static) {
    // The thread owns the instance, which keeps the name taken while the app runs.
    thread::spawn(move || {
        while matches!(instance.wait_for_show_request(None), Ok(true)) {
            if !show() {
                break;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    /// A name no other test and no running app uses.
    fn unique(label: &str) -> String {
        format!(r"Local\AgnoPeriph.UiTest.{}.{label}", std::process::id())
    }

    fn first_launch(name: &str, start_minimized: bool) -> PrimaryInstance {
        match claim(name, start_minimized) {
            Launch::Start(Some(instance)) => instance,
            other => panic!("expected to own {name}, got {other:?}"),
        }
    }

    #[test]
    fn a_second_launch_asks_the_first_for_its_window_and_exits() {
        let name = unique("second");
        let (sender, receiver) = mpsc::channel();
        on_show_request(first_launch(&name, true), move || sender.send(()).is_ok());

        for _ in 0..2 {
            assert!(matches!(claim(&name, false), Launch::HandedOver));
            receiver
                .recv_timeout(Duration::from_secs(5))
                .expect("the first launch is asked to show its window");
        }
    }

    #[test]
    fn a_second_minimized_launch_exits_without_showing_the_window() {
        let name = unique("minimized");
        let first = first_launch(&name, false);

        assert!(matches!(claim(&name, true), Launch::HandedOver));

        assert!(!first.wait_for_show_request(Some(Duration::ZERO)).unwrap());
    }

    #[test]
    fn a_launch_after_the_app_quit_starts_normally() {
        let name = unique("relaunch");
        drop(first_launch(&name, false));
        let _relaunched = first_launch(&name, false);
    }

    #[test]
    fn mock_and_real_runs_do_not_block_each_other() {
        let real = unique(instance_name(false).trim_start_matches(r"Local\"));
        let mock = unique(instance_name(true).trim_start_matches(r"Local\"));
        assert_ne!(real, mock);

        let _real = first_launch(&real, false);
        let _mock = first_launch(&mock, false);
    }
}
