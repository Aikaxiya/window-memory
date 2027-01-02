//! 缓存与公共状态：cache/windows.json 的读写、快捷方式解析、日志。
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

/// 后台保存位置后通知主窗口刷新列表（WM_APP + 2）
pub const WM_REFRESH: u32 = 0x8002;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AppEntry {
    /// 显示名称：快捷方式名或 exe 文件名（不含 .exe）
    pub name: String,
    /// 进程可执行文件名，小写，例如 com.sakuracat.app.exe
    pub exe: String,
    /// 用户选择的源地址（.lnk 或 .exe 的完整路径）
    #[serde(default)]
    pub source: String,
    /// 解析后的真实 exe 完整路径
    #[serde(default)]
    pub target: String,
    /// 记住的窗口外框坐标 [left, top, right, bottom]（物理像素），None 表示尚未记录
    #[serde(default)]
    pub rect: Option<[i32; 4]>,
    /// 保存 rect 时目标窗口的 DPI（GetDpiForWindow，96 = 100% 缩放）。
    /// 恢复时若当前 DPI 不同，按比例缩放宽高，避免跨缩放比例的屏幕上窗口大小错误。
    #[serde(default)]
    pub rect_dpi: Option<u32>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Cache {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub apps: Vec<AppEntry>,
}

/// 全局共享状态：UI 线程和后台监控线程都会访问
pub struct Shared {
    pub cache_dir: PathBuf,
    pub cache_path: PathBuf,
    pub log_path: PathBuf,
    pub cache: Mutex<Cache>,
    /// 每次保存后自增，UI 靠它感知后台保存的位置变化
    pub revision: AtomicU64,
    /// 主窗口句柄：保存后 PostMessage 通知界面刷新（0 表示界面尚未创建）
    pub ui_hwnd: AtomicIsize,
    start: Instant,
}

impl Shared {
    pub fn new(cache_dir: PathBuf, cache_path: PathBuf, log_path: PathBuf) -> Arc<Self> {
        let _ = fs::create_dir_all(&cache_dir);
        let cache = load_cache(&cache_path, &log_path);
        Arc::new(Self {
            cache_dir,
            cache_path,
            log_path,
            cache: Mutex::new(cache),
            revision: AtomicU64::new(0),
            ui_hwnd: AtomicIsize::new(0),
            start: Instant::now(),
        })
    }

    pub fn snapshot(&self) -> Vec<AppEntry> {
        self.cache.lock().unwrap().apps.clone()
    }

    pub fn set_ui_hwnd(&self, hwnd: isize) {
        self.ui_hwnd.store(hwnd, Ordering::Relaxed);
    }

    /// 把快照写入 cache/windows.json，并通知 UI 刷新列表
    pub fn save(&self, cache: &Cache) {
        if let Err(e) = write_cache(&self.cache_path, cache) {
            self.log(&format!("save cache failed: {e}"));
        }
        self.revision.fetch_add(1, Ordering::Relaxed);
        let hwnd = self.ui_hwnd.load(Ordering::Relaxed);
        if hwnd != 0 {
            unsafe {
                PostMessageW(hwnd as HWND, WM_REFRESH, 0, 0);
            }
        }
    }

    pub fn log(&self, msg: &str) {
        let _ = fs::create_dir_all(&self.cache_dir);
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&self.log_path) {
            // 带绝对时间，方便跨多次启动排查问题
            let mut st = unsafe { std::mem::zeroed() };
            unsafe {
                GetLocalTime(&mut st);
            }            let _ = writeln!(
                f,
                "[{:04}-{:02}-{:02} {:02}:{:02}:{:02}] [{:>8.2}s] {}",
                st.wYear,
                st.wMonth,
                st.wDay,
                st.wHour,
                st.wMinute,
                st.wSecond,
                self.start.elapsed().as_secs_f32(),
                msg
            );
        }
    }
}

fn load_cache(path: &Path, log_path: &Path) -> Cache {
    let mut cache = if path.exists() {
        match fs::read_to_string(path)
            .map_err(|e| e.to_string())
            .and_then(|s| serde_json::from_str::<Cache>(&s).map_err(|e| e.to_string()))
        {
            Ok(c) => c,
            Err(e) => {
                let bak = path.with_extension("json.broken");
                let _ = fs::rename(path, &bak);
                let _ = fs::create_dir_all(log_path.parent().unwrap_or(Path::new(".")));
                if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
                    let _ = writeln!(f, "cache parse error: {e}; moved to {}", bak.display());
                }
                Cache::default()
            }
        }
    } else {
        Cache::default()
    };
    cache.version = 1;
    for a in cache.apps.iter_mut() {
        a.exe = a.exe.to_ascii_lowercase();
    }
    cache
}

fn write_cache(path: &Path, cache: &Cache) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    let mut c = cache.clone();
    c.version = 1;
    let data = serde_json::to_string_pretty(&c)?;
    fs::write(&tmp, data)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// 解析用户选择的 .lnk / .exe，返回 (显示名, exe 文件名, 真实 exe 路径)
pub fn resolve_selection(source: &Path) -> Result<(String, String, PathBuf), String> {
    let ext = source
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let target = match ext.as_str() {
        "exe" => source.to_path_buf(),
        "lnk" => resolve_shortcut(source)?,
        _ => return Err("请选择 .lnk 快捷方式或 .exe 程序。".into()),
    };
    if !target.exists() {
        return Err(format!("目标程序不存在：\n{}", target.display()));
    }
    let exe = target
        .file_name()
        .ok_or_else(|| "无法获取程序文件名".to_string())?
        .to_string_lossy()
        .to_ascii_lowercase();
    if !exe.ends_with(".exe") {
        return Err("目标不是 .exe 程序。".into());
    }
    let name = source
        .file_stem()
        .or_else(|| target.file_stem())
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| exe.clone());
    Ok((name, exe, target))
}

/// 通过 Shell 的 IShellLinkW 解析快捷方式指向的真实路径
fn resolve_shortcut(path: &Path) -> Result<PathBuf, String> {
    use windows::core::{Interface, HSTRING};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
        STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("创建 ShellLink 失败：{e}"))?;
        let pf: IPersistFile = link.cast().map_err(|e| format!("获取 IPersistFile 失败：{e}"))?;
        let hpath = HSTRING::from(path.to_string_lossy().to_string());
        pf.Load(&hpath, STGM_READ)
            .map_err(|e| format!("读取快捷方式失败：{e}"))?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0)
            .map_err(|e| format!("解析快捷方式目标失败：{e}"))?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..end]);
        if s.is_empty() {
            return Err("该快捷方式没有可执行目标（可能指向 UWP 应用或特殊快捷方式）。".into());
        }
        Ok(PathBuf::from(s))
    }
}

/// 用资源管理器打开缓存目录
pub fn open_folder(dir: &Path) {
    let _ = fs::create_dir_all(dir);
    let op: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
    let path: Vec<u16> = dir
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1, // SW_SHOWNORMAL
        );
    }
}
