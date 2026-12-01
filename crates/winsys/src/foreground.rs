//! Notice of foreground window changes, from a `WinEvent` hook.
//!
//! The hook is out of context: Windows queues each event to the thread that set it, which
//! therefore runs a message loop and does nothing else. No code is injected into other
//! processes and none of them is opened.

use std::cell::RefCell;
use std::io;
use std::ptr::null_mut;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_SYSTEM_FOREGROUND, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW,
    PostThreadMessageW, WINEVENT_OUTOFCONTEXT, WM_QUIT, WM_USER,
};

type OnChange = Box<dyn Fn() + Send>;

thread_local! {
    /// The hook procedure takes no context pointer, but runs on the thread that set it.
    static ON_CHANGE: RefCell<Option<OnChange>> = const { RefCell::new(None) };
}

/// A running foreground hook. Dropping it removes the hook and ends its thread.
#[derive(Debug)]
pub struct ForegroundHook {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl ForegroundHook {
    /// Calls `on_change` on the hook's own thread whenever the foreground window changes.
    ///
    /// `on_change` must not block: further events, and dropping the hook, wait for it.
    ///
    /// # Errors
    ///
    /// Returns an error when the thread cannot be started or Windows refuses the hook.
    pub fn new(on_change: impl Fn() + Send + 'static) -> io::Result<Self> {
        let (ready, started) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("foreground-hook".to_owned())
            .spawn(move || run(Box::new(on_change), &ready))?;
        let thread_id = started.recv().map_err(io::Error::other)??;
        Ok(Self {
            thread_id,
            thread: Some(thread),
        })
    }
}

impl Drop for ForegroundHook {
    fn drop(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        // SAFETY: takes no pointers. The thread made its message queue before reporting its
        // id, and keeps running until this message arrives.
        let posted = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) } != 0;
        // A thread that could not be told to stop is left to end with the process, because
        // joining it would hang.
        if posted || thread.is_finished() {
            let _ = thread.join();
        }
    }
}

/// The hook thread: sets the hook, pumps messages until `WM_QUIT`, then removes it.
fn run(on_change: OnChange, ready: &mpsc::Sender<io::Result<u32>>) {
    let mut message = MSG::default();
    // SAFETY: `message` is writable. Peeking creates this thread's message queue, so that a
    // `WM_QUIT` posted as soon as the id is reported is not lost.
    unsafe { PeekMessageW(&raw mut message, null_mut(), WM_USER, WM_USER, PM_NOREMOVE) };
    ON_CHANGE.set(Some(on_change));
    // SAFETY: an out-of-context hook takes no module handle, and `on_event` has the
    // signature Windows calls and lives as long as the program.
    let hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            null_mut(),
            Some(on_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    if hook.is_null() {
        let _ = ready.send(Err(io::Error::other("Windows refused the foreground hook")));
    } else {
        // SAFETY: takes no pointers.
        let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));
        // SAFETY: `message` is writable, and a null window takes this thread's messages.
        // The result is 0 for `WM_QUIT` and -1 on failure.
        while unsafe { GetMessageW(&raw mut message, null_mut(), 0, 0) } > 0 {
            // SAFETY: `message` was just filled in by `GetMessageW`.
            unsafe { DispatchMessageW(&raw const message) };
        }
        // SAFETY: `hook` was set by this thread and is removed once.
        unsafe { UnhookWinEvent(hook) };
    }
    ON_CHANGE.set(None);
}

/// Called by Windows from inside this thread's `GetMessageW`.
unsafe extern "system" fn on_event(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _window: HWND,
    _object: i32,
    _child: i32,
    _event_thread: u32,
    _time: u32,
) {
    ON_CHANGE.with_borrow(|on_change| {
        if let Some(on_change) = on_change {
            on_change();
        }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn dropping_the_hook_ends_its_thread_and_releases_the_callback() {
        let callback_owner = Arc::new(());
        let held = Arc::clone(&callback_owner);
        let hook = ForegroundHook::new(move || {
            let _ = &held;
        })
        .unwrap();
        assert_eq!(Arc::strong_count(&callback_owner), 2);

        drop(hook);

        assert_eq!(Arc::strong_count(&callback_owner), 1);
    }

    #[test]
    fn an_event_calls_the_callback_of_its_thread() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        ON_CHANGE.set(Some(Box::new(move || {
            counted.fetch_add(1, Ordering::Relaxed);
        })));

        // SAFETY: `on_event` reads none of its arguments.
        unsafe {
            on_event(null_mut(), EVENT_SYSTEM_FOREGROUND, null_mut(), 0, 0, 0, 0);
        }
        ON_CHANGE.set(None);

        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }
}
