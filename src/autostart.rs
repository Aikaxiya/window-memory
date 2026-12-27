//! 开机自启动：通过任务计划程序 COM 接口注册登录时以最高权限静默启动（不弹 UAC、不显示窗口）。
use std::path::Path;

use windows::core::{BSTR, Interface};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::TaskScheduler::{
    IExecAction, ILogonTrigger, ITaskService, TaskScheduler, TASK_ACTION_EXEC, TASK_CREATE_OR_UPDATE,
    TASK_INSTANCES_IGNORE_NEW, TASK_LOGON_INTERACTIVE_TOKEN, TASK_RUNLEVEL_HIGHEST,
    TASK_TRIGGER_LOGON,
};
use windows::Win32::System::Variant::VARIANT;

const TASK_NAME: &str = "WinPosMemoryAutoStart";

/// 是否已注册开机自启动任务
#[allow(dead_code)]
pub fn is_enabled() -> bool {
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> windows::core::Result<bool> {
            let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            let empty = VARIANT::default();
            service.Connect(&empty, &empty, &empty, &empty)?;
            let root = service.GetFolder(&BSTR::from("\\"))?;
            Ok(root.GetTask(&BSTR::from(TASK_NAME)).is_ok())
        })();
        if com.is_ok() {
            CoUninitialize();
        }
        res.unwrap_or(false)
    }
}

/// 注册登录自启动：登录后以最高权限启动，参数 --silent 只驻留托盘、不显示窗口
pub fn enable(exe: &Path) -> Result<(), String> {
    let exe_str = exe.to_string_lossy().to_string();
    let workdir = exe
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> windows::core::Result<()> {
            let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            let empty = VARIANT::default();
            service.Connect(&empty, &empty, &empty, &empty)?;
            let root = service.GetFolder(&BSTR::from("\\"))?;
            let def = service.NewTask(0)?;

            let reg = def.RegistrationInfo()?;
            let _ = reg.SetDescription(&BSTR::from(
                "窗口记忆开机自启动：登录 Windows 后在托盘静默运行，不显示窗口。",
            ));

            let principal = def.Principal()?;
            principal.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN)?;
            principal.SetRunLevel(TASK_RUNLEVEL_HIGHEST)?;

            let triggers = def.Triggers()?;
            let trigger = triggers.Create(TASK_TRIGGER_LOGON)?;
            let logon: ILogonTrigger = trigger.cast()?;
            let _ = logon.SetDelay(&BSTR::from("PT0S"));
            if let Ok(user) = std::env::var("USERNAME") {
                let domain = std::env::var("USERDOMAIN").unwrap_or_default();
                let full = if domain.is_empty() {
                    user
                } else {
                    format!("{domain}\\{user}")
                };
                let _ = logon.SetUserId(&BSTR::from(full));
            }

            let settings = def.Settings()?;
            let _ = settings.SetMultipleInstances(TASK_INSTANCES_IGNORE_NEW);
            let _ = settings.SetDisallowStartIfOnBatteries(false.into());
            let _ = settings.SetStopIfGoingOnBatteries(false.into());
            let _ = settings.SetStartWhenAvailable(true.into());
            // 常驻托盘程序不能被任务计划程序的默认 72 小时上限结束
            let _ = settings.SetExecutionTimeLimit(&BSTR::from("PT0S"));

            let actions = def.Actions()?;
            let action = actions.Create(TASK_ACTION_EXEC)?;
            let exec: IExecAction = action.cast()?;
            exec.SetPath(&BSTR::from(exe_str))?;
            exec.SetArguments(&BSTR::from("--silent"))?;
            if !workdir.is_empty() {
                let _ = exec.SetWorkingDirectory(&BSTR::from(workdir));
            }

            let empty = VARIANT::default();
            let _task = root.RegisterTaskDefinition(
                &BSTR::from(TASK_NAME),
                &def,
                TASK_CREATE_OR_UPDATE.0,
                &empty,
                &empty,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &empty,
            )?;
            Ok(())
        })();
        if com.is_ok() {
            CoUninitialize();
        }
        res.map_err(|e| e.to_string())
    }
}

/// 取消开机自启动任务
pub fn disable() -> Result<(), String> {
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> windows::core::Result<()> {
            let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            let empty = VARIANT::default();
            service.Connect(&empty, &empty, &empty, &empty)?;
            let root = service.GetFolder(&BSTR::from("\\"))?;
            root.DeleteTask(&BSTR::from(TASK_NAME), 0)?;
            Ok(())
        })();
        if com.is_ok() {
            CoUninitialize();
        }
        res.map_err(|e| e.to_string())
    }
}
