//! 窗口记忆：选择快捷方式或 exe，记住它的窗口位置（缓存到程序目录的 cache 下）。
//! 使用原生 Win32 + GDI+ 自绘界面（无 GPU 渲染栈），常驻内存占用很低。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod gdi;
mod store;
mod sys;
mod watcher;

use std::ffi::c_void;
use std::mem::size_of;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::Arc;
#[cfg(not(debug_assertions))]
use std::time::Duration;

use gdi::{rgb, rgba, Canvas, GdiPlus};
use store::{AppEntry, Shared, WM_REFRESH};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateDIBSection, CreateFontW, CreateCompatibleDC, DeleteDC, DeleteObject,
    DrawTextW, EndPaint, GetTextExtentPoint32W, IntersectClipRect, InvalidateRect,
    MonitorFromPoint, RestoreDC, SaveDC, ScreenToClient, SelectObject, SetBkMode, SetTextColor,
    UpdateWindow, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS,
    DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_TOP, DT_VCENTER, DT_WORDBREAK, FF_DONTCARE,
    FW_BOLD, FW_NORMAL, FW_SEMIBOLD, GetMonitorInfoW, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY,
    TRANSPARENT, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetClientRect, GetCursorPos, GetMessageW, GetWindowLongPtrW, LoadCursorW,
    PostMessageW, PostQuitMessage, RegisterClassExW, SetCursor, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TrackPopupMenu, TranslateMessage, CS_HREDRAW,
    CS_VREDRAW, GWLP_USERDATA, HTCAPTION, HTCLIENT, IDC_ARROW, IDC_HAND, MF_SEPARATOR, MF_STRING,
    MSG, SWP_NOACTIVATE, SWP_NOZORDER, SW_SHOW, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCACTIVATE, WM_NCCALCSIZE,
    WM_NCHITTEST, WM_NCPAINT,
    WM_NULL, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_SYSCOMMAND, WNDCLASSEXW, WS_MINIMIZEBOX,
    WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};

const WIN_W_LOGICAL: f32 = 620.0;
const WIN_H_LOGICAL: f32 = 620.0;
const APP_TITLE: &str = "窗口记忆";
const WINDOW_CLASS: &str = "WinPosMemoryMain";

const WM_TRAY: u32 = WM_APP + 1;
const CMD_TRAY_SHOW: usize = 301;
const CMD_TRAY_QUIT: usize = 302;

const FONT_FACE: &str = "Microsoft YaHei UI";

// ---------- 基础矩形 ----------

#[derive(Clone, Copy, Default, Debug)]
struct R {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl R {
    fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    fn r(&self) -> f32 {
        self.x + self.w
    }
    fn b(&self) -> f32 {
        self.y + self.h
    }
    fn cx(&self) -> f32 {
        self.x + self.w * 0.5
    }
    fn cy(&self) -> f32 {
        self.y + self.h * 0.5
    }
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.r() && y >= self.y && y < self.b()
    }
}

// ---------- 图标（纯矢量绘制） ----------

fn draw_window_glyph(c: &Canvas, r: R, color: u32) {
    let s = r.w;
    let x = r.x;
    let y = r.y;
    // 外框
    c.stroke_round(x + 0.15 * s, y + 0.17 * s, 0.70 * s, 0.66 * s, 0.17 * s, 0.095 * s, color);
    // 标题栏横线
    c.line(x + 0.19 * s, y + 0.385 * s, x + 0.81 * s, y + 0.385 * s, 0.08 * s, color, true);
    // 两条内容条
    c.line(x + 0.31 * s, y + 0.545 * s, x + 0.57 * s, y + 0.545 * s, 0.085 * s, color, true);
    c.line(x + 0.31 * s, y + 0.67 * s, x + 0.69 * s, y + 0.67 * s, 0.085 * s, color, true);
}

fn draw_plus_icon(c: &Canvas, r: R, color: u32) {
    let u = r.w / 16.0;
    let w = 1.65 * u;
    c.line(r.x + 3.0 * u, r.cy(), r.x + 13.0 * u, r.cy(), w, color, true);
    c.line(r.cx(), r.y + 3.0 * u, r.cx(), r.y + 13.0 * u, w, color, true);
}

fn draw_minus_icon(c: &Canvas, r: R, color: u32) {
    let u = r.w / 16.0;
    c.line(r.x + 3.0 * u, r.cy(), r.x + 13.0 * u, r.cy(), 1.65 * u, color, true);
}

fn draw_close_icon(c: &Canvas, r: R, color: u32) {
    let u = r.w / 16.0;
    let w = 1.65 * u;
    c.line(r.x + 4.3 * u, r.y + 4.3 * u, r.x + 11.7 * u, r.y + 11.7 * u, w, color, true);
    c.line(r.x + 11.7 * u, r.y + 4.3 * u, r.x + 4.3 * u, r.y + 11.7 * u, w, color, true);
}

fn draw_folder_icon(c: &Canvas, r: R, color: u32) {
    let u = r.w / 16.0;
    // 文件夹顶部标签
    c.fill_round(r.x + 2.0 * u, r.y + 3.0 * u, 6.6 * u, 3.4 * u, 1.2 * u, color);
    // 文件夹主体
    c.fill_round(r.x + 2.0 * u, r.y + 4.9 * u, 12.0 * u, 8.3 * u, 1.5 * u, color);
}

fn draw_trash_icon(c: &Canvas, r: R, color: u32) {
    let u = r.w / 16.0;
    // 盖子与提手
    c.fill_round(r.x + 5.9 * u, r.y + 2.1 * u, 4.2 * u, 1.6 * u, 0.5 * u, color);
    c.fill_round(r.x + 2.8 * u, r.y + 3.4 * u, 10.4 * u, 1.5 * u, 0.5 * u, color);
    // 桶身（上宽下窄）
    c.fill_polygon(
        &[
            (r.x + 4.05 * u, r.y + 5.9 * u),
            (r.x + 11.95 * u, r.y + 5.9 * u),
            (r.x + 11.3 * u, r.y + 13.4 * u),
            (r.x + 4.7 * u, r.y + 13.4 * u),
        ],
        color,
    );
}

// ---------- 配色 ----------

#[derive(Clone, Copy, PartialEq)]
enum NoticeKind {
    Info,
    Error,
}

#[derive(Clone)]
struct Notice {
    kind: NoticeKind,
    text: String,
}

fn avatar_colors(seed: &str) -> (u32, u32) {
    let mut h: u32 = 0;
    for b in seed.bytes() {
        h = h.wrapping_mul(31).wrapping_add(b as u32);
    }
    const PAIRS: [(u32, u32); 5] = [
        (0x5FA3FF, 0x2F6BFF),
        (0xA995FF, 0x7C5CFC),
        (0x55D6B4, 0x12A37C),
        (0xFFC078, 0xF08A2C),
        (0xFF9AAE, 0xE85A78),
    ];
    PAIRS[(h as usize) % PAIRS.len()]
}

// ---------- 布局 ----------

#[derive(Default)]
struct NoticeLayout {
    card: R,
    close: R,
    text_x: f32,
    text_y: f32,
    text_w: f32,
    text_h: f32,
    dot: R,
}

struct RowLayout {
    rect: R,
    avatar: R,
    name_x: f32,
    name_y: f32,
    name_w: f32,
    name_h: f32,
    pill: R,
    pos_dot: R,
    pos_x: f32,
    pos_y: f32,
    pos_w: f32,
    pos_h: f32,
    remove: R,
    remove_icon: R,
    remove_x: f32,
    remove_w: f32,
    exe: String,
}

#[derive(Default)]
struct Layout {
    win_w: f32,
    win_h: f32,
    header: R,
    drag: R,
    min_btn: R,
    close_btn: R,
    icon_tile: R,
    icon_glyph: R,
    title_x: f32,
    title_y: f32,
    title_h: f32,
    sub_y: f32,
    sub_h: f32,

    notice: Option<NoticeLayout>,

    section_y: f32,
    section_h: f32,
    sec_title_x: f32,
    sec_title_y: f32,
    sec_title_h: f32,
    count_pill: R,
    sec_hint: R,

    list: R,
    rows: Vec<RowLayout>,
    scroll_used: f32,
    max_scroll: f32,
    viewport_h: f32,
    total_h: f32,

    empty_icon: R,
    empty_glyph: R,
    empty_title: R,
    empty_sub: R,
    empty_hint: R,

    footer_y: f32,
    add_btn: R,
    add_icon: R,
    add_text_x: f32,
    open_btn: R,
    open_icon: R,
    open_text_x: f32,
    footer_hint: R,
    auto_btn: R,
    auto_switch: R,
    auto_label: R,

    status_dot: R,
    status_text: R,
}

// ---------- 字体 ----------

struct Fonts {
    title: HFONT,
    sub: HFONT,
    notice: HFONT,
    notice_x: HFONT,
    section: HFONT,
    count: HFONT,
    hint: HFONT,
    row_name: HFONT,
    chip: HFONT,
    row_pos: HFONT,
    avatar: HFONT,
    remove: HFONT,
    empty_title: HFONT,
    empty_sub: HFONT,
    empty_hint: HFONT,
    btn: HFONT,
    btn2: HFONT,
    toggle: HFONT,
    status: HFONT,
}

use windows_sys::Win32::Graphics::Gdi::{HFONT, HGDIOBJ, HDC, HBITMAP};

fn make_font(scale: f32, px: f32, weight: u32) -> HFONT {
    let face: Vec<u16> = FONT_FACE.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        CreateFontW(
            -(px * scale).round() as i32,
            0,
            0,
            0,
            weight as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            face.as_ptr(),
        )
    }
}

impl Fonts {
    fn new(scale: f32) -> Self {
        Self {
            title: make_font(scale, 14.5, FW_SEMIBOLD),
            sub: make_font(scale, 11.0, FW_NORMAL),
            notice: make_font(scale, 12.0, FW_NORMAL),
            notice_x: make_font(scale, 11.0, FW_NORMAL),
            section: make_font(scale, 12.0, FW_SEMIBOLD),
            count: make_font(scale, 10.5, FW_NORMAL),
            hint: make_font(scale, 11.0, FW_NORMAL),
            row_name: make_font(scale, 13.5, FW_SEMIBOLD),
            chip: make_font(scale, 10.5, FW_NORMAL),
            row_pos: make_font(scale, 11.5, FW_NORMAL),
            avatar: make_font(scale, 15.0, FW_BOLD),
            remove: make_font(scale, 11.5, FW_NORMAL),
            empty_title: make_font(scale, 13.5, FW_SEMIBOLD),
            empty_sub: make_font(scale, 11.5, FW_NORMAL),
            empty_hint: make_font(scale, 11.0, FW_NORMAL),
            btn: make_font(scale, 13.0, FW_SEMIBOLD),
            btn2: make_font(scale, 12.5, FW_NORMAL),
            toggle: make_font(scale, 11.5, FW_NORMAL),
            status: make_font(scale, 10.5, FW_NORMAL),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            for f in [
                self.title,
                self.sub,
                self.notice,
                self.notice_x,
                self.section,
                self.count,
                self.hint,
                self.row_name,
                self.chip,
                self.row_pos,
                self.avatar,
                self.remove,
                self.empty_title,
                self.empty_sub,
                self.empty_hint,
                self.btn,
                self.btn2,
                self.toggle,
                self.status,
            ] {
                if !f.is_null() {
                    DeleteObject(f as HGDIOBJ);
                }
            }
        }
    }
}

fn measure_text(hdc: HDC, font: HFONT, text: &str) -> (i32, i32) {
    if text.is_empty() {
        return (0, 0);
    }
    let w: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let old = SelectObject(hdc, font as HGDIOBJ);
        let mut sz = windows_sys::Win32::Foundation::SIZE { cx: 0, cy: 0 };
        GetTextExtentPoint32W(hdc, w.as_ptr(), w.len() as i32, &mut sz);
        SelectObject(hdc, old);
        (sz.cx, sz.cy)
    }
}

fn measure_wrapped(hdc: HDC, font: HFONT, text: &str, width: f32) -> i32 {
    let w: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let old = SelectObject(hdc, font as HGDIOBJ);
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: width.round().max(1.0) as i32,
            bottom: 0,
        };
        DrawTextW(
            hdc,
            w.as_ptr(),
            w.len() as i32,
            &mut rc,
            DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
        );
        SelectObject(hdc, old);
        (rc.bottom - rc.top).max(1)
    }
}

fn compute_layout(
    hdc: HDC,
    fonts: &Fonts,
    w: f32,
    h: f32,
    s: f32,
    entries: &[AppEntry],
    notice: Option<&Notice>,
    scroll: f32,
    elevated: bool,
) -> Layout {
    let mut lay = Layout::default();
    lay.win_w = w;
    lay.win_h = h;

    let inner_x = 18.0 * s;
    let inner_w = w - 36.0 * s;

    // ----- 顶栏 -----
    let header_h = 58.0 * s;
    lay.header = R::new(0.0, 0.0, w, header_h);
    let btn = 30.0 * s;
    let btn_gap = 4.0 * s;
    let btn_y = (header_h - btn) * 0.5;
    let close_x = w - inner_x - btn;
    lay.close_btn = R::new(close_x, btn_y, btn, btn);
    lay.min_btn = R::new(close_x - btn_gap - btn, btn_y, btn, btn);
    lay.drag = R::new(inner_x, 0.0, (lay.min_btn.x - btn_gap) - inner_x, header_h);

    let tile = 32.0 * s;
    lay.icon_tile = R::new(inner_x, (header_h - tile) * 0.5, tile, tile);
    let glyph = 17.0 * s;
    lay.icon_glyph = R::new(lay.icon_tile.cx() - glyph * 0.5, lay.icon_tile.cy() - glyph * 0.5, glyph, glyph);

    let title_h = measure_text(hdc, fonts.title, APP_TITLE).1 as f32;
    let sub_h = measure_text(hdc, fonts.sub, "自动记住每个软件的窗口位置").1 as f32;
    let stack_h = title_h + 1.0 * s + sub_h;
    let stack_top = (header_h - stack_h) * 0.5;
    lay.title_x = lay.icon_tile.r() + 10.0 * s;
    lay.title_y = stack_top;
    lay.title_h = title_h;
    lay.sub_y = stack_top + title_h + 1.0 * s;
    lay.sub_h = sub_h;

    // ----- 内容区（顶部向下：提示条 -> 分区标题；底部向上：状态栏 -> 按钮行）-----
    let mut y = header_h + 14.0 * s;

    if let Some(n) = notice {
        let text_w = inner_w - 66.0 * s;
        let text_h = measure_wrapped(hdc, fonts.notice, &n.text, text_w) as f32;
        let card_h = text_h.max(20.0 * s) + 18.0 * s;
        let card = R::new(inner_x, y, inner_w, card_h);
        let close = R::new(card.r() - 12.0 * s - 20.0 * s, card.y + (card_h - 20.0 * s) * 0.5, 20.0 * s, 20.0 * s);
        let dot = R::new(card.x + 12.0 * s, card.cy() - 3.0 * s, 6.0 * s, 6.0 * s);
        let text_x = card.x + 12.0 * s + 6.0 * s + 8.0 * s;
        let text_y = card.y + (card_h - text_h) * 0.5;
        lay.notice = Some(NoticeLayout { card, close, text_x, text_y, text_w, text_h, dot });
        y += card_h + 10.0 * s;
    }

    let sec_text_w = measure_text(hdc, fonts.section, "已记住的软件").0 as f32;
    let sec_text_h = measure_text(hdc, fonts.section, "已记住的软件").1 as f32;
    let count_str = entries.len().to_string();
    let (count_w, count_h) = measure_text(hdc, fonts.count, &count_str);
    let pill_w = count_w as f32 + 14.0 * s;
    let pill_h = count_h as f32 + 2.0 * s;
    let sec_h = sec_text_h.max(pill_h).max(18.0 * s);
    lay.section_y = y;
    lay.section_h = sec_h;
    lay.sec_title_x = inner_x;
    lay.sec_title_y = y + (sec_h - sec_text_h) * 0.5;
    lay.sec_title_h = sec_text_h;
    lay.count_pill = R::new(inner_x + sec_text_w + 7.0 * s, y + (sec_h - pill_h) * 0.5, pill_w, pill_h);
    lay.sec_hint = R::new(inner_x + inner_w - 220.0 * s, y, 220.0 * s, sec_h);
    y += sec_h + 10.0 * s;

    let status_h = (measure_text(hdc, fonts.status, "后台监听中").1 as f32).max(8.0 * s);
    let status_y = h - 12.0 * s - status_h;
    let footer_h = 38.0 * s;
    let footer_y = status_y - 10.0 * s - footer_h;
    let list = R::new(inner_x, y, inner_w, (footer_y - 10.0 * s - y).max(40.0 * s));
    lay.list = list;
    lay.footer_y = footer_y;

    // 底部按钮
    let add_text_w = measure_text(hdc, fonts.btn, "添加软件").0 as f32;
    let add_w = 18.0 * s * 2.0 + 14.0 * s + 6.0 * s + add_text_w;
    lay.add_btn = R::new(inner_x, footer_y, add_w, footer_h);
    lay.add_icon = R::new(lay.add_btn.x + 18.0 * s, footer_y + (footer_h - 14.0 * s) * 0.5, 14.0 * s, 14.0 * s);
    lay.add_text_x = lay.add_icon.r() + 6.0 * s;

    let open_text_w = measure_text(hdc, fonts.btn2, "打开缓存目录").0 as f32;
    let open_w = 14.0 * s * 2.0 + 14.0 * s + 6.0 * s + open_text_w;
    lay.open_btn = R::new(lay.add_btn.r() + 10.0 * s, footer_y, open_w, footer_h);
    lay.open_icon = R::new(lay.open_btn.x + 14.0 * s, footer_y + (footer_h - 14.0 * s) * 0.5, 14.0 * s, 14.0 * s);
    lay.open_text_x = lay.open_icon.r() + 6.0 * s;
    lay.footer_hint = R::new(inner_x, footer_y, inner_w, footer_h);

    // 开机自启动开关（放在底部右侧提示文字左边）
    let hint_w = measure_text(hdc, fonts.hint, "关闭窗口后仍在托盘运行").0 as f32;
    let toggle_text_w = measure_text(hdc, fonts.toggle, "开机自启动").0 as f32;
    let switch_w = 28.0 * s;
    let switch_h = 16.0 * s;
    let auto_w = 8.0 * s * 2.0 + switch_w + 6.0 * s + toggle_text_w;
    let auto_h = 26.0 * s;
    let auto_x = (inner_x + inner_w - hint_w - 14.0 * s - auto_w).max(lay.open_btn.r() + 8.0 * s);
    lay.auto_btn = R::new(auto_x, footer_y + (footer_h - auto_h) * 0.5, auto_w, auto_h);
    lay.auto_switch = R::new(
        lay.auto_btn.x + 8.0 * s,
        lay.auto_btn.cy() - switch_h * 0.5,
        switch_w,
        switch_h,
    );
    lay.auto_label = R::new(
        lay.auto_switch.r() + 6.0 * s,
        footer_y,
        toggle_text_w + 4.0 * s,
        footer_h,
    );

    // 状态栏
    lay.status_dot = R::new(inner_x, status_y + (status_h - 6.0 * s) * 0.5, 6.0 * s, 6.0 * s);
    lay.status_text = R::new(inner_x + 12.0 * s, status_y, inner_w - 12.0 * s, status_h);

    // ----- 列表 -----
    let viewport_top = list.y + 1.0 * s;
    let viewport_h = (list.h - 2.0 * s).max(0.0);
    let row_h = 56.0 * s;
    let total_h = entries.len() as f32 * row_h;
    let max_scroll = (total_h - viewport_h).max(0.0);
    let scroll = scroll.clamp(0.0, max_scroll);
    lay.scroll_used = scroll;
    lay.max_scroll = max_scroll;
    lay.viewport_h = viewport_h;
    lay.total_h = total_h;

    if entries.is_empty() {
        let et_h = measure_text(hdc, fonts.empty_title, "还没有记住任何软件").1 as f32;
        let es_h = measure_text(hdc, fonts.empty_sub, "点击下方「添加软件」，选择快捷方式 (.lnk) 或程序 (.exe)").1 as f32;
        let eh_h = measure_text(hdc, fonts.empty_hint, "之后它每次打开都会回到你上次摆放的位置").1 as f32;
        let block_h = 56.0 * s + 6.0 * s + 4.0 * s + et_h + 6.0 * s + es_h + 6.0 * s + eh_h;
        let top = list.y + (list.h - block_h) * 0.5;
        let icon = 56.0 * s;
        lay.empty_icon = R::new(list.x + (list.w - icon) * 0.5, top, icon, icon);
        let eg = 26.0 * s;
        lay.empty_glyph = R::new(lay.empty_icon.cx() - eg * 0.5, lay.empty_icon.cy() - eg * 0.5, eg, eg);
        let ty = lay.empty_icon.b() + 10.0 * s;
        lay.empty_title = R::new(list.x, ty, list.w, et_h);
        let sy = lay.empty_title.b() + 6.0 * s;
        lay.empty_sub = R::new(list.x, sy, list.w, es_h);
        let hy = lay.empty_sub.b() + 6.0 * s;
        lay.empty_hint = R::new(list.x, hy, list.w, eh_h);
    } else {
        let rem_text_size = measure_text(hdc, fonts.remove, "移除");
        let rem_w = 8.0 * s * 2.0 + 13.0 * s + 4.0 * s + rem_text_size.0 as f32;
        let rem_h = rem_text_size.1 as f32 + 10.0 * s;
        let name_h = measure_text(hdc, fonts.row_name, "窗口").1 as f32;
        let pos_h = measure_text(hdc, fonts.row_pos, "窗口位置").1 as f32;

        for (i, e) in entries.iter().enumerate() {
            let ry = viewport_top + i as f32 * row_h - scroll;
            let row = R::new(list.x + 1.0 * s, ry, list.w - 2.0 * s, row_h);
            let avatar = R::new(list.x + 14.0 * s, ry + 10.0 * s, 36.0 * s, 36.0 * s);
            let remove = R::new(row.r() - 14.0 * s - rem_w, ry + (row_h - rem_h) * 0.5, rem_w, rem_h);
            let remove_icon = R::new(remove.x + 8.0 * s, remove.y + (rem_h - 13.0 * s) * 0.5, 13.0 * s, 13.0 * s);
            let tx = avatar.r() + 12.0 * s;
            let tw = (remove.x - 12.0 * s - tx).max(20.0 * s);
            let stack_h = name_h + 3.0 * s + pos_h;
            let ty = ry + (row_h - stack_h) * 0.5;

            let (chip_w, chip_h) = measure_text(hdc, fonts.chip, &e.exe);
            let max_pill = (tw - 8.0 * s - 20.0 * s).max(28.0 * s);
            let pill_w = (chip_w as f32 + 12.0 * s).min(max_pill);
            let pill_h = chip_h as f32 + 2.0 * s;
            let name_w = (tw - 8.0 * s - pill_w).max(20.0 * s);
            let pill = R::new(tx + name_w + 8.0 * s, ty + (name_h - pill_h) * 0.5, pill_w, pill_h);
            let pos_y = ty + name_h + 3.0 * s;
            let pos_dot = R::new(tx, pos_y + (pos_h - 6.0 * s) * 0.5, 6.0 * s, 6.0 * s);
            let pos_x = tx + 11.0 * s;
            let pos_w = (tw - 11.0 * s).max(20.0 * s);

            lay.rows.push(RowLayout {
                rect: row,
                avatar,
                name_x: tx,
                name_y: ty,
                name_w,
                name_h,
                pill,
                pos_dot,
                pos_x,
                pos_y,
                pos_w,
                pos_h,
                remove,
                remove_icon,
                remove_x: remove_icon.r() + 4.0 * s,
                remove_w: (remove.r() - 8.0 * s) - (remove_icon.r() + 4.0 * s),
                exe: e.exe.clone(),
            });
        }
    }

    let _ = elevated;
    lay
}

// ---------- 悬停与点击 ----------

#[derive(Default, Clone, Copy, PartialEq)]
struct Hover {
    min: bool,
    close: bool,
    notice_close: bool,
    add: bool,
    open: bool,
    autostart: bool,
    row: Option<usize>,
    remove: Option<usize>,
}

impl Hover {
    fn is_hand(&self) -> bool {
        self.min
            || self.close
            || self.notice_close
            || self.add
            || self.open
            || self.autostart
            || self.remove.is_some()
    }
}

#[derive(Clone, Copy)]
enum Action {
    None,
    Min,
    Hide,
    NoticeClose,
    Add,
    OpenDir,
    ToggleAutostart,
    Remove(usize),
}

fn hit_action(lay: &Layout, entries: &[AppEntry], x: f32, y: f32) -> Action {
    if lay.min_btn.contains(x, y) {
        return Action::Min;
    }
    if lay.close_btn.contains(x, y) {
        return Action::Hide;
    }
    if let Some(n) = &lay.notice {
        if n.close.contains(x, y) {
            return Action::NoticeClose;
        }
    }
    if lay.add_btn.contains(x, y) {
        return Action::Add;
    }
    if lay.open_btn.contains(x, y) {
        return Action::OpenDir;
    }
    if lay.auto_btn.contains(x, y) {
        return Action::ToggleAutostart;
    }
    if lay.list.contains(x, y) {
        for (i, row) in lay.rows.iter().enumerate() {
            if row.rect.contains(x, y) && i < entries.len() && entries[i].exe == row.exe {
                if row.remove.contains(x, y) {
                    return Action::Remove(i);
                }
                return Action::None;
            }
        }
    }
    Action::None
}

fn compute_hover(lay: &Layout, entries: &[AppEntry], x: f32, y: f32) -> Hover {
    let mut h = Hover::default();
    if lay.min_btn.contains(x, y) {
        h.min = true;
    }
    if lay.close_btn.contains(x, y) {
        h.close = true;
    }
    if let Some(n) = &lay.notice {
        if n.close.contains(x, y) {
            h.notice_close = true;
        }
    }
    if lay.add_btn.contains(x, y) {
        h.add = true;
    }
    if lay.open_btn.contains(x, y) {
        h.open = true;
    }
    if lay.auto_btn.contains(x, y) {
        h.autostart = true;
    }
    if lay.list.contains(x, y) {
        for (i, row) in lay.rows.iter().enumerate() {
            if row.rect.contains(x, y) && i < entries.len() && entries[i].exe == row.exe {
                h.row = Some(i);
                if row.remove.contains(x, y) {
                    h.remove = Some(i);
                }
                break;
            }
        }
    }
    h
}

// ---------- 离屏缓冲 ----------

struct BackBuffer {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    w: i32,
    h: i32,
}

impl BackBuffer {
    fn new() -> Self {
        let dc = unsafe { CreateCompatibleDC(null_mut()) };
        Self {
            dc,
            bmp: null_mut(),
            old: null_mut(),
            w: 0,
            h: 0,
        }
    }

    fn ensure(&mut self, w: i32, h: i32) {
        if w <= 0 || h <= 0 || (self.w == w && self.h == h && !self.bmp.is_null()) {
            return;
        }
        unsafe {
            if !self.bmp.is_null() {
                SelectObject(self.dc, self.old);
                DeleteObject(self.bmp as HGDIOBJ);
                self.bmp = null_mut();
            }
            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = w;
            bmi.bmiHeader.biHeight = -h;
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;
            let mut bits: *mut c_void = null_mut();
            let bmp = CreateDIBSection(self.dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bmp.is_null() {
                self.w = 0;
                self.h = 0;
                return;
            }
            self.old = SelectObject(self.dc, bmp as HGDIOBJ);
            self.bmp = bmp;
            self.w = w;
            self.h = h;
        }
    }
}

impl Drop for BackBuffer {
    fn drop(&mut self) {
        unsafe {
            if !self.bmp.is_null() {
                SelectObject(self.dc, self.old);
                DeleteObject(self.bmp as HGDIOBJ);
            }
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
        }
    }
}

// ---------- 应用状态 ----------

struct AppUi {
    hwnd: HWND,
    shared: Arc<Shared>,
    elevated: bool,
    exe_path: PathBuf,
    autostart_enabled: bool,
    entries: Vec<AppEntry>,
    notice: Option<Notice>,
    hover: Hover,
    layout: Layout,
    fonts: Fonts,
    scale: f32,
    back: BackBuffer,
    scroll: f32,
    max_scroll: f32,
    tray: NOTIFYICONDATAW,
    tray_added: bool,
    picker_busy: bool,
    tracking_mouse: bool,
}

impl AppUi {
    fn new(hwnd: HWND, shared: Arc<Shared>, elevated: bool, exe_path: PathBuf) -> Self {
        let scale = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
        #[cfg(debug_assertions)]
        let autostart_enabled = std::env::var_os("WINPOS_TEST_AUTOSTART").is_some();
        #[cfg(not(debug_assertions))]
        let autostart_enabled = autostart::is_enabled();
        let entries = shared.snapshot();
        let notice = if elevated {
            None
        } else {
            Some(Notice {
                kind: NoticeKind::Error,
                text: "当前以普通权限运行：无法移动以管理员身份运行的软件窗口（如 SakuraCat）。请关闭后重新打开，并在系统提示中选择“是”。".into(),
            })
        };
        Self {
            hwnd,
            shared,
            elevated,
            exe_path,
            autostart_enabled,
            entries,
            notice,
            hover: Hover::default(),
            layout: Layout::default(),
            fonts: Fonts::new(scale),
            scale,
            back: BackBuffer::new(),
            scroll: 0.0,
            max_scroll: 0.0,
            tray: unsafe { std::mem::zeroed() },
            tray_added: false,
            picker_busy: false,
            tracking_mouse: false,
        }
    }

    fn invalidate(&self) {
        unsafe {
            InvalidateRect(self.hwnd, null(), 0);
        }
    }

    fn hide_to_tray(&self) {
        sys::hide_window(self.hwnd);
        // 隐藏到托盘后释放工作集，降低后台常驻内存占用
        sys::trim_working_set();
    }

    fn refresh_from_cache(&mut self) {
        self.entries = self.shared.snapshot();
        self.invalidate();
    }

    fn set_notice(&mut self, kind: NoticeKind, text: String) {
        self.notice = Some(Notice { kind, text });
        self.invalidate();
    }

    fn add_tray(&mut self) {
        let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = self.hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = sys::load_app_icon(true);
        let tip: Vec<u16> = "窗口记忆 · 点击打开".encode_utf16().collect();
        for (i, c) in tip.iter().take(127).enumerate() {
            nid.szTip[i] = *c;
        }
        unsafe {
            Shell_NotifyIconW(NIM_ADD, &nid);
        }
        self.tray = nid;
        self.tray_added = true;
    }

    fn cleanup_tray(&mut self) {
        if self.tray_added {
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &self.tray);
            }
            self.tray_added = false;
        }
    }

    fn exit_app(&mut self) {
        self.cleanup_tray();
        unsafe {
            DestroyWindow(self.hwnd);
        }
    }

    fn apply_selected(&mut self, selected: PathBuf) {
        match store::resolve_selection(&selected) {
            Ok((name, exe, target)) => {
                let (snapshot, existed) = {
                    let mut cache = self.shared.cache.lock().unwrap();
                    let src = selected.to_string_lossy().to_string();
                    let tgt = target.to_string_lossy().to_string();
                    let existed = cache.apps.iter().any(|a| a.exe.eq_ignore_ascii_case(&exe));
                    if let Some(e) = cache.apps.iter_mut().find(|a| a.exe.eq_ignore_ascii_case(&exe)) {
                        e.name = name.clone();
                        e.source = src;
                        e.target = tgt;
                    } else {
                        cache.apps.push(AppEntry {
                            name: name.clone(),
                            exe: exe.clone(),
                            source: src,
                            target: tgt,
                            rect: None,
                            rect_dpi: None,
                        });
                    }
                    (cache.clone(), existed)
                };
                self.shared.log(&format!("add app: {name} ({exe}) <- {}", selected.display()));
                self.shared.save(&snapshot);
                self.entries = self.shared.snapshot();
                let text = if existed {
                    format!("已更新「{}」的来源地址。", name)
                } else {
                    format!("已添加「{}」：窗口打开后自动记录位置，拖动后自动保存。", name)
                };
                self.set_notice(NoticeKind::Info, text);
            }
            Err(e) => {
                self.shared.log(&format!("resolve failed: {e}"));
                self.set_notice(NoticeKind::Error, e);
            }
        }
    }

    fn remove_app(&mut self, exe: &str) {
        let removed = {
            let mut cache = self.shared.cache.lock().unwrap();
            let before = cache.apps.len();
            let name = cache
                .apps
                .iter()
                .find(|a| a.exe == exe)
                .map(|a| a.name.clone())
                .unwrap_or_else(|| exe.to_string());
            cache.apps.retain(|a| a.exe != exe);
            if cache.apps.len() == before {
                None
            } else {
                Some((cache.clone(), name))
            }
        };
        if let Some((snapshot, name)) = removed {
            self.shared.log(&format!("remove app: {exe}"));
            self.shared.save(&snapshot);
            self.entries = self.shared.snapshot();
            self.set_notice(
                NoticeKind::Info,
                format!("已移除「{}」，不再记忆它的窗口位置。", name),
            );
        }
    }

    fn toggle_autostart(&mut self) {
        if self.autostart_enabled {
            match autostart::disable() {
                Ok(()) => {
                    self.autostart_enabled = false;
                    self.shared.log("autostart disabled");
                    self.set_notice(NoticeKind::Info, "已关闭开机自启动。".into());
                }
                Err(e) => {
                    self.shared.log(&format!("autostart disable failed: {e}"));
                    self.set_notice(
                        NoticeKind::Error,
                        "关闭开机自启动失败，请确认窗口记忆以管理员身份运行后重试。".into(),
                    );
                }
            }
        } else {
            match autostart::enable(&self.exe_path) {
                Ok(()) => {
                    self.autostart_enabled = true;
                    self.shared
                        .log(&format!("autostart enabled: {}", self.exe_path.display()));
                    self.set_notice(
                        NoticeKind::Info,
                        "已开启开机自启动：登录 Windows 后会在托盘静默运行，不弹出窗口。".into(),
                    );
                }
                Err(e) => {
                    self.shared.log(&format!("autostart enable failed: {e}"));
                    let text = if self.elevated {
                        "开启开机自启动失败，请稍后重试。"
                    } else {
                        "开启开机自启动需要管理员权限：请以管理员身份重新打开窗口记忆后再试。"
                    };
                    self.set_notice(NoticeKind::Error, text.into());
                }
            }
        }
    }

    fn on_mouse_move(&mut self, lparam: LPARAM) {
        let (x, y) = lparam_xy(lparam);
        let hover = compute_hover(&self.layout, &self.entries, x, y);
        if hover != self.hover {
            self.hover = hover;
            self.invalidate();
        }
        if !self.tracking_mouse {
            self.tracking_mouse = true;
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                TrackMouseEvent(&mut tme);
            }
        }
    }

    fn on_mouse_leave(&mut self) {
        self.tracking_mouse = false;
        if self.hover != Hover::default() {
            self.hover = Hover::default();
            self.invalidate();
        }
    }

    fn on_wheel(&mut self, wparam: WPARAM, lparam: LPARAM) {
        if self.layout.max_scroll <= 0.0 {
            return;
        }
        let mut pt = POINT {
            x: (lparam & 0xFFFF) as i16 as i32,
            y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
        };
        unsafe {
            ScreenToClient(self.hwnd, &mut pt);
        }
        if !self.layout.list.contains(pt.x as f32, pt.y as f32) {
            return;
        }
        let delta = ((wparam >> 16) & 0xFFFF) as i16 as f32;
        let next = (self.scroll - delta / 120.0 * 44.0 * self.scale)
            .clamp(0.0, self.layout.max_scroll);
        if (next - self.scroll).abs() > 0.01 {
            self.scroll = next;
            self.hover = Hover::default();
            self.invalidate();
        }
    }

    // ----- 绘制：形状层 -----

    fn paint_shapes(&self, c: &Canvas) {
        let s = self.scale;
        let lay = &self.layout;
        let w = lay.win_w;
        let h = lay.win_h;
        let hover = self.hover;

        // 背景渐变
        c.fill_rect_grad(0.0, 0.0, w, h, rgb(0xF8FAFE), rgb(0xEDF2FB), 165.0);

        // 顶栏背景与分隔线
        c.fill_rect(0.0, 0.0, w, lay.header.h, rgba(0xFFFFFF, 0xCC));
        c.fill_rect(0.0, lay.header.h - 1.0, w, 1.0, rgb(0xE6ECF6));

        // 顶栏图标（阴影 + 渐变方块 + 白色窗口图形）
        let tile = lay.icon_tile;
        c.fill_round(tile.x - 2.0 * s, tile.cy() - tile.h * 0.5 - 2.0 * s, tile.w + 4.0 * s, tile.h + 4.0 * s, 11.0 * s, rgba(0x2F6BFF, 14));
        c.fill_round_grad(tile.x, tile.y, tile.w, tile.h, 9.0 * s, rgb(0x4C8DFF), rgb(0x2C5DF5), 135.0);
        draw_window_glyph(c, lay.icon_glyph, rgb(0xFFFFFF));

        // 最小化 / 关闭按钮
        if hover.min {
            c.fill_round(lay.min_btn.x, lay.min_btn.y, lay.min_btn.w, lay.min_btn.h, 8.0 * s, rgb(0xE9EEF7));
        }
        if hover.close {
            c.fill_round(lay.close_btn.x, lay.close_btn.y, lay.close_btn.w, lay.close_btn.h, 8.0 * s, rgb(0xFDE7E9));
        }
        let min_icon = R::new(lay.min_btn.cx() - 7.5 * s, lay.min_btn.cy() - 7.5 * s, 15.0 * s, 15.0 * s);
        let close_icon = R::new(lay.close_btn.cx() - 7.5 * s, lay.close_btn.cy() - 7.5 * s, 15.0 * s, 15.0 * s);
        draw_minus_icon(c, min_icon, rgb(0x5E6880));
        draw_close_icon(c, close_icon, rgb(0x5E6880));

        // 提示条
        if let (Some(n), Some(nl)) = (&self.notice, &lay.notice) {
            let (bg, border, dot) = match n.kind {
                NoticeKind::Info => (rgb(0xEEF4FF), rgb(0xD6E4FF), rgb(0x2F6BFF)),
                NoticeKind::Error => (rgb(0xFFF0F0), rgb(0xFAD4D4), rgb(0xE0484D)),
            };
            c.fill_round_border(nl.card.x, nl.card.y, nl.card.w, nl.card.h, 10.0 * s, bg, border, 1.0);
            c.dot(nl.dot.cx(), nl.dot.cy(), nl.dot.w * 0.5, dot);
            if hover.notice_close {
                c.fill_round(nl.close.x, nl.close.y, nl.close.w, nl.close.h, 6.0 * s, rgba(0x000000, 0x10));
            }
        }

        // 分区标题的小计数胶囊
        c.fill_round(lay.count_pill.x, lay.count_pill.y, lay.count_pill.w, lay.count_pill.h, lay.count_pill.h * 0.5, rgb(0xE3ECFF));

        // 列表卡片（阴影 + 白底 + 边框）
        let card = lay.list;
        c.fill_round(card.x - 1.0 * s, card.y + 2.0 * s, card.w + 2.0 * s, card.h + 2.0 * s, 16.0 * s, rgba(0x1B2B4B, 8));
        c.fill_round(card.x, card.y + 4.0 * s, card.w, card.h, 14.0 * s, rgba(0x1B2B4B, 8));
        c.fill_round_border(card.x, card.y, card.w, card.h, 14.0 * s, rgb(0xFFFFFF), rgb(0xE4EAF4), 1.0);

        if self.entries.is_empty() {
            // 空状态（图标部分）
            c.fill_ellipse(lay.empty_icon.x, lay.empty_icon.y, lay.empty_icon.w, lay.empty_icon.h, rgb(0xEAF1FF));
            draw_window_glyph(c, lay.empty_glyph, rgb(0x3B6FF6));
        } else {
            c.clip_round(card.x, card.y, card.w, card.h, 14.0 * s);
            for (i, row) in lay.rows.iter().enumerate() {
                if hover.row == Some(i) {
                    c.fill_rect(row.rect.x, row.rect.y, row.rect.w, row.rect.h, rgb(0xF8FAFE));
                }
                if i + 1 < self.entries.len() {
                    c.fill_rect(row.rect.x, row.rect.b() - 1.0, row.rect.w, 1.0, rgb(0xF0F3F9));
                }
                let (c1, c2) = avatar_colors(&row.exe);
                c.fill_round_grad(row.avatar.x, row.avatar.y, row.avatar.w, row.avatar.h, 10.0 * s, rgb(c1), rgb(c2), 135.0);
                c.fill_round(row.pill.x, row.pill.y, row.pill.w, row.pill.h, 5.0 * s, rgb(0xF0F3FA));
                let has_rect = self.entries.get(i).and_then(|e| e.rect).is_some();
                let dot_color = if has_rect { rgb(0x22B573) } else { rgb(0xF0A93B) };
                c.dot(row.pos_dot.cx(), row.pos_dot.cy(), row.pos_dot.w * 0.5, dot_color);
                if hover.remove == Some(i) {
                    c.fill_round(row.remove.x, row.remove.y, row.remove.w, row.remove.h, 7.0 * s, rgb(0xFDECEC));
                }
                let trash_color = if hover.remove == Some(i) { rgb(0xE0484D) } else { rgb(0x96A0B4) };
                draw_trash_icon(c, row.remove_icon, trash_color);
            }
            c.reset_clip();

            // 滚动条
            if lay.max_scroll > 0.0 && lay.viewport_h > 0.0 {
                let track_top = card.y + 8.0 * s;
                let track_h = (card.h - 16.0 * s).max(1.0);
                let thumb_h = (track_h * (lay.viewport_h / lay.total_h)).max(24.0 * s).min(track_h);
                let progress = lay.scroll_used / lay.max_scroll;
                let thumb_y = track_top + progress * (track_h - thumb_h);
                c.fill_round(card.r() - 11.0 * s, thumb_y, 4.0 * s, thumb_h, 2.0 * s, rgba(0x8A94A8, 110));
            }
        }

        // 底部按钮
        let add = lay.add_btn;
        c.fill_round(add.x - 1.0 * s, add.y + 3.0 * s, add.w + 2.0 * s, add.h, 11.0 * s, rgba(0x2F6BFF, 26));
        if hover.add {
            c.fill_round_grad(add.x, add.y, add.w, add.h, 10.0 * s, rgb(0x4A84FF), rgb(0x1F55E6), 180.0);
        } else {
            c.fill_round_grad(add.x, add.y, add.w, add.h, 10.0 * s, rgb(0x3E7BFF), rgb(0x2660F5), 180.0);
        }
        draw_plus_icon(c, lay.add_icon, rgb(0xFFFFFF));

        let open = lay.open_btn;
        let open_bg = if hover.open { rgb(0xF3F7FD) } else { rgb(0xFFFFFF) };
        c.fill_round_border(open.x, open.y, open.w, open.h, 10.0 * s, open_bg, rgb(0xDCE4F1), 1.0);
        draw_folder_icon(c, lay.open_icon, rgb(0x4A6FA5));

        // 开机自启动开关
        if hover.autostart {
            c.fill_round(lay.auto_btn.x, lay.auto_btn.y, lay.auto_btn.w, lay.auto_btn.h, 8.0 * s, rgb(0xF0F4FB));
        }
        let sw = lay.auto_switch;
        let track_color = if self.autostart_enabled { rgb(0x2F6BFF) } else { rgb(0xCBD5E3) };
        c.fill_round(sw.x, sw.y, sw.w, sw.h, sw.h * 0.5, track_color);
        let knob = sw.h - 4.0 * s;
        let knob_x = if self.autostart_enabled {
            sw.r() - 2.0 * s - knob
        } else {
            sw.x + 2.0 * s
        };
        c.fill_ellipse(knob_x, sw.y + 2.0 * s + 0.5 * s, knob, knob, rgba(0x000000, 28));
        c.fill_ellipse(knob_x, sw.y + 2.0 * s, knob, knob, rgb(0xFFFFFF));

        // 状态栏圆点
        c.dot(lay.status_dot.cx(), lay.status_dot.cy(), lay.status_dot.w * 0.5, rgb(0x22B573));
    }

    // ----- 绘制：文字层（GDI ClearType）-----

    fn paint_text(&self, hdc: HDC) {
        let s = self.scale;
        let lay = &self.layout;
        let fonts = &self.fonts;
        let hover = self.hover;

        unsafe {
            SetBkMode(hdc, TRANSPARENT as i32);

            // 顶栏文字
            draw_text(hdc, fonts.title, 0x1B2233, lay.title_x, lay.title_y, 400.0 * s, lay.title_h, APP_TITLE, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            draw_text(hdc, fonts.sub, 0x8A94A8, lay.title_x, lay.sub_y, 400.0 * s, lay.sub_h, "自动记住每个软件的窗口位置", DT_LEFT | DT_VCENTER | DT_SINGLELINE);

            // 提示条文字与关闭符号
            if let (Some(n), Some(nl)) = (&self.notice, &lay.notice) {
                let fg = match n.kind {
                    NoticeKind::Info => 0x2456C7,
                    NoticeKind::Error => 0xC0393E,
                };
                draw_text(hdc, fonts.notice, fg, nl.text_x, nl.text_y, nl.text_w, nl.text_h, &n.text, DT_LEFT | DT_TOP | DT_WORDBREAK);
                draw_text(hdc, fonts.notice_x, fg, nl.close.x, nl.close.y, nl.close.w, nl.close.h, "✕", DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            }

            // 分区标题
            draw_text(hdc, fonts.section, 0x4E5A72, lay.sec_title_x, lay.sec_title_y, 200.0 * s, lay.sec_title_h, "已记住的软件", DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            let count = self.entries.len().to_string();
            draw_text(hdc, fonts.count, 0x2F6BFF, lay.count_pill.x, lay.count_pill.y, lay.count_pill.w, lay.count_pill.h, &count, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            draw_text(hdc, fonts.hint, 0x96A0B4, lay.sec_hint.x, lay.sec_hint.y, lay.sec_hint.w, lay.sec_hint.h, "拖动窗口后自动保存位置", DT_RIGHT | DT_VCENTER | DT_SINGLELINE);

            // 空状态文字
            if self.entries.is_empty() {
                draw_text(hdc, fonts.empty_title, 0x2C3548, lay.empty_title.x, lay.empty_title.y, lay.empty_title.w, lay.empty_title.h, "还没有记住任何软件", DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                draw_text(hdc, fonts.empty_sub, 0x8A94A8, lay.empty_sub.x, lay.empty_sub.y, lay.empty_sub.w, lay.empty_sub.h, "点击下方「添加软件」，选择快捷方式 (.lnk) 或程序 (.exe)", DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                draw_text(hdc, fonts.empty_hint, 0xA6AFC1, lay.empty_hint.x, lay.empty_hint.y, lay.empty_hint.w, lay.empty_hint.h, "之后它每次打开都会回到你上次摆放的位置", DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            } else {
                // 列表行文字（裁剪在卡片内）
                let saved = SaveDC(hdc);
                let card = lay.list;
                IntersectClipRect(
                    hdc,
                    card.x.round() as i32,
                    card.y.round() as i32,
                    card.r().round() as i32,
                    card.b().round() as i32,
                );
                for (i, row) in lay.rows.iter().enumerate() {
                    let Some(e) = self.entries.get(i) else { continue };
                    // 首字
                    let ch = e
                        .name
                        .trim()
                        .chars()
                        .next()
                        .map(|c| c.to_uppercase().next().unwrap_or(c))
                        .unwrap_or('?')
                        .to_string();
                    draw_text(hdc, fonts.avatar, 0xFFFFFF, row.avatar.x, row.avatar.y, row.avatar.w, row.avatar.h, &ch, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                    // 名称
                    draw_text(hdc, fonts.row_name, 0x1B2233, row.name_x, row.name_y, row.name_w, row.name_h, &e.name, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
                    // exe 小标签
                    draw_text(hdc, fonts.chip, 0x7C869B, row.pill.x, row.pill.y, row.pill.w, row.pill.h, &e.exe, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
                    // 位置状态
                    let pos_text = match e.rect {
                        Some([l, t, r, b]) => format!("窗口位置  {}, {}  ·  {} × {}", l, t, r - l, b - t),
                        None => "尚未记录 · 打开一次后自动记住".to_string(),
                    };
                    draw_text(hdc, fonts.row_pos, 0x8A94A8, row.pos_x, row.pos_y, row.pos_w, row.pos_h, &pos_text, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
                    // 移除
                    let rm_color = if hover.remove == Some(i) { 0xE0484D } else { 0x96A0B4 };
                    draw_text(hdc, fonts.remove, rm_color, row.remove_x, row.remove.y, row.remove_w, row.remove.h, "移除", DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                }
                if saved != 0 {
                    RestoreDC(hdc, saved);
                }
            }

            // 底部按钮文字
            draw_text(hdc, fonts.btn, 0xFFFFFF, lay.add_text_x, lay.footer_y, lay.add_btn.r() - 18.0 * s - lay.add_text_x, lay.add_btn.h, "添加软件", DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            draw_text(hdc, fonts.btn2, 0x3F4B63, lay.open_text_x, lay.footer_y, lay.open_btn.r() - 14.0 * s - lay.open_text_x, lay.open_btn.h, "打开缓存目录", DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            draw_text(hdc, fonts.toggle, 0x4E5A72, lay.auto_label.x, lay.auto_label.y, lay.auto_label.w, lay.auto_label.h, "开机自启动", DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            draw_text(hdc, fonts.hint, 0x98A2B5, lay.footer_hint.x, lay.footer_hint.y, lay.footer_hint.w, lay.footer_hint.h, "关闭窗口后仍在托盘运行", DT_RIGHT | DT_VCENTER | DT_SINGLELINE);

            // 状态栏文字
            let cache_hint = format!("后台监听中  ·  缓存目录：{}", self.shared.cache_dir.display());
            draw_text(hdc, fonts.status, 0x96A0B4, lay.status_text.x, lay.status_text.y, lay.status_text.w, lay.status_text.h, &cache_hint, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        }
    }

    fn paint(&mut self) {
        unsafe {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            if hdc.is_null() {
                return;
            }
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(self.hwnd, &mut rc);
            let w = (rc.right - rc.left) as f32;
            let h = (rc.bottom - rc.top) as f32;
            let scale = GetDpiForWindow(self.hwnd) as f32 / 96.0;
            if (scale - self.scale).abs() > 0.001 {
                self.scale = scale;
                self.fonts = Fonts::new(scale);
            }
            self.back.ensure(w as i32, h as i32);
            if !self.back.dc.is_null() && w > 10.0 && h > 10.0 {
                let mem = self.back.dc;
                let lay = compute_layout(
                    mem,
                    &self.fonts,
                    w,
                    h,
                    self.scale,
                    &self.entries,
                    self.notice.as_ref(),
                    self.scroll,
                    self.elevated,
                );
                self.scroll = lay.scroll_used;
                self.max_scroll = lay.max_scroll;
                self.layout = lay;
                {
                    let canvas = Canvas::new(mem);
                    self.paint_shapes(&canvas);
                }
                self.paint_text(mem);
                BitBlt(hdc, 0, 0, w as i32, h as i32, mem, 0, 0, SRCCOPY);
            }
            EndPaint(self.hwnd, &mut ps);
        }
    }
}

impl Drop for AppUi {
    fn drop(&mut self) {
        self.cleanup_tray();
    }
}

// ---------- GDI 文字辅助 ----------

fn gdi_color(hex: u32) -> windows_sys::Win32::Foundation::COLORREF {
    let r = hex & 0xFF;
    let g = (hex >> 8) & 0xFF;
    let b = (hex >> 16) & 0xFF;
    r | (g << 8) | (b << 16)
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_text(
    hdc: HDC,
    font: HFONT,
    color_hex: u32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    text: &str,
    flags: u32,
) {
    if text.is_empty() || w <= 0.0 || h <= 0.0 {
        return;
    }
    let mut wtext: Vec<u16> = text.encode_utf16().collect();
    let old = SelectObject(hdc, font as HGDIOBJ);
    SetTextColor(hdc, gdi_color(color_hex));
    let mut rc = RECT {
        left: x.round() as i32,
        top: y.round() as i32,
        right: (x + w).round() as i32,
        bottom: (y + h).round() as i32,
    };
    DrawTextW(hdc, wtext.as_mut_ptr(), wtext.len() as i32, &mut rc, flags | DT_NOPREFIX);
    SelectObject(hdc, old);
}

// ---------- Win32 窗口过程 ----------

fn lparam_xy(lparam: LPARAM) -> (f32, f32) {
    let x = (lparam & 0xFFFF) as i16 as f32;
    let y = ((lparam >> 16) & 0xFFFF) as i16 as f32;
    (x, y)
}

unsafe fn with_app<R>(hwnd: HWND, f: impl FnOnce(&mut AppUi) -> R) -> Option<R> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppUi;
    if ptr.is_null() {
        None
    } else {
        Some(f(&mut *ptr))
    }
}

unsafe fn show_tray_menu(hwnd: HWND) -> usize {
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return 0;
    }
    let s1: Vec<u16> = "打开主界面".encode_utf16().chain(std::iter::once(0)).collect();
    let s2: Vec<u16> = "退出".encode_utf16().chain(std::iter::once(0)).collect();
    AppendMenuW(menu, MF_STRING, CMD_TRAY_SHOW, s1.as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    AppendMenuW(menu, MF_STRING, CMD_TRAY_QUIT, s2.as_ptr());
    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
        pt.x,
        pt.y,
        0,
        hwnd,
        null(),
    );
    DestroyMenu(menu);
    PostMessageW(hwnd, WM_NULL, 0, 0);
    cmd as usize
}

fn handle_tray(hwnd: HWND, lparam: LPARAM) {
    let ev = lparam as u32;
    match ev {
        WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
            sys::show_window(hwnd);
            unsafe {
                with_app(hwnd, |a| a.refresh_from_cache());
            }
        }
        WM_RBUTTONUP | WM_CONTEXTMENU => {
            let cmd = unsafe { show_tray_menu(hwnd) };
            match cmd {
                CMD_TRAY_SHOW => {
                    sys::show_window(hwnd);
                    unsafe {
                        with_app(hwnd, |a| a.refresh_from_cache());
                    }
                }
                CMD_TRAY_QUIT => unsafe {
                    with_app(hwnd, |a| a.exit_app());
                },
                _ => {}
            }
        }
        _ => {}
    }
}

fn do_add(hwnd: HWND) {
    let busy = unsafe {
        with_app(hwnd, |a| {
            if a.picker_busy {
                true
            } else {
                a.picker_busy = true;
                false
            }
        })
        .unwrap_or(true)
    };
    if busy {
        return;
    }
    let picked = unsafe { sys::pick_file(hwnd) };
    unsafe {
        with_app(hwnd, |a| {
            a.picker_busy = false;
            if let Some(path) = picked {
                a.apply_selected(path);
            }
        });
    }
}

fn on_click(hwnd: HWND, lparam: LPARAM) {
    let (x, y) = lparam_xy(lparam);
    let action = unsafe {
        with_app(hwnd, |a| hit_action(&a.layout, &a.entries, x, y)).unwrap_or(Action::None)
    };
    match action {
        Action::None => {}
        Action::Min => unsafe {
            ShowWindow(hwnd, windows_sys::Win32::UI::WindowsAndMessaging::SW_MINIMIZE);
        },
        Action::Hide => unsafe {
            with_app(hwnd, |a| a.hide_to_tray());
        },
        Action::NoticeClose => unsafe {
            with_app(hwnd, |a| {
                a.notice = None;
                a.invalidate();
            });
        },
        Action::Add => do_add(hwnd),
        Action::OpenDir => unsafe {
            with_app(hwnd, |a| store::open_folder(&a.shared.cache_dir));
        },
        Action::ToggleAutostart => unsafe {
            with_app(hwnd, |a| a.toggle_autostart());
        },
        Action::Remove(i) => unsafe {
            let exe = with_app(hwnd, |a| {
                a.entries.get(i).map(|e| e.exe.clone())
            })
            .flatten();
            if let Some(exe) = exe {
                with_app(hwnd, |a| a.remove_app(&exe));
            }
        },
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCCALCSIZE => {
            if wparam != 0 {
                return 0;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_NCPAINT => {
            // 客户区经 WM_NCCALCSIZE 已覆盖整个窗口，默认处理会把经典 GDI 边框
            // 直接画在窗口边缘上，这里直接吞掉
            0
        }
        WM_NCACTIVATE => {
            // lParam = -1：激活状态切换（失焦/点回窗口）时不重绘非客户区，
            // 否则系统会在边缘画一圈边框，拖动时残留成一圈“多余的边框”
            DefWindowProcW(hwnd, msg, wparam, -1)
        }
        WM_NCHITTEST => {
            let mut pt = POINT {
                x: (lparam & 0xFFFF) as i16 as i32,
                y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
            };
            ScreenToClient(hwnd, &mut pt);
            let result = with_app(hwnd, |a| {
                let x = pt.x as f32;
                let y = pt.y as f32;
                if a.layout.min_btn.contains(x, y) || a.layout.close_btn.contains(x, y) {
                    HTCLIENT as LRESULT
                } else if a.layout.header.contains(x, y) {
                    HTCAPTION as LRESULT
                } else {
                    HTCLIENT as LRESULT
                }
            });
            result.unwrap_or(DefWindowProcW(hwnd, msg, wparam, lparam))
        }
        WM_SETCURSOR => {
            if (lparam & 0xFFFF) as u32 == HTCLIENT {
                let hand = with_app(hwnd, |a| a.hover.is_hand()).unwrap_or(false);
                let cursor = LoadCursorW(null_mut(), if hand { IDC_HAND } else { IDC_ARROW });
                SetCursor(cursor);
                return 1;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            with_app(hwnd, |a| a.on_mouse_move(lparam));
            0
        }
        WM_MOUSELEAVE => {
            with_app(hwnd, |a| a.on_mouse_leave());
            0
        }
        WM_LBUTTONUP => {
            on_click(hwnd, lparam);
            0
        }
        WM_MOUSEWHEEL => {
            with_app(hwnd, |a| a.on_wheel(wparam, lparam));
            0
        }
        WM_CLOSE => {
            // 关闭窗口只隐藏到托盘，继续后台记忆
            with_app(hwnd, |a| a.hide_to_tray());
            0
        }
        WM_TRAY => {
            handle_tray(hwnd, lparam);
            0
        }
        WM_REFRESH => {
            with_app(hwnd, |a| a.refresh_from_cache());
            0
        }
        WM_DPICHANGED => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppUi;
            if !ptr.is_null() && lparam != 0 {
                let suggested = &*(lparam as *const RECT);
                let dpi = (wparam & 0xFFFF) as f32;
                let scale = dpi / 96.0;
                let w = (WIN_W_LOGICAL * scale).round() as i32;
                let h = (WIN_H_LOGICAL * scale).round() as i32;
                let app = &mut *ptr;
                app.scale = scale;
                app.fonts = Fonts::new(scale);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    suggested.left,
                    suggested.top,
                    w,
                    h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                app.invalidate();
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            with_app(hwnd, |a| a.paint());
            0
        }
        WM_DESTROY => {
            with_app(hwnd, |a| a.cleanup_tray());
            PostQuitMessage(0);
            0
        }
        WM_SYSCOMMAND => {
            if (wparam & 0xFFF0) == 0xF060 {
                // SC_CLOSE：和点关闭按钮一致，隐藏到托盘
                with_app(hwnd, |a| a.hide_to_tray());
                return 0;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------- 入口 ----------

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn main() {
    sys::enable_dpi_awareness();
    let silent = std::env::args().any(|a| a == "--silent");

    // 单实例：已有窗口（包括隐藏在托盘的）就把它叫出来
    // debug 版跳过，方便本地测试不影响正在运行的正式实例
    #[cfg(not(debug_assertions))]
    {
        let existing = sys::find_window_by_title(APP_TITLE);
        if !existing.is_null() {
            // 静默启动（开机自启/唤醒后的重复触发）：已有实例在跑就直接退出，
            // 保持后台安静，不把旧实例的窗口弹出来
            if !silent {
                sys::show_window(existing);
                if !sys::is_elevated() {
                    std::thread::sleep(Duration::from_millis(200));
                    if sys::is_window_hidden_or_iconic(existing) && sys::try_elevate(false) {
                        return;
                    }
                }
            }
            return;
        }
    }

    // 以管理员身份运行的软件（如 SakuraCat）的窗口受 UIPI 保护，普通权限进程无法移动它。
    // release 版启动时主动请求提权（UAC 提示）；用户取消则以普通权限继续，并在界面中提示。
    // debug 版不提权，便于本地测试。
    #[cfg(not(debug_assertions))]
    {
        let relaunched = std::env::args().any(|a| a == "--elevated");
        if !relaunched && !sys::is_elevated() && sys::try_elevate(silent) {
            return;
        }
    }
    let elevated = sys::is_elevated();

    let _gdiplus = GdiPlus::new();

    let exe_path = std::env::current_exe().unwrap_or_else(|_| "窗口记忆.exe".into());
    let exe_dir = exe_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| ".".into());
    let cache_dir = exe_dir.join("cache");
    let cache_path = cache_dir.join("windows.json");
    let log_path = cache_dir.join("winpos.log");
    let shared = Shared::new(cache_dir, cache_path, log_path);
    shared.log(match (elevated, silent) {
        (true, true) => "app started (elevated, silent)",
        (false, true) => "app started (standard, silent)",
        (true, false) => "app started (elevated)",
        (false, false) => "app started (standard)",
    });

    unsafe {
        let hinst = GetModuleHandleW(null());
        let class_name = wide(WINDOW_CLASS);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            hIcon: sys::load_app_icon(false),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: sys::load_app_icon(true),
            ..std::mem::zeroed()
        };
        RegisterClassExW(&wc);

        let title = wide(APP_TITLE);
        let style = WS_POPUP | WS_THICKFRAME | WS_MINIMIZEBOX | WS_SYSMENU;
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            style,
            0,
            0,
            620,
            620,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if hwnd.is_null() {
            return;
        }
        sys::set_rounded_corners(hwnd);
        sys::set_window_icon(hwnd);

        // 按当前显示器 DPI 计算逻辑尺寸并居中到主显示器工作区
        let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
        let win_w = (WIN_W_LOGICAL * scale).round() as i32;
        let win_h = (WIN_H_LOGICAL * scale).round() as i32;
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(mon, &mut mi);
        let x = mi.rcWork.left + ((mi.rcWork.right - mi.rcWork.left) - win_w) / 2;
        let y = mi.rcWork.top + ((mi.rcWork.bottom - mi.rcWork.top) - win_h) / 2;
        SetWindowPos(hwnd, null_mut(), x, y, win_w, win_h, SWP_NOZORDER | SWP_NOACTIVATE);

        let app = Box::into_raw(Box::new(AppUi::new(
            hwnd,
            shared.clone(),
            elevated,
            exe_path.clone(),
        )));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, app as isize);
        // 仅调试版：启动时模拟“已选中文件”，用于自动化验证添加流程
        #[cfg(debug_assertions)]
        if let Some(path) = std::env::var_os("WINPOS_TEST_ADD") {
            with_app(hwnd, |a| a.apply_selected(PathBuf::from(path)));
        }
        with_app(hwnd, |a| a.add_tray());
        shared.set_ui_hwnd(hwnd as isize);

        watcher::spawn(shared.clone());

        if silent {
            // 开机自启动：只驻留托盘并开始监听窗口，不显示主界面
            sys::trim_working_set();
        } else {
            ShowWindow(hwnd, SW_SHOW);
            UpdateWindow(hwnd);
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // 退出后释放界面资源
        drop(Box::from_raw(app));
    }
}
