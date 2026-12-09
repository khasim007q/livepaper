//! The Previous wallpapers window: past wallpapers as looping preview tiles or as a list.

use super::preview::{self, PREVIEW_H, PREVIEW_W};
use livepaper_core::geometry::Rect;
use livepaper_core::history::HistoryView;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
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

/// Which monitors a pick goes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Monitor(u32),
    All,
}

/// One row or tile.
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

/// What the user did in the window.
#[derive(Clone, Debug, PartialEq)]
pub enum WindowEvent {
    Pick(PathBuf),
    ChooseFile,
    Remove(PathBuf),
    ShowInFolder(PathBuf),
    ViewChanged(HistoryView),
    Closed,
}

pub const ID_PREVIEWS: i32 = 101;
pub const ID_LIST: i32 = 102;
pub const ID_CHOOSE: i32 = 103;
pub const ID_LISTVIEW: i32 = 104;
pub const ID_EMPTY: i32 = 105;

const CLASS: PCWSTR = w!("Livepaper.History");
/// SS_CENTER | SS_CENTERIMAGE: one line, centred both ways.
const SS_CENTER_CENTERIMAGE: u32 = 0x0001 | 0x0200;
const SMALL_W: i32 = 48;
const SMALL_H: i32 = 27;
const CMD_REMOVE: usize = 1;
const CMD_SHOW: usize = 2;
/// The tile animation's tick, about 15 frames a second.
pub const ANIM_MS: u32 = 66;
const ANIM_TIMER: usize = 1;
/// Delivers [`State::queued`].
const WM_QUEUED_EVENTS: u32 = WM_APP + 1;
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

struct State {
    hwnd: HWND,
    list: HWND,
    empty: HWND,
    /// Previews, List, Choose another file…
    buttons: [HWND; 3],
    target: Target,
    items: Vec<ItemView>,
    view: HistoryView,
    on_event: Rc<dyn Fn(WindowEvent)>,
    /// The current view's image list (big tiles in Previews, small stills in List).
    images: Option<HIMAGELIST>,
    font: HFONT,
    dark: bool,
    background: HBRUSH,
    /// The control that had the keyboard focus when the window was last deactivated.
    focus: Option<HWND>,
    /// Present only while the tiles move.
    anim: Option<Anim>,
    /// Events from inside the list's own handling, delivered once it is done.
    queued: Vec<WindowEvent>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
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

pub fn title(target: &Target) -> String {
    match target {
        Target::Monitor(n) => format!("Livepaper — Previous wallpapers for Monitor {n}"),
        Target::All => "Livepaper — Previous wallpapers for all monitors".to_owned(),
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

/// Opens the window, or retargets, refreshes and raises it if it is already open.
/// Call from outside any app-state borrow: creating the window sends messages.
pub fn open(target: Target, work: Rect, items: Vec<ItemView>, view: HistoryView, on_event: Box<dyn Fn(WindowEvent)>) -> windows::core::Result<()> {
    if let Some(h) = hwnd() {
        let cb: Rc<dyn Fn(WindowEvent)> = Rc::from(on_event);
        let keep = current_selection();
        with_state(|s| {
            s.target = target.clone();
            s.on_event = cb;
            s.items = items;
        });
        unsafe {
            let _ = SetWindowTextW(h, &HSTRING::from(title(&target)));
        }
        apply_view(view, keep);
        raise(h);
        return Ok(());
    }
    create(target, work, items, view, on_event)
}

/// Shows a new list of items. Does nothing if the window is closed.
pub fn update(items: Vec<ItemView>) {
    let keep = current_selection();
    if with_state(|s| s.items = items).is_some() {
        refresh(keep);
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
    STATE.with(|s| s.try_borrow().ok()?.as_ref().map(|s| s.target.clone()))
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
    with_state(|s| s.list).and_then(selected_index).and_then(item_file)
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

/// Starts or stops the tile animation. It runs only in Previews view, while the window
/// isn't minimized, and when some item has a preview.
fn sync_animation() {
    let Some((hwnd, wanted, running, n)) = with_state(|s| (s.hwnd, s.view == HistoryView::Previews && s.items.iter().any(|i| i.preview.is_some()), s.anim.is_some(), s.items.len())) else {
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
    let Some((list, n)) = with_state(|s| (s.list, s.items.len())) else {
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
        for (i, item) in s.items.iter().enumerate() {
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

fn create(target: Target, work: Rect, items: Vec<ItemView>, view: HistoryView, on_event: Box<dyn Fn(WindowEvent)>) -> windows::core::Result<()> {
    unsafe {
        let icc = INITCOMMONCONTROLSEX { dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES };
        let _ = InitCommonControlsEx(&icc);
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hIcon: LoadIconW(Some(instance), PCWSTR(1 as _)).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc); // fails harmlessly when already registered

        let center = POINT { x: (work.left + work.right) / 2, y: (work.top + work.bottom) / 2 };
        let (mut dpi, mut dpi_y) = (96u32, 96u32);
        let _ = GetDpiForMonitor(MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        let w = scale(760, dpi).min(work.right - work.left);
        let h = scale(560, dpi).min(work.bottom - work.top);
        let hwnd = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            CLASS,
            &HSTRING::from(title(&target)),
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
        let made = (|| -> windows::core::Result<(HWND, HWND, [HWND; 3])> {
            let child = |class: PCWSTR, text: &str, style: WINDOW_STYLE, id: i32| {
                CreateWindowExW(WINDOW_EX_STYLE(0), class, &HSTRING::from(text), WS_CHILD | style, 0, 0, 0, 0, Some(hwnd), Some(HMENU(id as _)), Some(instance), None)
            };
            let push_radio = WINDOW_STYLE((BS_AUTORADIOBUTTON | BS_PUSHLIKE) as u32) | WS_VISIBLE;
            let previews = child(w!("BUTTON"), "Previews", push_radio | WS_TABSTOP | WS_GROUP, ID_PREVIEWS)?;
            let list_btn = child(w!("BUTTON"), "List", push_radio, ID_LIST)?;
            let choose = child(w!("BUTTON"), "Choose another file…", WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_VISIBLE | WS_TABSTOP | WS_GROUP, ID_CHOOSE)?;
            let lv_style = WINDOW_STYLE(LVS_SHOWSELALWAYS | LVS_SINGLESEL | LVS_SHAREIMAGELISTS | LVS_AUTOARRANGE);
            let list = child(WC_LISTVIEW, "Previous wallpapers", lv_style | WS_VISIBLE | WS_TABSTOP | WS_GROUP, ID_LISTVIEW)?;
            let empty = child(w!("STATIC"), "No previous wallpapers yet", WINDOW_STYLE(SS_CENTER_CENTERIMAGE), ID_EMPTY)?;
            Ok((list, empty, [previews, list_btn, choose]))
        })();
        let (list, empty, buttons) = match made {
            Ok(m) => m,
            Err(e) => {
                let _ = DestroyWindow(hwnd);
                return Err(e);
            }
        };
        let _ = SetWindowSubclass(list, Some(list_proc), 1, 0);
        send(list, LVM_SETEXTENDEDLISTVIEWSTYLE, 0, (LVS_EX_DOUBLEBUFFER | LVS_EX_FULLROWSELECT) as isize);
        for (i, name) in ["Name", "Type", "Size", "Last used"].iter().enumerate() {
            let mut text = wide(name);
            let col = LVCOLUMNW { mask: LVCF_TEXT | LVCF_WIDTH | LVCF_SUBITEM, cx: 100, pszText: PWSTR(text.as_mut_ptr()), iSubItem: i as i32, ..Default::default() };
            send(list, LVM_INSERTCOLUMNW, i, &col as *const _ as isize);
        }
        let dark = apps_use_dark_theme();
        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                hwnd,
                list,
                empty,
                buttons,
                target,
                items,
                view,
                on_event: Rc::from(on_event),
                images: None,
                font: HFONT::default(),
                dark,
                background: HBRUSH::default(),
                focus: None,
                anim: None,
                queued: Vec::new(),
            })
        });
        apply_theme();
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

/// Focus to the list, or to the Choose button when the list is empty.
fn focus_default() {
    let Some((list, choose, empty)) = with_state(|s| (s.list, s.buttons[2], s.items.is_empty())) else {
        return;
    };
    unsafe {
        let _ = SetFocus(Some(if empty { choose } else { list }));
    }
}

/// Font, icon spacing and column widths for the window's current DPI.
fn apply_metrics() {
    let Some((hwnd, list, empty, buttons, old)) = with_state(|s| (s.hwnd, s.list, s.empty, s.buttons, s.font)) else {
        return;
    };
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let mut ncm = NONCLIENTMETRICSW { cbSize: size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        let font = if SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS.0, ncm.cbSize, Some(&mut ncm as *mut _ as _), 0, dpi).is_ok() {
            CreateFontIndirectW(&ncm.lfMessageFont)
        } else {
            HFONT::default()
        };
        for h in buttons.iter().chain([&list, &empty]) {
            send(*h, WM_SETFONT, font.0 as usize, 1);
        }
        with_state(|s| s.font = font);
        if !old.is_invalid() {
            let _ = DeleteObject(old.into());
        }
        let cx = PREVIEW_W as i32 + scale(20, dpi);
        let cy = PREVIEW_H as i32 + scale(44, dpi);
        send(list, LVM_SETICONSPACING, 0, ((cy as isize) << 16) | (cx as isize & 0xFFFF));
        size_columns(list, dpi);
    }
    layout();
}

/// Column widths for List view. The list control ignores them while it shows tiles, so
/// they are set again on each switch to List.
fn size_columns(list: HWND, dpi: u32) {
    for (i, w) in [320, 80, 110, 110].into_iter().enumerate() {
        send(list, LVM_SETCOLUMNWIDTH, i, scale(w, dpi) as isize);
    }
}

/// Light or dark, following the system app theme.
fn apply_theme() {
    let dark = apps_use_dark_theme();
    let Some((hwnd, list, buttons, old)) = with_state(|s| {
        s.dark = dark;
        (s.hwnd, s.list, s.buttons, s.background)
    }) else {
        return;
    };
    unsafe {
        let (bg, fg) = if dark { (COLORREF(0x0020_2020), COLORREF(0x00FF_FFFF)) } else { (COLORREF(GetSysColor(COLOR_WINDOW)), COLORREF(GetSysColor(COLOR_WINDOWTEXT))) };
        let brush = CreateSolidBrush(bg);
        with_state(|s| s.background = brush);
        if !old.is_invalid() {
            let _ = DeleteObject(old.into());
        }
        let on = BOOL::from(dark);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const _ as _, size_of::<BOOL>() as u32);
        let theme = if dark { w!("DarkMode_Explorer") } else { w!("Explorer") };
        let _ = SetWindowTheme(list, theme, PCWSTR::null());
        for b in buttons {
            let _ = SetWindowTheme(b, theme, PCWSTR::null());
        }
        let header = HWND(send(list, LVM_GETHEADER, 0, 0) as _);
        let _ = SetWindowTheme(header, if dark { w!("DarkMode_ItemsView") } else { w!("ItemsView") }, PCWSTR::null());
        send(list, LVM_SETBKCOLOR, 0, bg.0 as isize);
        send(list, LVM_SETTEXTBKCOLOR, 0, bg.0 as isize);
        send(list, LVM_SETTEXTCOLOR, 0, fg.0 as isize);
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

fn layout() {
    let Some((hwnd, list, empty, buttons)) = with_state(|s| (s.hwnd, s.list, s.empty, s.buttons)) else {
        return;
    };
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (m, bh, bw, cw) = (scale(12, dpi), scale(32, dpi), scale(96, dpi), scale(180, dpi));
        let _ = MoveWindow(buttons[0], m, m, bw, bh, true);
        let _ = MoveWindow(buttons[1], m + bw, m, bw, bh, true);
        let _ = MoveWindow(buttons[2], (rc.right - m - cw).max(m + 2 * bw + m), m, cw, bh, true);
        let top = m + bh + m;
        let (w, h) = ((rc.right - 2 * m).max(0), (rc.bottom - top - m).max(0));
        let _ = MoveWindow(list, m, top, w, h, true);
        let _ = MoveWindow(empty, m, top, w, h, true);
    }
}

/// Switches the list control to `view` and rebuilds its pictures.
fn apply_view(view: HistoryView, keep: Option<PathBuf>) {
    let Some((list, buttons)) = with_state(|s| {
        s.view = view;
        (s.list, s.buttons)
    }) else {
        return;
    };
    let previews = view == HistoryView::Previews;
    send(buttons[0], BM_SETCHECK, if previews { BST_CHECKED.0 } else { BST_UNCHECKED.0 } as usize, 0);
    send(buttons[1], BM_SETCHECK, if previews { BST_UNCHECKED.0 } else { BST_CHECKED.0 } as usize, 0);
    send(list, LVM_SETVIEW, if previews { LV_VIEW_ICON } else { LV_VIEW_DETAILS } as usize, 0);
    if !previews {
        size_columns(list, unsafe { GetDpiForWindow(list) });
    }
    refresh(keep);
}

/// Rebuilds the rows and the current view's image list, keeping the selection.
fn refresh(keep: Option<PathBuf>) {
    let Some((list, empty, items, view)) = with_state(|s| (s.list, s.empty, s.items.clone(), s.view)) else {
        return;
    };
    stop_animation();
    let selected = keep;
    let images = build_images(&items, view);
    let (keep, other) = match view {
        HistoryView::Previews => (LVSIL_NORMAL, LVSIL_SMALL),
        HistoryView::List => (LVSIL_SMALL, LVSIL_NORMAL),
    };
    send(list, LVM_SETIMAGELIST, other as usize, 0);
    send(list, LVM_SETIMAGELIST, keep as usize, images.0);
    if let Some(Some(old)) = with_state(|s| s.images.replace(images)) {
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
    unsafe {
        let _ = ShowWindow(empty, if items.is_empty() { SW_SHOW } else { SW_HIDE });
        let _ = ShowWindow(list, if items.is_empty() { SW_HIDE } else { SW_SHOW });
        let _ = InvalidateRect(Some(list), None, true);
    }
    sync_animation();
}

fn selected_index(list: HWND) -> Option<usize> {
    let i = send(list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize);
    usize::try_from(i).ok()
}

fn item_file(i: usize) -> Option<PathBuf> {
    with_state(|s| s.items.get(i).map(|it| it.file.clone())).flatten()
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
    [0x50u8, 0x50, 0x50, 0xFF].repeat((PREVIEW_W * PREVIEW_H) as usize)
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

/// `▶ Playing` at the top left, `GIF` at the top right.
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
            badge(dc, "▶ Playing", 6, false, COLORREF(0x00D4_7800));
        }
        if item.is_gif {
            badge(dc, "GIF", PREVIEW_W as i32 - 6, true, COLORREF(0x0020_2020));
        }
        SelectObject(dc, old_font);
        SelectObject(dc, old_bm);
        let _ = DeleteObject(font.into());
        let _ = DeleteDC(dc);
    }
}

/// A filled label 6 px from the top; `x` is its left edge, or its right edge if `from_right`.
fn badge(dc: HDC, text: &str, x: i32, from_right: bool, fill: COLORREF) {
    let t: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &t, &mut size);
        let (w, h) = (size.cx + 10, size.cy + 4);
        let left = if from_right { x - w } else { x };
        let r = RECT { left, top: 6, right: left + w, bottom: 6 + h };
        let brush = CreateSolidBrush(fill);
        FillRect(dc, &r, brush);
        let _ = DeleteObject(brush.into());
        let _ = TextOutW(dc, left + 5, 8, &t);
    }
}

fn pick(i: usize) {
    if let Some(f) = item_file(i) {
        post(WindowEvent::Pick(f));
    }
}

fn pick_selected() {
    if let Some(i) = with_state(|s| s.list).and_then(selected_index) {
        pick(i);
    }
}

fn remove_selected() {
    if let Some(f) = with_state(|s| s.list).and_then(selected_index).and_then(item_file) {
        post(WindowEvent::Remove(f));
    }
}

fn switch_to(view: HistoryView) {
    if with_state(|s| s.view) != Some(view) {
        apply_view(view, current_selection());
        emit(WindowEvent::ViewChanged(view));
    }
}

/// Right-click or the menu key on the selected item.
fn context_menu(hwnd: HWND, at: LPARAM) {
    let Some(list) = with_state(|s| s.list) else {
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
        if at.0 == -1 {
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
    send(st.list, LVM_SETIMAGELIST, LVSIL_NORMAL as usize, 0);
    send(st.list, LVM_SETIMAGELIST, LVSIL_SMALL as usize, 0);
    unsafe {
        if let Some(il) = st.images {
            let _ = ImageList_Destroy(Some(il));
        }
        if !st.font.is_invalid() {
            let _ = DeleteObject(st.font.into());
        }
        if !st.background.is_invalid() {
            let _ = DeleteObject(st.background.into());
        }
    }
    (st.on_event)(WindowEvent::Closed);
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
                    SetTextColor(cd.hdc, COLORREF(0x00FF_FFFF));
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
                let id = (wp.0 & 0xFFFF) as i32;
                let code = ((wp.0 >> 16) & 0xFFFF) as u32;
                match id {
                    ID_PREVIEWS if code == BN_CLICKED => switch_to(HistoryView::Previews),
                    ID_LIST if code == BN_CLICKED => switch_to(HistoryView::List),
                    ID_CHOOSE if code == BN_CLICKED => emit(WindowEvent::ChooseFile),
                    // From IsDialogMessage: Enter and Esc.
                    x if x == IDOK.0 => pick_selected(),
                    x if x == IDCANCEL.0 => close(),
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_NOTIFY => {
                let hdr = &*(lp.0 as *const NMHDR);
                if hdr.idFrom == ID_LISTVIEW as usize {
                    on_list_notify(hwnd, lp);
                }
            }
            WM_CONTEXTMENU => {
                if with_state(|s| s.list.0 as usize) == Some(wp.0) {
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
                mmi.ptMinTrackSize = POINT { x: scale(480, dpi), y: scale(320, dpi) };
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
            WM_ERASEBKGND => {
                if let Some(brush) = with_state(|s| s.background) {
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    FillRect(HDC(wp.0 as _), &rc, brush);
                    return LRESULT(1);
                }
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                if let Some((dark, brush)) = with_state(|s| (s.dark, s.background)) {
                    let dc = HDC(wp.0 as _);
                    let (bg, fg) = if dark { (0x0020_2020, 0x00FF_FFFF) } else { (GetSysColor(COLOR_WINDOW), GetSysColor(COLOR_WINDOWTEXT)) };
                    SetTextColor(dc, COLORREF(fg));
                    SetBkColor(dc, COLORREF(bg));
                    return LRESULT(brush.0 as isize);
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
    use std::cell::RefCell;
    use std::rc::Rc;
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;
    use windows::Win32::System::Time::*;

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

    fn recorder() -> (Rc<RefCell<Vec<WindowEvent>>>, Box<dyn Fn(WindowEvent)>) {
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

    #[test]
    fn titles_match_copy() {
        assert_eq!(title(&Target::Monitor(1)), "Livepaper — Previous wallpapers for Monitor 1");
        assert_eq!(title(&Target::All), "Livepaper — Previous wallpapers for all monitors");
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
        open(Target::Monitor(1), work(), items(1), HistoryView::Previews, cb).unwrap();
        // LVM_SETVIEW exists only in version 6 of the common controls.
        assert_eq!(send(child(ID_LISTVIEW), LVM_SETVIEW, LV_VIEW_DETAILS as usize, 0), 1);
        close();
    }

    #[test]
    fn opens_with_one_row_per_item_in_both_views() {
        let (log, cb) = recorder();
        open(Target::Monitor(1), work(), items(3), HistoryView::Previews, cb).unwrap();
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
        open(Target::Monitor(1), work(), items(2), HistoryView::Previews, cb).unwrap();
        send(child(ID_LIST), BM_CLICK, 0, 0);
        let dpi = unsafe { GetDpiForWindow(hwnd().unwrap()) };
        assert_eq!(send(child(ID_LISTVIEW), LVM_GETCOLUMNWIDTH, 0, 0), scale(320, dpi) as isize);
        close();
    }

    #[test]
    fn enter_picks_selected_item() {
        let (log, cb) = recorder();
        let its = items(3);
        open(Target::Monitor(1), work(), its.clone(), HistoryView::List, cb).unwrap();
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
        open(Target::Monitor(1), work(), its.clone(), HistoryView::List, cb).unwrap();
        let list = child(ID_LISTVIEW);
        let both = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
        let st = LVITEMW { stateMask: both, state: both, ..Default::default() };
        send(list, LVM_SETITEMSTATE, 1, &st as *const _ as isize);
        // clip1 was picked, so it moves to the front.
        update(vec![its[1].clone(), its[0].clone(), its[2].clone()]);
        assert_eq!(send(list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize), 0);
        close();
    }

    #[test]
    fn empty_history_shows_message() {
        let (_log, cb) = recorder();
        open(Target::Monitor(1), work(), Vec::new(), HistoryView::Previews, cb).unwrap();
        let empty = child(ID_EMPTY);
        let mut buf = [0u16; 64];
        let n = unsafe { GetWindowTextW(empty, &mut buf) } as usize;
        assert_eq!(String::from_utf16_lossy(&buf[..n]), "No previous wallpapers yet");
        let style = unsafe { GetWindowLongW(empty, GWL_STYLE) } as u32;
        assert!(style & WS_VISIBLE.0 != 0);
        close();
    }

    #[test]
    fn second_open_retargets_the_same_window() {
        let (_log, cb) = recorder();
        open(Target::Monitor(1), work(), items(2), HistoryView::Previews, cb).unwrap();
        let first = hwnd();
        let (_log2, cb2) = recorder();
        open(Target::Monitor(2), work(), items(2), HistoryView::Previews, cb2).unwrap();
        assert_eq!(hwnd(), first);
        assert_eq!(target(), Some(Target::Monitor(2)));
        let mut buf = [0u16; 128];
        let n = unsafe { GetWindowTextW(hwnd().unwrap(), &mut buf) } as usize;
        assert_eq!(String::from_utf16_lossy(&buf[..n]), "Livepaper — Previous wallpapers for Monitor 2");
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
        open(Target::Monitor(1), work(), its, HistoryView::Previews, cb).unwrap();
        assert!(animating());
        assert!((1..=3).contains(&open_readers()), "{}", open_readers());
        send(child(ID_LIST), BM_CLICK, 0, 0);
        assert!(!animating());
        assert_eq!(open_readers(), 0);
        close();
    }

    #[test]
    fn minimizing_stops_animation() {
        let its = with_previews("hw-min", 2);
        let (_log, cb) = recorder();
        open(Target::Monitor(1), offscreen(), its, HistoryView::Previews, cb).unwrap();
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
        open(Target::Monitor(1), work(), its, HistoryView::Previews, cb).unwrap();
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
        open(Target::Monitor(1), work(), its, HistoryView::Previews, cb).unwrap();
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
        open(Target::All, work(), items(2), HistoryView::Previews, cb).unwrap();
        assert!(is_open());
        close();
        assert!(!is_open());
        assert_eq!(log.borrow().last(), Some(&WindowEvent::Closed));
    }
}
