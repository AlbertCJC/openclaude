//! Native shell behaviors ported from the retired Tauri shell
//! (`docs/rust-desktop-plan.md` P5): tray menu, single-instance focus and
//! autostart. The engine runs in-process — no sidecar, no token handshake.
//! Windows gets the real implementation; other targets get no-ops.

use eframe::egui;

/// Show a folder in the system's file manager.
pub fn open_folder(dir: &std::path::Path) {
    let program = if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(program).arg(dir).spawn();
}

/// Brings the already-running window to the front (second launch).
#[cfg(windows)]
pub fn focus_existing() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetForegroundWindow, ShowWindow, SW_RESTORE,
    };
    if let Some(hwnd) = find_window() {
        unsafe {
            ShowWindow(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
        }
    }
}

#[cfg(not(windows))]
pub fn focus_existing() {}

/// The main window, by winit's class and our title: the title alone also
/// matches an Explorer window on a folder named OpenClaude.
#[cfg(windows)]
fn find_window() -> Option<windows_sys::Win32::Foundation::HWND> {
    use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;
    let title: Vec<u16> = "OpenClaude\0".encode_utf16().collect();
    let class: Vec<u16> = "Window Class\0".encode_utf16().collect();
    let hwnd = unsafe { FindWindowW(class.as_ptr(), title.as_ptr()) };
    (!hwnd.is_null()).then_some(hwnd)
}

#[cfg(windows)]
pub fn spawn_tray(ctx: egui::Context) {
    tray::spawn(ctx);
}

#[cfg(not(windows))]
pub fn spawn_tray(_ctx: egui::Context) {}

/// Ends the tray thread so its icon is removed before the process exits.
#[cfg(windows)]
pub fn stop_tray() {
    tray::stop();
}

#[cfg(not(windows))]
pub fn stop_tray() {}

/// Whether Setup is closing the app. It waits only ten seconds, and has
/// already said that a reply stops, so nothing may be asked then.
#[cfg(windows)]
pub fn setup_is_closing() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    // Held by `rust/installer/openclaude.nsi` while it closes the app.
    let name: Vec<u16> = "OpenClaudeClosing\0".encode_utf16().collect();
    let mutex = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()) };
    if mutex.is_null() {
        return false;
    }
    unsafe { CloseHandle(mutex) };
    true
}

#[cfg(not(windows))]
pub fn setup_is_closing() -> bool {
    false
}

/// A native yes-or-no question over the window.
pub fn confirm(window: &eframe::Frame, question: &str) -> bool {
    rfd::MessageDialog::new()
        .set_parent(window)
        .set_title("OpenClaude")
        .set_description(question)
        .set_level(rfd::MessageLevel::Warning)
        .set_buttons(rfd::MessageButtons::YesNo)
        .show()
        == rfd::MessageDialogResult::Yes
}

/// The one way into Bypass mode: a native dialog, so nothing the agent runs can
/// answer it through the app's settings.
pub fn confirm_bypass() -> bool {
    rfd::MessageDialog::new()
        .set_title("Turn on Bypass permissions?")
        .set_description(
            "OpenClaude will run every command, edit and web request without asking and without \
             a safety check. A bad instruction hidden in a file or web page could delete files or \
             send your data out.\n\nUse it only on a project you have backed up. Your deny and ask \
             rules still apply.",
        )
        .set_level(rfd::MessageLevel::Warning)
        .set_buttons(rfd::MessageButtons::OkCancel)
        .show()
        == rfd::MessageDialogResult::Ok
}

// ------------------------------------------------------------------ tray

#[cfg(windows)]
mod tray {
    use super::find_window;
    use eframe::egui;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem};
    use tray_icon::{Icon, TrayIconBuilder};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsWindowVisible, PostThreadMessageW, WM_QUIT,
    };

    static THREAD_ID: AtomicU32 = AtomicU32::new(0);
    static HANDLE: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

    /// Runs the tray on its own thread: tray-icon needs a Win32 message pump
    /// on the thread that owns the icon, and eframe's winit loop is not
    /// ours to borrow. Menu clicks act on the egui context directly; sending
    /// a viewport command wakes eframe's event loop.
    pub fn spawn(ctx: egui::Context) {
        let handle = std::thread::spawn(move || {
            if let Err(e) = run(ctx) {
                // Best-effort: without a tray the app still runs (quitting is
                // the window close button); release builds have no console.
                eprintln!("tray unavailable: {e}");
            }
        });
        *HANDLE.lock().unwrap() = Some(handle);
    }

    pub fn stop() {
        let tid = THREAD_ID.swap(0, Ordering::AcqRel);
        if tid != 0 {
            unsafe { PostThreadMessageW(tid, WM_QUIT, 0, 0) };
        }
        if let Some(handle) = HANDLE.lock().unwrap().take() {
            let _ = handle.join();
        }
    }

    fn run(ctx: egui::Context) -> Result<(), String> {
        let menu = Menu::new();
        let show_hide = MenuItem::new("Show/Hide window", true, None);
        let quit = MenuItem::new("Quit", true, None);
        menu.append(&show_hide).map_err(|e| e.to_string())?;
        menu.append(&quit).map_err(|e| e.to_string())?;
        // The exe's embedded icon (rust/assets/icon.ico via build.rs), so the
        // installed app needs no sidecar files.
        let icon = Icon::from_resource(1, None).map_err(|e| e.to_string())?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_icon(icon)
            .with_tooltip("OpenClaude")
            .build()
            .map_err(|e| e.to_string())?;
        let (show_id, quit_id) = (show_hide.id().clone(), quit.id().clone());
        MenuEvent::set_event_handler(Some(Arc::new(move |ev| {
            if *ev.id() == show_id {
                toggle(&ctx);
            } else if *ev.id() == quit_id {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        })));
        THREAD_ID.store(
            unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() },
            Ordering::Release,
        );
        // Keep the items alive alongside the menu until the tray is dropped.
        let items = (show_hide, quit);
        pump();
        drop((items, tray));
        Ok(())
    }

    fn toggle(ctx: &egui::Context) {
        // Read real visibility: egui's ViewportInfo doesn't track
        // set_visible, and a second launch can show the window behind our back.
        let visible = find_window().is_some_and(|hwnd| unsafe { IsWindowVisible(hwnd) != 0 });
        if visible {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        } else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
    }

    /// Win32 message pump for the tray thread; WM_QUIT comes from `stop`.
    fn pump() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, TranslateMessage, MSG,
        };
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

// -------------------------------------------------------------- autostart

/// Opt-in Windows autostart: the HKCU Run key IS the setting's storage, so
/// there is nothing extra to persist. Best-effort — a failed write is
/// reflected by the checkbox re-reading the registry next frame.
pub mod autostart {
    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE: &str = "OpenClaude";

    #[cfg(windows)]
    pub fn enabled() -> bool {
        read().is_some()
    }

    /// Returns whether the registry now matches the request.
    #[cfg(windows)]
    pub fn set(on: bool) -> bool {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        let Ok((key, _)) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_KEY) else {
            return false;
        };
        if on {
            match std::env::current_exe() {
                Ok(exe) => key
                    .set_value(VALUE, &format!("\"{}\"", exe.display()))
                    .is_ok(),
                Err(_) => false,
            }
        } else {
            let _ = key.delete_value(VALUE);
            !enabled()
        }
    }

    #[cfg(windows)]
    fn read() -> Option<String> {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(RUN_KEY)
            .and_then(|k| k.get_value::<String, _>(VALUE))
            .ok()
    }

    #[cfg(not(windows))]
    pub fn enabled() -> bool {
        false
    }

    #[cfg(not(windows))]
    pub fn set(_on: bool) -> bool {
        false
    }

    #[cfg(all(test, windows))]
    mod tests {
        use super::*;

        #[test]
        fn autostart_roundtrip() {
            let original = read();
            assert!(set(true));
            assert!(read().is_some());
            assert!(set(false));
            assert!(read().is_none());
            // Put the user's entry back exactly as it was.
            if let Some(v) = original {
                use winreg::enums::HKEY_CURRENT_USER;
                use winreg::RegKey;
                let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
                    .create_subkey(RUN_KEY)
                    .unwrap();
                key.set_value(VALUE, &v).unwrap();
            }
        }
    }
}
