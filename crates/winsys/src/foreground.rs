//! Notice of foreground window changes, from a `WinEvent` hook, and which process owns the
//! foreground window.
//!
//! The hook is out of context: Windows queues each event to the thread that set it, which
//! therefore runs a message loop and does nothing else. No code is injected into other
//! processes and none of them is opened.

use std::cell::RefCell;
use std::io;
use std::ptr::null_mut;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_SYSTEM_FOREGROUND, EnumChildWindows, GetClassNameW,
    GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, MSG, PM_NOREMOVE, PeekMessageW,
    PostThreadMessageW, WINEVENT_OUTOFCONTEXT, WM_QUIT, WM_USER,
};
use windows_sys::core::BOOL;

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

/// The window in the foreground when [`foreground_window`] was called.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ForegroundWindow {
    /// Id of the process that owns the window, as the process list names it. For a Store
    /// (UWP) app, whose frame `ApplicationFrameHost.exe` owns, it is the app's own process.
    pub process_id: u32,
    /// Whether the window is the shell's window switcher (Alt+Tab or Task View), which
    /// holds the foreground only while the user picks the next window.
    pub is_window_switcher: bool,
}

/// Window classes of the shell's window switchers: Alt+Tab on Windows 11, on Windows 10, the
/// classic one, and the window that briefly holds the foreground during a switch.
const SWITCHER_CLASSES: [&str; 4] = [
    "XamlExplorerHostIslandWindow",
    "MultitaskingViewFrame",
    "TaskSwitcherWnd",
    "ForegroundStaging",
];

/// Class of the frame that `ApplicationFrameHost.exe` draws around a Store (UWP) app. The
/// app's own process owns a window inside it.
const APP_FRAME_CLASS: &str = "ApplicationFrameWindow";

/// Room for any class in [`SWITCHER_CLASSES`]; a longer class name is cut and matches none.
const CLASS_CAPACITY: usize = 64;

/// The window in the foreground now and the process that owns it, without opening that
/// process. `None` while no window has the foreground, as during some switches.
pub fn foreground_window() -> Option<ForegroundWindow> {
    // SAFETY: takes no pointers.
    let window = unsafe { GetForegroundWindow() };
    if window.is_null() {
        return None;
    }
    let mut process_id = 0u32;
    // SAFETY: `process_id` is writable. A window that has closed since makes the call fail
    // and leave the id at 0.
    unsafe { GetWindowThreadProcessId(window, &raw mut process_id) };
    if process_id == 0 {
        return None;
    }
    let mut class = [0u16; CLASS_CAPACITY];
    let capacity = i32::try_from(class.len()).ok()?;
    // SAFETY: `class` is writable for `capacity` units. The result is the length copied,
    // without the terminating NUL, or 0 on failure.
    let length = unsafe { GetClassNameW(window, class.as_mut_ptr(), capacity) };
    let class = class
        .get(..usize::try_from(length).unwrap_or(0))
        .unwrap_or_default();
    let process_id = if is_class(class, APP_FRAME_CLASS) {
        // While the app is starting or suspended, the frame holds no window of it.
        hosted_app_process(window, process_id).unwrap_or(process_id)
    } else {
        process_id
    };
    Some(ForegroundWindow {
        process_id,
        is_window_switcher: is_switcher_class(class),
    })
}

/// The process of a window inside `frame` that `host_id` does not own: the Store app that
/// `ApplicationFrameHost.exe` shows in that frame.
fn hosted_app_process(frame: HWND, host_id: u32) -> Option<u32> {
    struct Search {
        host_id: u32,
        found: u32,
    }

    /// Stops at the first child window that another process owns.
    unsafe extern "system" fn visit(child: HWND, state: LPARAM) -> BOOL {
        // SAFETY: `state` is the address of the `Search` that `hosted_app_process` lends to
        // `EnumChildWindows`, which calls this only before it returns.
        let search = unsafe { &mut *(state as *mut Search) };
        let mut process_id = 0u32;
        // SAFETY: `process_id` is writable; a closed window leaves it at 0.
        unsafe { GetWindowThreadProcessId(child, &raw mut process_id) };
        if process_id != 0 && process_id != search.host_id {
            search.found = process_id;
            return 0;
        }
        1
    }

    let mut search = Search { host_id, found: 0 };
    // SAFETY: `visit` matches `WNDENUMPROC` and reads `search` only during this call. The
    // result only says whether the walk ended early, which `found` already tells.
    unsafe { EnumChildWindows(frame, Some(visit), (&raw mut search) as LPARAM) };
    (search.found != 0).then_some(search.found)
}

/// Whether the UTF-16 window class `class` is `name`.
fn is_class(class: &[u16], name: &str) -> bool {
    name.encode_utf16().eq(class.iter().copied())
}

/// Whether the UTF-16 window class `class` is one of [`SWITCHER_CLASSES`].
fn is_switcher_class(class: &[u16]) -> bool {
    SWITCHER_CLASSES.iter().any(|name| is_class(class, name))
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
    fn recognises_only_the_window_switcher_classes() {
        let utf16 = |name: &str| name.encode_utf16().collect::<Vec<_>>();
        for class in SWITCHER_CLASSES {
            assert!(is_switcher_class(&utf16(class)), "{class}");
        }
        for class in [
            "",
            "Notepad",
            "UnrealWindow",
            "TaskSwitcherWn",
            "taskswitcherwnd",
        ] {
            assert!(!is_switcher_class(&utf16(class)), "{class}");
        }
    }

    #[test]
    fn recognises_the_store_app_frame_class() {
        let utf16 = |name: &str| name.encode_utf16().collect::<Vec<_>>();
        assert!(is_class(&utf16("ApplicationFrameWindow"), APP_FRAME_CLASS));
        for class in ["", "ApplicationFrameWindo", "Windows.UI.Core.CoreWindow"] {
            assert!(!is_class(&utf16(class), APP_FRAME_CLASS), "{class}");
        }
    }

    #[test]
    fn foreground_window_names_a_process_or_none() {
        // A test runner may have no foreground window, but one it reports has an owner.
        if let Some(window) = foreground_window() {
            assert_ne!(window.process_id, 0);
        }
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
