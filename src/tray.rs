use crate::autostart::{disable_autostart, enable_autostart, is_autostart_enabled};
use crate::config::{AppPaths, BypassMode};
use crate::elevate::to_wide;
use crate::engine::uri::uri_to_singbox_outbound;
use crate::qbit::apply_qbit_optimization;
use crate::supervisor::{SnapshotHandle, SupervisorCmd, TrayStatusKind};
use crate::ui::{refresh_main_window, show_main_window};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, OpenClipboard,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIIF_INFO, NIIF_WARNING, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP,
    NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIcon, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, PostMessageW, PostQuitMessage, RegisterClassW, SetForegroundWindow,
    SetWindowLongPtrW, TrackPopupMenu, TranslateMessage, CW_USEDEFAULT, GWLP_USERDATA,
    HICON, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, TPM_BOTTOMALIGN,
    TPM_LEFTBUTTON, TPM_RETURNCMD, TPM_RIGHTALIGN, WM_APP, WM_DESTROY, WM_LBUTTONUP, WM_NULL,
    WM_RBUTTONUP, WNDCLASSW,
};

const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
pub const WM_SUPERVISOR_NOTIFY: u32 = WM_APP + 2;
const CF_UNICODETEXT: u32 = 13;

const ID_OPEN_UI: usize = 1000;
const ID_TOGGLE: usize = 1001;
const ID_RETUNE: usize = 1002;
const ID_PROBE_NOW: usize = 1003;
const ID_IMPORT_CLIPBOARD: usize = 1004;
const ID_OPT_QBIT: usize = 1005;
const ID_AUTOSTART: usize = 1006;
const ID_OPEN_DATA_DIR: usize = 1007;
const ID_EXIT: usize = 1008;

const ID_MODE_AUTO: usize = 2001;
const ID_MODE_WARP_QUIC: usize = 2002;
const ID_MODE_WARP_HTTP2: usize = 2003;
const ID_MODE_CUSTOM: usize = 2004;
const ID_MODE_DIRECT_DPI: usize = 2005;

struct TrayState {
    tx: Sender<SupervisorCmd>,
    snapshot: SnapshotHandle,
    cancel_tuning: Arc<AtomicBool>,
    paths: AppPaths,
    qbit_port: u16,
    main_hwnd: HWND,
    icons: StatusIcons,
    current_status: TrayStatusKind,
}

struct StatusIcons {
    stopped: HICON,
    tuning: HICON,
    connected: HICON,
    warning: HICON,
}

impl StatusIcons {
    fn create_all() -> Self {
        Self {
            stopped: make_solid_dot_icon(0x7A, 0x84, 0x94),
            tuning: make_solid_dot_icon(0xF5, 0x9E, 0x0B),
            connected: make_solid_dot_icon(0x10, 0xB9, 0x81),
            warning: make_solid_dot_icon(0xEF, 0x44, 0x44),
        }
    }

    fn for_kind(&self, kind: TrayStatusKind) -> HICON {
        match kind {
            TrayStatusKind::Stopped => self.stopped,
            TrayStatusKind::Tuning => self.tuning,
            TrayStatusKind::Connected => self.connected,
            TrayStatusKind::Warning => self.warning,
        }
    }
}

impl Drop for StatusIcons {
    fn drop(&mut self) {
        unsafe {
            for icon in [self.stopped, self.tuning, self.connected, self.warning] {
                if !icon.is_null() {
                    DestroyIcon(icon);
                }
            }
        }
    }
}

fn make_solid_dot_icon(r: u8, g: u8, b: u8) -> HICON {
    const W: i32 = 16;
    const H: i32 = 16;
    let mut color = [0u8; (W * H * 4) as usize];
    let mut and_mask = [0u8; ((W * H) / 8) as usize];

    for y in 0..H {
        for x in 0..W {
            let idx = ((y * W + x) * 4) as usize;

            // Bottom-right status dot badge (center 12.2, 12.2)
            let ddx = x as f32 - 12.2;
            let ddy = y as f32 - 12.2;
            let dot_dist = (ddx * ddx + ddy * ddy).sqrt();

            // Shield glyph inside 16x16 grid
            let in_squircle = !((x == 0 || x == 15) && (y == 0 || y == 15));
            let shield_half_w = if y <= 3 {
                5.5
            } else if y <= 8 {
                5.2 - (y - 3) as f32 * 0.15
            } else {
                (4.4 - (y - 8) as f32 * 0.72).max(0.0)
            };
            let cx = x as f32 - 7.5;
            let in_shield = (2..=13).contains(&y) && cx.abs() <= shield_half_w;
            let in_bolt = matches!(
                (x, y),
                (8, 4) | (7, 5) | (8, 5) | (6, 6) | (7, 6) | (6, 7) | (7, 7) | (8, 7) | (9, 7) | (7, 8) | (8, 8) | (7, 9) | (6, 10)
            );

            if dot_dist <= 3.3 {
                let (pr, pg, pb) = if dot_dist <= 2.3 {
                    (r, g, b)
                } else {
                    (14, 18, 28)
                };
                color[idx] = pb;
                color[idx + 1] = pg;
                color[idx + 2] = pr;
                color[idx + 3] = 255;
            } else if in_squircle {
                let (pr, pg, pb) = if in_bolt {
                    (255u8, 255u8, 255u8)
                } else if in_shield {
                    // Warm orange-to-amber gradient vertically across shield
                    let t = ((y - 2) as f32 / 11.0).clamp(0.0, 1.0);
                    (
                        249u8,
                        (165.0 - t * 65.0) as u8,
                        (38.0 - t * 20.0) as u8,
                    )
                } else if x == 0 || x == 15 || y == 0 || y == 15 {
                    (46u8, 62u8, 92u8)
                } else {
                    (15u8, 22u8, 36u8)
                };
                color[idx] = pb;
                color[idx + 1] = pg;
                color[idx + 2] = pr;
                color[idx + 3] = 255;
            } else {
                let byte_idx = ((y * W + x) / 8) as usize;
                let bit = 7 - ((x as usize) % 8);
                and_mask[byte_idx] |= 1 << bit;
            }
        }
    }

    unsafe {
        CreateIcon(
            ptr::null_mut(),
            W,
            H,
            1,
            32,
            and_mask.as_ptr(),
            color.as_ptr(),
        )
    }
}

fn copy_wide_trunc(dst: &mut [u16], text: &str) {
    dst.fill(0);
    for (i, ch) in text.encode_utf16().take(dst.len().saturating_sub(1)).enumerate() {
        dst[i] = ch;
    }
}

fn update_tray_icon(hwnd: HWND, state: &mut TrayState) {
    let snap = state.snapshot.lock().ok().map(|mut g| {
        let toast = g.toast.take();
        (
            g.status,
            g.headline.clone(),
            g.probe_line.clone(),
            toast,
        )
    });

    let Some((status, headline, probe_line, toast)) = snap else {
        return;
    };
    state.current_status = status;

    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_ICON | NIF_TIP;
    nid.hIcon = state.icons.for_kind(status);

    let tip = format!("Sidestep-GT: {headline}\n{probe_line}");
    copy_wide_trunc(&mut nid.szTip, &tip);

    if let Some((title, body, is_warn)) = toast {
        nid.uFlags |= NIF_INFO;
        copy_wide_trunc(&mut nid.szInfoTitle, &title);
        copy_wide_trunc(&mut nid.szInfo, &body);
        nid.dwInfoFlags = if is_warn { NIIF_WARNING } else { NIIF_INFO };
    }

    unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

pub fn show_balloon(hwnd: HWND, title: &str, body: &str, is_warn: bool) {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_INFO;
    copy_wide_trunc(&mut nid.szInfoTitle, title);
    copy_wide_trunc(&mut nid.szInfo, body);
    nid.dwInfoFlags = if is_warn { NIIF_WARNING } else { NIIF_INFO };
    unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

pub fn read_clipboard_text() -> Option<String> {
    unsafe {
        if OpenClipboard(ptr::null_mut()) == 0 {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        let result = if !handle.is_null() {
            let locked = GlobalLock(handle) as *const u16;
            if !locked.is_null() {
                let mut len = 0usize;
                while *locked.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(locked, len);
                let text = String::from_utf16_lossy(slice);
                GlobalUnlock(handle);
                Some(text)
            } else {
                None
            }
        } else {
            None
        };
        CloseClipboard();
        result
    }
}

fn show_context_menu(hwnd: HWND, state: &TrayState) {
    let snap = state.snapshot.lock().ok().map(|g| g.clone());
    let Some(snap) = snap else { return };

    unsafe {
        let menu = CreatePopupMenu();
        let mode_menu = CreatePopupMenu();
        if menu.is_null() || mode_menu.is_null() {
            return;
        }

        let head_w = to_wide(&snap.headline);
        let probe_w = to_wide(&snap.probe_line);
        AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, head_w.as_ptr());
        AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, probe_w.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());

        AppendMenuW(menu, MF_STRING, ID_OPEN_UI, to_wide("Open Sidestep-GT").as_ptr());
        let toggle_label = if snap.is_connected || snap.status == TrayStatusKind::Tuning {
            "Disconnect"
        } else {
            "Connect (Traffic Only)"
        };
        AppendMenuW(menu, MF_STRING, ID_TOGGLE, to_wide(toggle_label).as_ptr());
        AppendMenuW(menu, MF_STRING, ID_RETUNE, to_wide("Re-Tune Now").as_ptr());
        AppendMenuW(menu, MF_STRING, ID_PROBE_NOW, to_wide("Run Probe Check Now").as_ptr());

        let mode_flag = |m: BypassMode| {
            if snap.mode == m {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            }
        };
        AppendMenuW(mode_menu, mode_flag(BypassMode::Auto), ID_MODE_AUTO, to_wide(BypassMode::Auto.label()).as_ptr());
        AppendMenuW(mode_menu, mode_flag(BypassMode::WarpMasqueQuic), ID_MODE_WARP_QUIC, to_wide(BypassMode::WarpMasqueQuic.label()).as_ptr());
        AppendMenuW(mode_menu, mode_flag(BypassMode::WarpMasqueHttp2), ID_MODE_WARP_HTTP2, to_wide(BypassMode::WarpMasqueHttp2.label()).as_ptr());
        AppendMenuW(mode_menu, mode_flag(BypassMode::CustomRelay), ID_MODE_CUSTOM, to_wide(BypassMode::CustomRelay.label()).as_ptr());
        AppendMenuW(mode_menu, mode_flag(BypassMode::DirectDpiOnly), ID_MODE_DIRECT_DPI, to_wide(BypassMode::DirectDpiOnly.label()).as_ptr());

        AppendMenuW(menu, MF_POPUP, mode_menu as usize, to_wide("Mode").as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());

        AppendMenuW(
            menu,
            MF_STRING,
            ID_IMPORT_CLIPBOARD,
            to_wide("Import Tunnel Link from Clipboard").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING,
            ID_OPT_QBIT,
            to_wide("Optimize qBittorrent Settings").as_ptr(),
        );

        let autostart_flag = if is_autostart_enabled() {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        AppendMenuW(
            menu,
            autostart_flag,
            ID_AUTOSTART,
            to_wide("Autostart on Login (No UAC)").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING,
            ID_OPEN_DATA_DIR,
            to_wide("Open Config & Logs Folder").as_ptr(),
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
        AppendMenuW(menu, MF_STRING, ID_EXIT, to_wide("Exit").as_ptr());

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTALIGN | TPM_BOTTOMALIGN | TPM_LEFTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            ptr::null(),
        );
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);

        match cmd as usize {
            ID_OPEN_UI => {
                show_main_window(state.main_hwnd);
            }
            ID_TOGGLE => {
                if snap.status == TrayStatusKind::Tuning {
                    state.cancel_tuning.store(true, Ordering::Relaxed);
                } else {
                    let _ = state.tx.send(SupervisorCmd::Toggle);
                }
            }
            ID_RETUNE => {
                let _ = state.tx.send(SupervisorCmd::RetuneNow);
            }
            ID_PROBE_NOW => {
                let _ = state.tx.send(SupervisorCmd::ProbeNow);
            }
            ID_MODE_AUTO => {
                let _ = state.tx.send(SupervisorCmd::SetMode(BypassMode::Auto));
            }
            ID_MODE_WARP_QUIC => {
                let _ = state.tx.send(SupervisorCmd::SetMode(BypassMode::WarpMasqueQuic));
            }
            ID_MODE_WARP_HTTP2 => {
                let _ = state.tx.send(SupervisorCmd::SetMode(BypassMode::WarpMasqueHttp2));
            }
            ID_MODE_CUSTOM => {
                if !snap.has_custom_relay {
                    show_balloon(
                        hwnd,
                        "No Custom Relay Configured",
                        "Copy a vless://, trojan://, hy2://, or ss:// link and click 'Import Tunnel Link from Clipboard'.",
                        true,
                    );
                } else {
                    let _ = state.tx.send(SupervisorCmd::SetMode(BypassMode::CustomRelay));
                }
            }
            ID_MODE_DIRECT_DPI => {
                let _ = state.tx.send(SupervisorCmd::SetMode(BypassMode::DirectDpiOnly));
            }
            ID_IMPORT_CLIPBOARD => match read_clipboard_text() {
                Some(text) => match uri_to_singbox_outbound(&text) {
                    Ok(_) => {
                        let _ = state.tx.send(SupervisorCmd::SetCustomRelay(text.trim().to_string()));
                        show_balloon(
                            hwnd,
                            "Tunnel Link Imported",
                            "Switched to Custom Relay (Traffic Only) and connecting...",
                            false,
                        );
                    }
                    Err(e) => {
                        show_balloon(hwnd, "Invalid Tunnel Link", &e, true);
                    }
                },
                None => {
                    show_balloon(
                        hwnd,
                        "Clipboard Empty",
                        "Copy a vless://, trojan://, hy2://, or ss:// link first.",
                        true,
                    );
                }
            },
            ID_OPT_QBIT => match apply_qbit_optimization(state.qbit_port) {
                Ok(msg) => show_balloon(hwnd, "qBittorrent Optimized", &msg, false),
                Err(err) => show_balloon(hwnd, "qBittorrent Helper", &err, true),
            },
            ID_AUTOSTART => {
                let res = if is_autostart_enabled() {
                    disable_autostart().map(|()| "Autostart disabled.")
                } else {
                    enable_autostart(state.paths.portable).map(|()| "Autostart enabled (Task Scheduler).")
                };
                match res {
                    Ok(msg) => show_balloon(hwnd, "Sidestep-GT Autostart", msg, false),
                    Err(err) => show_balloon(hwnd, "Autostart Error", &err, true),
                }
            }
            ID_OPEN_DATA_DIR => {
                let _ = Command::new("explorer")
                    .arg(&state.paths.data_dir)
                    .creation_flags(0x0800_0000)
                    .spawn();
            }
            ID_EXIT => {
                let _ = state.tx.send(SupervisorCmd::Shutdown);
                if !state.main_hwnd.is_null() {
                    DestroyWindow(state.main_hwnd);
                }
                DestroyWindow(hwnd);
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayState;
    match msg {
        WM_TRAY_CALLBACK => {
            let ev = (lparam & 0xffff) as u32;
            if !ptr.is_null() {
                if ev == WM_LBUTTONUP {
                    show_main_window((*ptr).main_hwnd);
                } else if ev == WM_RBUTTONUP {
                    show_context_menu(hwnd, &*ptr);
                }
            }
            0
        }
        WM_SUPERVISOR_NOTIFY => {
            if !ptr.is_null() {
                update_tray_icon(hwnd, &mut *ptr);
                refresh_main_window((*ptr).main_hwnd);
            }
            0
        }
        WM_DESTROY => {
            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = 1;
            Shell_NotifyIconW(NIM_DELETE, &nid);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub fn create_tray_window() -> Result<HWND, String> {
    unsafe {
        let hinstance = GetModuleHandleW(ptr::null());
        let class_name = to_wide("SidestepGTTrayWindow");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: ptr::null_mut(),
            hCursor: ptr::null_mut(),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            to_wide("Sidestep-GT").as_ptr(),
            0,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            ptr::null_mut(),
            ptr::null_mut(),
            hinstance,
            ptr::null(),
        );
        if hwnd.is_null() {
            return Err("Failed to create hidden Win32 tray window".to_string());
        }
        Ok(hwnd)
    }
}

pub fn run_tray_loop(
    hwnd: HWND,
    main_hwnd: HWND,
    tx: Sender<SupervisorCmd>,
    snapshot: SnapshotHandle,
    cancel_tuning: Arc<AtomicBool>,
    paths: AppPaths,
    qbit_port: u16,
) {
    let icons = StatusIcons::create_all();
    let state = Box::new(TrayState {
        tx,
        snapshot,
        cancel_tuning,
        paths,
        qbit_port,
        main_hwnd,
        icons,
        current_status: TrayStatusKind::Stopped,
    });

    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_CALLBACK;
        nid.hIcon = state.icons.stopped;
        copy_wide_trunc(&mut nid.szTip, "Sidestep-GT: Starting...");
        Shell_NotifyIconW(NIM_ADD, &nid);

        let state_ptr = Box::into_raw(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(state_ptr));
    }
}
