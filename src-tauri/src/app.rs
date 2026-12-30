use crate::{Collection, agy, claude, client::Profile, codex, deepseek, home, integration,
    opencode, pi, sender, storage, resident, update, openclaw};
use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use rusqlite::{Connection,params};
use serde_json::{Value,json};
use std::{collections::HashMap,env,fs::File,io,
    path::PathBuf,time::{Instant,UNIX_EPOCH}};
use walkdir::WalkDir;

fn hook(host:&str,event:&str) -> Result<()> {
    let db = &mut storage::open()?;
    let mut origin = storage::Origin {
        harness: if host == "antigravity-cli" { "antigravity" } else { host }.to_owned(),
        event: Some(event.to_owned()),
    };
    let mut record = || -> Result<usize> {
        let input: Value = serde_json::from_reader(io::stdin().lock()).context("钩子输入无效")?;
        let batch = match host {
            "codex" => codex::collect(&input,event),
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
            .and_then(|item| item["harness"].as_str())
        {
            origin.harness = harness.to_owned();
        }
        let key = storage::identity(db,None)?;
        storage::insert(db,&key,batch,Some(event))
    };
    match record() {
        Ok(n) => {
            if n>0 || crate::profiles::options(db)?.1 {storage::log(db,"hook",n,0,0,None,[&origin])?;}
            resident::wake()?;
        }
        Err(err) => {
            storage::log(db,"hook",0,0,0,Some(&err.to_string()),[&origin])?;
            return Err(err);
        }
    }
    if host=="antigravity-cli" && event=="Stop" {
        println!("{}",json!({"decision":"allow"}));
    } else {
        println!("{{}}");
    }
    Ok(())
}

const CODEX_INDEX_VERSION:i64=2;
const SCAN_VERSION:i64=3;

fn index_version(db:&Connection)->Result<i64>{
    if !db.table_exists(None,"scanner")? {return Ok(0)}
    Ok(db.query_row("SELECT COALESCE(MAX(version),0) FROM scanner",[],|row|row.get(0))?)
}

pub fn needs_index(db:&Connection)->Result<bool>{
    Ok(index_version(db)? < SCAN_VERSION)
}

fn changed(db:&Connection,custom:Option<&std::path::Path>,full:bool) -> Result<Vec<(PathBuf,String,i64,i64)>> {
    let last:HashMap<String,(i64,i64)> = if full || index_version(db)? < CODEX_INDEX_VERSION {
        HashMap::new()
    } else {
        db.prepare("SELECT path,size,mtime FROM scanned")?
            .query_map([],|r| Ok((r.get(0)?,(r.get(1)?,r.get(2)?))))?.collect::<rusqlite::Result<_>>()?
    };
    let base = env::var_os("CODEX_HOME").filter(|p|!p.is_empty()).map(PathBuf::from)
        .unwrap_or_else(|| home().join(".codex"));
    let mut files = Vec::new();
    let roots=match custom {
        Some(dir)=>vec![dir.to_owned()],
        None=>vec![base.join("sessions"),base.join("archived_sessions")],
    };
    for root in roots {
        if !root.try_exists()? {continue}
        for item in WalkDir::new(root) {
            let item = item?;
            let name = item.file_name().to_string_lossy();
            if !item.file_type().is_file() || !name.starts_with("rollout-")
                || !(name.ends_with(".jsonl") || name.ends_with(".jsonl.zst")) {continue}
            let meta = item.metadata()?;
            let size = meta.len() as i64;
            let time = meta.modified()?.duration_since(UNIX_EPOCH)?.as_nanos() as i64;
            let path = item.path().to_string_lossy().into_owned();
            if full || last.get(&path) != Some(&(size,time)) {
                files.push((item.into_path(),path,size,time));
            }
        }
    }
    Ok(files)
}

pub fn scan() -> Result<Value> {
    scan_with(&History::default(),false)
}

#[derive(Default,clap::Args,serde::Deserialize)]
#[serde(default,rename_all="camelCase",deny_unknown_fields)]
pub struct History {
    #[arg(default_value="all")]
    pub harness:String,
    #[arg(long)]
    pub since:Option<String>,
    #[arg(long)]
    pub session:Option<String>,
    #[arg(long)]
    pub data_dir:Option<PathBuf>,
    #[arg(long)]
    pub upstream:Option<String>,
    #[arg(long)]
    pub concurrency:Option<usize>,
    #[arg(long)]
    pub include_reported:bool,
    #[arg(long)]
    pub dry_run:bool,
}

pub fn scan_with(config:&History,sync:bool) -> Result<Value> {
    let start = Instant::now();
    let target=crate::cli::harness(&config.harness)?;
    let dir=config.data_dir.as_deref();
    if let Some(path)=dir {
        ensure!(target!="all","自定义数据目录需要选择单个应用");
        ensure!(path.try_exists()?,"指定的数据目录不存在");
    }
    let since=if let Some(raw)=&config.since {
        Some(if let Ok(date)=chrono::DateTime::parse_from_rfc3339(raw) {
            date.timestamp_millis()
        } else if let Ok(date)=chrono::NaiveDate::parse_from_str(raw,"%Y-%m-%d") {
            date.and_hms_opt(0,0,0).context("日期无效")?.and_local_timezone(chrono::Local)
                .earliest().context("日期无效")?.timestamp_millis()
        } else {
            let duration=humantime::parse_duration(raw).context("请使用 24h、7d 或 ISO 日期")?;
            chrono::Utc::now().timestamp_millis().checked_sub(duration.as_millis().try_into()?).context("时间范围无效")?
        })
    } else {None};
    let concurrent=config.concurrency.unwrap_or(6);
    ensure!((1..=16).contains(&concurrent),"历史扫描并发数必须介于 1 和 16");
    let scoped=target!="all" || since.is_some() || config.session.is_some() || config.include_reported;
    let selected=|host:&str| target=="all" || target==host;
    let mut db = storage::open()?;
    let lock = File::options().create(true).truncate(false).write(true)
        .open(integration::root().join("index.lock"))?;
    lock.try_lock().context("已有历史扫描正在进行")?;
    let key = storage::identity(&db,None)?;
    let checkpoint=selected("codex") && !config.dry_run && since.is_none() && config.session.is_none() && dir.is_none();
    if checkpoint && index_version(&db)? < CODEX_INDEX_VERSION {
        db.execute_batch("CREATE TABLE IF NOT EXISTS scanned(path TEXT PRIMARY KEY,size INTEGER,mtime INTEGER);
            CREATE TABLE IF NOT EXISTS scanner(version INTEGER NOT NULL);
            DELETE FROM scanned;")?;
    }
    let files = if selected("codex"){changed(&db,dir,scoped || config.dry_run)?}else{Vec::new()};
    let pool = rayon::ThreadPoolBuilder::new().num_threads(concurrent).build()?;
    let mut added=0;
    let mut ids=std::collections::HashSet::new();
    let mut requests=0;
    let mut tokens=0u64;
    let mut take=|db:&mut Connection,mut data:Collection| -> Result<()> {
        data.turns.retain(|turn|
            config.session.as_ref().is_none_or(|id|turn["sessionId"]==*id) &&
            since.is_none_or(|at|crate::usage::timestamp(&turn["endedAt"]).is_some_and(|v|v>=at))
        );
        for turn in &data.turns {
            if ids.insert(key.turn_id(turn)?) {
                let reqs=turn["requests"].as_array().context("请求记录无效")?;
                requests+=reqs.len();
                for req in reqs {
                    for field in ["inputTokens","outputTokens","cacheReadTokens","cacheWriteTokens"] {
                        tokens+=crate::usage::count(&req["usage"][field]);
                    }
                }
            }
        }
        if !config.dry_run {added+=storage::insert(db,&key,data,None)?;}
        Ok(())
    };
    for part in files.chunks(4*concurrent) {
        let results = pool.install(||part.par_iter().map(|file|codex::scan_file(&file.0))
            .collect::<Result<Vec<Collection>>>())?;
        for (data,(_,path,size,time)) in results.into_iter().zip(part) {
            take(&mut db,data)?;
            if checkpoint {
                db.execute("INSERT OR REPLACE INTO scanned VALUES(?,?,?)",params![path,size,time])?;
            }
        }
    }
    if matches!(target,"all"|"antigravity"|"antigravity-app"|"antigravity-cli") {
        take(&mut db, agy::scan(target,dir)?)?;
    }
    type Adapter=fn(Option<&std::path::Path>)->Result<Collection>;
    let adapters:[(&str,Adapter);5]=[("opencode",opencode::scan),
        ("deepseek-harness",deepseek::scan),("claude-code",claude::scan),("pi",pi::scan),("openclaw",openclaw::scan)];
    for (host,adapter) in adapters {
        if selected(host) {take(&mut db,adapter(dir).with_context(||format!("无法读取 {host} 历史记录"))?)?;}
    }
    if checkpoint {
        let version = if target == "all" { SCAN_VERSION } else { index_version(&db)?.max(CODEX_INDEX_VERSION) };
        let tx=db.transaction()?;
        tx.execute("DELETE FROM scanner",[])?;
        tx.execute("INSERT INTO scanner(version) VALUES(?)",[version])?;
        tx.commit()?;
    }
    drop(lock);
    let ids:Vec<_>=ids.into_iter().collect();
    let confirmed=if sync && !config.dry_run {
        sender::send(config.upstream.as_deref(),scoped.then_some(&ids),config.include_reported,None,config.concurrency)?
    } else {0};
    Ok(json!({"added":added,"matched":ids.len(),"requests":requests,"tokens":tokens,"confirmed":confirmed,
        "dryRun":config.dry_run,"codexFiles":files.len(),"elapsedMs":start.elapsed().as_millis()}))
}

fn sync_all() -> Result<Value> {
    scan_with(&History::default(),true)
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
async fn sync() -> Reply<Value> { blocking(sync_all).await }
#[tauri::command]
async fn install() -> Reply<()> { blocking(integration::install).await }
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
        crate::profiles::grant(&target,Some(&id),allowed,&binding,false)?;
        if allowed {resident::wake()?;}
        Ok(())
    }).await
}
#[tauri::command]
async fn set_all(allowed:bool,target:String,binding:String,remember:bool) -> Reply<()> {
    blocking(move||{
        crate::profiles::grant(&target,None,allowed,&binding,remember)?;
        if allowed {resident::wake()?;}
        Ok(())
    }).await
}

#[tauri::command]
async fn stop_default(target:String,binding:String)->Reply<()> {
    blocking(move||crate::profiles::stop_default(&target,&binding)).await
}
#[tauri::command]
async fn settings() -> Reply<Value> { blocking(resident::settings).await }
#[tauri::command]
async fn autostart(enabled:bool) -> Reply<()> {
    blocking(move||resident::autostart(enabled)).await
}
#[tauri::command]
async fn login(endpoint:String) -> Reply<Value> {
    blocking(move||crate::login::start(endpoint)).await
}
#[tauri::command]
async fn login_poll(id:String) -> Reply<bool> {
    blocking(move||crate::login::poll(id)).await
}
#[tauri::command]
async fn login_cancel(id:String) -> Reply<()> {
    blocking(move||crate::login::cancel(id)).await
}
#[tauri::command]
async fn check_update(app:tauri::AppHandle) -> Reply<Value> {
    update::check(&app).await.map_err(error)
}
#[tauri::command]
async fn apply_update(app:tauri::AppHandle,version:String) -> Reply<()> {
    update::apply(&app,&version).await.map_err(error)
}

#[tauri::command]
async fn manage(args:Vec<String>)->Reply<Value> {
    blocking(move||crate::cli::manage(&args)).await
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
        .invoke_handler(tauri::generate_handler![snapshot,projects,sync,install,connect,import_device,
            rename_project,save_project,set_all,settings,autostart,login,login_poll,login_cancel,
            check_update,apply_update,manage,stop_default]);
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
        "--index" => scan()?,
        "--sync" => sync_all()?,
        "--drain" => return sender::drain(),
        "--install" => {integration::setup()?;integration::status()?}
        "--restore" => {integration::undo()?;integration::status()?}
        "--reuse-identity" => {
            let (_,key) = Profile::legacy()?;
            let db = storage::open()?;
            let local = storage::identity(&db,Some(crate::client::Identity(key.0)))?;
            ensure!(local.0==key.0,"本机身份已初始化，无法切换历史记录标识");
            json!({"identityReused":true})
        }
        _ => return crate::cli::run(&args),
    };
    println!("{response}");
    Ok(())
}
