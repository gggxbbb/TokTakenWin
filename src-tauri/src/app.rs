use crate::{agy, claude, cli, client::Profile, codex, history, integration, login as auth,
    opencode, openclaw, pi, profiles, resident, sender, storage, update};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value,json};
use std::{env,io};

fn hook(host:&str,event:&str) -> Result<()> {
    let db = &mut storage::open()?;
    let mut origin = storage::Origin {
        harness: if host == "antigravity-cli" { "antigravity" } else { host }.to_owned(),
        event: Some(event.to_owned()),
    };
    let mut record = || -> Result<usize> {
        let input: Value = serde_json::from_reader(io::stdin().lock()).context("钩子输入无效")?;
        let batch = match host {
            "codex" => {
                ensure!(crate::catalog::CODEX_EVENTS.contains(&event),"未知 Codex 事件");
                ensure!(input.get("hook_event_name").is_none_or(|name|name==event),"Codex 事件与命令不符");
                codex::collect(db,&input,event)
            }
            "antigravity-cli" => {
                let session = agy::resolve(&input)?;
                origin.harness = session.product.harness.to_owned();
                agy::collect(db, &session, &input, event)
            }
            "claude-code" => claude::collect(&input,event),
            "pi" => pi::collect(&input,event),
            "opencode" => opencode::collect(&input,event),
            "openclaw" => openclaw::collect(&input,event),
            _ => bail!("未知钩子来源"),
        }?;
        if let Some(harness) = batch.pulses.iter().chain(&batch.turns).next()
            .and_then(|item| item["harness"].as_str()) {
            origin.harness = harness.to_owned();
        }
        let key = storage::identity(db,None)?;
        storage::insert(db,&key,batch,storage::Import::Hook(event))
    };
    match record() {
        Ok(n) => {
            db.execute("INSERT OR REPLACE INTO hook_seen(harness,event,at) VALUES(?,?,unixepoch())",[host,event])?;
            if n>0 || profiles::options(db)?.1 {storage::log(db,"hook",n,0,0,None,[&origin])?;}
            resident::wake()?;
        }
        Err(err) => {
            storage::log(db,"hook",0,0,0,Some(&format!("{err:#}")),[&origin])?;
            return Err(err);
        }
    }
    if host=="antigravity-cli" && event=="Stop" {
        println!("{}",json!({"decision":"allow"}));
    } else {println!("{{}}");}
    Ok(())
}

type Reply<T> = Result<T,String>;
fn error(e:anyhow::Error) -> String { format!("{e:#}") }

async fn blocking<T:Send+'static>(f:impl FnOnce()->Result<T>+Send+'static) -> Reply<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e|e.to_string())?.map_err(error)
}

#[tauri::command]
async fn snapshot(days:i64) -> Reply<Value> { blocking(move||storage::snapshot(days)).await }
#[tauri::command]
async fn projects(target:String) -> Reply<Value> { blocking(move||storage::projects(&target)).await }
#[tauri::command]
async fn sync() -> Reply<Value> { blocking(||history::scan_with(&history::History::default(),true)).await }
#[tauri::command]
async fn dismiss_welcome()->Reply<()> {
    blocking(||{
        storage::open()?.execute("INSERT OR REPLACE INTO preferences VALUES('welcome','done')",[])?;
        Ok(())
    }).await
}
#[tauri::command]
async fn retry_scan()->Reply<Value> {blocking(history::retry).await}
#[tauri::command]
async fn connect(endpoint:String,credential:String) -> Reply<()> {
    blocking(move||storage::configure(Some(Profile::new(endpoint,credential)?),None)).await
}
#[tauri::command]
async fn import_device() -> Reply<()> {
    blocking(||{
        let (profile,identity)=Profile::legacy()?;
        storage::configure(Some(profile),Some(identity))
    }).await
}
#[tauri::command]
async fn rename_project(id:String,alias:String) -> Reply<()> {
    blocking(move||storage::rename(id,alias)).await
}
#[tauri::command]
async fn save_project(id:String,allowed:bool,target:String,binding:String) -> Reply<()> {
    blocking(move||{
        profiles::grant(&target,Some(&id),allowed,&binding,false)?;
        if allowed {resident::wake()?;}
        Ok(())
    }).await
}
#[tauri::command]
async fn set_all(allowed:bool,target:String,binding:String,remember:bool) -> Reply<()> {
    blocking(move||{
        profiles::grant(&target,None,allowed,&binding,remember)?;
        if allowed {resident::wake()?;}
        Ok(())
    }).await
}
#[tauri::command]
async fn stop_default(target:String,binding:String)->Reply<()> {
    blocking(move||profiles::stop_default(&target,&binding)).await
}
#[tauri::command]
async fn settings() -> Reply<Value> { blocking(resident::settings).await }
#[tauri::command]
async fn autostart(enabled:bool) -> Reply<()> {
    blocking(move||resident::autostart(enabled)).await
}
#[tauri::command]
async fn login(endpoint:String) -> Reply<Value> {blocking(move||auth::start(endpoint)).await}
#[tauri::command]
async fn login_poll(id:String) -> Reply<bool> {blocking(move||auth::poll(id)).await}
#[tauri::command]
async fn login_cancel(id:String) -> Reply<()> {blocking(move||auth::cancel(id)).await}
#[tauri::command]
async fn check_update(app:tauri::AppHandle) -> Reply<Value> {
    update::check(&app).await.map_err(error)
}
#[tauri::command]
async fn apply_update(app:tauri::AppHandle,version:String) -> Reply<()> {
    update::apply(&app,&version).await.map_err(error)
}
#[tauri::command]
async fn manage(operation:cli::Action)->Reply<Value> {
    blocking(move||cli::manage(operation)).await
}

pub fn updater(version:Option<String>)->Result<Value> {
    let app=tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .build(tauri::generate_context!())?;
    tauri::async_runtime::block_on(async {
        if let Some(version)=version {
            update::apply(app.handle(),&version).await?;
            Ok(json!({"installing":version}))
        } else {
            update::check(app.handle()).await
        }
    })
}

fn desktop(silent:bool) -> Result<()> {
    let builder=tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![snapshot,projects,sync,connect,import_device,
            rename_project,save_project,set_all,settings,autostart,login,login_poll,login_cancel,
            check_update,apply_update,manage,stop_default,dismiss_welcome,retry_scan]);
    resident::run(builder,silent)
}

pub fn run() -> Result<()> {
    let args:Vec<_> = env::args().skip(1).collect();
    let Some(cmd) = args.first() else {return desktop(false)};
    let response = match cmd.as_str() {
        "hook" => {
            ensure!(args.len()==3,"请指定应用和事件");
            return hook(&args[1],&args[2]);
        }
        "--background" => return desktop(true),
        "--shutdown" => return resident::shutdown(),
        "--enable-autostart" => return resident::autostart(true),
        "--disable-autostart" => return resident::autostart(false),
        "--status" => {
            let mut summary=storage::snapshot(30)?;
            summary["running"]=json!(resident::running()?);
            summary["settings"]=resident::settings()?;
            summary
        }
        "--index" => history::scan_with(&history::History::default(),false)?,
        "--sync" => history::scan_with(&history::History::default(),true)?,
        "--drain" => return sender::drain(),
        "--detect" => {
            print!("{}",integration::detect(args.get(1).context("请指定应用")?)?);
            return Ok(());
        }
        "--install" => {
            let selection = match &args[1..] {
                [] => None,
                [flag,hosts] if flag=="--select"=>Some(hosts.as_str()),
                _=>bail!("请使用 --select 指定应用列表"),
            };
            integration::setup(selection)?
        }
        "--restore" => {integration::undo()?;integration::status()?}
        "--reuse-identity" => {
            let (_,key) = Profile::legacy()?;
            let db = storage::open()?;
            let local = storage::identity(&db,Some(crate::client::Identity::new(key.0)))?;
            ensure!(local.0==key.0,"本机身份已初始化，无法切换历史记录标识");
            json!({"identityReused":true})
        }
        _ => return cli::run(&args),
    };
    println!("{response}");
    Ok(())
}
