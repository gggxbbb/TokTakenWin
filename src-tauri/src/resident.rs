use crate::{integration, sender, storage};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    env, fs::{self,File,TryLockError}, io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr, sync::mpsc, thread, time::{Duration,Instant},
};
use tauri::{
    AppHandle, Manager, WebviewWindowBuilder,
    menu::{Menu,MenuItem}, tray::{TrayIconBuilder,TrayIconEvent,MouseButton,MouseButtonState},
};
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0,WAIT_TIMEOUT}, System::Threading::*,
};
use winreg::{RegKey, enums::{HKEY_CURRENT_USER,KEY_READ,KEY_SET_VALUE}};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const SHOW: &str = r"Local\TokTakenWin.Show";
const QUIT: &str = r"Local\TokTakenWin.Exit";
const DRAIN: &str = r"Local\TokTakenWin.Drain";
const INSTALL: &str = r"Local\TokTakenWin.Setup";

fn startup_command() -> Result<String> {
    let exe = integration::root().join("TokTakenWin.exe");
    Ok(format!("\"{}\" --background",exe.to_str().context("安装路径无效")?))
}

fn read_autostart() -> Result<Option<String>> {
    let hive = RegKey::predef(HKEY_CURRENT_USER);
    match hive.open_subkey_with_flags(RUN,KEY_READ).and_then(|key|key.get_value("TokTakenWin")) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind()==io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn autostart(enabled:bool) -> Result<()> {
    let command=startup_command()?;
    if let Some(existing) = read_autostart()? {
        ensure!(existing.eq_ignore_ascii_case(&command), "已有同名启动项，路径与安装目录不符");
    } else if !enabled {
        return Ok(());
    }
    let (key,_) = RegKey::predef(HKEY_CURRENT_USER).create_subkey_with_flags(RUN,KEY_SET_VALUE)?;
    if enabled {
        ensure!(integration::root().join("TokTakenWin.exe").is_file(),"请先安装 TokTakenWin");
        key.set_value("TokTakenWin",&command)?;
    } else {
        key.delete_value("TokTakenWin")?;
    }
    Ok(())
}

pub fn settings() -> Result<Value> {
    let command=startup_command()?;
    Ok(json!({
        "version":env!("CARGO_PKG_VERSION"),
        "autostart":read_autostart()?.is_some_and(|v|v.eq_ignore_ascii_case(&command))
    }))
}

fn wide(text:&str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn event_name(name:&str)->Vec<u16> {
    use sha2::{Digest,Sha256};
    let path=integration::root().to_string_lossy().to_lowercase();
    wide(&format!("{name}.{:x}",Sha256::digest(path.as_bytes())))
}

fn event(name:&str) -> Result<OwnedHandle> {
    // 自动重置事件允许同一时刻的多个唤醒合并为一次队列检查。
    unsafe {
        let raw = CreateEventW(ptr::null(),0,0,event_name(name).as_ptr());
        if raw.is_null() {return Err(io::Error::last_os_error().into())}
        Ok(OwnedHandle::from_raw_handle(raw))
    }
}

fn open(name:&str) -> Result<Option<OwnedHandle>> {
    unsafe {
        let raw = if name==INSTALL {
            OpenMutexW(MUTEX_MODIFY_STATE,0,wide(name).as_ptr())
        } else {
            OpenEventW(EVENT_MODIFY_STATE,0,event_name(name).as_ptr())
        };
        if raw.is_null() {
            let e=io::Error::last_os_error();
            if e.kind()==io::ErrorKind::NotFound {return Ok(None)}
            return Err(e.into());
        }
        Ok(Some(OwnedHandle::from_raw_handle(raw)))
    }
}

fn signal(name:&str) -> Result<bool> {
    let Some(handle)=open(name)? else {return Ok(false)};
    if unsafe {SetEvent(handle.as_raw_handle())}==0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(true)
}

pub fn running() -> Result<bool> { Ok(open(QUIT)?.is_some()) }

fn instance_file() -> Result<File> {
    fs::create_dir_all(integration::root())?;
    Ok(File::options().read(true).write(true).create(true).truncate(false)
        .open(integration::root().join("resident.lock"))?)
}

pub fn shutdown() -> Result<()> {
    let instance=instance_file()?;
    let until=Instant::now()+Duration::from_secs(15);
    loop {
        match instance.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::Error(e)) => return Err(e.into()),
            Err(TryLockError::WouldBlock) => {
                ensure!(Instant::now()<until,"等待后台退出超时");
                signal(QUIT)?;
                thread::sleep(Duration::from_millis(80));
            }
        }
    }
}

pub fn wake() -> Result<()> {
    if open(INSTALL)?.is_some() || signal(DRAIN)? {return Ok(())}
    let exe = env::current_exe()?;
    let path=exe.to_str().context("程序路径无效")?;
    let program=wide(path);
    let mut command=wide(&format!("\"{path}\" --background"));
    let working=wide(integration::root().to_str().context("数据目录无效")?);
    let startup=STARTUPINFOW{cb:std::mem::size_of::<STARTUPINFOW>() as u32,
        dwFlags:STARTF_USESHOWWINDOW,wShowWindow:0,..Default::default()};
    let mut child=PROCESS_INFORMATION::default();
    // 禁止继承宿主的管道句柄。钩子退出时宿主应立即读到文件结尾。
    unsafe {
        if CreateProcessW(program.as_ptr(),command.as_mut_ptr(),ptr::null(),ptr::null(),0,
            CREATE_NO_WINDOW|CREATE_NEW_PROCESS_GROUP,ptr::null(),working.as_ptr(),&startup,&mut child)==0 {
            return Err(io::Error::last_os_error().into())
        }
        drop(OwnedHandle::from_raw_handle(child.hThread));
        drop(OwnedHandle::from_raw_handle(child.hProcess));
    }
    Ok(())
}

fn show(app:&AppHandle) -> Result<()> {
    if let Some(window)=app.get_webview_window("main") {
        window.unminimize()?;
        window.show()?;
        window.set_focus()?;
    } else {
        let cfg=app.config().app.windows.first().context("缺少窗口配置")?;
        WebviewWindowBuilder::from_config(app,cfg)?.build()?;
    }
    Ok(())
}

fn report(result:Result<()>) {
    if let Err(e)=result {
        let detail=e.to_string();
        eprintln!("{detail}");
        if let Ok(db)=storage::open()
            && let Err(log_err)=storage::log(&db,"background",0,0,0,Some(&detail),[]) {
            eprintln!("{log_err}");
        }
    }
}

fn bring_up(app:&AppHandle) {
    let app = app.clone();
    thread::spawn(move||report(show(&app)));
}

fn tray(app:&AppHandle) -> Result<()> {
    let main=MenuItem::with_id(app,"show","打开 TokTakenWin",true,None::<&str>)?;
    let quit=MenuItem::with_id(app,"quit","退出",true,None::<&str>)?;
    let menu=Menu::with_items(app,&[&main,&quit])?;
    TrayIconBuilder::with_id("TokTakenWin")
        .tooltip("TokTakenWin")
        .icon(app.default_window_icon().context("缺少托盘图标")?.clone())
        .menu(&menu).show_menu_on_left_click(false)
        .on_menu_event(|app,e| match e.id().as_ref() {
            "show" => bring_up(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|icon,event| {
            if matches!(event,TrayIconEvent::Click {button:MouseButton::Left,button_state:MouseButtonState::Up,..}) {
                bring_up(icon.app_handle());
            }
        }).build(app)?;
    Ok(())
}

pub fn run(builder:tauri::Builder<tauri::Wry>, silent:bool) -> Result<()> {
    let instance=instance_file()?;
    match instance.try_lock() {
        Ok(()) => {}
        Err(TryLockError::Error(e)) => return Err(e.into()),
        Err(TryLockError::WouldBlock) => {
            let until=Instant::now()+Duration::from_secs(4);
            while !signal(if silent {DRAIN} else {SHOW})? {
                ensure!(Instant::now()<until,"后台未响应");
                thread::sleep(Duration::from_millis(50));
            }
            return Ok(());
        }
    }
    let events=[event(QUIT)?,event(SHOW)?,event(DRAIN)?];
    let app=builder.setup(move |app| {
        let handle=app.handle().clone();
        tray(&handle)?;
        if !silent {show(&handle)?;}
        let (tx,rx)=mpsc::sync_channel(1);
        thread::spawn(move||{
            // 首次运行或采集规则升级后补扫历史，失败时留待下次重新读取。
            report((|| -> Result<()> {
                let db=storage::open()?;
                if crate::history::needs_index(&db)? && !db.prepare(
                    "SELECT 1 FROM preferences WHERE key='retryScan'")?.exists([])? {
                    crate::history::scan()?;
                }
                Ok(())
            })());
            let mut workers=sender::Workers::default();
            loop {
                report(sender::background(&mut workers));
                if let Err(mpsc::RecvTimeoutError::Disconnected)=rx.recv_timeout(Duration::from_secs(30)) {return}
            }
        });
        thread::spawn(move||{
            let handles=events.each_ref().map(|e|e.as_raw_handle());
            loop {
                let code=unsafe{WaitForMultipleObjects(3,handles.as_ptr(),0,INFINITE)};
                match code {
                    WAIT_OBJECT_0 => {handle.exit(0);return}
                    1 => bring_up(&handle),
                    2 => if let Err(mpsc::TrySendError::Disconnected(_))=tx.try_send(()) {
                        report(Err(anyhow::anyhow!("后台发送线程已退出")));
                        handle.exit(1);
                        return;
                    },
                    WAIT_TIMEOUT => continue,
                    _ => {
                        report(Err(io::Error::last_os_error().into()));
                        handle.exit(1);
                        return;
                    }
                }
            }
        });
        Ok(())
    }).build(tauri::generate_context!())?;
    app.run(|_,event| {
        if let tauri::RunEvent::ExitRequested {code:None,api,..}=event {
            api.prevent_exit();
        }
    });
    drop(instance);
    Ok(())
}
