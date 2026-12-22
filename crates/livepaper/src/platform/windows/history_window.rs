//! The main Livepaper Manager window: monitor controls, looping wallpaper previews/list,
//! and native Win32 Settings (autostart, auto-updates, telemetry, hardware info, quit).

use super::preview::{self, PREVIEW_H, PREVIEW_W};
use crate::ui_model::{MonitorStatus, MonitorView, monitor_label};
use livepaper_core::config::FitMode;
use livepaper_core::geometry::Rect;
use livepaper_core::history::HistoryView;
use livepaper_core::icon;
use livepaper_core::telemetry::RecordMode;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI, SystemParametersInfoForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR, w};

/// Which monitors a pick or control action applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Monitor(u32),
    All,
}

/// Active tab inside the Manager window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowTab {
    Wallpapers,
    Settings,
}

/// One row or tile in the Wallpapers tab.
#[derive(Clone, Debug, PartialEq)]
pub struct ItemView {
    pub file: PathBuf,
    pub name: String,
    pub is_gif: bool,
    pub size: Option<(u32, u32)>,
    pub last_used: String,
    pub playing: bool,
    pub preview: Option<PathBuf>,
}

/// Complete state displayed by the Livepaper Manager window.
#[derive(Clone, Debug, PartialEq)]
pub struct ManagerSnapshot {
    pub monitors: Vec<MonitorView>,
    pub target: Target,
    pub items: Vec<ItemView>,
    pub view: HistoryView,
    pub paused: bool,
    pub autostart: bool,
    pub auto_update: bool,
    pub recording: Option<RecordMode>,
    pub status_text: String,
    pub update_status_text: String,
    pub update_checking: bool,
    pub update_ready_version: Option<String>,
    pub hw_summary: String,
}

/// What the user did in the Manager window.
#[derive(Clone, Debug, PartialEq)]
pub enum WindowEvent {
    Pick(PathBuf),
    ChooseFile,
    Remove(PathBuf),
    ShowInFolder(PathBuf),
    ViewChanged(HistoryView),
    SelectTarget(Target),
    SetFit(FitMode),
    Clear,
    TogglePause,
    ToggleAutostart(bool),
    ToggleAutoUpdate(bool),
    CheckForUpdates,
    ApplyUpdate,
    StartRecording(RecordMode),
    StopRecording,
    OpenTelemetryFolder,
    Quit,
    Closed,
}

pub const ID_PREVIEWS: i32 = 101;
pub const ID_LIST: i32 = 102;
pub const ID_CHOOSE: i32 = 103;
pub const ID_LISTVIEW: i32 = 104;
pub const ID_EMPTY: i32 = 105;

pub const ID_MONITOR_COMBO: i32 = 106;
pub const ID_FIT_FILL: i32 = 107;
pub const ID_FIT_FIT: i32 = 108;
pub const ID_CLEAR: i32 = 109;
pub const ID_PAUSE: i32 = 110;
pub const ID_TAB_WALLPAPERS: i32 = 111;
pub const ID_TAB_SETTINGS: i32 = 112;
pub const ID_STATUS_TEXT: i32 = 113;

pub const ID_BANNER_TEXT: i32 = 114;
pub const ID_BANNER_APPLY: i32 = 115;

pub const ID_CHK_AUTOSTART: i32 = 116;
pub const ID_CHK_AUTOUPDATE: i32 = 117;
pub const ID_UPDATE_STATUS: i32 = 118;
pub const ID_BTN_CHECK_UPDATE: i32 = 119;
pub const ID_BTN_APPLY_UPDATE: i32 = 120;
pub const ID_TELEM_COMBO: i32 = 121;
pub const ID_BTN_TELEM_TOGGLE: i32 = 122;
pub const ID_BTN_TELEM_FOLDER: i32 = 123;
pub const ID_HW_INFO: i32 = 124;
pub const ID_TRAY_HINT: i32 = 125;
pub const ID_BTN_QUIT: i32 = 126;

const CLASS: PCWSTR = w!("Livepaper.History");
/// SS_CENTER | SS_CENTERIMAGE: one line, centred both ways.
const SS_CENTER_CENTERIMAGE: u32 = 0x0001 | 0x0200;
/// SS_LEFT | SS_NOPREFIX | SS_CENTERIMAGE | SS_ENDELLIPSIS.
const SS_SINGLELINE_ELLIPSIS: u32 = 0x0080 | 0x0200 | 0x4000;
/// SS_LEFT | SS_NOPREFIX: multi-line static text.
const SS_LEFT_NOPREFIX: u32 = 0x0080;

const SMALL_W: i32 = 48;
const SMALL_H: i32 = 27;
const CMD_REMOVE: usize = 1;
const CMD_SHOW: usize = 2;
/// The tile animation's tick, about 15 frames a second.
pub const ANIM_MS: u32 = 66;
const ANIM_TIMER: usize = 1;
/// Delivers [`State::queued`].
const WM_QUEUED_EVENTS: u32 = WM_APP + 1;
const BTN_SUBCLASS_ID: usize = 2;
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(((b as u32) << 16) | ((g as u32) << 8) | (r as u32))
}

/// Cohesive Warm Sunset Pixel palette for both Dark Mode and Light Mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Theme {
    canvas: COLORREF,
    surface: COLORREF,
    border: COLORREF,
    divider: COLORREF,
    text_primary: COLORREF,
    text_secondary: COLORREF,
    text_disabled: COLORREF,
    accent: COLORREF,
    accent_hover: COLORREF,
    accent_pressed: COLORREF,
    accent_text: COLORREF,
    amber: COLORREF,
    banner_bg: COLORREF,
    banner_border: COLORREF,
    btn_bg: COLORREF,
    btn_hover: COLORREF,
    btn_pressed: COLORREF,
    btn_border: COLORREF,
    seg_track: COLORREF,
    seg_active: COLORREF,
    quit_hover_bg: COLORREF,
    quit_hover_border: COLORREF,
    quit_hover_text: COLORREF,
}

impl Theme {
    const fn for_mode(dark: bool) -> Self {
        if dark {
            Self {
                canvas: rgb(0x17, 0x17, 0x1B),
                surface: rgb(0x20, 0x20, 0x26),
                border: rgb(0x31, 0x31, 0x3B),
                divider: rgb(0x2B, 0x2B, 0x34),
                text_primary: rgb(0xF5, 0xF3, 0xEE),
                text_secondary: rgb(0xA1, 0xA0, 0xA8),
                text_disabled: rgb(0x63, 0x62, 0x6B),
                accent: rgb(0xE8, 0x54, 0x3E),
                accent_hover: rgb(0xF2, 0x67, 0x52),
                accent_pressed: rgb(0xC9, 0x43, 0x30),
                accent_text: rgb(0xFF, 0xFF, 0xFF),
                amber: rgb(0xF2, 0xA7, 0x3B),
                banner_bg: rgb(0x2C, 0x24, 0x1C),
                banner_border: rgb(0x5E, 0x45, 0x24),
                btn_bg: rgb(0x29, 0x29, 0x31),
                btn_hover: rgb(0x34, 0x34, 0x3F),
                btn_pressed: rgb(0x23, 0x23, 0x2B),
                btn_border: rgb(0x3A, 0x3A, 0x46),
                seg_track: rgb(0x1B, 0x1B, 0x21),
                seg_active: rgb(0x39, 0x39, 0x47),
                quit_hover_bg: rgb(0x36, 0x22, 0x24),
                quit_hover_border: rgb(0x8F, 0x3A, 0x34),
                quit_hover_text: rgb(0xF5, 0x89, 0x7A),
            }
        } else {
            Self {
                canvas: rgb(0xF6, 0xF2, 0xEA),
                surface: rgb(0xFF, 0xFF, 0xFF),
                border: rgb(0xDE, 0xD7, 0xCB),
                divider: rgb(0xEA, 0xE4, 0xDA),
                text_primary: rgb(0x1B, 0x1A, 0x22),
                text_secondary: rgb(0x64, 0x61, 0x6B),
                text_disabled: rgb(0xA6, 0xA1, 0xA9),
                accent: rgb(0xDC, 0x48, 0x32),
                accent_hover: rgb(0xE8, 0x54, 0x3E),
                accent_pressed: rgb(0xB8, 0x38, 0x25),
                accent_text: rgb(0xFF, 0xFF, 0xFF),
                amber: rgb(0xD9, 0x8E, 0x23),
                banner_bg: rgb(0xFD, 0xF4, 0xE3),
                banner_border: rgb(0xE8, 0xC6, 0x8B),
                btn_bg: rgb(0xEF, 0xEA, 0xE0),
                btn_hover: rgb(0xE5, 0xDF, 0xD2),
                btn_pressed: rgb(0xDB, 0xD4, 0xC6),
                btn_border: rgb(0xD3, 0xCB, 0xBD),
                seg_track: rgb(0xE9, 0xE3, 0xD7),
                seg_active: rgb(0xFF, 0xFF, 0xFF),
                quit_hover_bg: rgb(0xFA, 0xE8, 0xE5),
                quit_hover_border: rgb(0xDC, 0x48, 0x32),
                quit_hover_text: rgb(0xB8, 0x38, 0x25),
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct ThemeBrushes {
    canvas: HBRUSH,
    surface: HBRUSH,
    banner: HBRUSH,
}

impl ThemeBrushes {
    unsafe fn delete(self) {
        unsafe {
            for b in [self.canvas, self.surface, self.banner] {
                if !b.is_invalid() {
                    let _ = DeleteObject(b.into());
                }
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct ThemeFonts {
    body: HFONT,
    semibold: HFONT,
    brand: HFONT,
    section: HFONT,
}

impl ThemeFonts {
    unsafe fn delete(self) {
        unsafe {
            for f in [self.body, self.semibold, self.brand, self.section] {
                if !f.is_invalid() {
                    let _ = DeleteObject(f.into());
                }
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct IconBitmaps {
    header: HBITMAP,
    header_size: i32,
    empty: HBITMAP,
    empty_size: i32,
}

impl IconBitmaps {
    unsafe fn delete(self) {
        unsafe {
            for bm in [self.header, self.empty] {
                if !bm.is_invalid() {
                    let _ = DeleteObject(bm.into());
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Controls {
    banner_text: HWND,
    banner_apply: HWND,

    monitor_combo: HWND,
    fit_fill: HWND,
    fit_fit: HWND,
    clear: HWND,
    pause: HWND,
    tab_wallpapers: HWND,
    tab_settings: HWND,

    previews: HWND,
    list_btn: HWND,
    status_text: HWND,
    choose: HWND,
    list: HWND,
    empty: HWND,

    chk_autostart: HWND,
    chk_autoupdate: HWND,
    update_status: HWND,
    btn_check_update: HWND,
    btn_apply_update: HWND,
    telem_combo: HWND,
    btn_telem_toggle: HWND,
    btn_telem_folder: HWND,
    hw_info: HWND,
    tray_hint: HWND,
    btn_quit: HWND,
}

impl Controls {
    fn all(&self) -> [HWND; 26] {
        [
            self.banner_text,
            self.banner_apply,
            self.monitor_combo,
            self.fit_fill,
            self.fit_fit,
            self.clear,
            self.pause,
            self.tab_wallpapers,
            self.tab_settings,
            self.previews,
            self.list_btn,
            self.status_text,
            self.choose,
            self.list,
            self.empty,
            self.chk_autostart,
            self.chk_autoupdate,
            self.update_status,
            self.btn_check_update,
            self.btn_apply_update,
            self.telem_combo,
            self.btn_telem_toggle,
            self.btn_telem_folder,
            self.hw_info,
            self.tray_hint,
            self.btn_quit,
        ]
    }

    fn owner_drawn(&self) -> [(HWND, i32); 17] {
        [
            (self.banner_apply, ID_BANNER_APPLY),
            (self.fit_fill, ID_FIT_FILL),
            (self.fit_fit, ID_FIT_FIT),
            (self.clear, ID_CLEAR),
            (self.pause, ID_PAUSE),
            (self.tab_wallpapers, ID_TAB_WALLPAPERS),
            (self.tab_settings, ID_TAB_SETTINGS),
            (self.previews, ID_PREVIEWS),
            (self.list_btn, ID_LIST),
            (self.choose, ID_CHOOSE),
            (self.chk_autostart, ID_CHK_AUTOSTART),
            (self.chk_autoupdate, ID_CHK_AUTOUPDATE),
            (self.btn_check_update, ID_BTN_CHECK_UPDATE),
            (self.btn_apply_update, ID_BTN_APPLY_UPDATE),
            (self.btn_telem_toggle, ID_BTN_TELEM_TOGGLE),
            (self.btn_telem_folder, ID_BTN_TELEM_FOLDER),
            (self.btn_quit, ID_BTN_QUIT),
        ]
    }
}

/// Shared layout geometry computed once per size/DPI/banner state for both `layout()`
/// and `paint()` so painted surfaces and child controls align with equal edges.
#[derive(Clone, Copy, Debug)]
struct LayoutRects {
    header: RECT,
    header_icon: RECT,
    brand_title: RECT,
    tab_wallpapers: RECT,
    tab_settings: RECT,
    pause: RECT,

    banner_card: RECT,
    banner_text: RECT,
    banner_apply: RECT,

    // Wallpapers tab
    monitor_combo: RECT,
    fit_fill: RECT,
    fit_fit: RECT,
    clear: RECT,
    previews: RECT,
    list_btn: RECT,
    choose: RECT,
    status_text: RECT,
    wp_card: RECT,
    list: RECT,
    empty_icon: RECT,
    empty_text: RECT,

    // Settings tab
    card1: RECT,
    card1_heading: RECT,
    chk_autostart: RECT,
    chk_autoupdate: RECT,
    card1_divider_y: i32,
    update_status: RECT,
    btn_check_update: RECT,
    btn_apply_update: RECT,

    card2: RECT,
    card2_heading: RECT,
    telem_combo: RECT,
    btn_telem_toggle: RECT,
    btn_telem_folder: RECT,
    card2_divider_y: i32,
    hw_info: RECT,

    footer_y: i32,
    tray_hint: RECT,
    btn_quit: RECT,
}

fn rect_xywh(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT { left: x, top: y, right: x + w.max(0), bottom: y + h.max(0) }
}

fn compute_layout(rc: RECT, dpi: u32, has_banner: bool) -> LayoutRects {
    let m = scale(20, dpi);
    let g = scale(8, dpi);
    let bh = scale(32, dpi);
    let cw = (rc.right - 2 * m).max(0);

    // Top Header Band
    let header_h = scale(56, dpi);
    let header = RECT { left: 0, top: 0, right: rc.right, bottom: header_h };
    let icon_sz = scale(32, dpi);
    let header_icon = rect_xywh(m, (header_h - icon_sz) / 2, icon_sz, icon_sz);
    let brand_x = header_icon.right + scale(10, dpi);
    let brand_w = scale(88, dpi);
    let brand_title = rect_xywh(brand_x, 0, brand_w, header_h - 1);

    let tabs_x = brand_title.right + scale(18, dpi);
    let tab_wp_w = scale(96, dpi);
    let tab_st_w = scale(80, dpi);
    let tab_wallpapers = rect_xywh(tabs_x, 0, tab_wp_w, header_h - 1);
    let tab_settings = rect_xywh(tabs_x + tab_wp_w + scale(4, dpi), 0, tab_st_w, header_h - 1);

    let pause_w = scale(88, dpi);
    let pause = rect_xywh((rc.right - m - pause_w).max(tab_settings.right + g), (header_h - bh) / 2, pause_w, bh);

    // Optional Update Ready Banner
    let mut y = header_h + scale(14, dpi);
    let (banner_card, banner_text, banner_apply) = if has_banner {
        let ban_h = scale(44, dpi);
        let pad_x = scale(14, dpi);
        let card = rect_xywh(m, y, cw, ban_h);
        let btn_w = scale(144, dpi);
        let btn_h = scale(28, dpi);
        let bx = (card.right - pad_x - btn_w).max(card.left + pad_x);
        let by = card.top + (ban_h - btn_h) / 2;
        let btxt = rect_xywh(card.left + pad_x, card.top + scale(2, dpi), (bx - card.left - pad_x - g).max(0), ban_h - scale(4, dpi));
        let bbtn = rect_xywh(bx, by, btn_w, btn_h);
        y = card.bottom + scale(14, dpi);
        (card, btxt, bbtn)
    } else {
        (RECT::default(), RECT::default(), RECT::default())
    };

    // Wallpapers tab — unified control bar with equal left/right margins
    let choose_w = scale(168, dpi);
    let prev_w = scale(80, dpi);
    let list_bw = scale(56, dpi);
    let seg_gap = scale(10, dpi);
    let choose_x = (rc.right - m - choose_w).max(m);
    let list_bx = (choose_x - seg_gap - list_bw).max(m);
    let prev_x = (list_bx - prev_w).max(m);

    let fill_w = scale(48, dpi);
    let fit_w = scale(44, dpi);
    let clear_w = scale(58, dpi);
    let left_fixed = g + fill_w + fit_w + g + clear_w + seg_gap;
    let combo_w = (prev_x - m - left_fixed).clamp(scale(130, dpi), scale(236, dpi));
    let combo_y = y + scale(4, dpi);
    let monitor_combo = rect_xywh(m, combo_y, combo_w, scale(220, dpi));
    let mut x = m + combo_w + g;
    let fit_fill = rect_xywh(x, y, fill_w, bh);
    x += fill_w;
    let fit_fit = rect_xywh(x, y, fit_w, bh);
    x += fit_w + g;
    let clear = rect_xywh(x, y, clear_w, bh);

    let previews = rect_xywh(prev_x, y, prev_w, bh);
    let list_btn = rect_xywh(list_bx, y, list_bw, bh);
    let choose = rect_xywh(choose_x, y, choose_w, bh);

    // Subtle status strip
    let status_y = y + bh + scale(8, dpi);
    let status_h = scale(20, dpi);
    let status_text = rect_xywh(m, status_y, cw, status_h);

    // Framed Canvas Card
    let wp_card_top = status_y + status_h + scale(8, dpi);
    let wp_card = RECT {
        left: m,
        top: wp_card_top,
        right: (rc.right - m).max(m),
        bottom: (rc.bottom - m).max(wp_card_top),
    };
    let inset = scale(6, dpi);
    let list = RECT {
        left: wp_card.left + inset,
        top: wp_card.top + inset,
        right: (wp_card.right - inset).max(wp_card.left + inset),
        bottom: (wp_card.bottom - inset).max(wp_card.top + inset),
    };
    let empty_sz = scale(64, dpi);
    let empty_text_h = scale(28, dpi);
    let empty_gap = scale(14, dpi);
    let empty_block_h = empty_sz + empty_gap + empty_text_h;
    let card_h = (wp_card.bottom - wp_card.top).max(0);
    let empty_top = wp_card.top + ((card_h - empty_block_h) / 2).max(scale(12, dpi));
    let card_cx = wp_card.left + (wp_card.right - wp_card.left) / 2;
    let empty_icon = rect_xywh(card_cx - empty_sz / 2, empty_top, empty_sz, empty_sz);
    let empty_text = rect_xywh(
        wp_card.left + scale(20, dpi),
        empty_icon.bottom + empty_gap,
        (wp_card.right - wp_card.left - scale(40, dpi)).max(0),
        empty_text_h,
    );

    // Settings tab — elevated surface cards + bottom footer bar
    let pad_x = scale(18, dpi);
    let pad_y = scale(14, dpi);
    let head_h = scale(16, dpi);
    let chk_h = scale(26, dpi);
    let inner_w = (cw - 2 * pad_x).max(0);

    let card1_top = y;
    let card1_heading = rect_xywh(m + pad_x, card1_top + pad_y, inner_w, head_h);
    let chk_autostart = rect_xywh(m + pad_x, card1_heading.bottom + scale(10, dpi), inner_w, chk_h);
    let chk_autoupdate = rect_xywh(m + pad_x, chk_autostart.bottom + scale(6, dpi), inner_w, chk_h);
    let card1_divider_y = chk_autoupdate.bottom + scale(12, dpi);
    let upd_y = card1_divider_y + scale(12, dpi);
    let apply_w = scale(144, dpi);
    let check_w = scale(140, dpi);
    let (btn_apply_update, check_x) = if has_banner {
        let ax = (m + cw - pad_x - apply_w).max(m + pad_x);
        (rect_xywh(ax, upd_y, apply_w, bh), (ax - g - check_w).max(m + pad_x))
    } else {
        (RECT::default(), (m + cw - pad_x - check_w).max(m + pad_x))
    };
    let btn_check_update = rect_xywh(check_x, upd_y, check_w, bh);
    let update_status = rect_xywh(m + pad_x, upd_y, (check_x - (m + pad_x) - g).max(0), bh);
    let card1 = RECT { left: m, top: card1_top, right: m + cw, bottom: upd_y + bh + pad_y };

    // Footer bar (bottom aligned, equal edges)
    let footer_h = scale(54, dpi);
    let footer_y = (rc.bottom - footer_h).max(card1.bottom + scale(128, dpi));
    let quit_w = scale(126, dpi);
    let quit_x = (rc.right - m - quit_w).max(m);
    let quit_y = footer_y + (footer_h - bh) / 2;
    let btn_quit = rect_xywh(quit_x, quit_y, quit_w, bh);
    let tray_hint = rect_xywh(m, quit_y, (quit_x - m - g).max(0), bh);

    // Card 2: TELEMETRY & HARDWARE
    let card2_top = card1.bottom + scale(14, dpi);
    let card2_bottom = (footer_y - scale(14, dpi)).max(card2_top);
    let card2 = RECT { left: m, top: card2_top, right: m + cw, bottom: card2_bottom };
    let card2_heading = rect_xywh(m + pad_x, card2_top + pad_y, inner_w, head_h);
    let telem_y = card2_heading.bottom + scale(10, dpi);
    let telem_cw = scale(200, dpi);
    let telem_tw = scale(140, dpi);
    let telem_fw = scale(168, dpi);
    let telem_combo = rect_xywh(m + pad_x, telem_y + scale(4, dpi), telem_cw, scale(200, dpi));
    let btn_telem_toggle = rect_xywh(m + pad_x + telem_cw + g, telem_y, telem_tw, bh);
    let btn_telem_folder = rect_xywh((card2.right - pad_x - telem_fw).max(btn_telem_toggle.right + g), telem_y, telem_fw, bh);
    let card2_divider_y = telem_y + bh + scale(12, dpi);
    let hw_top = card2_divider_y + scale(10, dpi);
    let hw_info = rect_xywh(m + pad_x, hw_top, inner_w, (card2.bottom - pad_y - hw_top).max(0));

    LayoutRects {
        header,
        header_icon,
        brand_title,
        tab_wallpapers,
        tab_settings,
        pause,
        banner_card,
        banner_text,
        banner_apply,
        monitor_combo,
        fit_fill,
        fit_fit,
        clear,
        previews,
        list_btn,
        choose,
        status_text,
        wp_card,
        list,
        empty_icon,
        empty_text,
        card1,
        card1_heading,
        chk_autostart,
        chk_autoupdate,
        card1_divider_y,
        update_status,
        btn_check_update,
        btn_apply_update,
        card2,
        card2_heading,
        telem_combo,
        btn_telem_toggle,
        btn_telem_folder,
        card2_divider_y,
        hw_info,
        footer_y,
        tray_hint,
        btn_quit,
    }
}

struct State {
    hwnd: HWND,
    c: Controls,
    tab: WindowTab,
    snap: ManagerSnapshot,
    active_fit: Option<FitMode>,
    combo_targets: Vec<Target>,
    combo_labels: Vec<String>,
    telem_modes: Vec<RecordMode>,
    telem_labels: Vec<String>,
    on_event: Rc<dyn Fn(WindowEvent)>,
    /// The current view's image list (big tiles in Previews, small stills in List).
    images: Option<HIMAGELIST>,
    fonts: ThemeFonts,
    dark: bool,
    brushes: ThemeBrushes,
    icons: IconBitmaps,
    hovered_btn: Option<i32>,
    /// The control that had the keyboard focus when the window was last deactivated.
    focus: Option<HWND>,
    /// Present only while the tiles move.
    anim: Option<Anim>,
    /// Events from inside the list's own handling, delivered once it is done.
    queued: Vec<WindowEvent>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    /// Suppresses spurious control notifications while programmatically syncing UI state.
    static UPDATING_CONTROLS: Cell<bool> = const { Cell::new(false) };
}

struct UpdatingGuard {
    prev: bool,
}

impl UpdatingGuard {
    fn enter() -> Self {
        let prev = UPDATING_CONTROLS.with(|u| u.replace(true));
        Self { prev }
    }
}

impl Drop for UpdatingGuard {
    fn drop(&mut self) {
        UPDATING_CONTROLS.with(|u| u.set(self.prev));
    }
}

/// Runs `f` on the state. None if the window is closed, or the state is already borrowed
/// (a message arriving while another handler holds it).
fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| {
        let mut g = s.try_borrow_mut().ok()?;
        g.as_mut().map(f)
    })
}

/// Queues an event raised while the list control is still handling a click or key. The app
/// answers by rebuilding the list, so the event is delivered just afterwards.
fn post(event: WindowEvent) {
    if let Some(h) = with_state(|s| {
        s.queued.push(event);
        s.hwnd
    }) {
        unsafe {
            let _ = PostMessageW(Some(h), WM_QUEUED_EVENTS, WPARAM(0), LPARAM(0));
        }
    }
}

/// Calls the app's handler with no borrow held, so it may call [`update`] or [`close`].
fn emit(event: WindowEvent) {
    if let Some(cb) = with_state(|s| s.on_event.clone()) {
        cb(event);
    }
}

/// `Today`, `Yesterday`, else a short date such as `2 Dec`, in local time.
pub fn last_used_label(then: i64, now: i64) -> String {
    let (Some(a), Some(b)) = (local_date(then), local_date(now)) else {
        return String::new();
    };
    match day_number(b) - day_number(a) {
        ..=0 => "Today".to_owned(),
        1 => "Yesterday".to_owned(),
        _ => format!("{} {}", a.2, MONTHS[(a.1 - 1) as usize]),
    }
}

fn local_date(unix: i64) -> Option<(i64, u32, u32)> {
    let ticks = u64::try_from(unix.checked_add(11_644_473_600)?.checked_mul(10_000_000)?).ok()?;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some((local.wYear as i64, local.wMonth as u32, local.wDay as u32))
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
fn day_number((y, m, d): (i64, u32, u32)) -> i64 {
    let (m, d) = (m as i64, d as i64);
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Opens the Manager window, or refreshes and raises it if it is already open.
/// Call from outside any app-state borrow: creating the window sends messages.
/// When `force_wallpapers_tab` is true (e.g. tray Monitor › Choose wallpaper…), switches
/// back to the Wallpapers tab even if the same monitor target was already selected.
pub fn open(
    work: Rect,
    snap: ManagerSnapshot,
    force_wallpapers_tab: bool,
    on_event: Box<dyn Fn(WindowEvent)>,
) -> windows::core::Result<()> {
    if let Some(h) = hwnd() {
        let cb: Rc<dyn Fn(WindowEvent)> = Rc::from(on_event);
        let keep = current_selection();
        let Some((items_changed, view_changed, banner_changed, tab_changed, new_view)) = with_state(|s| {
            let items_changed = s.snap.items != snap.items;
            let view_changed = s.snap.view != snap.view;
            let banner_changed = s.snap.update_ready_version.is_some() != snap.update_ready_version.is_some();
            let target_changed = s.snap.target != snap.target;
            s.on_event = cb;
            s.snap = snap;
            let tab_changed = if force_wallpapers_tab || target_changed {
                let prev = s.tab;
                s.tab = WindowTab::Wallpapers;
                prev != s.tab
            } else {
                false
            };
            (items_changed, view_changed, banner_changed, tab_changed, s.snap.view)
        }) else {
            return Ok(());
        };
        sync_controls();
        if banner_changed || tab_changed {
            layout();
        }
        if view_changed {
            apply_view(new_view, keep);
        } else if items_changed {
            refresh(keep);
        } else {
            sync_tab_visibility();
            sync_animation();
        }
        raise(h);
        return Ok(());
    }
    create(work, snap, on_event)
}

/// Updates the Manager window with a new snapshot without resetting the active tab or
/// rebuilding the ListView image list if `items` and `view` have not changed.
pub fn update(snap: ManagerSnapshot) {
    let keep = current_selection();
    let Some((items_changed, view_changed, banner_changed, new_view)) = with_state(|s| {
        let items_changed = s.snap.items != snap.items;
        let view_changed = s.snap.view != snap.view;
        let banner_changed = s.snap.update_ready_version.is_some() != snap.update_ready_version.is_some();
        s.snap = snap;
        (items_changed, view_changed, banner_changed, s.snap.view)
    }) else {
        return;
    };
    sync_controls();
    if banner_changed {
        layout();
    }
    if view_changed {
        apply_view(new_view, keep);
    } else if items_changed {
        refresh(keep);
    } else {
        sync_tab_visibility();
        sync_animation();
    }
}

pub fn close() {
    if let Some(h) = hwnd() {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

pub fn is_open() -> bool {
    hwnd().is_some()
}

pub fn target() -> Option<Target> {
    STATE.with(|s| s.try_borrow().ok()?.as_ref().map(|s| s.snap.target.clone()))
}

/// The window, as the owner for the file picker.
pub fn hwnd() -> Option<HWND> {
    STATE.with(|s| s.try_borrow().ok()?.as_ref().map(|s| s.hwnd))
}

/// Gives the window Tab, Enter and Esc. Call from the message loop before dispatching;
/// true means the message was handled.
pub fn pre_translate(msg: &MSG) -> bool {
    match hwnd() {
        Some(h) => unsafe { IsDialogMessageW(h, msg).as_bool() },
        None => false,
    }
}

/// The tile animation is running: its timer is set and at least one preview is open.
#[cfg(test)]
fn animating() -> bool {
    open_readers() > 0
}

/// How many previews are open for the animation.
#[cfg(test)]
fn open_readers() -> usize {
    with_state(|s| s.anim.as_ref().map_or(0, |a| a.readers.iter().filter(|r| matches!(r, Slot::Open(_))).count())).unwrap_or(0)
}

/// The selected item's file.
fn current_selection() -> Option<PathBuf> {
    with_state(|s| s.c.list).and_then(selected_index).and_then(item_file)
}

/// One tile's preview while the tiles move.
enum Slot {
    /// Not open: out of view, or no preview.
    Idle,
    Open(preview::PreviewReader),
    /// Failed to open or read; left alone until the items change.
    Broken,
}

/// What exists only while the tiles move: the open previews and one scratch bitmap.
struct Anim {
    readers: Vec<Slot>,
    scratch: HBITMAP,
    pixels: *mut u8,
    _mf: Option<livepaper_core::media::MfRuntime>,
}

impl Drop for Anim {
    fn drop(&mut self) {
        self.readers.clear();
        unsafe {
            let _ = DeleteObject(self.scratch.into());
        }
    }
}

/// Starts or stops the tile animation. It runs only on the Wallpapers tab, in Previews view,
/// while the window isn't minimized, and when some item has a preview.
fn sync_animation() {
    let Some((hwnd, wanted, running, n)) = with_state(|s| {
        let wanted = s.tab == WindowTab::Wallpapers
            && s.snap.view == HistoryView::Previews
            && s.snap.items.iter().any(|i| i.preview.is_some());
        (s.hwnd, wanted, s.anim.is_some(), s.snap.items.len())
    }) else {
        return;
    };
    let wanted = wanted && unsafe { !IsIconic(hwnd).as_bool() };
    if wanted && !running {
        let Some((scratch, px)) = (unsafe { dib(PREVIEW_W as i32, PREVIEW_H as i32) }) else {
            return;
        };
        let anim = Anim { readers: (0..n).map(|_| Slot::Idle).collect(), scratch, pixels: px.as_mut_ptr(), _mf: livepaper_core::media::MfRuntime::start().ok() };
        with_state(|s| s.anim = Some(anim));
        unsafe {
            SetTimer(Some(hwnd), ANIM_TIMER, ANIM_MS, None);
        }
        tick();
    } else if !wanted && running {
        stop_animation();
    }
}

/// Stops the timer and closes every preview.
fn stop_animation() {
    let Some((hwnd, anim)) = with_state(|s| (s.hwnd, s.anim.take())) else {
        return;
    };
    if anim.is_some() {
        unsafe {
            let _ = KillTimer(Some(hwnd), ANIM_TIMER);
        }
    }
    drop(anim);
}

/// Shows the next frame of each tile in view. Tiles scrolled out of view close their previews.
fn tick() {
    let Some((list, n)) = with_state(|s| (s.c.list, s.snap.items.len())) else {
        return;
    };
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(list, &mut client);
    }
    let in_view: Vec<bool> = (0..n)
        .map(|i| {
            let mut r = RECT { left: LVIR_BOUNDS as i32, ..Default::default() };
            send(list, LVM_GETITEMRECT, i, &mut r as *mut _ as isize) != 0 && r.bottom > client.top && r.top < client.bottom && r.right > client.left && r.left < client.right
        })
        .collect();
    let changed = with_state(|s| {
        let (Some(anim), Some(il)) = (s.anim.as_mut(), s.images) else {
            return Vec::new();
        };
        let px = unsafe { std::slice::from_raw_parts_mut(anim.pixels, (PREVIEW_W * PREVIEW_H * 4) as usize) };
        let mut changed = Vec::new();
        for (i, item) in s.snap.items.iter().enumerate() {
            let slot = &mut anim.readers[i];
            if !in_view[i] {
                if matches!(slot, Slot::Open(_)) {
                    *slot = Slot::Idle;
                }
                continue;
            }
            if matches!(slot, Slot::Idle)
                && let Some(p) = item.preview.as_deref()
            {
                *slot = preview::PreviewReader::open(p).map_or(Slot::Broken, Slot::Open);
            }
            let Slot::Open(reader) = slot else {
                continue;
            };
            match reader.next_frame() {
                Ok(frame) => {
                    px.copy_from_slice(frame);
                    draw_badges(anim.scratch, item);
                    opaque(px);
                    unsafe {
                        let _ = ImageList_Replace(il, i as i32, anim.scratch, None);
                    }
                    changed.push(i);
                }
                Err(_) => *slot = Slot::Broken,
            }
        }
        changed
    })
    .unwrap_or_default();
    if let (Some(first), Some(last)) = (changed.first(), changed.last()) {
        send(list, LVM_REDRAWITEMS, *first, *last as isize);
    }
}

fn send(h: HWND, msg: u32, w: usize, l: isize) -> isize {
    unsafe { SendMessageW(h, msg, Some(WPARAM(w)), Some(LPARAM(l))).0 }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn scale(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

fn set_text(h: HWND, text: &str) {
    unsafe {
        let _ = SetWindowTextW(h, &HSTRING::from(text));
    }
}

fn show(h: HWND, visible: bool) {
    unsafe {
        let _ = ShowWindow(h, if visible { SW_SHOW } else { SW_HIDE });
    }
}

fn move_rect(h: HWND, r: RECT) {
    unsafe {
        let _ = MoveWindow(h, r.left, r.top, (r.right - r.left).max(0), (r.bottom - r.top).max(0), true);
    }
}

fn invalidate(h: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(h), None, false);
    }
}

/// Renders the pixel-art application icon composited onto `bg` into a 32-bit DIB bitmap.
/// Uses pure GDI `BitBlt` (no `AlphaBlend`/`msimg32.dll` import).
fn make_icon_bitmap(size: i32, bg: COLORREF) -> HBITMAP {
    let size = size.max(1);
    let Some((bm, dst)) = (unsafe { dib(size, size) }) else {
        return HBITMAP::default();
    };
    let src = icon::render_app_icon(size as u32);
    let bg_r = bg.0 & 0xFF;
    let bg_g = (bg.0 >> 8) & 0xFF;
    let bg_b = (bg.0 >> 16) & 0xFF;
    for (i, &px) in src.iter().enumerate() {
        let a = px >> 24;
        let r = (px >> 16) & 0xFF;
        let g = (px >> 8) & 0xFF;
        let b = px & 0xFF;
        let (or, og, ob) = if a == 255 {
            (r, g, b)
        } else if a == 0 {
            (bg_r, bg_g, bg_b)
        } else {
            let inv = 255 - a;
            ((r * a + bg_r * inv + 127) / 255, (g * a + bg_g * inv + 127) / 255, (b * a + bg_b * inv + 127) / 255)
        };
        let off = i * 4;
        dst[off] = ob as u8;
        dst[off + 1] = og as u8;
        dst[off + 2] = or as u8;
        dst[off + 3] = 0xFF;
    }
    bm
}

/// Rebuilds the cached header (32 px scaled) and empty-state (64 px scaled) icon bitmaps
/// for the current theme surface colour and DPI.
fn rebuild_icons() {
    let Some((hwnd, dark, old)) = with_state(|s| (s.hwnd, s.dark, s.icons)) else {
        return;
    };
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let theme = Theme::for_mode(dark);
    let header_size = scale(32, dpi);
    let empty_size = scale(64, dpi);
    let icons = IconBitmaps {
        header: make_icon_bitmap(header_size, theme.surface),
        header_size,
        empty: make_icon_bitmap(empty_size, theme.surface),
        empty_size,
    };
    if with_state(|s| s.icons = icons).is_some() {
        unsafe {
            old.delete();
        }
    } else {
        unsafe {
            icons.delete();
        }
    }
}

/// The system's app theme (Settings › Personalization › Colors › app mode).
fn apps_use_dark_theme() -> bool {
    let mut v: u32 = 1;
    let mut size = 4u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as _),
            Some(&mut size),
        )
    };
    r.is_ok() && v == 0
}

fn create(work: Rect, snap: ManagerSnapshot, on_event: Box<dyn Fn(WindowEvent)>) -> windows::core::Result<()> {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        static REGISTER_CLASS: std::sync::Once = std::sync::Once::new();
        REGISTER_CLASS.call_once(|| {
            let icc = INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES,
            };
            let _ = InitCommonControlsEx(&icc);
            let sm_cx = GetSystemMetrics(SM_CXSMICON).max(16);
            let sm_cy = GetSystemMetrics(SM_CYSMICON).max(16);
            let h_icon_sm = LoadImageW(
                Some(instance),
                PCWSTR(1 as _),
                IMAGE_ICON,
                sm_cx,
                sm_cy,
                LR_DEFAULTCOLOR | LR_SHARED,
            )
            .map(|h| HICON(h.0))
            .unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wndproc),
                hInstance: instance,
                hIcon: LoadIconW(Some(instance), PCWSTR(1 as _)).unwrap_or_default(),
                hIconSm: h_icon_sm,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });

        let center = POINT { x: (work.left + work.right) / 2, y: (work.top + work.bottom) / 2 };
        let (mut dpi, mut dpi_y) = (96u32, 96u32);
        let _ = GetDpiForMonitor(MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        let dpi = dpi.max(96);
        let w = scale(880, dpi).min(work.right - work.left);
        let h = scale(640, dpi).min(work.bottom - work.top);
        let hwnd = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            CLASS,
            w!("Livepaper"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            work.left + (work.right - work.left - w) / 2,
            work.top + (work.bottom - work.top - h) / 2,
            w,
            h,
            None,
            None,
            Some(instance),
            None,
        )?;
        let made = (|| -> windows::core::Result<Controls> {
            let child = |class: PCWSTR, text: &str, style: WINDOW_STYLE, id: i32| {
                CreateWindowExW(WINDOW_EX_STYLE(0), class, &HSTRING::from(text), WS_CHILD | style, 0, 0, 0, 0, Some(hwnd), Some(HMENU(id as _)), Some(instance), None)
            };
            let owner_btn = WINDOW_STYLE(BS_OWNERDRAW as u32);
            let combo = WINDOW_STYLE(CBS_DROPDOWNLIST as u32) | WS_VSCROLL | WS_TABSTOP;

            // Update banner (hidden until update_ready_version is Some)
            let banner_text = child(w!("STATIC"), "", WINDOW_STYLE(SS_SINGLELINE_ELLIPSIS), ID_BANNER_TEXT)?;
            let banner_apply = child(w!("BUTTON"), "Restart to update", owner_btn | WS_TABSTOP | WS_GROUP, ID_BANNER_APPLY)?;

            // Top header navigation & global pause
            let tab_wallpapers = child(w!("BUTTON"), "Wallpapers", owner_btn | WS_VISIBLE | WS_TABSTOP | WS_GROUP, ID_TAB_WALLPAPERS)?;
            let tab_settings = child(w!("BUTTON"), "Settings", owner_btn | WS_VISIBLE | WS_TABSTOP, ID_TAB_SETTINGS)?;
            let pause = child(w!("BUTTON"), "Pause", owner_btn | WS_VISIBLE | WS_TABSTOP | WS_GROUP, ID_PAUSE)?;

            // Wallpapers tab controls
            let monitor_combo = child(w!("COMBOBOX"), "", combo | WS_VISIBLE | WS_GROUP, ID_MONITOR_COMBO)?;
            let fit_fill = child(w!("BUTTON"), "Fill", owner_btn | WS_VISIBLE | WS_TABSTOP | WS_GROUP, ID_FIT_FILL)?;
            let fit_fit = child(w!("BUTTON"), "Fit", owner_btn | WS_VISIBLE | WS_TABSTOP, ID_FIT_FIT)?;
            let clear = child(w!("BUTTON"), "Clear", owner_btn | WS_VISIBLE | WS_TABSTOP | WS_GROUP, ID_CLEAR)?;
            let previews = child(w!("BUTTON"), "Previews", owner_btn | WS_VISIBLE | WS_TABSTOP | WS_GROUP, ID_PREVIEWS)?;
            let list_btn = child(w!("BUTTON"), "List", owner_btn | WS_VISIBLE | WS_TABSTOP, ID_LIST)?;
            let choose = child(w!("BUTTON"), "Choose another file…", owner_btn | WS_VISIBLE | WS_TABSTOP | WS_GROUP, ID_CHOOSE)?;
            let status_text = child(w!("STATIC"), "", WINDOW_STYLE(SS_SINGLELINE_ELLIPSIS) | WS_VISIBLE | WS_GROUP, ID_STATUS_TEXT)?;
            let lv_style = WINDOW_STYLE(LVS_SHOWSELALWAYS | LVS_SINGLESEL | LVS_SHAREIMAGELISTS | LVS_AUTOARRANGE);
            let list = child(WC_LISTVIEW, "Wallpapers", lv_style | WS_VISIBLE | WS_TABSTOP | WS_GROUP, ID_LISTVIEW)?;
            let empty = child(
                w!("STATIC"),
                "No wallpapers yet — click Choose another file… to pick a video or GIF",
                WINDOW_STYLE(SS_CENTER_CENTERIMAGE),
                ID_EMPTY,
            )?;

            // Settings tab (initially hidden)
            let chk_autostart = child(w!("BUTTON"), "Start with Windows (minimized to tray)", owner_btn | WS_TABSTOP | WS_GROUP, ID_CHK_AUTOSTART)?;
            let chk_autoupdate = child(w!("BUTTON"), "Automatically download updates in the background", owner_btn | WS_TABSTOP, ID_CHK_AUTOUPDATE)?;
            let update_status = child(w!("STATIC"), "", WINDOW_STYLE(SS_SINGLELINE_ELLIPSIS), ID_UPDATE_STATUS)?;
            let btn_check_update = child(w!("BUTTON"), "Check for updates", owner_btn | WS_TABSTOP | WS_GROUP, ID_BTN_CHECK_UPDATE)?;
            let btn_apply_update = child(w!("BUTTON"), "Restart to update", owner_btn | WS_TABSTOP, ID_BTN_APPLY_UPDATE)?;
            let telem_combo = child(w!("COMBOBOX"), "", combo | WS_GROUP, ID_TELEM_COMBO)?;
            let btn_telem_toggle = child(w!("BUTTON"), "Record telemetry", owner_btn | WS_TABSTOP, ID_BTN_TELEM_TOGGLE)?;
            let btn_telem_folder = child(w!("BUTTON"), "Open telemetry folder", owner_btn | WS_TABSTOP, ID_BTN_TELEM_FOLDER)?;
            let hw_info = child(w!("STATIC"), "", WINDOW_STYLE(SS_LEFT_NOPREFIX), ID_HW_INFO)?;
            let tray_hint = child(
                w!("STATIC"),
                "Closing this window keeps Livepaper running in the system tray.",
                WINDOW_STYLE(SS_SINGLELINE_ELLIPSIS),
                ID_TRAY_HINT,
            )?;
            let btn_quit = child(w!("BUTTON"), "Quit Livepaper", owner_btn | WS_TABSTOP | WS_GROUP, ID_BTN_QUIT)?;

            Ok(Controls {
                banner_text,
                banner_apply,
                monitor_combo,
                fit_fill,
                fit_fit,
                clear,
                pause,
                tab_wallpapers,
                tab_settings,
                previews,
                list_btn,
                status_text,
                choose,
                list,
                empty,
                chk_autostart,
                chk_autoupdate,
                update_status,
                btn_check_update,
                btn_apply_update,
                telem_combo,
                btn_telem_toggle,
                btn_telem_folder,
                hw_info,
                tray_hint,
                btn_quit,
            })
        })();
        let c = match made {
            Ok(c) => c,
            Err(e) => {
                let _ = DestroyWindow(hwnd);
                return Err(e);
            }
        };
        let _ = SetWindowSubclass(c.list, Some(list_proc), 1, 0);
        for (btn, id) in c.owner_drawn() {
            let _ = SetWindowSubclass(btn, Some(btn_proc), BTN_SUBCLASS_ID, id as usize);
        }
        send(c.list, LVM_SETEXTENDEDLISTVIEWSTYLE, 0, (LVS_EX_DOUBLEBUFFER | LVS_EX_FULLROWSELECT) as isize);
        for (i, name) in ["Name", "Type", "Size", "Last used"].iter().enumerate() {
            let mut text = wide(name);
            let col = LVCOLUMNW { mask: LVCF_TEXT | LVCF_WIDTH | LVCF_SUBITEM, cx: 100, pszText: PWSTR(text.as_mut_ptr()), iSubItem: i as i32, ..Default::default() };
            send(c.list, LVM_INSERTCOLUMNW, i, &col as *const _ as isize);
        }
        let view = snap.view;
        let dark = apps_use_dark_theme();
        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                hwnd,
                c,
                tab: WindowTab::Wallpapers,
                snap,
                active_fit: None,
                combo_targets: Vec::new(),
                combo_labels: Vec::new(),
                telem_modes: Vec::new(),
                telem_labels: Vec::new(),
                on_event: Rc::from(on_event),
                images: None,
                fonts: ThemeFonts::default(),
                dark,
                brushes: ThemeBrushes::default(),
                icons: IconBitmaps::default(),
                hovered_btn: None,
                focus: None,
                anim: None,
                queued: Vec::new(),
            })
        });
        apply_theme();
        sync_controls();
        apply_metrics();
        apply_view(view, None);
        if !cfg!(test) {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(hwnd);
            focus_default();
        }
    }
    Ok(())
}

fn raise(h: HWND) {
    if cfg!(test) {
        return;
    }
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
    }
}

/// Focus to the list (or Choose when empty) on Wallpapers tab, or autostart checkbox on Settings tab.
fn focus_default() {
    let Some((tab, list, choose, chk, empty)) = with_state(|s| (s.tab, s.c.list, s.c.choose, s.c.chk_autostart, s.snap.items.is_empty())) else {
        return;
    };
    let target = match tab {
        WindowTab::Wallpapers => if empty { choose } else { list },
        WindowTab::Settings => chk,
    };
    unsafe {
        let _ = SetFocus(Some(target));
    }
}

/// Fonts, cached pixel-art icons, icon spacing and column widths for the window's current DPI.
fn apply_metrics() {
    let Some((hwnd, c, old_fonts)) = with_state(|s| (s.hwnd, s.c, s.fonts)) else {
        return;
    };
    unsafe {
        let dpi = GetDpiForWindow(hwnd).max(96);
        let mut ncm = NONCLIENTMETRICSW { cbSize: size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        let fonts = if SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS.0, ncm.cbSize, Some(&mut ncm as *mut _ as _), 0, dpi).is_ok() {
            let mut lf_semi = ncm.lfMessageFont;
            lf_semi.lfWeight = FW_SEMIBOLD.0 as i32;
            let mut lf_brand = lf_semi;
            lf_brand.lfHeight = -scale(16, dpi);
            let mut lf_section = lf_semi;
            lf_section.lfHeight = -scale(11, dpi);
            ThemeFonts {
                body: CreateFontIndirectW(&ncm.lfMessageFont),
                semibold: CreateFontIndirectW(&lf_semi),
                brand: CreateFontIndirectW(&lf_brand),
                section: CreateFontIndirectW(&lf_section),
            }
        } else {
            ThemeFonts::default()
        };
        for h in c.all() {
            send(h, WM_SETFONT, fonts.body.0 as usize, 1);
        }
        with_state(|s| s.fonts = fonts);
        old_fonts.delete();
        let cx = PREVIEW_W as i32 + scale(20, dpi);
        let cy = PREVIEW_H as i32 + scale(44, dpi);
        send(c.list, LVM_SETICONSPACING, 0, ((cy as isize) << 16) | (cx as isize & 0xFFFF));
        size_columns(c.list, dpi);
    }
    rebuild_icons();
    layout();
}

/// Column widths for List view. The list control ignores them while it shows tiles, so
/// they are set again on each switch to List.
fn size_columns(list: HWND, dpi: u32) {
    for (i, w) in [320, 80, 110, 110].into_iter().enumerate() {
        send(list, LVM_SETCOLUMNWIDTH, i, scale(w, dpi) as isize);
    }
}

/// Light or dark, following the system app theme with our cohesive Warm Sunset Pixel palette.
fn apply_theme() {
    let dark = apps_use_dark_theme();
    let Some((hwnd, c, old_brushes)) = with_state(|s| {
        s.dark = dark;
        (s.hwnd, s.c, s.brushes)
    }) else {
        return;
    };
    let t = Theme::for_mode(dark);
    unsafe {
        let brushes = ThemeBrushes {
            canvas: CreateSolidBrush(t.canvas),
            surface: CreateSolidBrush(t.surface),
            banner: CreateSolidBrush(t.banner_bg),
        };
        with_state(|s| s.brushes = brushes);
        old_brushes.delete();

        let on = BOOL::from(dark);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const _ as _, size_of::<BOOL>() as u32);
        // Windows 11 seamless titlebar matching the top header band (harmlessly ignored on Windows 10).
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &t.surface.0 as *const _ as _, size_of::<u32>() as u32);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_TEXT_COLOR, &t.text_primary.0 as *const _ as _, size_of::<u32>() as u32);

        let list_theme = if dark { w!("DarkMode_Explorer") } else { w!("Explorer") };
        let combo_theme = if dark { w!("DarkMode_CFD") } else { w!("Explorer") };
        let _ = SetWindowTheme(c.list, list_theme, PCWSTR::null());
        for cb in [c.monitor_combo, c.telem_combo] {
            let _ = SetWindowTheme(cb, combo_theme, PCWSTR::null());
        }
        let header = HWND(send(c.list, LVM_GETHEADER, 0, 0) as _);
        let _ = SetWindowTheme(header, if dark { w!("DarkMode_ItemsView") } else { w!("ItemsView") }, PCWSTR::null());
        send(c.list, LVM_SETBKCOLOR, 0, t.surface.0 as isize);
        send(c.list, LVM_SETTEXTBKCOLOR, 0, t.surface.0 as isize);
        send(c.list, LVM_SETTEXTCOLOR, 0, t.text_primary.0 as isize);
    }
    rebuild_icons();
    unsafe {
        let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME);
    }
}

struct ControlSync {
    c: Controls,
    banner_text: String,
    monitor_combo_items: Option<Vec<String>>,
    monitor_combo_sel: Option<usize>,
    has_monitors: bool,
    has_wallpaper: bool,
    paused: bool,
    status_text: String,
    update_status_text: String,
    update_checking: bool,
    has_update_ready: bool,
    telem_combo_items: Option<Vec<String>>,
    telem_recording_idx: Option<Option<usize>>,
    telem_count: usize,
    hw_summary: String,
}

/// Synchronises all non-ListView controls (banner, monitor combo, fit/clear/pause, tabs,
/// status text, settings checkboxes, update controls, telemetry, hardware summary) to `s.snap`.
///
/// Extracts all control data under a short `STATE` borrow, then performs every Win32 call
/// outside the borrow while `UpdatingGuard` suppresses spurious `WM_COMMAND` notifications.
fn sync_controls() {
    let Some(sync) = with_state(|s| {
        let banner_text = match &s.snap.update_ready_version {
            Some(ver) => format!("Livepaper v{ver} is ready to install"),
            None => String::new(),
        };

        // Monitor combobox
        let mut new_targets = Vec::with_capacity(s.snap.monitors.len() + 1);
        let mut new_labels = Vec::with_capacity(s.snap.monitors.len() + 1);
        for m in &s.snap.monitors {
            new_labels.push(monitor_label(m));
            new_targets.push(Target::Monitor(m.number));
        }
        if s.snap.monitors.len() >= 2 {
            new_labels.push("All monitors".to_owned());
            new_targets.push(Target::All);
        }
        let monitor_combo_items = if new_labels != s.combo_labels || new_targets != s.combo_targets {
            let items = new_labels.clone();
            s.combo_labels = new_labels;
            s.combo_targets = new_targets;
            Some(items)
        } else {
            None
        };
        let monitor_combo_sel = s
            .combo_targets
            .iter()
            .position(|t| *t == s.snap.target)
            .or_else(|| (!s.combo_targets.is_empty()).then_some(0));

        // Fit, Clear, Pause
        let (active_fit, has_wallpaper) = match s.snap.target {
            Target::Monitor(n) => {
                let m = s.snap.monitors.iter().find(|m| m.number == n);
                (m.map(|m| m.fit), m.is_some_and(|m| m.status != MonitorStatus::Empty))
            }
            Target::All => {
                let primary = s.snap.monitors.iter().find(|m| m.primary).or(s.snap.monitors.first());
                let any_set = s.snap.monitors.iter().any(|m| m.status != MonitorStatus::Empty);
                (primary.map(|m| m.fit), any_set)
            }
        };
        s.active_fit = active_fit;

        // Telemetry scope combobox
        let mut telem_labels = vec!["All monitors".to_owned()];
        let mut telem_modes = vec![RecordMode::All];
        if s.snap.monitors.len() >= 2 {
            for (i, m) in s.snap.monitors.iter().enumerate() {
                telem_labels.push(format!("Monitor {} only", m.number));
                telem_modes.push(RecordMode::Only { monitor_index: i as u16 });
            }
        }
        let telem_combo_items = if telem_labels != s.telem_labels || telem_modes != s.telem_modes {
            let items = telem_labels.clone();
            s.telem_labels = telem_labels;
            s.telem_modes = telem_modes;
            Some(items)
        } else {
            None
        };
        let telem_recording_idx = s.snap.recording.map(|rec| s.telem_modes.iter().position(|m| *m == rec));

        ControlSync {
            c: s.c,
            banner_text,
            monitor_combo_items,
            monitor_combo_sel,
            has_monitors: !s.snap.monitors.is_empty(),
            has_wallpaper,
            paused: s.snap.paused,
            status_text: s.snap.status_text.clone(),
            update_status_text: s.snap.update_status_text.clone(),
            update_checking: s.snap.update_checking,
            has_update_ready: s.snap.update_ready_version.is_some(),
            telem_combo_items,
            telem_recording_idx,
            telem_count: s.telem_modes.len(),
            hw_summary: s.snap.hw_summary.clone(),
        }
    }) else {
        return;
    };

    {
        let _guard = UpdatingGuard::enter();
        let c = sync.c;

        // 1. Update banner
        set_text(c.banner_text, &sync.banner_text);

        // 2. Monitor combobox
        if let Some(items) = &sync.monitor_combo_items {
            send(c.monitor_combo, CB_RESETCONTENT, 0, 0);
            for label in items {
                let w = wide(label);
                send(c.monitor_combo, CB_ADDSTRING, 0, w.as_ptr() as isize);
            }
        }
        if let Some(idx) = sync.monitor_combo_sel {
            send(c.monitor_combo, CB_SETCURSEL, idx, 0);
        }

        // 3. Fit, Clear, Choose, Pause
        unsafe {
            let _ = EnableWindow(c.fit_fill, sync.has_monitors);
            let _ = EnableWindow(c.fit_fit, sync.has_monitors);
            let _ = EnableWindow(c.choose, sync.has_monitors);
            let _ = EnableWindow(c.clear, sync.has_wallpaper);
        }
        set_text(c.pause, if sync.paused { "Resume" } else { "Pause" });

        // 4. Wallpapers toolbar
        set_text(c.status_text, &sync.status_text);

        // 5. Settings controls
        set_text(c.update_status, &sync.update_status_text);
        set_text(c.btn_check_update, if sync.update_checking { "Checking…" } else { "Check for updates" });
        let can_apply_update = sync.has_update_ready && !sync.update_checking;
        unsafe {
            let _ = EnableWindow(c.btn_check_update, !sync.update_checking);
            let _ = EnableWindow(c.banner_apply, can_apply_update);
            let _ = EnableWindow(c.btn_apply_update, can_apply_update);
        }

        // 6. Telemetry scope combobox & toggle button
        if let Some(items) = &sync.telem_combo_items {
            let prev_sel = usize::try_from(send(c.telem_combo, CB_GETCURSEL, 0, 0)).unwrap_or(0);
            send(c.telem_combo, CB_RESETCONTENT, 0, 0);
            for label in items {
                let w = wide(label);
                send(c.telem_combo, CB_ADDSTRING, 0, w.as_ptr() as isize);
            }
            let sel = prev_sel.min(items.len().saturating_sub(1));
            send(c.telem_combo, CB_SETCURSEL, sel, 0);
        }
        if let Some(rec_idx) = sync.telem_recording_idx {
            if let Some(idx) = rec_idx {
                send(c.telem_combo, CB_SETCURSEL, idx, 0);
            }
            unsafe {
                let _ = EnableWindow(c.telem_combo, false);
            }
            set_text(c.btn_telem_toggle, "Stop recording");
        } else {
            if send(c.telem_combo, CB_GETCURSEL, 0, 0) < 0 && sync.telem_count > 0 {
                send(c.telem_combo, CB_SETCURSEL, 0, 0);
            }
            unsafe {
                let _ = EnableWindow(c.telem_combo, true);
            }
            set_text(c.btn_telem_toggle, "Record telemetry");
        }

        // 7. Hardware info
        set_text(c.hw_info, &sync.hw_summary);

        // Repaint owner-drawn buttons to reflect updated active/checked/enabled states.
        for (btn, _) in c.owner_drawn() {
            invalidate(btn);
        }
    }
    sync_tab_visibility();
}

/// Shows controls belonging to the active tab and hides controls for the inactive tab.
fn sync_tab_visibility() {
    let Some((hwnd, c, tab, has_banner, empty)) =
        with_state(|s| (s.hwnd, s.c, s.tab, s.snap.update_ready_version.is_some(), s.snap.items.is_empty()))
    else {
        return;
    };
    show(c.banner_text, has_banner);
    show(c.banner_apply, has_banner);

    let wp = tab == WindowTab::Wallpapers;
    show(c.monitor_combo, wp);
    show(c.fit_fill, wp);
    show(c.fit_fit, wp);
    show(c.clear, wp);
    show(c.previews, wp);
    show(c.list_btn, wp);
    show(c.status_text, wp);
    show(c.choose, wp);
    show(c.list, wp && !empty);
    show(c.empty, wp && empty);

    let st = tab == WindowTab::Settings;
    show(c.chk_autostart, st);
    show(c.chk_autoupdate, st);
    show(c.update_status, st);
    show(c.btn_check_update, st);
    show(c.btn_apply_update, st && has_banner);
    show(c.telem_combo, st);
    show(c.btn_telem_toggle, st);
    show(c.btn_telem_folder, st);
    show(c.hw_info, st);
    show(c.tray_hint, st);
    show(c.btn_quit, st);

    invalidate(hwnd);
}

fn layout() {
    let Some((hwnd, c, has_banner)) = with_state(|s| (s.hwnd, s.c, s.snap.update_ready_version.is_some())) else {
        return;
    };
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let l = compute_layout(rc, dpi, has_banner);

    // Header bar
    move_rect(c.tab_wallpapers, l.tab_wallpapers);
    move_rect(c.tab_settings, l.tab_settings);
    move_rect(c.pause, l.pause);

    // Optional update banner
    if has_banner {
        move_rect(c.banner_text, l.banner_text);
        move_rect(c.banner_apply, l.banner_apply);
    }

    // Wallpapers tab
    move_rect(c.monitor_combo, l.monitor_combo);
    move_rect(c.fit_fill, l.fit_fill);
    move_rect(c.fit_fit, l.fit_fit);
    move_rect(c.clear, l.clear);
    move_rect(c.previews, l.previews);
    move_rect(c.list_btn, l.list_btn);
    move_rect(c.choose, l.choose);
    move_rect(c.status_text, l.status_text);
    move_rect(c.list, l.list);
    move_rect(c.empty, l.empty_text);

    // Settings tab
    move_rect(c.chk_autostart, l.chk_autostart);
    move_rect(c.chk_autoupdate, l.chk_autoupdate);
    move_rect(c.update_status, l.update_status);
    move_rect(c.btn_check_update, l.btn_check_update);
    if has_banner {
        move_rect(c.btn_apply_update, l.btn_apply_update);
    }
    move_rect(c.telem_combo, l.telem_combo);
    move_rect(c.btn_telem_toggle, l.btn_telem_toggle);
    move_rect(c.btn_telem_folder, l.btn_telem_folder);
    move_rect(c.hw_info, l.hw_info);
    move_rect(c.tray_hint, l.tray_hint);
    move_rect(c.btn_quit, l.btn_quit);

    invalidate(hwnd);
}

fn switch_tab(tab: WindowTab) {
    let Some((tab_wallpapers, tab_settings)) = with_state(|s| {
        if s.tab == tab {
            return None;
        }
        s.tab = tab;
        Some((s.c.tab_wallpapers, s.c.tab_settings))
    })
    .flatten() else {
        return;
    };
    invalidate(tab_wallpapers);
    invalidate(tab_settings);
    sync_tab_visibility();
    layout();
    sync_animation();
}

/// Switches the list control to `view` and rebuilds its pictures.
fn apply_view(view: HistoryView, keep: Option<PathBuf>) {
    let Some((list, previews_btn, list_btn)) = with_state(|s| {
        s.snap.view = view;
        (s.c.list, s.c.previews, s.c.list_btn)
    }) else {
        return;
    };
    let previews = view == HistoryView::Previews;
    invalidate(previews_btn);
    invalidate(list_btn);
    send(list, LVM_SETVIEW, if previews { LV_VIEW_ICON } else { LV_VIEW_DETAILS } as usize, 0);
    if !previews {
        size_columns(list, unsafe { GetDpiForWindow(list) }.max(96));
    }
    refresh(keep);
}

/// Rebuilds the rows and the current view's image list, keeping the selection.
fn refresh(keep: Option<PathBuf>) {
    let Some((list, items, view)) = with_state(|s| (s.c.list, s.snap.items.clone(), s.snap.view)) else {
        return;
    };
    stop_animation();
    let selected = keep;
    let images = build_images(&items, view);
    let Some(old) = with_state(|s| s.images.replace(images)) else {
        unsafe {
            let _ = ImageList_Destroy(Some(images));
        }
        return;
    };
    let (keep_il, other_il) = match view {
        HistoryView::Previews => (LVSIL_NORMAL, LVSIL_SMALL),
        HistoryView::List => (LVSIL_SMALL, LVSIL_NORMAL),
    };
    send(list, LVM_SETIMAGELIST, other_il as usize, 0);
    send(list, LVM_SETIMAGELIST, keep_il as usize, images.0);
    if let Some(old) = old {
        unsafe {
            let _ = ImageList_Destroy(Some(old));
        }
    }
    send(list, WM_SETREDRAW, 0, 0);
    send(list, LVM_DELETEALLITEMS, 0, 0);
    for (i, it) in items.iter().enumerate() {
        let label = match view {
            HistoryView::Previews => format!("{} · {}", it.name, it.last_used),
            HistoryView::List => it.name.clone(),
        };
        let mut text = wide(&label);
        let row = LVITEMW {
            mask: LVIF_TEXT | LVIF_IMAGE | LVIF_PARAM,
            iItem: i as i32,
            pszText: PWSTR(text.as_mut_ptr()),
            iImage: i as i32,
            lParam: LPARAM(i as isize),
            ..Default::default()
        };
        let at = send(list, LVM_INSERTITEMW, 0, &row as *const _ as isize);
        let size = it.size.map(|(w, h)| format!("{w} × {h}")).unwrap_or_default();
        for (sub, value) in [(1, if it.is_gif { "GIF" } else { "Video" }), (2, size.as_str()), (3, it.last_used.as_str())] {
            let mut text = wide(value);
            let cell = LVITEMW { iSubItem: sub, pszText: PWSTR(text.as_mut_ptr()), ..Default::default() };
            send(list, LVM_SETITEMTEXTW, at as usize, &cell as *const _ as isize);
        }
        if selected.as_ref().is_some_and(|f| livepaper_core::history::same_path(f, &it.file)) {
            let both = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
            let st = LVITEMW { stateMask: both, state: both, ..Default::default() };
            send(list, LVM_SETITEMSTATE, at as usize, &st as *const _ as isize);
            send(list, LVM_ENSUREVISIBLE, at as usize, 0);
        }
    }
    send(list, WM_SETREDRAW, 1, 0);
    sync_tab_visibility();
    unsafe {
        let _ = InvalidateRect(Some(list), None, true);
    }
    sync_animation();
}

fn selected_index(list: HWND) -> Option<usize> {
    let i = send(list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize);
    usize::try_from(i).ok()
}

fn item_file(i: usize) -> Option<PathBuf> {
    with_state(|s| s.snap.items.get(i).map(|it| it.file.clone())).flatten()
}

/// One image per item: the preview's first frame (or a grey placeholder), with its
/// badges in Previews view, or scaled down to a small still in List view.
fn build_images(items: &[ItemView], view: HistoryView) -> HIMAGELIST {
    let (w, h) = match view {
        HistoryView::Previews => (PREVIEW_W as i32, PREVIEW_H as i32),
        HistoryView::List => (SMALL_W, SMALL_H),
    };
    let _mf = items.iter().any(|i| i.preview.is_some()).then(livepaper_core::media::MfRuntime::start);
    unsafe {
        let il = ImageList_Create(w, h, ILC_COLOR32, items.len() as i32, 1);
        for it in items {
            let frame = it.preview.as_deref().and_then(|p| preview::first_frame(p).ok()).unwrap_or_else(placeholder);
            if let Some(bm) = item_bitmap(&frame, it, view) {
                ImageList_Add(il, bm, None);
                let _ = DeleteObject(bm.into());
            }
        }
        il
    }
}

fn placeholder() -> Vec<u8> {
    [0x36u8, 0x2F, 0x2E, 0xFF].repeat((PREVIEW_W * PREVIEW_H) as usize)
}

/// A top-down 32-bit DIB section and its pixels.
unsafe fn dib(w: i32, h: i32) -> Option<(HBITMAP, &'static mut [u8])> {
    let bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let bm = unsafe { CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    if bits.is_null() {
        return None;
    }
    Some((bm, unsafe { std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize) }))
}

/// The bitmap for one item, in the size of `view`'s image list. The caller deletes it.
fn item_bitmap(frame: &[u8], item: &ItemView, view: HistoryView) -> Option<HBITMAP> {
    unsafe {
        let (big, px) = dib(PREVIEW_W as i32, PREVIEW_H as i32)?;
        px.copy_from_slice(&frame[..px.len()]);
        if view == HistoryView::Previews {
            draw_badges(big, item);
            opaque(px);
            return Some(big);
        }
        let mut small = dib(SMALL_W, SMALL_H);
        if let Some((sm, spx)) = small.as_mut().map(|(b, p)| (*b, &mut **p)) {
            let src = CreateCompatibleDC(None);
            let dst = CreateCompatibleDC(None);
            let os = SelectObject(src, big.into());
            let od = SelectObject(dst, sm.into());
            SetStretchBltMode(dst, HALFTONE);
            let _ = SetBrushOrgEx(dst, 0, 0, None);
            let _ = StretchBlt(dst, 0, 0, SMALL_W, SMALL_H, Some(src), 0, 0, PREVIEW_W as i32, PREVIEW_H as i32, SRCCOPY);
            SelectObject(src, os);
            SelectObject(dst, od);
            let _ = DeleteDC(src);
            let _ = DeleteDC(dst);
            opaque(spx);
        }
        let _ = DeleteObject(big.into());
        small.map(|(sm, _)| sm)
    }
}

/// GDI drawing leaves alpha at 0; image lists need it opaque.
fn opaque(px: &mut [u8]) {
    unsafe {
        let _ = GdiFlush();
    }
    for p in px.chunks_exact_mut(4) {
        p[3] = 0xFF;
    }
}

/// `▶ Playing` at the top left (Sunset Coral), `GIF` at the top right (Deep Plum).
fn draw_badges(bm: HBITMAP, item: &ItemView) {
    if !item.playing && !item.is_gif {
        return;
    }
    unsafe {
        let dc = CreateCompatibleDC(None);
        let old_bm = SelectObject(dc, bm.into());
        let font = CreateFontW(
            -13,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            w!("Segoe UI"),
        );
        let old_font = SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00FF_FFFF));
        if item.playing {
            badge(dc, "▶ Playing", 6, false, rgb(0xE8, 0x54, 0x3E));
        }
        if item.is_gif {
            badge(dc, "GIF", PREVIEW_W as i32 - 6, true, rgb(0x4E, 0x23, 0x56));
        }
        SelectObject(dc, old_font);
        SelectObject(dc, old_bm);
        let _ = DeleteObject(font.into());
        let _ = DeleteDC(dc);
    }
}

/// A crisp rounded pill label 6 px from the top; `x` is its left edge, or right edge if `from_right`.
fn badge(dc: HDC, text: &str, x: i32, from_right: bool, fill: COLORREF) {
    let t: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &t, &mut size);
        let (w, h) = (size.cx + 12, size.cy + 4);
        let left = if from_right { x - w } else { x };
        let r = RECT { left, top: 6, right: left + w, bottom: 6 + h };
        fill_round_rect(dc, r, 4, fill, fill);
        let _ = TextOutW(dc, left + 6, 8, &t);
    }
}

/// Draws a filled rounded rectangle with a crisp 1 px border.
unsafe fn fill_round_rect(dc: HDC, r: RECT, radius: i32, fill: COLORREF, border: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(fill);
        let pen = CreatePen(PS_SOLID, 1, border);
        let old_b = SelectObject(dc, brush.into());
        let old_p = SelectObject(dc, pen.into());
        let d = (radius * 2).max(0);
        let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, d, d);
        SelectObject(dc, old_b);
        SelectObject(dc, old_p);
        let _ = DeleteObject(brush.into());
        let _ = DeleteObject(pen.into());
    }
}

/// Draws a 1 px horizontal divider line across `[left, right)` at `y`.
unsafe fn draw_hline(dc: HDC, left: i32, right: i32, y: i32, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        let r = RECT { left, top: y, right, bottom: y + 1 };
        FillRect(dc, &r, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// Blits a cached opaque DIB bitmap (`size × size`) at `(x, y)`.
unsafe fn blit_bitmap(dc: HDC, bm: HBITMAP, x: i32, y: i32, size: i32) {
    if bm.is_invalid() || size <= 0 {
        return;
    }
    unsafe {
        let src = CreateCompatibleDC(Some(dc));
        let old = SelectObject(src, bm.into());
        let _ = BitBlt(dc, x, y, size, size, Some(src), 0, 0, SRCCOPY);
        SelectObject(src, old);
        let _ = DeleteDC(src);
    }
}

/// Double-buffered parent paint: draws canvas, seamless top header band with pixel-art icon
/// & brand title, optional amber update banner card, framed Wallpapers canvas card (with 64 px
/// empty-state pixel-art icon when empty), or Settings surface cards & footer hairline.
/// Returns `false` if `STATE` is absent or borrowed so `WM_PAINT` falls through to `DefWindowProcW`.
fn paint(hwnd: HWND) -> bool {
    let Some((tab, empty, has_banner, dark, fonts, icons)) =
        with_state(|s| (s.tab, s.snap.items.is_empty(), s.snap.update_ready_version.is_some(), s.dark, s.fonts, s.icons))
    else {
        return false;
    };
    let t = Theme::for_mode(dark);
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        if w <= 0 || h <= 0 {
            let _ = EndPaint(hwnd, &ps);
            return true;
        }
        let dpi = GetDpiForWindow(hwnd).max(96);
        let l = compute_layout(rc, dpi, has_banner);

        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old_bmp = SelectObject(mem, bmp.into());

        // 1. Canvas background
        let canvas_b = CreateSolidBrush(t.canvas);
        FillRect(mem, &rc, canvas_b);
        let _ = DeleteObject(canvas_b.into());

        // 2. Top header band + 1 px bottom hairline
        let surf_b = CreateSolidBrush(t.surface);
        FillRect(mem, &l.header, surf_b);
        let _ = DeleteObject(surf_b.into());
        draw_hline(mem, l.header.left, l.header.right, l.header.bottom - 1, t.border);

        // Header pixel-art logo icon + brand wordmark
        blit_bitmap(mem, icons.header, l.header_icon.left, l.header_icon.top, icons.header_size);
        let old_f = SelectObject(mem, fonts.brand.into());
        SetBkMode(mem, TRANSPARENT);
        SetTextColor(mem, t.text_primary);
        let mut title: Vec<u16> = "Livepaper".encode_utf16().collect();
        let mut brand_r = l.brand_title;
        let _ = DrawTextW(mem, &mut title, &mut brand_r, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        SelectObject(mem, old_f);

        // 3. Optional update-ready banner card
        if has_banner {
            fill_round_rect(mem, l.banner_card, scale(6, dpi), t.banner_bg, t.banner_border);
        }

        // 4. Tab-specific cards & dividers
        let card_r = scale(8, dpi);
        let pad_x = scale(18, dpi);
        match tab {
            WindowTab::Wallpapers => {
                fill_round_rect(mem, l.wp_card, card_r, t.surface, t.border);
                if empty {
                    blit_bitmap(mem, icons.empty, l.empty_icon.left, l.empty_icon.top, icons.empty_size);
                }
            }
            WindowTab::Settings => {
                // Card 1: STARTUP & UPDATES
                fill_round_rect(mem, l.card1, card_r, t.surface, t.border);
                draw_hline(mem, l.card1.left + pad_x, l.card1.right - pad_x, l.card1_divider_y, t.divider);

                // Card 2: TELEMETRY & HARDWARE
                fill_round_rect(mem, l.card2, card_r, t.surface, t.border);
                draw_hline(mem, l.card2.left + pad_x, l.card2.right - pad_x, l.card2_divider_y, t.divider);

                // Section headings
                let prev_f = SelectObject(mem, fonts.section.into());
                SetTextColor(mem, t.text_secondary);
                let mut h1: Vec<u16> = "STARTUP & UPDATES".encode_utf16().collect();
                let mut r1 = l.card1_heading;
                let _ = DrawTextW(mem, &mut h1, &mut r1, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                let mut h2: Vec<u16> = "TELEMETRY & HARDWARE".encode_utf16().collect();
                let mut r2 = l.card2_heading;
                let _ = DrawTextW(mem, &mut h2, &mut r2, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(mem, prev_f);

                // Footer top hairline
                draw_hline(mem, 0, rc.right, l.footer_y, t.border);
            }
        }

        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        let _ = EndPaint(hwnd, &ps);
    }
    true
}

struct DrawSnapshot {
    dark: bool,
    fonts: ThemeFonts,
    hovered: bool,
    tab: WindowTab,
    view: HistoryView,
    active_fit: Option<FitMode>,
    paused: bool,
    recording: bool,
    autostart: bool,
    auto_update: bool,
}

/// Custom owner-drawn renderer for all buttons, header navigation tabs, segmented toggles,
/// primary Sunset Coral CTAs, and crisp pixel-aligned checkboxes (dark & light mode).
fn draw_item(dis: &DRAWITEMSTRUCT) {
    let id = dis.CtlID as i32;
    let Some(snap) = with_state(|s| DrawSnapshot {
        dark: s.dark,
        fonts: s.fonts,
        hovered: s.hovered_btn == Some(id),
        tab: s.tab,
        view: s.snap.view,
        active_fit: s.active_fit,
        paused: s.snap.paused,
        recording: s.snap.recording.is_some(),
        autostart: s.snap.autostart,
        auto_update: s.snap.auto_update,
    }) else {
        return;
    };

    let t = Theme::for_mode(snap.dark);
    let dc = dis.hDC;
    let rc = dis.rcItem;
    let disabled = (dis.itemState.0 & ODS_DISABLED.0) != 0;
    let pressed = (dis.itemState.0 & ODS_SELECTED.0) != 0;
    let focused = (dis.itemState.0 & ODS_FOCUS.0) != 0 && (dis.itemState.0 & ODS_NOFOCUSRECT.0) == 0;
    let hovered = snap.hovered && !disabled;

    unsafe {
        let dpi = GetDpiForWindow(dis.hwndItem).max(96);
        let mut label_buf = [0u16; 128];
        let label_len = GetWindowTextW(dis.hwndItem, &mut label_buf) as usize;
        let label = &mut label_buf[..label_len];
        SetBkMode(dc, TRANSPARENT);

        match id {
            // 1. Seamless Header Navigation Tabs with crisp Sunset Coral bottom underline
            ID_TAB_WALLPAPERS | ID_TAB_SETTINGS => {
                let active = (id == ID_TAB_WALLPAPERS && snap.tab == WindowTab::Wallpapers)
                    || (id == ID_TAB_SETTINGS && snap.tab == WindowTab::Settings);
                let bg_b = CreateSolidBrush(t.surface);
                FillRect(dc, &rc, bg_b);
                let _ = DeleteObject(bg_b.into());

                if active {
                    let bar_h = scale(2, dpi).max(2);
                    let inset = scale(12, dpi);
                    let bar = RECT {
                        left: rc.left + inset,
                        top: rc.bottom - bar_h,
                        right: (rc.right - inset).max(rc.left + inset),
                        bottom: rc.bottom,
                    };
                    let acc_b = CreateSolidBrush(t.accent);
                    FillRect(dc, &bar, acc_b);
                    let _ = DeleteObject(acc_b.into());
                } else if hovered {
                    let pill_r = RECT {
                        left: rc.left + scale(4, dpi),
                        top: rc.top + scale(12, dpi),
                        right: rc.right - scale(4, dpi),
                        bottom: rc.bottom - scale(12, dpi),
                    };
                    fill_round_rect(dc, pill_r, scale(6, dpi), t.btn_bg, t.btn_bg);
                }

                let f = if active { snap.fonts.semibold } else { snap.fonts.body };
                let old_f = SelectObject(dc, f.into());
                SetTextColor(dc, if active || hovered { t.text_primary } else { t.text_secondary });
                let mut tr = rc;
                let _ = DrawTextW(dc, label, &mut tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(dc, old_f);
            }

            // 2. Crisp Pixel-Aligned Checkboxes (zero classic white box halos in Dark Mode)
            ID_CHK_AUTOSTART | ID_CHK_AUTOUPDATE => {
                let checked = if id == ID_CHK_AUTOSTART { snap.autostart } else { snap.auto_update };
                let bg_b = CreateSolidBrush(t.surface);
                FillRect(dc, &rc, bg_b);
                let _ = DeleteObject(bg_b.into());

                let box_sz = scale(16, dpi);
                let box_y = rc.top + (rc.bottom - rc.top - box_sz) / 2;
                let box_r = rect_xywh(rc.left, box_y, box_sz, box_sz);
                let rad = scale(4, dpi);
                if checked {
                    let fill = if pressed {
                        t.accent_pressed
                    } else if hovered {
                        t.accent_hover
                    } else {
                        t.accent
                    };
                    fill_round_rect(dc, box_r, rad, fill, fill);

                    // Crisp white checkmark polyline
                    let pen_w = scale(2, dpi).max(2);
                    let pen = CreatePen(PS_SOLID, pen_w, t.accent_text);
                    let old_p = SelectObject(dc, pen.into());
                    let pts = [
                        POINT { x: box_r.left + box_sz * 24 / 100, y: box_r.top + box_sz * 52 / 100 },
                        POINT { x: box_r.left + box_sz * 44 / 100, y: box_r.top + box_sz * 72 / 100 },
                        POINT { x: box_r.left + box_sz * 77 / 100, y: box_r.top + box_sz * 30 / 100 },
                    ];
                    let _ = Polyline(dc, &pts);
                    SelectObject(dc, old_p);
                    let _ = DeleteObject(pen.into());
                } else {
                    let fill = if hovered { t.btn_hover } else { t.seg_track };
                    let bdr = if hovered { t.text_secondary } else { t.btn_border };
                    fill_round_rect(dc, box_r, rad, fill, bdr);
                }

                let old_f = SelectObject(dc, snap.fonts.body.into());
                SetTextColor(dc, if disabled { t.text_disabled } else { t.text_primary });
                let mut tr = RECT { left: box_r.right + scale(10, dpi), top: rc.top, right: rc.right, bottom: rc.bottom };
                let _ = DrawTextW(dc, label, &mut tr, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(dc, old_f);
            }

            // 3. Primary Sunset Coral CTAs
            ID_CHOOSE | ID_BANNER_APPLY | ID_BTN_APPLY_UPDATE => {
                let outer_bg = match id {
                    ID_BANNER_APPLY => t.banner_bg,
                    ID_BTN_APPLY_UPDATE => t.surface,
                    _ => t.canvas,
                };
                let bg_b = CreateSolidBrush(outer_bg);
                FillRect(dc, &rc, bg_b);
                let _ = DeleteObject(bg_b.into());

                let (fill, border, fg) = if disabled {
                    (t.btn_bg, t.border, t.text_disabled)
                } else if pressed {
                    (t.accent_pressed, t.accent_pressed, t.accent_text)
                } else if hovered {
                    (t.accent_hover, t.accent_hover, t.accent_text)
                } else {
                    (t.accent, t.accent, t.accent_text)
                };
                fill_round_rect(dc, rc, scale(6, dpi), fill, border);
                let old_f = SelectObject(dc, snap.fonts.semibold.into());
                SetTextColor(dc, fg);
                let mut tr = rc;
                let _ = DrawTextW(dc, label, &mut tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(dc, old_f);
            }

            // 4. Segmented Toggle Controls (Fill/Fit, Previews/List)
            ID_FIT_FILL | ID_FIT_FIT | ID_PREVIEWS | ID_LIST => {
                let active = match id {
                    ID_FIT_FILL => snap.active_fit == Some(FitMode::Fill),
                    ID_FIT_FIT => snap.active_fit == Some(FitMode::Fit),
                    ID_PREVIEWS => snap.view == HistoryView::Previews,
                    ID_LIST => snap.view == HistoryView::List,
                    _ => false,
                };
                let bg_b = CreateSolidBrush(t.canvas);
                FillRect(dc, &rc, bg_b);
                let _ = DeleteObject(bg_b.into());

                let (fill, border, fg) = if disabled {
                    (t.seg_track, t.border, t.text_disabled)
                } else if active {
                    (t.seg_active, t.btn_border, t.text_primary)
                } else if pressed {
                    (t.btn_pressed, t.btn_border, t.text_primary)
                } else if hovered {
                    (t.btn_hover, t.btn_border, t.text_primary)
                } else {
                    (t.seg_track, t.border, t.text_secondary)
                };
                fill_round_rect(dc, rc, scale(5, dpi), fill, border);

                let f = if active { snap.fonts.semibold } else { snap.fonts.body };
                let old_f = SelectObject(dc, f.into());
                SetTextColor(dc, fg);
                let mut tr = rc;
                let _ = DrawTextW(dc, label, &mut tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(dc, old_f);
            }

            // 5. Subtle Destructive Quit Button
            ID_BTN_QUIT => {
                let bg_b = CreateSolidBrush(t.canvas);
                FillRect(dc, &rc, bg_b);
                let _ = DeleteObject(bg_b.into());

                let (fill, border, fg) = if pressed || hovered {
                    (t.quit_hover_bg, t.quit_hover_border, t.quit_hover_text)
                } else {
                    (t.btn_bg, t.btn_border, t.text_secondary)
                };
                fill_round_rect(dc, rc, scale(6, dpi), fill, border);
                let old_f = SelectObject(dc, snap.fonts.body.into());
                SetTextColor(dc, fg);
                let mut tr = rc;
                let _ = DrawTextW(dc, label, &mut tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(dc, old_f);
            }

            // 6. Standard Secondary Surface Buttons (Pause, Clear, Check updates, Telemetry)
            _ => {
                let outer_bg = match id {
                    ID_PAUSE | ID_BTN_CHECK_UPDATE | ID_BTN_TELEM_TOGGLE | ID_BTN_TELEM_FOLDER => t.surface,
                    _ => t.canvas,
                };
                let bg_b = CreateSolidBrush(outer_bg);
                FillRect(dc, &rc, bg_b);
                let _ = DeleteObject(bg_b.into());

                let highlight_border = if id == ID_PAUSE && snap.paused {
                    Some(t.amber)
                } else if id == ID_BTN_TELEM_TOGGLE && snap.recording {
                    Some(t.accent)
                } else {
                    None
                };

                let (fill, border, fg) = if disabled {
                    (t.seg_track, t.border, t.text_disabled)
                } else if pressed {
                    (t.btn_pressed, highlight_border.unwrap_or(t.btn_border), t.text_primary)
                } else if hovered {
                    (t.btn_hover, highlight_border.unwrap_or(t.btn_border), t.text_primary)
                } else {
                    (t.btn_bg, highlight_border.unwrap_or(t.btn_border), t.text_primary)
                };
                fill_round_rect(dc, rc, scale(6, dpi), fill, border);
                let f = if highlight_border.is_some() { snap.fonts.semibold } else { snap.fonts.body };
                let old_f = SelectObject(dc, f.into());
                SetTextColor(dc, fg);
                let mut tr = rc;
                let _ = DrawTextW(dc, label, &mut tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(dc, old_f);
            }
        }

        // Crisp accessible focus ring when navigating with keyboard
        if focused {
            let inset = scale(2, dpi).max(2);
            let fr = RECT {
                left: rc.left + inset,
                top: rc.top + inset,
                right: (rc.right - inset).max(rc.left + inset),
                bottom: (rc.bottom - inset).max(rc.top + inset),
            };
            let _ = DrawFocusRect(dc, &fr);
        }
    }
}

fn pick(i: usize) {
    if let Some(f) = item_file(i) {
        post(WindowEvent::Pick(f));
    }
}

fn pick_selected() {
    if with_state(|s| s.tab) != Some(WindowTab::Wallpapers) {
        return;
    }
    if let Some(i) = with_state(|s| s.c.list).and_then(selected_index) {
        pick(i);
    }
}

/// Handles `IDOK` (Enter from `IsDialogMessage`): clicks the focused owner-drawn
/// button/tab/checkbox if visible and enabled, otherwise picks the selected wallpaper.
fn on_enter(focused: HWND) {
    let is_owner_drawn = !focused.is_invalid()
        && with_state(|s| s.c.owner_drawn().iter().any(|(h, _)| *h == focused)).unwrap_or(false);
    if is_owner_drawn {
        unsafe {
            if IsWindowVisible(focused).as_bool() && IsWindowEnabled(focused).as_bool() {
                let _ = SendMessageW(focused, BM_CLICK, None, None);
            }
        }
    } else {
        pick_selected();
    }
}

fn remove_selected() {
    if let Some(f) = with_state(|s| s.c.list).and_then(selected_index).and_then(item_file) {
        post(WindowEvent::Remove(f));
    }
}

fn switch_to(view: HistoryView) {
    if with_state(|s| s.snap.view) != Some(view) {
        apply_view(view, current_selection());
        emit(WindowEvent::ViewChanged(view));
    }
}

/// Right-click or the menu key on the selected item.
fn context_menu(hwnd: HWND, at: LPARAM) {
    let Some(list) = with_state(|s| s.c.list) else {
        return;
    };
    let Some(i) = selected_index(list) else {
        return;
    };
    let Some(file) = item_file(i) else {
        return;
    };
    unsafe {
        let mut pt = POINT { x: (at.0 & 0xFFFF) as i16 as i32, y: ((at.0 >> 16) & 0xFFFF) as i16 as i32 };
        if pt.x == -1 && pt.y == -1 {
            let mut r = RECT { left: LVIR_BOUNDS as i32, ..Default::default() };
            send(list, LVM_GETITEMRECT, i, &mut r as *mut _ as isize);
            pt = POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
            let _ = ClientToScreen(list, &mut pt);
        }
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let _ = AppendMenuW(menu, MF_STRING, CMD_REMOVE, w!("Remove from this list"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_SHOW, w!("Show in folder"));
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, None, hwnd, None);
        let _ = DestroyMenu(menu);
        match cmd.0 as usize {
            CMD_REMOVE => post(WindowEvent::Remove(file)),
            CMD_SHOW => post(WindowEvent::ShowInFolder(file)),
            _ => {}
        }
    }
}

fn on_list_notify(hwnd: HWND, lp: LPARAM) {
    let hdr = unsafe { &*(lp.0 as *const NMHDR) };
    match hdr.code {
        NM_CLICK => {
            let ia = unsafe { &*(lp.0 as *const NMITEMACTIVATE) };
            if let Ok(i) = usize::try_from(ia.iItem) {
                pick(i);
            }
        }
        LVN_KEYDOWN => {
            let k = unsafe { &*(lp.0 as *const NMLVKEYDOWN) };
            match VIRTUAL_KEY(k.wVKey) {
                VK_RETURN => pick_selected(),
                VK_DELETE => remove_selected(),
                // Destroying the list inside its own key handling isn't safe; close afterwards.
                VK_ESCAPE => unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                },
                _ => {}
            }
        }
        _ => {}
    }
}

fn on_destroy() {
    let Some(mut st) = STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.take())) else {
        return;
    };
    unsafe {
        let _ = KillTimer(Some(st.hwnd), ANIM_TIMER);
    }
    st.anim = None;
    send(st.c.list, LVM_SETIMAGELIST, LVSIL_NORMAL as usize, 0);
    send(st.c.list, LVM_SETIMAGELIST, LVSIL_SMALL as usize, 0);
    unsafe {
        if let Some(il) = st.images {
            let _ = ImageList_Destroy(Some(il));
        }
        st.fonts.delete();
        st.brushes.delete();
        st.icons.delete();
    }
    (st.on_event)(WindowEvent::Closed);
}

/// Hover-tracking subclass for owner-drawn buttons and checkboxes.
unsafe extern "system" fn btn_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, subclass_id: usize, data: usize) -> LRESULT {
    let ctrl_id = data as i32;
    unsafe {
        match msg {
            WM_MOUSEMOVE => {
                if let Some(prev) = with_state(|s| {
                    if s.hovered_btn != Some(ctrl_id) {
                        Some(s.hovered_btn.replace(ctrl_id))
                    } else {
                        None
                    }
                })
                .flatten()
                {
                    if let Some(prev_id) = prev
                        && let Ok(parent) = GetParent(h)
                        && let Ok(prev_hwnd) = GetDlgItem(Some(parent), prev_id)
                    {
                        invalidate(prev_hwnd);
                    }
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: h,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    invalidate(h);
                }
            }
            WM_MOUSELEAVE => {
                with_state(|s| {
                    if s.hovered_btn == Some(ctrl_id) {
                        s.hovered_btn = None;
                    }
                });
                invalidate(h);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(h, Some(btn_proc), subclass_id);
            }
            _ => {}
        }
        DefSubclassProc(h, msg, wp, lp)
    }
}

/// The list control's own messages: in dark mode its column headings get light text
/// (the dark header theme leaves them dark).
unsafe extern "system" fn list_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, id: usize, _data: usize) -> LRESULT {
    unsafe {
        if msg == WM_NOTIFY {
            let hdr = &*(lp.0 as *const NMHDR);
            if hdr.code == NM_CUSTOMDRAW && with_state(|s| s.dark) == Some(true) && hdr.hwndFrom.0 as isize == send(h, LVM_GETHEADER, 0, 0) {
                let cd = &*(lp.0 as *const NMCUSTOMDRAW);
                if cd.dwDrawStage == CDDS_PREPAINT {
                    return LRESULT(CDRF_NOTIFYITEMDRAW as isize);
                }
                if cd.dwDrawStage == CDDS_ITEMPREPAINT {
                    SetTextColor(cd.hdc, Theme::for_mode(true).text_primary);
                    return LRESULT(0); // CDRF_DEFAULT: draw as usual, with this colour
                }
            }
        } else if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(h, Some(list_proc), id);
        }
        DefSubclassProc(h, msg, wp, lp)
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND => {
                if UPDATING_CONTROLS.with(|u| u.get()) {
                    return LRESULT(0);
                }
                let id = (wp.0 & 0xFFFF) as i32;
                let code = ((wp.0 >> 16) & 0xFFFF) as u32;
                match id {
                    ID_PREVIEWS if code == BN_CLICKED => switch_to(HistoryView::Previews),
                    ID_LIST if code == BN_CLICKED => switch_to(HistoryView::List),
                    ID_CHOOSE if code == BN_CLICKED => emit(WindowEvent::ChooseFile),
                    ID_TAB_WALLPAPERS if code == BN_CLICKED => switch_tab(WindowTab::Wallpapers),
                    ID_TAB_SETTINGS if code == BN_CLICKED => switch_tab(WindowTab::Settings),
                    ID_MONITOR_COMBO if code == CBN_SELCHANGE => {
                        if let Some(combo) = with_state(|s| s.c.monitor_combo)
                            && let Ok(idx) = usize::try_from(send(combo, CB_GETCURSEL, 0, 0))
                        {
                            let chosen = with_state(|s| {
                                let t = s.combo_targets.get(idx)?.clone();
                                s.snap.target = t.clone();
                                Some(t)
                            })
                            .flatten();
                            if let Some(t) = chosen {
                                emit(WindowEvent::SelectTarget(t));
                            }
                        }
                    }
                    ID_FIT_FILL if code == BN_CLICKED => {
                        if let Some((b1, b2)) = with_state(|s| {
                            s.active_fit = Some(FitMode::Fill);
                            (s.c.fit_fill, s.c.fit_fit)
                        }) {
                            invalidate(b1);
                            invalidate(b2);
                        }
                        emit(WindowEvent::SetFit(FitMode::Fill));
                    }
                    ID_FIT_FIT if code == BN_CLICKED => {
                        if let Some((b1, b2)) = with_state(|s| {
                            s.active_fit = Some(FitMode::Fit);
                            (s.c.fit_fill, s.c.fit_fit)
                        }) {
                            invalidate(b1);
                            invalidate(b2);
                        }
                        emit(WindowEvent::SetFit(FitMode::Fit));
                    }
                    ID_CLEAR if code == BN_CLICKED => emit(WindowEvent::Clear),
                    ID_PAUSE if code == BN_CLICKED => emit(WindowEvent::TogglePause),
                    ID_BANNER_APPLY | ID_BTN_APPLY_UPDATE if code == BN_CLICKED => {
                        if with_state(|s| s.snap.update_ready_version.is_some() && !s.snap.update_checking) == Some(true) {
                            emit(WindowEvent::ApplyUpdate);
                        }
                    }
                    ID_CHK_AUTOSTART if code == BN_CLICKED => {
                        if let Some((chk, next)) = with_state(|s| {
                            s.snap.autostart = !s.snap.autostart;
                            (s.c.chk_autostart, s.snap.autostart)
                        }) {
                            invalidate(chk);
                            emit(WindowEvent::ToggleAutostart(next));
                        }
                    }
                    ID_CHK_AUTOUPDATE if code == BN_CLICKED => {
                        if let Some((chk, next)) = with_state(|s| {
                            s.snap.auto_update = !s.snap.auto_update;
                            (s.c.chk_autoupdate, s.snap.auto_update)
                        }) {
                            invalidate(chk);
                            emit(WindowEvent::ToggleAutoUpdate(next));
                        }
                    }
                    ID_BTN_CHECK_UPDATE if code == BN_CLICKED => emit(WindowEvent::CheckForUpdates),
                    ID_BTN_TELEM_TOGGLE if code == BN_CLICKED => {
                        if let Some((recording, combo)) = with_state(|s| (s.snap.recording.is_some(), s.c.telem_combo)) {
                            let ev = if recording {
                                Some(WindowEvent::StopRecording)
                            } else {
                                let idx = usize::try_from(send(combo, CB_GETCURSEL, 0, 0)).unwrap_or(0);
                                with_state(|s| {
                                    let mode = s.telem_modes.get(idx).copied().unwrap_or(RecordMode::All);
                                    WindowEvent::StartRecording(mode)
                                })
                            };
                            if let Some(ev) = ev {
                                emit(ev);
                            }
                        }
                    }
                    ID_BTN_TELEM_FOLDER if code == BN_CLICKED => emit(WindowEvent::OpenTelemetryFolder),
                    ID_BTN_QUIT if code == BN_CLICKED => emit(WindowEvent::Quit),
                    // From IsDialogMessage: Enter and Esc.
                    x if x == IDOK.0 => on_enter(GetFocus()),
                    x if x == IDCANCEL.0 => close(),
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_DRAWITEM => {
                if lp.0 != 0 {
                    draw_item(&*(lp.0 as *const DRAWITEMSTRUCT));
                    return LRESULT(1);
                }
            }
            WM_PAINT => {
                if paint(hwnd) {
                    return LRESULT(0);
                }
            }
            WM_NOTIFY => {
                let hdr = &*(lp.0 as *const NMHDR);
                if hdr.idFrom == ID_LISTVIEW as usize {
                    on_list_notify(hwnd, lp);
                }
            }
            WM_CONTEXTMENU => {
                if with_state(|s| s.c.list.0 as usize) == Some(wp.0) {
                    context_menu(hwnd, lp);
                    return LRESULT(0);
                }
            }
            WM_ACTIVATE => {
                if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                    let f = GetFocus();
                    if IsChild(hwnd, f).as_bool() {
                        with_state(|s| s.focus = Some(f));
                    }
                } else {
                    match with_state(|s| s.focus).flatten() {
                        Some(f) if IsWindowVisible(f).as_bool() => {
                            let _ = SetFocus(Some(f));
                        }
                        _ => focus_default(),
                    }
                }
                return LRESULT(0);
            }
            WM_SIZE => {
                layout();
                sync_animation();
            }
            WM_QUEUED_EVENTS => {
                for e in with_state(|s| std::mem::take(&mut s.queued)).unwrap_or_default() {
                    emit(e);
                }
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == ANIM_TIMER => {
                tick();
                return LRESULT(0);
            }
            WM_GETMINMAXINFO => {
                let mmi = &mut *(lp.0 as *mut MINMAXINFO);
                let dpi = GetDpiForWindow(hwnd).max(96);
                mmi.ptMinTrackSize = POINT { x: scale(700, dpi), y: scale(560, dpi) };
                return LRESULT(0);
            }
            WM_DPICHANGED => {
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                apply_metrics();
                refresh(current_selection());
                return LRESULT(0);
            }
            WM_SETTINGCHANGE => {
                if lp.0 != 0 && PCWSTR(lp.0 as *const u16).to_string().is_ok_and(|s| s == "ImmersiveColorSet") {
                    apply_theme();
                }
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_CTLCOLORSTATIC => {
                if let Some((dark, brushes)) = with_state(|s| (s.dark, s.brushes)) {
                    let t = Theme::for_mode(dark);
                    let dc = HDC(wp.0 as _);
                    let ctrl_id = GetDlgCtrlID(HWND(lp.0 as _));
                    let (bg, fg, brush) = match ctrl_id {
                        ID_BANNER_TEXT => (t.banner_bg, t.text_primary, brushes.banner),
                        ID_EMPTY | ID_UPDATE_STATUS | ID_HW_INFO => (t.surface, t.text_secondary, brushes.surface),
                        _ => (t.canvas, t.text_secondary, brushes.canvas),
                    };
                    SetTextColor(dc, fg);
                    SetBkColor(dc, bg);
                    return LRESULT(brush.0 as isize);
                }
            }
            WM_CTLCOLORBTN | WM_CTLCOLORLISTBOX | WM_CTLCOLOREDIT => {
                if let Some((dark, brushes)) = with_state(|s| (s.dark, s.brushes)) {
                    let t = Theme::for_mode(dark);
                    let dc = HDC(wp.0 as _);
                    SetTextColor(dc, t.text_primary);
                    SetBkColor(dc, t.surface);
                    return LRESULT(brushes.surface.0 as isize);
                }
            }
            WM_DESTROY => on_destroy(),
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_model::DecodePath;
    use std::cell::RefCell;
    use std::rc::Rc;
    use windows::Win32::System::Time::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;

    fn work() -> livepaper_core::geometry::Rect {
        livepaper_core::geometry::Rect { left: 0, top: 0, right: 1920, bottom: 1040 }
    }

    fn items(n: usize) -> Vec<ItemView> {
        (0..n)
            .map(|i| ItemView {
                file: PathBuf::from(format!(r"C:\v\clip{i}.mp4")),
                name: format!("clip{i}.mp4"),
                is_gif: i == 1,
                size: Some((1920, 1080)),
                last_used: "Today".into(),
                playing: i == 0,
                preview: None,
            })
            .collect()
    }

    fn sample_monitors() -> Vec<MonitorView> {
        vec![
            MonitorView {
                number: 1,
                width: 2560,
                height: 1440,
                primary: true,
                fit: FitMode::Fill,
                status: MonitorStatus::Playing(DecodePath::Hardware),
            },
            MonitorView {
                number: 2,
                width: 1920,
                height: 1080,
                primary: false,
                fit: FitMode::Fit,
                status: MonitorStatus::Empty,
            },
        ]
    }

    fn snapshot(target: Target, items: Vec<ItemView>, view: HistoryView) -> ManagerSnapshot {
        ManagerSnapshot {
            monitors: sample_monitors(),
            target,
            items,
            view,
            paused: false,
            autostart: false,
            auto_update: true,
            recording: None,
            status_text: "Playing (Hardware GPU)".into(),
            update_status_text: "Version 0.2.0 — Up to date".into(),
            update_checking: false,
            update_ready_version: None,
            hw_summary: "Monitors & Hardware:\r\nMonitor 1 (primary): 2560×1440 @ 60 Hz · GPU · Playing · Hardware GPU".into(),
        }
    }

    type EventRecorder = (Rc<RefCell<Vec<WindowEvent>>>, Box<dyn Fn(WindowEvent)>);

    fn recorder() -> EventRecorder {
        let log = Rc::new(RefCell::new(Vec::new()));
        let l = log.clone();
        (log, Box::new(move |e| l.borrow_mut().push(e)))
    }

    fn child(id: i32) -> HWND {
        unsafe { GetDlgItem(hwnd(), id).unwrap() }
    }

    fn send(h: HWND, msg: u32, w: usize, l: isize) -> isize {
        unsafe { SendMessageW(h, msg, Some(WPARAM(w)), Some(LPARAM(l))).0 }
    }

    fn is_visible(id: i32) -> bool {
        let style = unsafe { GetWindowLongW(child(id), GWL_STYLE) } as u32;
        style & WS_VISIBLE.0 != 0
    }

    fn unix_from_local(st: SYSTEMTIME) -> i64 {
        let mut utc = SYSTEMTIME::default();
        let mut ft = FILETIME::default();
        unsafe {
            TzSpecificLocalTimeToSystemTime(None, &st, &mut utc).unwrap();
            SystemTimeToFileTime(&utc, &mut ft).unwrap();
        }
        let ticks = ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64;
        (ticks / 10_000_000) as i64 - 11_644_473_600
    }

    #[test]
    fn last_used_labels() {
        let noon = |month: u16, day: u16| SYSTEMTIME { wYear: 2026, wMonth: month, wDay: day, wHour: 12, ..Default::default() };
        let now = unix_from_local(noon(12, 3));
        assert_eq!(last_used_label(now - 3600, now), "Today");
        assert_eq!(last_used_label(unix_from_local(noon(12, 2)), now), "Yesterday");
        assert_eq!(last_used_label(unix_from_local(noon(11, 2)), now), "2 Nov");
    }

    #[test]
    fn common_controls_v6_are_active() {
        let (_log, cb) = recorder();
        open(work(), snapshot(Target::Monitor(1), items(1), HistoryView::Previews), false, cb).unwrap();
        // LVM_SETVIEW exists only in version 6 of the common controls.
        assert_eq!(send(child(ID_LISTVIEW), LVM_SETVIEW, LV_VIEW_DETAILS as usize, 0), 1);
        close();
    }

    #[test]
    fn opens_with_one_row_per_item_in_both_views() {
        let (log, cb) = recorder();
        open(work(), snapshot(Target::Monitor(1), items(3), HistoryView::Previews), false, cb).unwrap();
        let list = child(ID_LISTVIEW);
        assert_eq!(send(list, LVM_GETITEMCOUNT, 0, 0), 3);
        assert_eq!(send(list, LVM_GETVIEW, 0, 0), LV_VIEW_ICON as isize);
        send(child(ID_LIST), BM_CLICK, 0, 0);
        assert_eq!(send(list, LVM_GETVIEW, 0, 0), LV_VIEW_DETAILS as isize);
        let header = HWND(send(list, LVM_GETHEADER, 0, 0) as _);
        assert_eq!(send(header, HDM_GETITEMCOUNT, 0, 0), 4);
        assert!(log.borrow().contains(&WindowEvent::ViewChanged(HistoryView::List)));
        close();
    }

    #[test]
    fn list_columns_get_their_widths_after_switching() {
        let (_log, cb) = recorder();
        open(work(), snapshot(Target::Monitor(1), items(2), HistoryView::Previews), false, cb).unwrap();
        send(child(ID_LIST), BM_CLICK, 0, 0);
        let dpi = unsafe { GetDpiForWindow(hwnd().unwrap()) }.max(96);
        assert_eq!(send(child(ID_LISTVIEW), LVM_GETCOLUMNWIDTH, 0, 0), scale(320, dpi) as isize);
        close();
    }

    #[test]
    fn enter_picks_selected_item() {
        let (log, cb) = recorder();
        let its = items(3);
        open(work(), snapshot(Target::Monitor(1), its.clone(), HistoryView::List), false, cb).unwrap();
        let list = child(ID_LISTVIEW);
        let both = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
        let st = LVITEMW { stateMask: both, state: both, ..Default::default() };
        send(list, LVM_SETITEMSTATE, 1, &st as *const _ as isize);
        send(list, WM_KEYDOWN, VK_RETURN.0 as usize, 0);
        // Not from inside the list's own key handling: the app rebuilds the list in response.
        assert!(log.borrow().is_empty(), "{:?}", log.borrow());
        pump(20);
        assert!(log.borrow().contains(&WindowEvent::Pick(its[1].file.clone())), "{:?}", log.borrow());
        close();
    }

    #[test]
    fn update_keeps_the_selected_file_selected() {
        let (_log, cb) = recorder();
        let its = items(3);
        open(work(), snapshot(Target::Monitor(1), its.clone(), HistoryView::List), false, cb).unwrap();
        let list = child(ID_LISTVIEW);
        let both = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
        let st = LVITEMW { stateMask: both, state: both, ..Default::default() };
        send(list, LVM_SETITEMSTATE, 1, &st as *const _ as isize);
        // clip1 was picked, so it moves to the front.
        update(snapshot(Target::Monitor(1), vec![its[1].clone(), its[0].clone(), its[2].clone()], HistoryView::List));
        assert_eq!(send(list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize), 0);
        close();
    }

    #[test]
    fn empty_history_shows_message() {
        let (_log, cb) = recorder();
        open(work(), snapshot(Target::Monitor(1), Vec::new(), HistoryView::Previews), false, cb).unwrap();
        let empty = child(ID_EMPTY);
        let mut buf = [0u16; 128];
        let n = unsafe { GetWindowTextW(empty, &mut buf) } as usize;
        assert_eq!(
            String::from_utf16_lossy(&buf[..n]),
            "No wallpapers yet — click Choose another file… to pick a video or GIF"
        );
        assert!(is_visible(ID_EMPTY));
        assert!(!is_visible(ID_LISTVIEW));
        close();
    }

    #[test]
    fn second_open_retargets_the_same_window() {
        let (_log, cb) = recorder();
        open(work(), snapshot(Target::Monitor(1), items(2), HistoryView::Previews), false, cb).unwrap();
        let first = hwnd();
        let (_log2, cb2) = recorder();
        open(work(), snapshot(Target::Monitor(2), items(2), HistoryView::Previews), true, cb2).unwrap();
        assert_eq!(hwnd(), first);
        assert_eq!(target(), Some(Target::Monitor(2)));
        assert_eq!(send(child(ID_MONITOR_COMBO), CB_GETCURSEL, 0, 0), 1);
        let mut buf = [0u16; 128];
        let n = unsafe { GetWindowTextW(hwnd().unwrap(), &mut buf) } as usize;
        assert_eq!(String::from_utf16_lossy(&buf[..n]), "Livepaper");
        close();
    }

    /// `n` items whose previews were made from real (colour-cycling) test videos.
    fn with_previews(name: &str, n: usize) -> Vec<ItemView> {
        use crate::platform::windows::gif::tests::test_dir;
        use livepaper_core::media::{MfRuntime, testutil::make_test_video};
        let _mf = MfRuntime::start().unwrap();
        let d = test_dir().join(name);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let mut its = items(n);
        for (i, it) in its.iter_mut().enumerate() {
            let v = d.join(format!("clip{i}.mp4"));
            make_test_video(&v, 320, 180, 90, 30).unwrap();
            it.preview = Some(crate::platform::windows::preview::make_preview(&v, &d.join("cache")).unwrap().preview);
            it.file = v;
        }
        its
    }

    /// Dispatches this thread's messages for `ms` milliseconds.
    fn pump(ms: u64) {
        let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        let mut msg = MSG::default();
        loop {
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if std::time::Instant::now() >= end {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Somewhere no monitor shows, for tests that have to show the window.
    fn offscreen() -> livepaper_core::geometry::Rect {
        livepaper_core::geometry::Rect { left: -20000, top: -20000, right: -18080, bottom: -18960 }
    }

    #[test]
    fn animates_only_visible_items_in_previews_view() {
        let its = with_previews("hw-anim", 3);
        let (_log, cb) = recorder();
        open(work(), snapshot(Target::Monitor(1), its, HistoryView::Previews), false, cb).unwrap();
        assert!(animating());
        assert!((1..=3).contains(&open_readers()), "{}", open_readers());
        send(child(ID_LIST), BM_CLICK, 0, 0);
        assert!(!animating());
        assert_eq!(open_readers(), 0);
        close();
    }

    #[test]
    fn switching_to_settings_tab_stops_animation_and_shows_settings_controls() {
        let its = with_previews("hw-tabs", 2);
        let (_log, cb) = recorder();
        open(work(), snapshot(Target::Monitor(1), its, HistoryView::Previews), false, cb).unwrap();
        assert!(animating());
        assert!(is_visible(ID_LISTVIEW));
        assert!(!is_visible(ID_CHK_AUTOSTART));

        // Switch to Settings tab: animation stops and settings controls appear.
        send(child(ID_TAB_SETTINGS), BM_CLICK, 0, 0);
        assert!(!animating());
        assert_eq!(open_readers(), 0);
        assert!(!is_visible(ID_LISTVIEW));
        assert!(is_visible(ID_CHK_AUTOSTART));
        assert!(is_visible(ID_CHK_AUTOUPDATE));
        assert!(is_visible(ID_BTN_CHECK_UPDATE));
        assert!(is_visible(ID_BTN_QUIT));

        // Switch back to Wallpapers tab: animation resumes and list reappears.
        send(child(ID_TAB_WALLPAPERS), BM_CLICK, 0, 0);
        assert!(animating());
        assert!(is_visible(ID_LISTVIEW));
        assert!(!is_visible(ID_CHK_AUTOSTART));
        close();
    }

    #[test]
    fn control_clicks_emit_expected_window_events() {
        let (log, cb) = recorder();
        open(work(), snapshot(Target::Monitor(1), items(2), HistoryView::Previews), false, cb).unwrap();

        send(child(ID_FIT_FIT), BM_CLICK, 0, 0);
        send(child(ID_FIT_FILL), BM_CLICK, 0, 0);
        send(child(ID_CLEAR), BM_CLICK, 0, 0);
        send(child(ID_PAUSE), BM_CLICK, 0, 0);

        send(child(ID_TAB_SETTINGS), BM_CLICK, 0, 0);
        send(child(ID_CHK_AUTOSTART), BM_CLICK, 0, 0);
        send(child(ID_CHK_AUTOUPDATE), BM_CLICK, 0, 0);
        send(child(ID_BTN_CHECK_UPDATE), BM_CLICK, 0, 0);
        send(child(ID_BTN_QUIT), BM_CLICK, 0, 0);

        let evs = log.borrow().clone();
        assert!(evs.contains(&WindowEvent::SetFit(FitMode::Fit)), "{evs:?}");
        assert!(evs.contains(&WindowEvent::SetFit(FitMode::Fill)), "{evs:?}");
        assert!(evs.contains(&WindowEvent::Clear), "{evs:?}");
        assert!(evs.contains(&WindowEvent::TogglePause), "{evs:?}");
        assert!(evs.contains(&WindowEvent::ToggleAutostart(true)), "{evs:?}");
        assert!(evs.contains(&WindowEvent::ToggleAutoUpdate(false)), "{evs:?}");
        assert!(evs.contains(&WindowEvent::CheckForUpdates), "{evs:?}");
        assert!(evs.contains(&WindowEvent::Quit), "{evs:?}");
        close();
    }

    #[test]
    fn monitor_combobox_selection_emits_select_target() {
        let (log, cb) = recorder();
        open(work(), snapshot(Target::Monitor(1), items(2), HistoryView::Previews), false, cb).unwrap();
        let combo = child(ID_MONITOR_COMBO);
        // 0 = Monitor 1, 1 = Monitor 2, 2 = All monitors
        send(combo, CB_SETCURSEL, 2, 0);
        let wp = ((CBN_SELCHANGE as usize) << 16) | (ID_MONITOR_COMBO as usize);
        send(hwnd().unwrap(), WM_COMMAND, wp, combo.0 as isize);

        assert_eq!(target(), Some(Target::All));
        assert!(log.borrow().contains(&WindowEvent::SelectTarget(Target::All)), "{:?}", log.borrow());
        close();
    }

    #[test]
    fn update_ready_banner_visibility_and_apply_event() {
        let (log, cb) = recorder();
        let mut snap = snapshot(Target::Monitor(1), items(1), HistoryView::List);
        open(work(), snap.clone(), false, cb).unwrap();

        assert!(!is_visible(ID_BANNER_TEXT));
        assert!(!is_visible(ID_BANNER_APPLY));

        snap.update_ready_version = Some("0.3.0".into());
        snap.update_status_text = "Update v0.3.0 ready — restart to apply".into();
        update(snap);

        assert!(is_visible(ID_BANNER_TEXT));
        assert!(is_visible(ID_BANNER_APPLY));

        send(child(ID_BANNER_APPLY), BM_CLICK, 0, 0);
        assert!(log.borrow().contains(&WindowEvent::ApplyUpdate), "{:?}", log.borrow());
        close();
    }

    #[test]
    fn minimizing_stops_animation() {
        let its = with_previews("hw-min", 2);
        let (_log, cb) = recorder();
        open(offscreen(), snapshot(Target::Monitor(1), its, HistoryView::Previews), false, cb).unwrap();
        assert!(animating());
        let h = hwnd().unwrap();
        unsafe {
            let _ = ShowWindow(h, SW_SHOWMINNOACTIVE);
        }
        pump(50);
        assert!(!animating());
        assert_eq!(open_readers(), 0);
        unsafe {
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        }
        pump(50);
        assert!(animating());
        close();
    }

    fn thread_count() -> u32 {
        use windows::Win32::System::Diagnostics::ToolHelp::*;
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).unwrap();
            let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut ok = Process32FirstW(snap, &mut e).is_ok();
            let mut n = 0;
            while ok {
                if e.th32ProcessID == std::process::id() {
                    n = e.cntThreads;
                    break;
                }
                ok = Process32NextW(snap, &mut e).is_ok();
            }
            let _ = CloseHandle(snap);
            n
        }
    }

    #[test]
    fn closing_releases_everything() {
        // Other tests start and end threads in parallel, so the count is taken in a process
        // that runs only this test.
        const NAME: &str = "platform::windows::history_window::tests::closing_releases_everything";
        if std::env::var_os("LIVEPAPER_THREAD_PROBE").is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--test-threads=1"])
                .env("LIVEPAPER_THREAD_PROBE", "1")
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success() && text.contains("1 passed"), "{text}");
            return;
        }
        let its = with_previews("hw-close", 3);
        pump(200);
        let before = thread_count();
        let (log, cb) = recorder();
        open(work(), snapshot(Target::Monitor(1), its, HistoryView::Previews), false, cb).unwrap();
        assert!(animating());
        pump(300);
        close();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while thread_count() > before && std::time::Instant::now() < deadline {
            pump(50);
        }
        assert!(!animating());
        assert_eq!(open_readers(), 0);
        assert!(thread_count() <= before, "threads: {} before, {} after", before, thread_count());
        assert_eq!(log.borrow().last(), Some(&WindowEvent::Closed));
    }

    /// The big image list's pixels.
    fn tile_pixels() -> Vec<u8> {
        unsafe {
            let il = HIMAGELIST(send(child(ID_LISTVIEW), LVM_GETIMAGELIST, LVSIL_NORMAL as usize, 0) as _);
            let mut info = IMAGEINFO::default();
            assert!(ImageList_GetImageInfo(il, 0, &mut info).as_bool());
            let mut bm = BITMAP::default();
            GetObjectW(info.hbmImage.into(), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _));
            let mut px = vec![0u8; (bm.bmWidthBytes * bm.bmHeight) as usize];
            GetBitmapBits(info.hbmImage, px.len() as i32, px.as_mut_ptr() as _);
            px
        }
    }

    #[test]
    fn frames_change_over_time() {
        let its = with_previews("hw-frames", 1);
        let (_log, cb) = recorder();
        open(work(), snapshot(Target::Monitor(1), its, HistoryView::Previews), false, cb).unwrap();
        let first = tile_pixels();
        // The fixture changes colour every 10 frames (every 5 preview frames, about 330 ms).
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
        let mut changed = false;
        while !changed && std::time::Instant::now() < deadline {
            pump(100);
            changed = tile_pixels() != first;
        }
        assert!(changed);
        close();
    }

    #[test]
    fn closing_reports_closed_and_frees_state() {
        let (log, cb) = recorder();
        open(work(), snapshot(Target::All, items(2), HistoryView::Previews), false, cb).unwrap();
        assert!(is_open());
        close();
        assert!(!is_open());
        assert_eq!(log.borrow().last(), Some(&WindowEvent::Closed));
    }

    #[test]
    fn updating_guard_restores_nested_and_suppresses_wm_command_without_borrowing_state() {
        let (log, cb) = recorder();
        open(work(), snapshot(Target::Monitor(1), items(1), HistoryView::List), false, cb).unwrap();

        assert!(!UPDATING_CONTROLS.with(|u| u.get()));
        {
            let _outer = UpdatingGuard::enter();
            assert!(UPDATING_CONTROLS.with(|u| u.get()));
            {
                let _inner = UpdatingGuard::enter();
                assert!(UPDATING_CONTROLS.with(|u| u.get()));
                // Even if STATE were borrowed, WM_COMMAND checks thread-local UPDATING_CONTROLS first
                // and suppresses notifications cleanly without touching STATE.
                let wp = ((BN_CLICKED as usize) << 16) | (ID_PAUSE as usize);
                send(hwnd().unwrap(), WM_COMMAND, wp, child(ID_PAUSE).0 as isize);
                assert!(log.borrow().is_empty(), "suppressed WM_COMMAND emitted event: {:?}", log.borrow());
            }
            assert!(UPDATING_CONTROLS.with(|u| u.get()), "inner guard must restore true");
        }
        assert!(!UPDATING_CONTROLS.with(|u| u.get()), "outer guard must restore false");

        // After guard drops, clicks emit normally.
        send(child(ID_PAUSE), BM_CLICK, 0, 0);
        assert!(log.borrow().contains(&WindowEvent::TogglePause));
        close();
    }

    #[test]
    fn open_with_force_wallpapers_tab_switches_from_settings_for_same_target() {
        let (_log, cb) = recorder();
        let snap = snapshot(Target::Monitor(1), items(2), HistoryView::List);
        open(work(), snap.clone(), false, cb).unwrap();

        // Switch to Settings tab.
        send(child(ID_TAB_SETTINGS), BM_CLICK, 0, 0);
        assert!(is_visible(ID_CHK_AUTOSTART));
        assert!(!is_visible(ID_LISTVIEW));

        // Re-opening without forcing tab preserves Settings tab for the same monitor target.
        let (_log2, cb2) = recorder();
        open(work(), snap.clone(), false, cb2).unwrap();
        assert!(is_visible(ID_CHK_AUTOSTART));
        assert!(!is_visible(ID_LISTVIEW));

        // Re-opening with force_wallpapers_tab = true switches back to Wallpapers tab even for same target.
        let (_log3, cb3) = recorder();
        open(work(), snap, true, cb3).unwrap();
        assert!(!is_visible(ID_CHK_AUTOSTART));
        assert!(is_visible(ID_LISTVIEW));
        close();
    }

    #[test]
    fn empty_monitors_disables_choose_fit_and_clear() {
        let (_log, cb) = recorder();
        let mut snap = snapshot(Target::Monitor(1), items(1), HistoryView::List);
        snap.monitors.clear();
        open(work(), snap, false, cb).unwrap();

        unsafe {
            assert!(!IsWindowEnabled(child(ID_CHOOSE)).as_bool());
            assert!(!IsWindowEnabled(child(ID_FIT_FILL)).as_bool());
            assert!(!IsWindowEnabled(child(ID_FIT_FIT)).as_bool());
            assert!(!IsWindowEnabled(child(ID_CLEAR)).as_bool());
        }
        close();
    }

    #[test]
    fn layout_maintains_equal_edges_and_non_overlapping_controls() {
        for (w, h) in [(880, 640), (700, 480)] {
            for has_banner in [false, true] {
                let rc = RECT { left: 0, top: 0, right: w, bottom: h };
                let l = compute_layout(rc, 96, has_banner);
                let m = scale(20, 96);
                assert_eq!(l.header_icon.left, m);
                assert_eq!(l.pause.right, w - m);
                assert_eq!(l.monitor_combo.left, m);
                assert_eq!(l.choose.right, w - m);
                assert_eq!(l.wp_card.left, m);
                assert_eq!(l.wp_card.right, w - m);
                assert_eq!(l.card1.left, m);
                assert_eq!(l.card1.right, w - m);
                assert_eq!(l.card2.left, m);
                assert_eq!(l.card2.right, w - m);
                assert_eq!(l.btn_quit.right, w - m);

                // Wallpapers bar controls must not overlap left-to-right.
                assert!(l.monitor_combo.right < l.fit_fill.left);
                assert!(l.fit_fill.right <= l.fit_fit.left);
                assert!(l.fit_fit.right < l.clear.left);
                assert!(l.clear.right < l.previews.left);
                assert!(l.previews.right <= l.list_btn.left);
                assert!(l.list_btn.right < l.choose.left);

                // Empty-state icon sits cleanly above empty-state text inside wp_card.
                assert!(l.empty_icon.top >= l.wp_card.top);
                assert!(l.empty_icon.bottom < l.empty_text.top);

                // Settings cards never overlap vertically.
                assert!(l.card1.bottom < l.card2.top);
                if has_banner {
                    assert_eq!(l.banner_card.left, m);
                    assert_eq!(l.banner_card.right, w - m);
                    assert!(l.banner_card.bottom < l.card1.top);
                }
            }
        }
    }

    #[test]
    fn settings_tab_hides_monitor_playback_bar_and_keeps_header_pause() {
        let (_log, cb) = recorder();
        open(work(), snapshot(Target::Monitor(1), items(2), HistoryView::List), false, cb).unwrap();

        assert!(is_visible(ID_MONITOR_COMBO));
        assert!(is_visible(ID_FIT_FILL));
        assert!(is_visible(ID_FIT_FIT));
        assert!(is_visible(ID_CLEAR));
        assert!(is_visible(ID_PAUSE));

        send(child(ID_TAB_SETTINGS), BM_CLICK, 0, 0);
        assert!(!is_visible(ID_MONITOR_COMBO));
        assert!(!is_visible(ID_FIT_FILL));
        assert!(!is_visible(ID_FIT_FIT));
        assert!(!is_visible(ID_CLEAR));
        assert!(is_visible(ID_PAUSE));

        send(child(ID_TAB_WALLPAPERS), BM_CLICK, 0, 0);
        assert!(is_visible(ID_MONITOR_COMBO));
        assert!(is_visible(ID_FIT_FILL));
        assert!(is_visible(ID_FIT_FIT));
        assert!(is_visible(ID_CLEAR));
        assert!(is_visible(ID_PAUSE));
        close();
    }

    #[test]
    fn icon_bitmap_renders_composited_pixel_art() {
        let bg = Theme::for_mode(true).surface;
        let bm = make_icon_bitmap(32, bg);
        assert!(!bm.is_invalid());
        unsafe {
            let _ = DeleteObject(bm.into());
        }
    }

    #[test]
    fn enter_on_focused_button_activates_control_not_pick_selected() {
        let (log, cb) = recorder();
        let its = items(3);
        open(offscreen(), snapshot(Target::Monitor(1), its.clone(), HistoryView::List), false, cb).unwrap();
        let h = hwnd().unwrap();
        unsafe {
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        }

        // Select item 1 in the ListView so pick_selected() would pick clip1.mp4 if invoked.
        let list = child(ID_LISTVIEW);
        let both = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
        let st = LVITEMW { stateMask: both, state: both, ..Default::default() };
        send(list, LVM_SETITEMSTATE, 1, &st as *const _ as isize);

        // Enter on a focused visible/enabled button clicks that button instead of picking a wallpaper.
        on_enter(child(ID_PAUSE));
        pump(20);
        assert!(log.borrow().contains(&WindowEvent::TogglePause), "{:?}", log.borrow());
        assert!(!log.borrow().iter().any(|e| matches!(e, WindowEvent::Pick(_))), "{:?}", log.borrow());
        log.borrow_mut().clear();

        // Enter on Settings tab switches to Settings without picking a wallpaper.
        on_enter(child(ID_TAB_SETTINGS));
        pump(20);
        assert!(is_visible(ID_CHK_AUTOSTART));
        assert!(log.borrow().is_empty(), "{:?}", log.borrow());

        // Enter on focused Settings checkbox toggles it instead of picking a wallpaper.
        on_enter(child(ID_CHK_AUTOSTART));
        pump(20);
        assert!(log.borrow().contains(&WindowEvent::ToggleAutostart(true)), "{:?}", log.borrow());
        assert!(!log.borrow().iter().any(|e| matches!(e, WindowEvent::Pick(_))), "{:?}", log.borrow());
        log.borrow_mut().clear();

        // Enter on a hidden Wallpapers button while on Settings does not fire it.
        on_enter(child(ID_CLEAR));
        pump(20);
        assert!(log.borrow().is_empty(), "{:?}", log.borrow());

        // Enter back to Wallpapers tab, then Enter on ListView picks the selected wallpaper.
        on_enter(child(ID_TAB_WALLPAPERS));
        assert!(is_visible(ID_LISTVIEW));
        on_enter(list);
        pump(20);
        assert!(log.borrow().contains(&WindowEvent::Pick(its[1].file.clone())), "{:?}", log.borrow());
        close();
    }

    #[test]
    fn minimum_size_settings_layout_has_no_clipping_or_overlap() {
        let (_log, cb) = recorder();
        open(work(), snapshot(Target::Monitor(1), items(1), HistoryView::List), false, cb).unwrap();
        let h = hwnd().unwrap();
        let dpi = unsafe { GetDpiForWindow(h) }.max(96);
        let mut mmi = MINMAXINFO::default();
        send(h, WM_GETMINMAXINFO, 0, &mut mmi as *mut _ as isize);
        assert_eq!(mmi.ptMinTrackSize.x, scale(700, dpi));
        assert_eq!(mmi.ptMinTrackSize.y, scale(560, dpi));
        close();

        // Compute exact client rect for a 700x560 outer window at 96 DPI.
        let mut chrome = RECT::default();
        unsafe {
            let _ = AdjustWindowRectEx(&mut chrome, WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, false, WS_EX_CONTROLPARENT);
        }
        let client_rc = RECT {
            left: 0,
            top: 0,
            right: 700 - (chrome.right - chrome.left),
            bottom: 560 - (chrome.bottom - chrome.top),
        };
        for has_banner in [false, true] {
            let l = compute_layout(client_rc, 96, has_banner);
            assert!(l.card1.bottom < l.card2.top, "banner={has_banner}: card1 overlaps card2");
            assert!(
                l.card2.bottom <= l.footer_y - scale(14, 96),
                "banner={has_banner}: card2.bottom={} > footer_y-14={}",
                l.card2.bottom,
                l.footer_y - scale(14, 96)
            );
            assert!(l.hw_info.top >= l.card2.top);
            assert!(l.hw_info.bottom > l.hw_info.top, "banner={has_banner}: hw_info collapsed at min size");
            assert!(l.hw_info.bottom <= l.card2.bottom, "banner={has_banner}: hw_info bleeds past card2");
            assert!(l.hw_info.bottom < l.footer_y, "banner={has_banner}: hw_info overlaps footer");
            assert!(l.btn_quit.top >= l.footer_y);
            assert!(l.btn_quit.bottom <= client_rc.bottom, "banner={has_banner}: btn_quit clipped below client rect");
            assert!(l.btn_quit.right <= client_rc.right);
            assert!(l.card2.right <= client_rc.right);
            assert!(l.hw_info.right <= l.card2.right);
        }

        // Even below minimum height, card2 and hw_info never overlap the footer or bleed out of card2.
        let tiny = RECT { left: 0, top: 0, right: 680, bottom: 420 };
        let l = compute_layout(tiny, 96, true);
        assert!(l.card2.bottom <= l.footer_y - scale(14, 96));
        assert!(l.hw_info.bottom <= l.card2.bottom);
        assert!(l.hw_info.bottom >= l.hw_info.top);
    }

    #[test]
    fn apply_update_buttons_disabled_while_update_checking() {
        let (log, cb) = recorder();
        let mut snap = snapshot(Target::Monitor(1), items(1), HistoryView::List);
        snap.update_ready_version = Some("0.3.0".into());
        snap.update_checking = true;
        open(work(), snap.clone(), false, cb).unwrap();

        unsafe {
            assert!(!IsWindowEnabled(child(ID_BANNER_APPLY)).as_bool());
            assert!(!IsWindowEnabled(child(ID_BTN_APPLY_UPDATE)).as_bool());
            assert!(!IsWindowEnabled(child(ID_BTN_CHECK_UPDATE)).as_bool());
        }
        send(child(ID_BANNER_APPLY), BM_CLICK, 0, 0);
        send(child(ID_BTN_APPLY_UPDATE), BM_CLICK, 0, 0);
        assert!(log.borrow().is_empty(), "{:?}", log.borrow());

        snap.update_checking = false;
        update(snap);
        unsafe {
            assert!(IsWindowEnabled(child(ID_BANNER_APPLY)).as_bool());
            assert!(IsWindowEnabled(child(ID_BTN_APPLY_UPDATE)).as_bool());
            assert!(IsWindowEnabled(child(ID_BTN_CHECK_UPDATE)).as_bool());
        }
        close();
    }

    #[test]
    fn paint_returns_false_when_state_is_absent_or_borrowed() {
        assert!(!paint(HWND::default()));
        let (_log, cb) = recorder();
        open(work(), snapshot(Target::Monitor(1), items(1), HistoryView::List), false, cb).unwrap();
        let h = hwnd().unwrap();
        STATE.with(|s| {
            let _guard = s.borrow_mut();
            assert!(!paint(h));
        });
        close();
        assert!(!paint(HWND::default()));
    }
}
