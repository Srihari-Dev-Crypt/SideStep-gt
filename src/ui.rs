use crate::autostart::{disable_autostart, enable_autostart, is_autostart_enabled};
use crate::config::{AppPaths, BypassMode};
use crate::elevate::to_wide;
use crate::engine::uri::uri_to_singbox_outbound;
use crate::net_tweaks::{
    apply_gaming_network_tweaks, are_gaming_tweaks_applied, restore_gaming_network_tweaks,
};
use crate::probe::ProbeOutcome;
use crate::qbit::apply_qbit_optimization;
use crate::supervisor::{SnapshotHandle, SupervisorCmd, TrayStatusKind, UiSnapshot};
use crate::tray::{read_clipboard_text, show_balloon};
use crate::tuner::RouteBenchmarkStatus;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
    EndPaint, InvalidateRect, SelectObject, PAINTSTRUCT, SRCCOPY,
};
use windows_sys::Win32::Graphics::GdiPlus::{
    FillModeWinding, FontStyleBold, FontStyleRegular, GdipAddPathArc, GdipClosePathFigure,
    GdipCreateFont, GdipCreateFontFamilyFromName, GdipCreateFromHDC, GdipCreatePath,
    GdipCreatePen1, GdipCreateSolidFill, GdipCreateStringFormat, GdipDeleteBrush,
    GdipDeleteFont, GdipDeleteFontFamily, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen,
    GdipDeleteStringFormat, GdipDrawEllipse, GdipDrawLine, GdipDrawPath, GdipDrawString,
    GdipFillEllipse, GdipFillPath, GdipFillRectangle, GdipSetSmoothingMode,
    GdipSetStringFormatAlign, GdipSetStringFormatLineAlign, GdipSetTextRenderingHint,
    GdiplusShutdown, GdiplusStartup, GdiplusStartupInput, GpBrush, GpFont, GpFontFamily,
    GpGraphics, GpPath, GpPen, GpSolidFill, GpStringFormat, RectF, SmoothingModeAntiAlias,
    StringAlignmentCenter, StringAlignmentNear, TextRenderingHintClearTypeGridFit, UnitPixel,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetSystemMetrics,
    GetWindowLongPtrW, LoadCursorW, LoadImageW, PostQuitMessage, RegisterClassW, SendMessageW,
    SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, ShowWindow, GWLP_USERDATA,
    ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, IMAGE_ICON, LR_DEFAULTCOLOR, SM_CXICON,
    SM_CXSMICON, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_SHOW, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND,
    WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WM_SETICON, WM_TIMER, WNDCLASSW,
    WS_CAPTION, WS_CLIPCHILDREN, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};

const WIN_WIDTH: i32 = 880;
const WIN_HEIGHT: i32 = 750;
const SIDEBAR_W: f32 = 216.0;
const TIMER_ANIM_ID: usize = 1;

// Cloudflare One / WARP dark theme palette (ARGB)
const COL_SIDEBAR: u32 = 0xFF0A_0B0E;
const COL_CANVAS: u32 = 0xFF12_1419;
const COL_CARD: u32 = 0xFF1A_1D25;
const COL_CARD_HOVER: u32 = 0xFF23_2733;
const COL_NAV_ACTIVE: u32 = 0xFF20_242F;
const COL_BORDER: u32 = 0xFF2A_2F3D;
const COL_TEXT: u32 = 0xFFF3_F4F6;
const COL_TEXT_MUTED: u32 = 0xFF9C_A3AF;
const COL_TEXT_DIM: u32 = 0xFF6B_7280;
const COL_WARP_BLUE: u32 = 0xFF4B_93E6;
const COL_WARP_BLUE_HOVER: u32 = 0xFF60_A5FA;
const COL_CF_ORANGE: u32 = 0xFFF6_821F;
const COL_GREEN: u32 = 0xFF10_B981;
const COL_AMBER: u32 = 0xFFF5_9E0B;
const COL_RED: u32 = 0xFFEF_4444;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavTab {
    Home,
    Connectivity,
    GameBoost,
    Settings,
    About,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UiAction {
    Tab(NavTab),
    ToggleConnect,
    ToggleModeDropdown,
    SelectMode(BypassMode),
    RunProbeNow,
    RetuneNow,
    BenchmarkBestRoute,
    ApplyGamingTweaks,
    RestoreGamingTweaks,
    ToggleValorantIsolate,
    CycleTetherInterface,
    ImportRelayClipboard,
    ClearRelay,
    OptimizeQbit,
    ToggleAutostart,
    OpenDataDir,
    ExitApp,
}

#[derive(Clone, Copy)]
struct HitRegion {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    action: UiAction,
}

impl HitRegion {
    fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

pub struct MainWindowState {
    tx: Sender<SupervisorCmd>,
    snapshot: SnapshotHandle,
    cancel_tuning: Arc<AtomicBool>,
    paths: AppPaths,
    qbit_port: u16,
    tray_hwnd: HWND,
    active_tab: NavTab,
    mode_dropdown_open: bool,
    hovered_action: Option<UiAction>,
    hit_regions: Vec<HitRegion>,
    anim_tick: u64,
    autostart_enabled: bool,
    inline_notice: Option<(String, bool)>,
}

pub struct GdiPlusGuard {
    token: usize,
}

impl GdiPlusGuard {
    pub fn init() -> Result<Self, String> {
        let mut token: usize = 0;
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: 0,
            SuppressExternalCodecs: 0,
        };
        let status = unsafe { GdiplusStartup(&mut token, &input, ptr::null_mut()) };
        if status != 0 {
            return Err(format!("GdiplusStartup failed with status {status}"));
        }
        Ok(Self { token })
    }
}

impl Drop for GdiPlusGuard {
    fn drop(&mut self) {
        if self.token != 0 {
            unsafe { GdiplusShutdown(self.token) };
        }
    }
}

pub fn show_main_window(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        InvalidateRect(hwnd, ptr::null(), 0);
    }
}

pub fn refresh_main_window(hwnd: HWND) {
    if !hwnd.is_null() {
        unsafe {
            InvalidateRect(hwnd, ptr::null(), 0);
        }
    }
}

fn make_round_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> *mut GpPath {
    unsafe {
        let mut path: *mut GpPath = ptr::null_mut();
        GdipCreatePath(FillModeWinding, &mut path);
        let d = (r * 2.0).min(w).min(h);
        if d <= 0.1 {
            return path;
        }
        GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
        GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
        GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
        GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
        GdipClosePathFigure(path);
        path
    }
}

unsafe fn fill_rect(g: *mut GpGraphics, x: f32, y: f32, w: f32, h: f32, col: u32) {
    let mut brush: *mut GpSolidFill = ptr::null_mut();
    GdipCreateSolidFill(col, &mut brush);
    GdipFillRectangle(g, brush as *mut GpBrush, x, y, w, h);
    GdipDeleteBrush(brush as *mut GpBrush);
}

unsafe fn fill_round_rect(g: *mut GpGraphics, x: f32, y: f32, w: f32, h: f32, r: f32, col: u32) {
    let path = make_round_rect_path(x, y, w, h, r);
    let mut brush: *mut GpSolidFill = ptr::null_mut();
    GdipCreateSolidFill(col, &mut brush);
    GdipFillPath(g, brush as *mut GpBrush, path);
    GdipDeleteBrush(brush as *mut GpBrush);
    GdipDeletePath(path);
}

unsafe fn stroke_round_rect(
    g: *mut GpGraphics,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    col: u32,
    width: f32,
) {
    let path = make_round_rect_path(x, y, w, h, r);
    let mut pen: *mut GpPen = ptr::null_mut();
    GdipCreatePen1(col, width, UnitPixel, &mut pen);
    GdipDrawPath(g, pen, path);
    GdipDeletePen(pen);
    GdipDeletePath(path);
}

unsafe fn fill_ellipse(g: *mut GpGraphics, x: f32, y: f32, w: f32, h: f32, col: u32) {
    let mut brush: *mut GpSolidFill = ptr::null_mut();
    GdipCreateSolidFill(col, &mut brush);
    GdipFillEllipse(g, brush as *mut GpBrush, x, y, w, h);
    GdipDeleteBrush(brush as *mut GpBrush);
}

unsafe fn stroke_ellipse(g: *mut GpGraphics, x: f32, y: f32, w: f32, h: f32, col: u32, width: f32) {
    let mut pen: *mut GpPen = ptr::null_mut();
    GdipCreatePen1(col, width, UnitPixel, &mut pen);
    GdipDrawEllipse(g, pen, x, y, w, h);
    GdipDeletePen(pen);
}

unsafe fn draw_line(g: *mut GpGraphics, x1: f32, y1: f32, x2: f32, y2: f32, col: u32, width: f32) {
    let mut pen: *mut GpPen = ptr::null_mut();
    GdipCreatePen1(col, width, UnitPixel, &mut pen);
    GdipDrawLine(g, pen, x1, y1, x2, y2);
    GdipDeletePen(pen);
}

unsafe fn draw_text(
    g: *mut GpGraphics,
    text: &str,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    size: f32,
    bold: bool,
    center: bool,
    col: u32,
) {
    let family_name = to_wide("Segoe UI");
    let mut family: *mut GpFontFamily = ptr::null_mut();
    GdipCreateFontFamilyFromName(family_name.as_ptr(), ptr::null_mut(), &mut family);
    if family.is_null() {
        return;
    }
    let style = if bold { FontStyleBold } else { FontStyleRegular };
    let mut font: *mut GpFont = ptr::null_mut();
    GdipCreateFont(family, size, style, UnitPixel, &mut font);

    let mut fmt: *mut GpStringFormat = ptr::null_mut();
    GdipCreateStringFormat(0, 0, &mut fmt);
    GdipSetStringFormatAlign(
        fmt,
        if center {
            StringAlignmentCenter
        } else {
            StringAlignmentNear
        },
    );
    GdipSetStringFormatLineAlign(fmt, StringAlignmentCenter);

    let mut brush: *mut GpSolidFill = ptr::null_mut();
    GdipCreateSolidFill(col, &mut brush);

    let rect = RectF {
        X: x,
        Y: y,
        Width: w,
        Height: h,
    };
    let wide = to_wide(text);
    GdipDrawString(
        g,
        wide.as_ptr(),
        (wide.len() - 1) as i32,
        font,
        &rect,
        fmt,
        brush as *mut GpBrush,
    );

    GdipDeleteBrush(brush as *mut GpBrush);
    GdipDeleteStringFormat(fmt);
    GdipDeleteFont(font);
    GdipDeleteFontFamily(family);
}

unsafe fn draw_cf_logo_mark(g: *mut GpGraphics, x: f32, y: f32, scale: f32, color: u32) {
    // Stylized minimal Cloudflare-inspired orange cloud emblem
    fill_ellipse(g, x + 6.0 * scale, y + 6.0 * scale, 14.0 * scale, 14.0 * scale, color);
    fill_ellipse(g, x + 15.0 * scale, y + 10.0 * scale, 10.0 * scale, 10.0 * scale, color);
    fill_ellipse(g, x + 1.0 * scale, y + 11.0 * scale, 9.0 * scale, 9.0 * scale, color);
    fill_round_rect(g, x + 4.0 * scale, y + 14.0 * scale, 18.0 * scale, 6.0 * scale, 3.0 * scale, color);
}

unsafe fn draw_nav_icon(g: *mut GpGraphics, tab: NavTab, x: f32, y: f32, col: u32) {
    match tab {
        NavTab::Home => {
            draw_line(g, x + 2.0, y + 8.0, x + 8.5, y + 2.0, col, 1.8);
            draw_line(g, x + 8.5, y + 2.0, x + 15.0, y + 8.0, col, 1.8);
            stroke_round_rect(g, x + 4.0, y + 8.0, 9.0, 7.0, 1.5, col, 1.7);
        }
        NavTab::Connectivity => {
            stroke_ellipse(g, x + 2.0, y + 5.0, 5.0, 5.0, col, 1.6);
            stroke_ellipse(g, x + 10.0, y + 2.0, 5.0, 5.0, col, 1.6);
            stroke_ellipse(g, x + 10.0, y + 10.0, 5.0, 5.0, col, 1.6);
            draw_line(g, x + 6.5, y + 6.5, x + 10.5, y + 4.5, col, 1.4);
            draw_line(g, x + 6.5, y + 8.5, x + 10.5, y + 11.5, col, 1.4);
        }
        NavTab::Settings => {
            stroke_ellipse(g, x + 4.5, y + 4.5, 8.0, 8.0, col, 1.7);
            stroke_ellipse(g, x + 2.0, y + 2.0, 13.0, 13.0, col & 0x60FF_FFFF | 0x6000_0000, 1.2);
        }
        NavTab::GameBoost => {
            // Crisp lightning bolt icon for ExitLag-style Game Boost
            draw_line(g, x + 10.5, y + 1.5, x + 4.0, y + 9.0, col, 1.9);
            draw_line(g, x + 4.0, y + 9.0, x + 9.5, y + 9.0, col, 1.9);
            draw_line(g, x + 9.5, y + 9.0, x + 6.5, y + 15.5, col, 1.9);
            draw_line(g, x + 6.5, y + 15.5, x + 13.0, y + 7.5, col, 1.9);
            draw_line(g, x + 13.0, y + 7.5, x + 7.5, y + 7.5, col, 1.9);
            draw_line(g, x + 7.5, y + 7.5, x + 10.5, y + 1.5, col, 1.9);
        }
        NavTab::About => {
            stroke_ellipse(g, x + 2.0, y + 2.0, 13.0, 13.0, col, 1.7);
            fill_ellipse(g, x + 7.6, y + 5.0, 2.0, 2.0, col);
            draw_line(g, x + 8.5, y + 8.5, x + 8.5, y + 12.5, col, 1.8);
        }
    }
}

unsafe fn draw_cloud_hero(
    g: *mut GpGraphics,
    cx: f32,
    cy: f32,
    status: TrayStatusKind,
    anim_tick: u64,
) {
    let phase = (anim_tick as f32) * 0.14;

    // Subtle ambient glow behind cloud
    let glow_col = match status {
        TrayStatusKind::Stopped => 0x16FF_FFFF,
        TrayStatusKind::Tuning => 0x28F5_9E0B,
        TrayStatusKind::Connected => 0x2610_B981,
        TrayStatusKind::Warning => 0x28EF_4444,
    };
    fill_ellipse(g, cx - 84.0, cy - 58.0, 168.0, 116.0, glow_col);

    // Floating Cloudflare-style particles around the cloud
    let particles: &[(f32, f32, f32, u32)] = match status {
        TrayStatusKind::Stopped => &[
            (-76.0, -34.0, 4.0, 0xFF9C_A3AF),
            (-92.0, 6.0, 5.0, 0xFFEF_4444),
            (-64.0, 32.0, 3.5, 0xFF6B_7280),
            (66.0, -40.0, 5.0, 0xFFEF_4444),
            (88.0, -6.0, 4.0, 0xFF9C_A3AF),
            (74.0, 28.0, 4.5, 0xFFEF_4444),
            (-18.0, -56.0, 3.5, 0xFF6B_7280),
            (22.0, -54.0, 3.5, 0xFF9C_A3AF),
        ],
        TrayStatusKind::Tuning => &[
            (-78.0, -28.0, 5.0, COL_AMBER),
            (-86.0, 14.0, 4.0, COL_CF_ORANGE),
            (72.0, -34.0, 5.0, COL_AMBER),
            (86.0, 12.0, 4.5, COL_CF_ORANGE),
            (0.0, -62.0, 5.0, COL_AMBER),
            (-42.0, 38.0, 3.5, COL_TEXT_MUTED),
            (48.0, 36.0, 3.5, COL_TEXT_MUTED),
        ],
        TrayStatusKind::Connected => &[
            (-78.0, -32.0, 5.0, COL_GREEN),
            (-90.0, 10.0, 4.0, COL_CF_ORANGE),
            (-58.0, 34.0, 4.0, COL_GREEN),
            (72.0, -36.0, 5.0, COL_CF_ORANGE),
            (90.0, 8.0, 4.5, COL_GREEN),
            (60.0, 32.0, 4.0, COL_WARP_BLUE),
            (-14.0, -58.0, 4.0, COL_GREEN),
        ],
        TrayStatusKind::Warning => &[
            (-76.0, -30.0, 5.0, COL_RED),
            (-88.0, 10.0, 4.5, COL_AMBER),
            (74.0, -32.0, 5.0, COL_RED),
            (84.0, 12.0, 4.5, COL_AMBER),
        ],
    };

    for (i, &(ox, oy, rad, pcol)) in particles.iter().enumerate() {
        let drift = if status == TrayStatusKind::Stopped {
            0.0
        } else {
            (phase + i as f32 * 0.9).sin() * 4.5
        };
        fill_ellipse(
            g,
            cx + ox - rad,
            cy + oy + drift - rad,
            rad * 2.0,
            rad * 2.0,
            pcol,
        );
    }

    // Cloud shadow/rim
    let cloud_fill = 0xFFE5_E7EB;
    let cloud_rim = 0xFF9C_A3AF;
    fill_ellipse(g, cx - 36.0, cy - 38.0, 62.0, 62.0, cloud_fill);
    fill_ellipse(g, cx + 6.0, cy - 22.0, 46.0, 46.0, cloud_fill);
    fill_ellipse(g, cx - 56.0, cy - 16.0, 42.0, 42.0, cloud_fill);
    fill_round_rect(g, cx - 38.0, cy + 2.0, 76.0, 26.0, 13.0, cloud_fill);

    // Inner subtle highlight border along base
    draw_line(g, cx - 34.0, cy + 28.0, cx + 34.0, cy + 28.0, cloud_rim, 1.0);

    // Center glyph inside cloud
    let glyph_col = match status {
        TrayStatusKind::Stopped => 0xFF1F_2937,
        TrayStatusKind::Tuning => 0xFFB4_5309,
        TrayStatusKind::Connected => 0xFF04_7857,
        TrayStatusKind::Warning => 0xFFB9_1C1C,
    };
    match status {
        TrayStatusKind::Stopped => {
            draw_line(g, cx - 8.0, cy - 10.0, cx + 8.0, cy + 6.0, glyph_col, 3.0);
            draw_line(g, cx + 8.0, cy - 10.0, cx - 8.0, cy + 6.0, glyph_col, 3.0);
        }
        TrayStatusKind::Connected => {
            draw_line(g, cx - 10.0, cy - 2.0, cx - 2.0, cy + 6.0, glyph_col, 3.2);
            draw_line(g, cx - 2.0, cy + 6.0, cx + 12.0, cy - 10.0, glyph_col, 3.2);
        }
        TrayStatusKind::Tuning => {
            let active_dot = (anim_tick / 5) % 3;
            for idx in 0..3u64 {
                let dx = (idx as f32 - 1.0) * 11.0;
                let col = if idx == active_dot {
                    COL_CF_ORANGE
                } else {
                    0xFF6B_7280
                };
                fill_ellipse(g, cx + dx - 3.5, cy - 5.5, 7.0, 7.0, col);
            }
        }
        TrayStatusKind::Warning => {
            draw_line(g, cx, cy - 12.0, cx, cy + 1.0, glyph_col, 3.2);
            fill_ellipse(g, cx - 2.0, cy + 5.0, 4.0, 4.0, glyph_col);
        }
    }
}

fn outcome_color(outcome: Option<ProbeOutcome>) -> u32 {
    match outcome {
        Some(ProbeOutcome::Passed) => COL_GREEN,
        Some(ProbeOutcome::DpiBlocked) => COL_AMBER,
        Some(ProbeOutcome::PortOrIpBlocked) => COL_RED,
        None => COL_TEXT_DIM,
    }
}

fn outcome_badge_text(label: &str, outcome: Option<ProbeOutcome>) -> String {
    match outcome {
        Some(o) => format!("{label}: {}", o.label()),
        None => format!("{label}: Idle"),
    }
}

unsafe fn paint_sidebar(g: *mut GpGraphics, state: &mut MainWindowState, win_h: f32) {
    fill_rect(g, 0.0, 0.0, SIDEBAR_W, win_h, COL_SIDEBAR);
    draw_line(g, SIDEBAR_W, 0.0, SIDEBAR_W, win_h, COL_BORDER, 1.0);

    // Top brand header
    draw_cf_logo_mark(g, 20.0, 18.0, 1.15, COL_CF_ORANGE);
    draw_text(g, "Sidestep-GT", 58.0, 16.0, 140.0, 26.0, 15.0, true, false, COL_TEXT);

    let tabs = [
        (NavTab::Home, "Home"),
        (NavTab::Connectivity, "Connectivity"),
        (NavTab::GameBoost, "Game Boost"),
        (NavTab::Settings, "Settings"),
        (NavTab::About, "About"),
    ];

    for (i, &(tab, label)) in tabs.iter().enumerate() {
        let x = 12.0;
        let y = 72.0 + (i as f32) * 46.0;
        let w = SIDEBAR_W - 24.0;
        let h = 40.0;
        let action = UiAction::Tab(tab);
        let is_active = state.active_tab == tab;
        let is_hover = state.hovered_action == Some(action);

        if is_active {
            fill_round_rect(g, x, y, w, h, 8.0, COL_NAV_ACTIVE);
        } else if is_hover {
            fill_round_rect(g, x, y, w, h, 8.0, 0xFF15_1820);
        }

        let fg = if is_active { COL_TEXT } else { COL_TEXT_MUTED };
        draw_nav_icon(g, tab, x + 14.0, y + 11.5, if is_active { COL_CF_ORANGE } else { fg });
        draw_text(g, label, x + 42.0, y, w - 48.0, h, 14.0, is_active, false, fg);

        state.hit_regions.push(HitRegion { x, y, w, h, action });
    }

    // Footer badge
    draw_line(g, 16.0, win_h - 54.0, SIDEBAR_W - 16.0, win_h - 54.0, COL_BORDER, 1.0);
    fill_ellipse(g, 20.0, win_h - 33.0, 8.0, 8.0, COL_GREEN);
    draw_text(
        g,
        "Traffic Only  •  WinTUN",
        34.0,
        win_h - 42.0,
        SIDEBAR_W - 44.0,
        26.0,
        12.0,
        false,
        false,
        COL_TEXT_MUTED,
    );
}

unsafe fn paint_home(
    g: *mut GpGraphics,
    state: &mut MainWindowState,
    snap: &UiSnapshot,
    canvas_x: f32,
    canvas_w: f32,
    win_h: f32,
) {
    let cx = canvas_x + canvas_w / 2.0;

    // 1. Hero cloud emblem
    draw_cloud_hero(g, cx, 132.0, snap.status, state.anim_tick);

    // 2. Bold Status Heading
    let title = match snap.status {
        TrayStatusKind::Stopped => "Disconnected",
        TrayStatusKind::Tuning => "Connecting...",
        TrayStatusKind::Connected => "Connected",
        TrayStatusKind::Warning => "Attention Needed",
    };
    draw_text(g, title, canvas_x + 40.0, 205.0, canvas_w - 80.0, 38.0, 28.0, true, true, COL_TEXT);

    // 3. Subtitle
    let subtitle = match snap.status {
        TrayStatusKind::Stopped => "Your campus traffic is not tunneled.".to_string(),
        TrayStatusKind::Tuning => "Testing WARP MASQUE & Traffic-Only routes...".to_string(),
        TrayStatusKind::Connected => {
            if let Some(lat) = &snap.latency {
                format!("Traffic Only active  •  {}", lat.summary())
            } else {
                format!("Traffic Only active via {}", snap.active_transport)
            }
        }
        TrayStatusKind::Warning => snap.probe_line.clone(),
    };
    draw_text(
        g,
        &subtitle,
        canvas_x + 48.0,
        242.0,
        canvas_w - 96.0,
        44.0,
        12.5,
        false,
        true,
        COL_TEXT_MUTED,
    );

    // 4. Primary Connect / Disconnect Button
    let btn_w = 156.0;
    let btn_h = 42.0;
    let btn_x = cx - btn_w / 2.0;
    let btn_y = 296.0;
    let hovering_btn = state.hovered_action == Some(UiAction::ToggleConnect);

    match snap.status {
        TrayStatusKind::Stopped => {
            let col = if hovering_btn { COL_WARP_BLUE_HOVER } else { COL_WARP_BLUE };
            fill_round_rect(g, btn_x, btn_y, btn_w, btn_h, 9.0, col);
            draw_text(g, "Connect", btn_x, btn_y, btn_w, btn_h, 15.0, true, true, 0xFFFF_FFFF);
        }
        TrayStatusKind::Tuning => {
            let col = if hovering_btn { 0xFF37_2B14 } else { 0xFF28_2012 };
            fill_round_rect(g, btn_x, btn_y, btn_w, btn_h, 9.0, col);
            stroke_round_rect(g, btn_x, btn_y, btn_w, btn_h, 9.0, COL_AMBER, 1.3);
            draw_text(g, "Stop Tuning", btn_x, btn_y, btn_w, btn_h, 14.0, true, true, COL_AMBER);
        }
        TrayStatusKind::Connected | TrayStatusKind::Warning if snap.is_connected => {
            let col = if hovering_btn { 0xFF2D_1C22 } else { COL_CARD };
            let border = if hovering_btn { COL_RED } else { COL_BORDER };
            fill_round_rect(g, btn_x, btn_y, btn_w, btn_h, 9.0, col);
            stroke_round_rect(g, btn_x, btn_y, btn_w, btn_h, 9.0, border, 1.3);
            draw_text(g, "Disconnect", btn_x, btn_y, btn_w, btn_h, 14.5, true, true, COL_TEXT);
        }
        TrayStatusKind::Connected | TrayStatusKind::Warning => {
            let col = if hovering_btn { COL_WARP_BLUE_HOVER } else { COL_WARP_BLUE };
            fill_round_rect(g, btn_x, btn_y, btn_w, btn_h, 9.0, col);
            draw_text(g, "Retry Connect", btn_x, btn_y, btn_w, btn_h, 14.5, true, true, 0xFFFF_FFFF);
        }
    }
    state.hit_regions.push(HitRegion {
        x: btn_x,
        y: btn_y,
        w: btn_w,
        h: btn_h,
        action: UiAction::ToggleConnect,
    });

    // 5. Mode Selector (matching Cloudflare One Client dropdown below Connect)
    let mode_w = 340.0;
    let mode_x = cx - mode_w / 2.0;
    let mode_label_y = 368.0;
    draw_text(g, "Mode", mode_x, mode_label_y, mode_w, 22.0, 13.0, true, false, COL_TEXT);

    let drop_y = 396.0;
    let drop_h = 42.0;
    let drop_hover = state.hovered_action == Some(UiAction::ToggleModeDropdown);
    fill_round_rect(
        g,
        mode_x,
        drop_y,
        mode_w,
        drop_h,
        8.0,
        if drop_hover || state.mode_dropdown_open {
            COL_CARD_HOVER
        } else {
            COL_CARD
        },
    );
    stroke_round_rect(
        g,
        mode_x,
        drop_y,
        mode_w,
        drop_h,
        8.0,
        if state.mode_dropdown_open { COL_WARP_BLUE } else { COL_BORDER },
        1.2,
    );
    draw_text(
        g,
        snap.mode.label(),
        mode_x + 14.0,
        drop_y,
        mode_w - 44.0,
        drop_h,
        13.5,
        false,
        false,
        COL_TEXT,
    );
    let chev = if state.mode_dropdown_open { "^" } else { "v" };
    draw_text(g, chev, mode_x + mode_w - 32.0, drop_y, 24.0, drop_h, 13.0, true, true, COL_TEXT_MUTED);

    state.hit_regions.push(HitRegion {
        x: mode_x,
        y: drop_y,
        w: mode_w,
        h: drop_h,
        action: UiAction::ToggleModeDropdown,
    });

    // Bottom live probe pills (when dropdown is closed or below it)
    let pill_y = win_h - 72.0;
    let rep = snap.last_report.as_ref();
    let pills = [
        ("Riot / TLS", rep.map(|r| r.tls)),
        ("UDP / STUN", rep.map(|r| r.stun)),
        ("Torrent DHT", rep.map(|r| r.torrent)),
    ];
    let pill_w = 166.0;
    let gap = 14.0;
    let total_pills_w = pill_w * 3.0 + gap * 2.0;
    let start_px = cx - total_pills_w / 2.0;
    for (idx, &(lbl, out)) in pills.iter().enumerate() {
        let px = start_px + (idx as f32) * (pill_w + gap);
        fill_round_rect(g, px, pill_y, pill_w, 32.0, 16.0, COL_CARD);
        stroke_round_rect(g, px, pill_y, pill_w, 32.0, 16.0, COL_BORDER, 1.0);
        fill_ellipse(g, px + 12.0, pill_y + 12.0, 8.0, 8.0, outcome_color(out));
        draw_text(
            g,
            &outcome_badge_text(lbl, out),
            px + 26.0,
            pill_y,
            pill_w - 34.0,
            32.0,
            11.8,
            false,
            false,
            COL_TEXT_MUTED,
        );
    }

    // Floating Mode Dropdown Menu (drawn last so it overlays cleanly)
    if state.mode_dropdown_open {
        let modes = [
            BypassMode::Auto,
            BypassMode::WarpMasqueQuic,
            BypassMode::WarpMasqueHttp2,
            BypassMode::CustomRelay,
            BypassMode::DirectDpiOnly,
        ];
        let item_h = 36.0;
        let menu_y = drop_y + drop_h + 6.0;
        let menu_h = (modes.len() as f32) * item_h + 12.0;

        fill_round_rect(g, mode_x, menu_y, mode_w, menu_h, 8.0, 0xFF1E_222B);
        stroke_round_rect(g, mode_x, menu_y, mode_w, menu_h, 8.0, COL_BORDER, 1.2);

        for (idx, &m) in modes.iter().enumerate() {
            let iy = menu_y + 6.0 + (idx as f32) * item_h;
            let action = UiAction::SelectMode(m);
            let is_sel = snap.mode == m;
            let is_hov = state.hovered_action == Some(action);
            if is_hov || is_sel {
                fill_round_rect(
                    g,
                    mode_x + 6.0,
                    iy,
                    mode_w - 12.0,
                    item_h - 2.0,
                    6.0,
                    if is_hov { 0xFF2B_3140 } else { 0xFF23_2836 },
                );
            }
            draw_text(
                g,
                m.label(),
                mode_x + 16.0,
                iy,
                mode_w - 48.0,
                item_h - 2.0,
                13.0,
                is_sel,
                false,
                if is_sel { COL_TEXT } else { COL_TEXT_MUTED },
            );
            if is_sel {
                draw_text(
                    g,
                    "✓",
                    mode_x + mode_w - 32.0,
                    iy,
                    20.0,
                    item_h - 2.0,
                    14.0,
                    true,
                    true,
                    COL_WARP_BLUE,
                );
            }
            state.hit_regions.push(HitRegion {
                x: mode_x + 6.0,
                y: iy,
                w: mode_w - 12.0,
                h: item_h - 2.0,
                action,
            });
        }
    }
}

unsafe fn draw_action_button(
    g: *mut GpGraphics,
    state: &mut MainWindowState,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    label: &str,
    primary: bool,
    danger: bool,
    action: UiAction,
) {
    let hov = state.hovered_action == Some(action);
    let (bg, border, fg) = if primary {
        (
            if hov { COL_WARP_BLUE_HOVER } else { COL_WARP_BLUE },
            0x0000_0000,
            0xFFFF_FFFF,
        )
    } else if danger {
        (
            if hov { 0xFF3A_1B22 } else { 0xFF24_171B },
            COL_RED,
            0xFFFCA5A5,
        )
    } else {
        (
            if hov { COL_CARD_HOVER } else { 0xFF21_2530 },
            COL_BORDER,
            COL_TEXT,
        )
    };
    fill_round_rect(g, x, y, w, h, 8.0, bg);
    if border != 0 {
        stroke_round_rect(g, x, y, w, h, 8.0, border, 1.0);
    }
    draw_text(g, label, x, y, w, h, 13.0, true, true, fg);
    state.hit_regions.push(HitRegion { x, y, w, h, action });
}

unsafe fn paint_connectivity(
    g: *mut GpGraphics,
    state: &mut MainWindowState,
    snap: &UiSnapshot,
    canvas_x: f32,
    canvas_w: f32,
) {
    let px = canvas_x + 36.0;
    let pw = canvas_w - 72.0;

    draw_text(g, "Connectivity & Diagnostics", px, 28.0, pw, 34.0, 22.0, true, false, COL_TEXT);
    draw_text(
        g,
        "Live multi-protocol verification runs every 90 seconds.",
        px,
        62.0,
        pw,
        22.0,
        13.0,
        false,
        false,
        COL_TEXT_MUTED,
    );

    // Card 1: Tunnel summary
    fill_round_rect(g, px, 100.0, pw, 152.0, 10.0, COL_CARD);
    stroke_round_rect(g, px, 100.0, pw, 152.0, 10.0, COL_BORDER, 1.0);
    draw_text(g, "ACTIVE TUNNEL", px + 20.0, 114.0, 200.0, 20.0, 11.0, true, false, COL_TEXT_DIM);

    let rows = [
        ("Selected Mode", snap.mode.label().to_string()),
        ("Active Transport", snap.active_transport.clone()),
        ("DNS Behavior", "Traffic Only (Windows DNS preserved)".to_string()),
        ("Network Profile", snap.network_key.clone()),
    ];
    for (idx, (k, v)) in rows.iter().enumerate() {
        let ry = 140.0 + (idx as f32) * 26.0;
        draw_text(g, k, px + 20.0, ry, 160.0, 24.0, 13.0, false, false, COL_TEXT_MUTED);
        draw_text(g, v, px + 185.0, ry, pw - 205.0, 24.0, 13.0, true, false, COL_TEXT);
    }

    // Card 2: Protocol Probe Matrix
    fill_round_rect(g, px, 270.0, pw, 186.0, 10.0, COL_CARD);
    stroke_round_rect(g, px, 270.0, pw, 186.0, 10.0, COL_BORDER, 1.0);
    draw_text(g, "PROTOCOL PROBES", px + 20.0, 284.0, 220.0, 20.0, 11.0, true, false, COL_TEXT_DIM);

    let rep = snap.last_report.as_ref();
    let probe_rows = [
        ("Riot Client / Game Stores (TLS SNI)", rep.map(|r| r.tls)),
        ("Valorant / Voice Transport (UDP STUN)", rep.map(|r| r.stun)),
        ("qBittorrent (BEP-15 Tracker + DHT Ping)", rep.map(|r| r.torrent)),
    ];
    for (idx, &(name, out)) in probe_rows.iter().enumerate() {
        let ry = 316.0 + (idx as f32) * 42.0;
        fill_ellipse(g, px + 22.0, ry + 11.0, 10.0, 10.0, outcome_color(out));
        draw_text(g, name, px + 42.0, ry, 340.0, 32.0, 13.5, false, false, COL_TEXT);
        let badge = out.map(|o| o.label()).unwrap_or("Not probed yet");
        draw_text(g, badge, px + pw - 170.0, ry, 150.0, 32.0, 13.0, true, false, outcome_color(out));
    }

    draw_action_button(g, state, px, 476.0, 160.0, 38.0, "Run Probe Now", true, false, UiAction::RunProbeNow);
    draw_action_button(g, state, px + 174.0, 476.0, 160.0, 38.0, "Re-Tune Route", false, false, UiAction::RetuneNow);
}

unsafe fn paint_settings(
    g: *mut GpGraphics,
    state: &mut MainWindowState,
    snap: &UiSnapshot,
    canvas_x: f32,
    canvas_w: f32,
) {
    let px = canvas_x + 36.0;
    let pw = canvas_w - 72.0;

    draw_text(g, "Settings", px, 28.0, pw, 34.0, 22.0, true, false, COL_TEXT);
    draw_text(
        g,
        "Configure custom fallback relay, qBittorrent, and startup behavior.",
        px,
        62.0,
        pw,
        22.0,
        13.0,
        false,
        false,
        COL_TEXT_MUTED,
    );

    // Card 1: Custom Relay
    fill_round_rect(g, px, 100.0, pw, 112.0, 10.0, COL_CARD);
    stroke_round_rect(g, px, 100.0, pw, 112.0, 10.0, COL_BORDER, 1.0);
    draw_text(g, "Custom Relays (sing-box Traffic Only)", px + 20.0, 114.0, pw - 40.0, 24.0, 15.0, true, false, COL_TEXT);
    let relay_desc = if snap.has_custom_relay {
        format!(
            "{} relay URI(s) saved. Auto & Game Boost benchmark all saved relays.",
            snap.relay_count
        )
    } else {
        "No custom relay set. Copy a vless://, trojan://, hy2://, or ss:// link first.".to_string()
    };
    draw_text(g, &relay_desc, px + 20.0, 138.0, pw - 40.0, 22.0, 12.5, false, false, COL_TEXT_MUTED);
    draw_action_button(g, state, px + 20.0, 166.0, 210.0, 34.0, "Add Link from Clipboard", true, false, UiAction::ImportRelayClipboard);
    if snap.has_custom_relay {
        draw_action_button(g, state, px + 242.0, 166.0, 120.0, 34.0, "Clear Relays", false, true, UiAction::ClearRelay);
    }

    // Card 2: qBittorrent Optimizer
    fill_round_rect(g, px, 226.0, pw, 106.0, 10.0, COL_CARD);
    stroke_round_rect(g, px, 226.0, pw, 106.0, 10.0, COL_BORDER, 1.0);
    draw_text(g, "qBittorrent Optimization", px + 20.0, 240.0, pw - 40.0, 24.0, 15.0, true, false, COL_TEXT);
    draw_text(
        g,
        &format!("Sets Encryption=Required, fixed port {}, UPnP=off (close qBittorrent first).", state.qbit_port),
        px + 20.0,
        264.0,
        pw - 40.0,
        22.0,
        12.5,
        false,
        false,
        COL_TEXT_MUTED,
    );
    draw_action_button(g, state, px + 20.0, 290.0, 200.0, 32.0, "Optimize qBittorrent", false, false, UiAction::OptimizeQbit);

    // Card 3: Autostart & Storage
    fill_round_rect(g, px, 346.0, pw, 126.0, 10.0, COL_CARD);
    stroke_round_rect(g, px, 346.0, pw, 126.0, 10.0, COL_BORDER, 1.0);
    draw_text(g, "Startup & Files", px + 20.0, 360.0, pw - 40.0, 24.0, 15.0, true, false, COL_TEXT);
    let mode_txt = if state.paths.portable { "Portable Mode" } else { "Installed Mode" };
    draw_text(
        g,
        &format!("{mode_txt}: {}", state.paths.data_dir.display()),
        px + 20.0,
        384.0,
        pw - 40.0,
        22.0,
        12.5,
        false,
        false,
        COL_TEXT_MUTED,
    );
    let auto_lbl = if state.autostart_enabled {
        "Autostart on Login: ON"
    } else {
        "Autostart on Login: OFF"
    };
    draw_action_button(g, state, px + 20.0, 418.0, 190.0, 34.0, auto_lbl, false, false, UiAction::ToggleAutostart);
    draw_action_button(g, state, px + 222.0, 418.0, 190.0, 34.0, "Open Config & Logs", false, false, UiAction::OpenDataDir);
    draw_action_button(g, state, px + 424.0, 418.0, 140.0, 34.0, "Quit App", false, true, UiAction::ExitApp);

    if let Some((msg, is_err)) = &state.inline_notice {
        let col = if *is_err { COL_RED } else { COL_GREEN };
        fill_round_rect(g, px, 492.0, pw, 38.0, 8.0, 0xFF19_1D26);
        stroke_round_rect(g, px, 492.0, pw, 38.0, 8.0, col, 1.0);
        draw_text(g, msg, px + 14.0, 492.0, pw - 28.0, 38.0, 12.5, false, false, col);
    }
}

unsafe fn paint_game_boost(
    g: *mut GpGraphics,
    state: &mut MainWindowState,
    snap: &UiSnapshot,
    canvas_x: f32,
    canvas_w: f32,
) {
    let px = canvas_x + 36.0;
    let pw = canvas_w - 72.0;

    draw_text(g, "Game Boost (ExitLag Mode)", px, 28.0, pw, 34.0, 22.0, true, false, COL_TEXT);
    draw_text(
        g,
        "Vanguard-safe latency benchmarking, Windows TCP/QoS tuning, and Valorant match isolation.",
        px,
        62.0,
        pw,
        22.0,
        13.0,
        false,
        false,
        COL_TEXT_MUTED,
    );

    // Card 1: Live Ping / Jitter / Loss + Previous Route + Benchmark
    fill_round_rect(g, px, 92.0, pw, 162.0, 10.0, COL_CARD);
    stroke_round_rect(g, px, 92.0, pw, 162.0, 10.0, COL_BORDER, 1.0);
    draw_text(g, "LIVE ROUTE TELEMETRY", px + 20.0, 104.0, 220.0, 20.0, 11.0, true, false, COL_TEXT_DIM);

    let valo_badge = if snap.valorant_active {
        "VALORANT DETECTED (ACTIVE)"
    } else {
        "VALORANT STANDBY"
    };
    let valo_col = if snap.valorant_active { COL_GREEN } else { COL_TEXT_MUTED };
    draw_text(g, valo_badge, px + pw - 230.0, 104.0, 210.0, 20.0, 11.0, true, false, valo_col);

    let (ping_txt, jitter_txt, loss_txt, score_col) = match &snap.latency {
        Some(l) if l.is_usable() => (
            format!("{:.0} ms", l.avg_rtt_ms),
            format!("{:.1} ms", l.jitter_ms),
            format!("{:.0}%", l.loss_pct),
            if l.loss_pct > 0.0 || l.jitter_ms > 15.0 {
                COL_AMBER
            } else {
                COL_GREEN
            },
        ),
        Some(_) => ("--".into(), "--".into(), "100%".into(), COL_RED),
        None => ("--".into(), "--".into(), "--".into(), COL_TEXT_MUTED),
    };

    let metrics = [
        ("Avg Ping", ping_txt),
        ("Jitter", jitter_txt),
        ("Packet Loss", loss_txt),
    ];
    let col_w = (pw - 40.0) / 3.0;
    for (idx, (lbl, val)) in metrics.iter().enumerate() {
        let mx = px + 20.0 + (idx as f32) * col_w;
        draw_text(g, lbl, mx, 126.0, col_w, 18.0, 12.0, false, false, COL_TEXT_MUTED);
        draw_text(g, val, mx, 144.0, col_w, 28.0, 19.0, true, false, score_col);
    }

    let prev_txt = match &snap.previous_route {
        Some(p) => format!("Previous Route: {p}"),
        None => "Previous Route: None yet (first run)".to_string(),
    };
    draw_text(g, &prev_txt, px + 20.0, 178.0, pw - 40.0, 20.0, 11.8, false, false, COL_TEXT_MUTED);

    draw_action_button(
        g,
        state,
        px + 20.0,
        206.0,
        200.0,
        34.0,
        "Benchmark Best Route",
        true,
        false,
        UiAction::BenchmarkBestRoute,
    );
    draw_action_button(
        g,
        state,
        px + 232.0,
        206.0,
        150.0,
        34.0,
        "Measure Ping Now",
        false,
        false,
        UiAction::RunProbeNow,
    );

    // Card 2: Tested Routes Comparison (Winner vs Congested vs Blocked)
    fill_round_rect(g, px, 266.0, pw, 146.0, 10.0, COL_CARD);
    stroke_round_rect(g, px, 266.0, pw, 146.0, 10.0, COL_BORDER, 1.0);
    draw_text(
        g,
        "BENCHMARKED ROUTES (BEFORE / AFTER)",
        px + 20.0,
        276.0,
        320.0,
        20.0,
        11.0,
        true,
        false,
        COL_TEXT_DIM,
    );

    if snap.benchmark_results.is_empty() {
        draw_text(
            g,
            "Click 'Benchmark Best Route' to compare ping, jitter & loss across all available endpoints.",
            px + 20.0,
            318.0,
            pw - 40.0,
            24.0,
            12.5,
            false,
            false,
            COL_TEXT_MUTED,
        );
    } else {
        for (idx, entry) in snap.benchmark_results.iter().take(4).enumerate() {
            let ry = 302.0 + (idx as f32) * 26.0;
            let badge_col = match entry.status {
                RouteBenchmarkStatus::Selected => COL_GREEN,
                RouteBenchmarkStatus::Congested => COL_AMBER,
                RouteBenchmarkStatus::Slower => COL_TEXT_MUTED,
                RouteBenchmarkStatus::Blocked => COL_RED,
            };
            let lat_txt = match &entry.latency {
                Some(l) if l.is_usable() => {
                    format!("{:.0} ms | {:.1} ms jit | {:.0}%", l.avg_rtt_ms, l.jitter_ms, l.loss_pct)
                }
                _ => "--".to_string(),
            };
            fill_ellipse(g, px + 20.0, ry + 8.0, 7.0, 7.0, badge_col);
            draw_text(g, &entry.label, px + 34.0, ry, pw - 270.0, 22.0, 12.0, false, false, COL_TEXT);
            draw_text(g, &lat_txt, px + pw - 230.0, ry, 140.0, 22.0, 11.8, false, false, COL_TEXT_MUTED);
            draw_text(g, entry.status.label(), px + pw - 86.0, ry, 72.0, 22.0, 11.8, true, false, badge_col);
        }
    }

    // Card 3: Windows Gaming Network Tweaks (Vanguard-safe)
    fill_round_rect(g, px, 424.0, pw, 108.0, 10.0, COL_CARD);
    stroke_round_rect(g, px, 424.0, pw, 108.0, 10.0, COL_BORDER, 1.0);
    let tweaks_on = are_gaming_tweaks_applied(&state.paths.data_dir);
    let tweak_status = if tweaks_on { "ACTIVE" } else { "WINDOWS DEFAULT" };
    draw_text(g, "WINDOWS NETWORK BOOST", px + 20.0, 434.0, 220.0, 20.0, 11.0, true, false, COL_TEXT_DIM);
    draw_text(
        g,
        tweak_status,
        px + pw - 160.0,
        434.0,
        140.0,
        20.0,
        11.0,
        true,
        false,
        if tweaks_on { COL_GREEN } else { COL_TEXT_MUTED },
    );
    draw_text(
        g,
        "Disables Nagle (TCPNoDelay), disables Windows network throttling, and sets QoS DSCP 46 for VALORANT.",
        px + 20.0,
        456.0,
        pw - 40.0,
        22.0,
        12.2,
        false,
        false,
        COL_TEXT_MUTED,
    );
    draw_action_button(
        g,
        state,
        px + 20.0,
        486.0,
        190.0,
        34.0,
        "Apply Gaming Boost",
        !tweaks_on,
        false,
        UiAction::ApplyGamingTweaks,
    );
    draw_action_button(
        g,
        state,
        px + 222.0,
        486.0,
        160.0,
        34.0,
        "Restore Defaults",
        false,
        false,
        UiAction::RestoreGamingTweaks,
    );

    // Card 4: Match Isolation & Hybrid USB-Tether Split
    fill_round_rect(g, px, 544.0, pw, 110.0, 10.0, COL_CARD);
    stroke_round_rect(g, px, 544.0, pw, 110.0, 10.0, COL_BORDER, 1.0);
    draw_text(g, "MATCH TRAFFIC ISOLATION (SING-BOX TUN)", px + 20.0, 554.0, 320.0, 20.0, 11.0, true, false, COL_TEXT_DIM);
    draw_text(
        g,
        "Isolate qBittorrent during Valorant matches or bind Riot traffic to a USB-tethered 5G interface.",
        px + 20.0,
        576.0,
        pw - 40.0,
        22.0,
        12.2,
        false,
        false,
        COL_TEXT_MUTED,
    );

    let iso_lbl = if snap.valorant_isolate_torrents {
        "Isolate qBittorrent: ON"
    } else {
        "Isolate qBittorrent: OFF"
    };
    let tether_lbl = match &snap.hybrid_tether_interface {
        Some(iface) => format!("Tether Split: {iface}"),
        None => "Tether Split: OFF".to_string(),
    };
    draw_action_button(
        g,
        state,
        px + 20.0,
        606.0,
        200.0,
        34.0,
        iso_lbl,
        snap.valorant_isolate_torrents,
        false,
        UiAction::ToggleValorantIsolate,
    );
    draw_action_button(
        g,
        state,
        px + 232.0,
        606.0,
        280.0,
        34.0,
        &tether_lbl,
        snap.hybrid_tether_interface.is_some(),
        false,
        UiAction::CycleTetherInterface,
    );

    if let Some((msg, is_err)) = &state.inline_notice {
        let col = if *is_err { COL_RED } else { COL_GREEN };
        fill_round_rect(g, px, 666.0, pw, 36.0, 8.0, 0xFF19_1D26);
        stroke_round_rect(g, px, 666.0, pw, 36.0, 8.0, col, 1.0);
        draw_text(g, msg, px + 14.0, 666.0, pw - 28.0, 36.0, 12.2, false, false, col);
    }
}

unsafe fn paint_about(g: *mut GpGraphics, canvas_x: f32, canvas_w: f32) {
    let px = canvas_x + 36.0;
    let pw = canvas_w - 72.0;

    draw_text(g, "About Sidestep-GT", px, 28.0, pw, 34.0, 22.0, true, false, COL_TEXT);
    fill_round_rect(g, px, 82.0, pw, 290.0, 10.0, COL_CARD);
    stroke_round_rect(g, px, 82.0, pw, 290.0, 10.0, COL_BORDER, 1.0);

    let lines = [
        ("Version", "0.1.0  (Self-Contained Rust Windows Client)"),
        ("Tunnel Driver", "Wintun 0.14.1 (Signed L3 Virtual NIC, Riot Vanguard safe)"),
        ("Tier 1 Engine", "usque v4.2.1 (Cloudflare WARP MASQUE HTTP/3 & HTTP/2 443)"),
        ("Tier 2 Engine", "sing-box v1.14.7 (Traffic-Only TUN, dns_mode=disabled)"),
        ("Tier 3 Engine", "zapret winws + WinDivert64 (TTL 1-12 DPI desync fallback)"),
        ("Design", "Local-only supervisor, 90s protocol probes, zero external accounts"),
    ];
    for (idx, &(k, v)) in lines.iter().enumerate() {
        let ry = 104.0 + (idx as f32) * 38.0;
        draw_text(g, k, px + 20.0, ry, 130.0, 28.0, 13.0, true, false, COL_TEXT_MUTED);
        draw_text(g, v, px + 155.0, ry, pw - 175.0, 28.0, 13.0, false, false, COL_TEXT);
    }
}

unsafe fn render_window(hwnd: HWND, state: &mut MainWindowState) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let hdc = BeginPaint(hwnd, &mut ps);

    let mut rc: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut rc);
    let w = (rc.right - rc.left).max(1);
    let h = (rc.bottom - rc.top).max(1);

    let mem_dc = CreateCompatibleDC(hdc);
    let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
    let old_bmp = SelectObject(mem_dc, mem_bmp);

    let mut g: *mut GpGraphics = ptr::null_mut();
    GdipCreateFromHDC(mem_dc, &mut g);
    GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
    GdipSetTextRenderingHint(g, TextRenderingHintClearTypeGridFit);

    state.hit_regions.clear();
    let wf = w as f32;
    let hf = h as f32;

    fill_rect(g, 0.0, 0.0, wf, hf, COL_CANVAS);
    paint_sidebar(g, state, hf);

    let snap = state
        .snapshot
        .lock()
        .map(|s| s.clone())
        .unwrap_or_else(|_| UiSnapshot {
            status: TrayStatusKind::Stopped,
            is_connected: false,
            headline: "Stopped".into(),
            probe_line: String::new(),
            active_transport: "None".into(),
            network_key: "default".into(),
            last_report: None,
            latency: None,
            previous_route: None,
            benchmark_results: Vec::new(),
            valorant_active: false,
            valorant_isolate_torrents: true,
            hybrid_tether_interface: None,
            mode: BypassMode::Auto,
            has_custom_relay: false,
            relay_count: 0,
            toast: None,
        });

    let canvas_x = SIDEBAR_W;
    let canvas_w = (wf - SIDEBAR_W).max(100.0);
    match state.active_tab {
        NavTab::Home => paint_home(g, state, &snap, canvas_x, canvas_w, hf),
        NavTab::Connectivity => paint_connectivity(g, state, &snap, canvas_x, canvas_w),
        NavTab::GameBoost => paint_game_boost(g, state, &snap, canvas_x, canvas_w),
        NavTab::Settings => paint_settings(g, state, &snap, canvas_x, canvas_w),
        NavTab::About => paint_about(g, canvas_x, canvas_w),
    }

    GdipDeleteGraphics(g);
    BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
    SelectObject(mem_dc, old_bmp);
    DeleteObject(mem_bmp);
    DeleteDC(mem_dc);

    EndPaint(hwnd, &ps);
}

unsafe fn handle_click(hwnd: HWND, state: &mut MainWindowState, px: f32, py: f32) {
    let clicked = state
        .hit_regions
        .iter()
        .rev()
        .find(|r| r.contains(px, py))
        .map(|r| r.action);

    let Some(action) = clicked else {
        if state.mode_dropdown_open {
            state.mode_dropdown_open = false;
            InvalidateRect(hwnd, ptr::null(), 0);
        }
        return;
    };

    if !matches!(action, UiAction::ToggleModeDropdown | UiAction::SelectMode(_)) {
        state.mode_dropdown_open = false;
    }

    match action {
        UiAction::Tab(tab) => {
            state.active_tab = tab;
            state.inline_notice = None;
            if tab == NavTab::Settings {
                state.autostart_enabled = is_autostart_enabled();
            }
        }
        UiAction::ToggleConnect => {
            let is_tuning = state
                .snapshot
                .lock()
                .map(|s| s.status == TrayStatusKind::Tuning)
                .unwrap_or(false);
            if is_tuning {
                state.cancel_tuning.store(true, Ordering::Relaxed);
            } else {
                let _ = state.tx.send(SupervisorCmd::Toggle);
            }
        }
        UiAction::ToggleModeDropdown => {
            state.mode_dropdown_open = !state.mode_dropdown_open;
        }
        UiAction::SelectMode(mode) => {
            state.mode_dropdown_open = false;
            if mode == BypassMode::CustomRelay {
                let has_relay = state
                    .snapshot
                    .lock()
                    .map(|s| s.has_custom_relay)
                    .unwrap_or(false);
                if !has_relay {
                    state.active_tab = NavTab::Settings;
                    state.inline_notice = Some((
                        "Paste a vless://, trojan://, hy2://, or ss:// link first.".to_string(),
                        true,
                    ));
                    InvalidateRect(hwnd, ptr::null(), 0);
                    return;
                }
            }
            let _ = state.tx.send(SupervisorCmd::SetMode(mode));
        }
        UiAction::RunProbeNow => {
            let _ = state.tx.send(SupervisorCmd::ProbeNow);
        }
        UiAction::RetuneNow => {
            let _ = state.tx.send(SupervisorCmd::RetuneNow);
        }
        UiAction::BenchmarkBestRoute => {
            let _ = state.tx.send(SupervisorCmd::BenchmarkBestRoute);
            state.inline_notice = Some((
                "Benchmarking all low-jitter endpoints for lowest ping/loss...".to_string(),
                false,
            ));
        }
        UiAction::ApplyGamingTweaks => match apply_gaming_network_tweaks(&state.paths.data_dir) {
            Ok(msg) => state.inline_notice = Some((msg, false)),
            Err(err) => state.inline_notice = Some((err, true)),
        },
        UiAction::RestoreGamingTweaks => {
            match restore_gaming_network_tweaks(&state.paths.data_dir) {
                Ok(msg) => state.inline_notice = Some((msg, false)),
                Err(err) => state.inline_notice = Some((err, true)),
            }
        }
        UiAction::ToggleValorantIsolate => {
            let _ = state.tx.send(SupervisorCmd::ToggleValorantIsolate);
        }
        UiAction::CycleTetherInterface => {
            let _ = state.tx.send(SupervisorCmd::CycleTetherInterface);
        }
        UiAction::ImportRelayClipboard => match read_clipboard_text() {
            Some(text) => match uri_to_singbox_outbound(&text) {
                Ok(_) => {
                    let _ = state.tx.send(SupervisorCmd::SetCustomRelay(text.trim().to_string()));
                    state.inline_notice = Some((
                        "Tunnel link imported! Switched to Custom Relay and connecting...".to_string(),
                        false,
                    ));
                    show_balloon(
                        state.tray_hwnd,
                        "Tunnel Link Imported",
                        "Switched to Custom Relay (Traffic Only) and connecting...",
                        false,
                    );
                }
                Err(e) => {
                    state.inline_notice = Some((e, true));
                }
            },
            None => {
                state.inline_notice = Some((
                    "Clipboard does not contain text. Copy a tunnel URI first.".to_string(),
                    true,
                ));
            }
        },
        UiAction::ClearRelay => {
            let _ = state.tx.send(SupervisorCmd::ClearCustomRelay);
            state.inline_notice = Some(("Custom relay link cleared.".to_string(), false));
        }
        UiAction::OptimizeQbit => match apply_qbit_optimization(state.qbit_port) {
            Ok(msg) => {
                state.inline_notice = Some((msg.clone(), false));
                show_balloon(state.tray_hwnd, "qBittorrent Optimized", &msg, false);
            }
            Err(err) => {
                state.inline_notice = Some((err, true));
            }
        },
        UiAction::ToggleAutostart => {
            let res = if state.autostart_enabled {
                disable_autostart().map(|()| "Autostart disabled.".to_string())
            } else {
                enable_autostart(state.paths.portable)
                    .map(|()| "Autostart enabled (Task Scheduler, no UAC).".to_string())
            };
            state.autostart_enabled = is_autostart_enabled();
            match res {
                Ok(msg) => state.inline_notice = Some((msg, false)),
                Err(err) => state.inline_notice = Some((err, true)),
            }
        }
        UiAction::OpenDataDir => {
            let _ = Command::new("explorer")
                .arg(&state.paths.data_dir)
                .creation_flags(0x0800_0000)
                .spawn();
        }
        UiAction::ExitApp => {
            let _ = state.tx.send(SupervisorCmd::Shutdown);
            DestroyWindow(state.tray_hwnd);
            DestroyWindow(hwnd);
            PostQuitMessage(0);
        }
    }

    InvalidateRect(hwnd, ptr::null(), 0);
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut MainWindowState;
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            if !ptr.is_null() {
                render_window(hwnd, &mut *ptr);
                return 0;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            if !ptr.is_null() {
                let state = &mut *ptr;
                let px = (lparam & 0xffff) as i16 as f32;
                let py = ((lparam >> 16) & 0xffff) as i16 as f32;
                let next = state
                    .hit_regions
                    .iter()
                    .rev()
                    .find(|r| r.contains(px, py))
                    .map(|r| r.action);
                if next != state.hovered_action {
                    state.hovered_action = next;
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
            }
            0
        }
        WM_SETCURSOR => {
            if !ptr.is_null() && (*ptr).hovered_action.is_some() {
                let hand = LoadCursorW(ptr::null_mut(), IDC_HAND);
                SetCursor(hand);
                return 1;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            if !ptr.is_null() {
                let px = (lparam & 0xffff) as i16 as f32;
                let py = ((lparam >> 16) & 0xffff) as i16 as f32;
                handle_click(hwnd, &mut *ptr, px, py);
            }
            0
        }
        WM_TIMER => {
            if wparam == TIMER_ANIM_ID && !ptr.is_null() {
                let state = &mut *ptr;
                let animate = state
                    .snapshot
                    .lock()
                    .map(|s| matches!(s.status, TrayStatusKind::Tuning | TrayStatusKind::Connected))
                    .unwrap_or(false);
                if animate {
                    state.anim_tick = state.anim_tick.wrapping_add(1);
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
            }
            0
        }
        WM_CLOSE => {
            ShowWindow(hwnd, SW_HIDE);
            0
        }
        WM_DESTROY => {
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub fn create_main_window(
    tx: Sender<SupervisorCmd>,
    snapshot: SnapshotHandle,
    cancel_tuning: Arc<AtomicBool>,
    paths: AppPaths,
    qbit_port: u16,
    tray_hwnd: HWND,
    start_hidden: bool,
) -> Result<HWND, String> {
    unsafe {
        let hinstance = GetModuleHandleW(ptr::null());
        let class_name = to_wide("SidestepGTMainWindow");
        let cursor = LoadCursorW(ptr::null_mut(), IDC_ARROW);
        let big_sz = GetSystemMetrics(SM_CXICON).max(32);
        let small_sz = GetSystemMetrics(SM_CXSMICON).max(16);
        let hicon_big = LoadImageW(
            hinstance,
            1usize as *const u16,
            IMAGE_ICON,
            big_sz,
            big_sz,
            LR_DEFAULTCOLOR,
        );
        let hicon_small = LoadImageW(
            hinstance,
            1usize as *const u16,
            IMAGE_ICON,
            small_sz,
            small_sz,
            LR_DEFAULTCOLOR,
        );
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(main_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: hicon_big,
            hCursor: cursor,
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let screen_w = GetSystemMetrics(SM_CXSCREEN);
        let screen_h = GetSystemMetrics(SM_CYSCREEN);
        let x = ((screen_w - WIN_WIDTH) / 2).max(40);
        let y = ((screen_h - WIN_HEIGHT) / 2).max(40);

        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            to_wide("Sidestep-GT Client").as_ptr(),
            style,
            x,
            y,
            WIN_WIDTH,
            WIN_HEIGHT,
            ptr::null_mut(),
            ptr::null_mut(),
            hinstance,
            ptr::null(),
        );
        if hwnd.is_null() {
            return Err("Failed to create main UI window".to_string());
        }

        if !hicon_big.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, hicon_big as isize);
        }
        if !hicon_small.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, hicon_small as isize);
        }

        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            &dark as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );

        let state = Box::new(MainWindowState {
            tx,
            snapshot,
            cancel_tuning,
            paths,
            qbit_port,
            tray_hwnd,
            active_tab: NavTab::Home,
            mode_dropdown_open: false,
            hovered_action: None,
            hit_regions: Vec::with_capacity(24),
            anim_tick: 0,
            autostart_enabled: is_autostart_enabled(),
            inline_notice: None,
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        SetTimer(hwnd, TIMER_ANIM_ID, 55, None);

        if !start_hidden {
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
        }
        Ok(hwnd)
    }
}
