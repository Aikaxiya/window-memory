//! 后台监控线程：监听缓存里配置的进程，窗口出现时立即恢复到上次位置，拖动后自动保存。
//!
//! 为了消除“窗口先居中显示再跳到记忆位置”的闪烁，这里不单纯靠轮询：
//! 用 SetWinEventHook 监听目标进程顶层窗口的显示/移动/隐藏事件，
//! 一有变化立即扫描并恢复（毫秒级）；同时保留较短间隔的轮询作为兜底。
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EnumWindows, GetGUIThreadInfo, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextLengthW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed,
    MsgWaitForMultipleObjects, PeekMessageW, SetWindowPos, TranslateMessage, EVENT_OBJECT_HIDE,
    EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW, GUI_INMOVESIZE, GUITHREADINFO, GWL_EXSTYLE,
    MSG, OBJID_WINDOW, PM_REMOVE, QS_ALLINPUT, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_EX_TOOLWINDOW,
};

use crate::store::{AppEntry, Shared};

/// 兜底轮询间隔（正常情况下事件驱动，毫秒级响应）
const POLL: Duration = Duration::from_millis(100);
const ENFORCE: Duration = Duration::from_millis(3000);
const SETTLE: Duration = Duration::from_millis(800);

thread_local! {
    /// 目标进程窗口发生了 显示/移动/隐藏 事件
    static WAKE: Cell<bool> = Cell::new(false);
    /// 当前需要关注的 exe 名（小写）
    static TARGET_EXES: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

struct AppState {
    hwnd: isize,
    enforce_until: Instant,
    last_rect: Option<[i32; 4]>,
    /// 与 last_rect 配套记录的窗口 DPI（窗口隐藏后句柄失效，供隐藏时保存用）
    last_dpi: Option<u32>,
    stable_since: Instant,
    /// 窗口刚出现时的位置（通常是程序自己居中后的位置）
    appear_rect: [i32; 4],
    /// 移动窗口失败（通常是目标程序以管理员身份运行，被 UIPI 拦截）
    move_blocked: bool,
    /// 校正节流：避免用户拖动或窗口拒绝移动时事件驱动循环在同一时刻疯狂重试
    retry_after: Instant,
    retries: u32,
}

struct ScanCtx {
    targets: HashSet<String>,
    found: HashMap<String, (isize, [i32; 4], i64)>,
    exe_cache: HashMap<u32, Option<String>>,
}

pub fn spawn(shared: Arc<Shared>) {
    std::thread::spawn(move || run(shared));
}

fn run(shared: Arc<Shared>) {
    let mut states: HashMap<String, AppState> = HashMap::new();

    // 监听：窗口显示/隐藏 + 位置变化（不区分进程，回调里再按目标 exe 过滤）
    let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
    let hooks = unsafe {
        [
            SetWinEventHook(
                EVENT_OBJECT_SHOW,
                EVENT_OBJECT_HIDE,
                std::ptr::null_mut(),
                Some(win_event_proc),
                0,
                0,
                flags,
            ),
            SetWinEventHook(
                EVENT_OBJECT_LOCATIONCHANGE,
                EVENT_OBJECT_LOCATIONCHANGE,
                std::ptr::null_mut(),
                Some(win_event_proc),
                0,
                0,
                flags,
            ),
        ]
    };

    loop {
        // 刷新目标 exe 列表供事件回调快速过滤
        let entries: Vec<AppEntry> = shared.snapshot();
        let targets: HashSet<String> = entries
            .iter()
            .map(|e| e.exe.to_ascii_lowercase())
            .collect();
        TARGET_EXES.with(|t| *t.borrow_mut() = targets.clone());

        let found = scan(&targets);
        states.retain(|exe, _| targets.contains(exe));

        for entry in &entries {
            let exe = entry.exe.to_ascii_lowercase();
            let cur = found.get(&exe).copied();
            let now = Instant::now();
            let prev = states.remove(&exe);

            match cur {
                None => {
                    // 窗口被最小化/隐藏/关闭
                    if let Some(st) = prev {
                        flush(&shared, &exe, entry, &st);
                        shared.log(&format!("window hidden/closed: {exe}"));
                    }
                }
                Some((hwnd, rect)) => match prev {
                    Some(mut st) if st.hwnd == hwnd => {
                        // 同一个窗口，继续跟踪 / 校正
                        let saved = entry.rect;
                        let dpi = window_dpi(hwnd);
                        let zoomed = is_zoomed(hwnd);
                        if now < st.enforce_until && saved.is_some() {
                            if !zoomed {
                                if user_is_moving(hwnd) {
                                    // 用户正在拖动窗口：停止强制拉回，松手后按新位置保存
                                    st.enforce_until = now;
                                } else if let Some(target) =
                                    clamp_rect(rescale_rect(saved.unwrap(), entry.rect_dpi, dpi))
                                {
                                    if rect == target {
                                        st.move_blocked = false;
                                        st.last_rect = Some(target);
                                        st.last_dpi = dpi;
                                        st.retries = 0;
                                    } else if st.retries >= 6 {
                                        // 多次尝试仍对不齐（如窗口有最小尺寸限制），放弃本次校正
                                        st.enforce_until = now;
                                    } else if now >= st.retry_after {
                                        st.retries += 1;
                                        st.retry_after = now + Duration::from_millis(60);
                                        try_move(&shared, &exe, hwnd, target, &mut st, true);
                                    }
                                }
                            }
                        } else if !zoomed {
                            if st.last_rect != Some(rect) {
                                st.last_rect = Some(rect);
                                st.last_dpi = dpi;
                                st.stable_since = now;
                            } else if saved != Some(rect)
                                && now.duration_since(st.stable_since) >= SETTLE
                            {
                                // 不要把“刚出现时的位置”保存成用户位置：
                                // 那通常是程序自己居中，或者我们恢复失败（如权限不足）后的结果。
                                let looks_like_appear = saved.is_some()
                                    && rect == st.appear_rect
                                    && saved != Some(st.appear_rect);
                                if !looks_like_appear {
                                    if update_rect(&shared, &exe, rect, dpi) {
                                        shared.log(&format!(
                                            "saved {exe} -> {rect:?} dpi={dpi:?}"
                                        ));
                                    }
                                }
                            }
                        }
                        states.insert(exe, st);
                    }
                    other => {
                        // 主窗口刚出现，或换成了另一个窗口
                        if let Some(st) = other {
                            flush(&shared, &exe, entry, &st);
                        }
                        states.insert(exe.clone(), on_appear(&shared, &exe, entry, hwnd, rect, now));
                    }
                },
            }
        }

        // 等待：目标窗口有事件立即醒来，否则最多等 POLL 作为兜底
        let deadline = Instant::now() + POLL;
        loop {
            // 排空本线程消息队列，WinEvent 回调会在其中触发并把 WAKE 置位
            pump_messages();
            if WAKE.with(|w| w.replace(false)) {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let wait_ms = (deadline - now).as_millis().clamp(1, 100) as u32;
            unsafe {
                MsgWaitForMultipleObjects(0, std::ptr::null(), 0, wait_ms, QS_ALLINPUT);
            }
        }
        let _ = (&hooks[0], &hooks[1]);
    }
}

fn pump_messages() {
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// WinEvent 回调：只关心目标进程的顶层窗口
unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread_id: u32,
    _time: u32,
) {
    if hwnd.is_null() || id_object != OBJID_WINDOW || id_child != 0 {
        return;
    }
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == 0 {
        return;
    }
    let Some(exe) = process_exe_name(pid) else {
        return;
    };
    let is_target = TARGET_EXES.with(|t| t.borrow().contains(&exe));
    if is_target {
        WAKE.with(|w| w.set(true));
    }
}

fn on_appear(
    shared: &Arc<Shared>,
    exe: &str,
    entry: &AppEntry,
    hwnd: isize,
    rect: [i32; 4],
    now: Instant,
) -> AppState {
    let zoomed = is_zoomed(hwnd);
    let dpi = window_dpi(hwnd);
    let mut st = AppState {
        hwnd,
        enforce_until: now,
        last_rect: if zoomed { None } else { Some(rect) },
        last_dpi: dpi,
        stable_since: now,
        appear_rect: rect,
        move_blocked: false,
        retry_after: now,
        retries: 0,
    };
    match entry.rect {
        Some(saved) => {
            shared.log(&format!(
                "window appeared: {exe} hwnd={hwnd:#x} rect={rect:?} dpi={dpi:?} saved={saved:?} saved_dpi={:?}",
                entry.rect_dpi
            ));
            if !zoomed {
                if let Some(target) = clamp_rect(rescale_rect(saved, entry.rect_dpi, dpi)) {
                    if rect != target {
                        if try_move(shared, exe, hwnd, target, &mut st, false) {
                            shared.log(&format!("restore {exe} -> {target:?}"));
                        }
                    } else {
                        st.last_rect = Some(target);
                    }
                }
            }
            st.enforce_until = now + ENFORCE;
        }
        None => {
            if !zoomed {
                if update_rect(shared, exe, rect, dpi) {
                    shared.log(&format!("record initial position {exe} -> {rect:?} dpi={dpi:?}"));
                }
            }
        }
    }
    st
}

/// 尝试移动窗口；失败时记录一次错误（例如目标窗口以管理员身份运行，被 UIPI 拦截）
fn try_move(
    shared: &Arc<Shared>,
    exe: &str,
    hwnd: isize,
    target: [i32; 4],
    st: &mut AppState,
    is_retry: bool,
) -> bool {
    if move_window(hwnd, target) {
        st.move_blocked = false;
        st.last_rect = Some(target);
        st.last_dpi = window_dpi(hwnd);
        if is_retry {
            shared.log(&format!("re-apply {exe} -> {target:?}"));
        }
        true
    } else {
        if !st.move_blocked {
            st.move_blocked = true;
            let err = unsafe { GetLastError() };
            shared.log(&format!(
                "move failed {exe} -> {target:?} (Win32 error {err}); 目标程序可能以管理员身份运行，需要以管理员身份运行本程序"
            ));
        }
        false
    }
}

fn flush(shared: &Arc<Shared>, exe: &str, entry: &AppEntry, st: &AppState) {
    if let Some(last) = st.last_rect {
        if entry.rect == Some(last) {
            return;
        }
        // 恢复未成功（或未移动过）时，不要把刚出现的位置覆盖成用户位置
        if entry.rect.is_some() && last == st.appear_rect && entry.rect != Some(last) {
            return;
        }
        if update_rect(shared, exe, last, st.last_dpi) {
            shared.log(&format!("save on hide/close {exe} -> {last:?}"));
        }
    }
}

fn update_rect(shared: &Arc<Shared>, exe: &str, rect: [i32; 4], dpi: Option<u32>) -> bool {
    let snapshot = {
        let mut cache = shared.cache.lock().unwrap();
        let Some(a) = cache.apps.iter_mut().find(|a| a.exe.eq_ignore_ascii_case(exe)) else {
            return false;
        };
        if a.rect == Some(rect) && (dpi.is_none() || a.rect_dpi == dpi) {
            return false;
        }
        a.rect = Some(rect);
        if dpi.is_some() {
            a.rect_dpi = dpi;
        }
        cache.clone()
    };
    shared.save(&snapshot);
    true
}

fn scan(targets: &HashSet<String>) -> HashMap<String, (isize, [i32; 4])> {
    if targets.is_empty() {
        return HashMap::new();
    }
    let mut ctx = ScanCtx {
        targets: targets.clone(),
        found: HashMap::new(),
        exe_cache: HashMap::new(),
    };
    unsafe {
        EnumWindows(Some(enum_proc), &mut ctx as *mut ScanCtx as LPARAM);
    }
    ctx.found
        .into_iter()
        .map(|(k, (hwnd, rect, _))| (k, (hwnd, rect)))
        .collect()
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
    let ctx = &mut *(lparam as *mut ScanCtx);
    if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
        return 1;
    }
    if (GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & (WS_EX_TOOLWINDOW as isize)) != 0 {
        return 1;
    }
    if GetWindowTextLengthW(hwnd) <= 0 {
        return 1;
    }
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == 0 {
        return 1;
    }
    let exe = match ctx.exe_cache.get(&pid) {
        Some(v) => v.clone(),
        None => {
            let v = process_exe_name(pid);
            ctx.exe_cache.insert(pid, v.clone());
            v
        }
    };
    let Some(exe) = exe else { return 1 };
    if !ctx.targets.contains(&exe) {
        return 1;
    }
    let mut rc: RECT = std::mem::zeroed();
    if GetWindowRect(hwnd, &mut rc) == 0 {
        return 1;
    }
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w < 60 || h < 60 {
        return 1;
    }
    let area = w as i64 * h as i64;
    if ctx.found.get(&exe).map_or(true, |p| area > p.2) {
        ctx.found
            .insert(exe, (hwnd as isize, [rc.left, rc.top, rc.right, rc.bottom], area));
    }
    1
}

fn process_exe_name(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut len: u32 = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        if ok == 0 || len == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit(|c| c == '\\' || c == '/')
            .next()
            .map(|s| s.to_ascii_lowercase())
    }
}

fn is_zoomed(hwnd: isize) -> bool {
    unsafe { IsZoomed(hwnd as HWND) != 0 }
}

/// 目标窗口当前生效的 DPI（96 = 100% 缩放）；句柄无效时返回 None。
/// 对 PMv2 窗口是所在显示器的 DPI，对 DPI-unaware 窗口是系统 DPI——
/// 恰好就是 Windows 用来决定该窗口物理尺寸的那个比例。
fn window_dpi(hwnd: isize) -> Option<u32> {
    let dpi = unsafe { GetDpiForWindow(hwnd as HWND) };
    if dpi == 0 {
        None
    } else {
        Some(dpi)
    }
}

/// 保存与恢复时的缩放比例（DPI）不同时，按比例缩放宽高（Windows 对跨 DPI
/// 窗口也是按这个比例给 WM_DPICHANGED 的建议矩形）。位置不动，越界由 clamp 兜底。
fn rescale_rect(saved: [i32; 4], saved_dpi: Option<u32>, cur_dpi: Option<u32>) -> [i32; 4] {
    let (Some(sd), Some(cd)) = (saved_dpi, cur_dpi) else {
        return saved;
    };
    if sd == 0 || sd == cd {
        return saved;
    }
    let ratio = cd as f32 / sd as f32;
    let w = (((saved[2] - saved[0]) as f32) * ratio).round() as i32;
    let h = (((saved[3] - saved[1]) as f32) * ratio).round() as i32;
    if w < 60 || h < 60 {
        return saved;
    }
    [saved[0], saved[1], saved[0] + w, saved[1] + h]
}

/// 目标窗口是否正处于用户拖动/缩放循环中（此时不应把它拉回记忆位置）
fn user_is_moving(hwnd: isize) -> bool {
    unsafe {
        let mut pid: u32 = 0;
        let tid = GetWindowThreadProcessId(hwnd as HWND, &mut pid);
        if tid == 0 {
            return false;
        }
        let mut gti: GUITHREADINFO = std::mem::zeroed();
        gti.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
        if GetGUIThreadInfo(tid, &mut gti) == 0 {
            return false;
        }
        (gti.flags & GUI_INMOVESIZE) != 0
    }
}

/// 同步移动窗口并返回是否成功（失败时可通过 GetLastError 得到原因，如 ERROR_ACCESS_DENIED）
fn move_window(hwnd: isize, rect: [i32; 4]) -> bool {
    // 仅调试版：用于模拟高权限窗口无法被普通权限移动的场景（验证不会被居中位置覆盖）
    #[cfg(debug_assertions)]
    if std::env::var_os("WINPOS_TEST_FAIL_MOVE").is_some() {
        unsafe {
            windows_sys::Win32::Foundation::SetLastError(5);
        }
        return false;
    }
    unsafe {
        SetWindowPos(
            hwnd as HWND,
            std::ptr::null_mut(),
            rect[0],
            rect[1],
            rect[2] - rect[0],
            rect[3] - rect[1],
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        ) != 0
    }
}

/// 保存的坐标完全不在任何屏幕内（如副屏被拔掉）时，拉回最近的显示器工作区
fn clamp_rect(rect: [i32; 4]) -> Option<[i32; 4]> {
    let (l, t, r, b) = (rect[0], rect[1], rect[2], rect[3]);
    if r <= l || b <= t {
        return None;
    }
    unsafe {
        let rc = RECT {
            left: l,
            top: t,
            right: r,
            bottom: b,
        };
        if !MonitorFromRect(&rc, MONITOR_DEFAULTTONULL).is_null() {
            return Some(rect);
        }
        let mon = MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST);
        if mon.is_null() {
            return Some(rect);
        }
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi) == 0 {
            return Some(rect);
        }
        let w = r - l;
        let h = b - t;
        let max_l = (mi.rcWork.right - w).max(mi.rcWork.left);
        let max_t = (mi.rcWork.bottom - h).max(mi.rcWork.top);
        let nl = l.max(mi.rcWork.left).min(max_l);
        let nt = t.max(mi.rcWork.top).min(max_t);
        Some([nl, nt, nl + w, nt + h])
    }
}
