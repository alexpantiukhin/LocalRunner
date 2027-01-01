//! Windows: console control events, and a hidden window for the end of the session, which a
//! process that has loaded `user32` does not get as a console event.

use super::StopCause;
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tokio::signal::windows;
use tokio::sync::broadcast as queue;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW,
    ENDSESSION_LOGOFF, MSG, WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSW,
};

/// How long the end of a session is held for the role to write its stop down.
const HELD: Duration = Duration::from_secs(5);

static ENDING: OnceLock<queue::Sender<StopCause>> = OnceLock::new();
static DONE: OnceLock<Mutex<mpsc::Receiver<()>>> = OnceLock::new();
static TOLD: OnceLock<mpsc::Sender<()>> = OnceLock::new();

pub(super) fn finished() {
    if let Some(told) = TOLD.get() {
        let _ = told.send(());
    }
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION if wparam != 0 => {
            let logoff = lparam as u32 & ENDSESSION_LOGOFF != 0;
            let cause = match logoff {
                true => StopCause::Logoff,
                false => StopCause::WindowsShutdown,
            };
            if let Some(ending) = ENDING.get() {
                let _ = ending.send(cause);
            }
            if let Some(done) = DONE.get() {
                let done = done.lock().unwrap_or_else(|e| e.into_inner());
                let _ = done.recv_timeout(HELD);
            }
            0
        }
        _ => DefWindowProcW(window, message, wparam, lparam),
    }
}

fn pump() {
    let class: Vec<u16> = "al-localrunner-session\0".encode_utf16().collect();
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let mut described: WNDCLASSW = std::mem::zeroed();
        described.lpfnWndProc = Some(procedure);
        described.hInstance = instance;
        described.lpszClassName = class.as_ptr();
        if RegisterClassW(&described) == 0 {
            return;
        }
        let window = CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        if window.is_null() {
            return;
        }
        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
            DispatchMessageW(&message);
        }
    }
}

/// Each call gets the ends of a session from then on; the window is made by the first one.
fn session_end() -> queue::Receiver<StopCause> {
    ENDING
        .get_or_init(|| {
            let (told, done) = mpsc::channel();
            let _ = TOLD.set(told);
            let _ = DONE.set(Mutex::new(done));
            std::thread::spawn(pump);
            queue::channel(1).0
        })
        .subscribe()
}

macro_rules! console_event {
    ($listen:path) => {
        async {
            match $listen() {
                Ok(mut s) => {
                    s.recv().await;
                }
                Err(_) => std::future::pending().await,
            }
        }
    };
}

pub(super) async fn watch() -> StopCause {
    let mut session = session_end();
    let session = async {
        match session.recv().await {
            Ok(cause) => cause,
            Err(_) => std::future::pending().await,
        }
    };
    tokio::select! {
        cause = session => cause,
        _ = console_event!(windows::ctrl_c) => StopCause::CtrlC,
        _ = console_event!(windows::ctrl_break) => StopCause::CtrlC,
        _ = console_event!(windows::ctrl_close) => StopCause::ConsoleClosed,
        _ = console_event!(windows::ctrl_logoff) => StopCause::Logoff,
        _ = console_event!(windows::ctrl_shutdown) => StopCause::WindowsShutdown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_watch_gets_the_end_of_the_session() {
        drop(session_end());
        let mut again = session_end();
        finished();
        unsafe { procedure(std::ptr::null_mut(), WM_ENDSESSION, 1, 0) };
        assert_eq!(again.try_recv(), Ok(StopCause::WindowsShutdown));
    }
}
