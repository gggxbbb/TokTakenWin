use crate::{Collection, agy, catalog, claude, client::Identity, codex, deepseek, home,
    integration, opencode, openclaw, pi, profiles, sender, storage::{self,Import}, usage};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{collections::{HashMap, HashSet}, env, fs::File, path::{Path, PathBuf},
    time::{Instant, UNIX_EPOCH}};
use walkdir::WalkDir;

const SCAN_VERSION: i64 = 4;

#[derive(Default,clap::Args,serde::Deserialize,serde::Serialize)]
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
    /// 允许选定服务同步范围内已授权项目的本机专用记录
    #[arg(long,requires="upstream")]
    pub include_local:bool,
    #[arg(skip)]
    pub binding:Option<String>,
    #[arg(long)]
    pub dry_run:bool,
}

fn since(raw:&str)->Result<i64> {
    if let Ok(date)=chrono::DateTime::parse_from_rfc3339(raw) {
        return Ok(date.timestamp_millis());
    }
    if let Ok(date)=chrono::NaiveDate::parse_from_str(raw,"%Y-%m-%d") {
        return Ok(date.and_hms_opt(0,0,0).context("日期无效")?.and_local_timezone(chrono::Local)
            .earliest().context("日期无效")?.timestamp_millis());
    }
    let duration=humantime::parse_duration(raw).context("请使用 24h、7d 或 ISO 日期")?;
    chrono::Utc::now().timestamp_millis().checked_sub(duration.as_millis().try_into()?).context("时间范围无效")
}

pub fn needs_index(db:&Connection)->Result<bool> {
    if !db.table_exists(None,"scanner")? {return Ok(true)}
    Ok(db.query_row("SELECT COALESCE(MAX(version),0) < ? FROM scanner",[SCAN_VERSION],|r|r.get(0))?)
}

struct Rollout {
    path:PathBuf,
    size:i64,
    modified:i64,
}

fn changed(db:&Connection,custom:Option<&Path>,full:bool,only:Option<&str>)->Result<Vec<Rollout>> {
    let last:HashMap<String,(i64,i64)> = if full || needs_index(db)? {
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
                || !(name.ends_with(".jsonl") || name.ends_with(".jsonl.zst"))
                || only.is_some_and(|id|codex::file_session(item.path()) != id) {continue}
            let meta = item.metadata()?;
            let size = meta.len() as i64;
            let modified = meta.modified()?.duration_since(UNIX_EPOCH)?.as_nanos() as i64;
            if last.get(item.path().to_string_lossy().as_ref()) != Some(&(size,modified)) {
                files.push(Rollout{path:item.into_path(),size,modified});
            }
        }
    }
    Ok(files)
}

fn checkpoint(db:&Connection,phase:&str,app:&str,added:usize,error:Option<&str>)->Result<()> {
    db.execute("INSERT OR REPLACE INTO scans(id,phase,app,added,error,at)
        VALUES(1,?,?,?,?,unixepoch())",params![phase,app,added,error])?;
    Ok(())
}

pub fn progress(db:&Connection)->Result<Option<Value>> {
    let mut status = db.query_row("SELECT phase,app,added,error,at FROM scans WHERE id=1", [],
        |r|Ok(json!({"phase":r.get::<_,String>(0)?,"app":r.get::<_,String>(1)?,"added":r.get::<_,usize>(2)?,
            "error":r.get::<_,Option<String>>(3)?,"at":r.get::<_,i64>(4)?}))).optional()?;
    if let Some(row)=&mut status && row["phase"]=="running" {
        let lock = index_lock()?;
        match lock.try_lock() {
            Ok(()) => {
                row["phase"]="failed".into();
                row["error"]="上次历史导入中断，请重新导入。".into();
            }
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(status)
}

fn index_lock()->Result<File> {
    Ok(File::options().create(true).truncate(false).write(true)
        .open(integration::root().join("index.lock"))?)
}

#[derive(Default)]
struct Summary {
    ids:HashSet<String>,
    added:usize,
    requests:usize,
    tokens:u64,
    files:usize,
}

struct Scan<'a> {
    config:&'a History,
    db:Connection,
    key:Identity,
    mode:Import<'static>,
    since:Option<i64>,
    summary:Summary,
}

impl Scan<'_> {
    fn take(&mut self,mut data:Collection)->Result<()> {
        data.turns.retain(|turn| self.config.session.as_ref().is_none_or(|id|turn["sessionId"]==*id));
        for turn in &data.turns {
            ensure!(usage::timestamp(&turn["endedAt"]).is_some_and(|n| n>0),
                "会话 {} 的回合 {} 缺少有效结束时间",turn["sessionId"],turn["turnId"]);
        }
        if let Some(from)=self.since {
            data.turns.retain(|turn| usage::timestamp(&turn["endedAt"]).is_some_and(|time|time>=from));
        }
        for turn in &data.turns {
            if self.summary.ids.insert(self.key.turn_id(turn)?) {
                let reqs=turn["requests"].as_array().context("请求记录无效")?;
                self.summary.requests+=reqs.len();
                for req in reqs {
                    for field in ["inputTokens","outputTokens","cacheReadTokens","cacheWriteTokens"] {
                        self.summary.tokens+=usage::count(&req["usage"][field]);
                    }
                }
            }
        }
        if !self.config.dry_run {
            self.summary.added+=storage::insert(&mut self.db,&self.key,data,self.mode)?;
        }
        Ok(())
    }

    fn running(&self,app:&str)->Result<()> {
        if !self.config.dry_run {checkpoint(&self.db,"running",app,self.summary.added,None)?;}
        Ok(())
    }

    fn codex(&mut self,full:bool,concurrent:usize)->Result<()> {
        let config=self.config;
        let track=!config.dry_run && config.since.is_none() && config.session.is_none() && config.data_dir.is_none();
        if track {
            self.db.execute_batch("CREATE TABLE IF NOT EXISTS scanned(path TEXT PRIMARY KEY,size INTEGER,mtime INTEGER);
                CREATE TABLE IF NOT EXISTS scanner(version INTEGER NOT NULL);")?;
        }
        let files=changed(&self.db,config.data_dir.as_deref(),full,config.session.as_deref())?;
        self.summary.files=files.len();
        let pool=rayon::ThreadPoolBuilder::new().num_threads(concurrent).build()?;
        let mut failures=Vec::new();
        for part in files.chunks(4*concurrent) {
            let results=pool.install(|| part.par_iter().map(|file|codex::scan_file(&file.path)).collect::<Vec<_>>());
            for (result,file) in results.into_iter().zip(part) {
                match result.and_then(|data| self.take(data)) {
                    Ok(()) if track => {
                        self.db.execute("INSERT OR REPLACE INTO scanned VALUES(?,?,?)",
                            params![file.path.to_string_lossy(),file.size,file.modified])?;
                    }
                    Ok(()) => {}
                    Err(error) => failures.push(format!("{} · {error:#}",file.path.display())),
                }
            }
            self.running("codex")?;
        }
        ensure!(failures.is_empty(),"{} 个会话读取失败。{}",failures.len(),failures.join("\n"));
        Ok(())
    }

    fn read(&mut self,host:&str,full:bool,concurrent:usize)->Result<()> {
        let dir=self.config.data_dir.as_deref();
        let only=self.config.session.as_deref();
        let data=match host {
            "codex"=>return self.codex(full,concurrent),
            "antigravity"|"antigravity-cli"|"antigravity-app"=>agy::scan(host,dir,only),
            "opencode"=>opencode::scan(dir,only),
            "deepseek-harness"=>deepseek::scan(dir,only),
            "claude-code"=>claude::scan(dir,only),
            "pi"=>pi::scan(dir,only),
            "openclaw"=>openclaw::scan(dir,only),
            _=>anyhow::bail!("未知应用 {host}"),
        }?;
        self.take(data)
    }

    fn run(&mut self,target:&str,full:bool,concurrent:usize)->Result<()> {
        let mut failures=Vec::new();
        for host in catalog::histories(target,self.config.data_dir.is_some()) {
            self.running(host)?;
            let before=self.summary.added;
            let result=self.read(host,full,concurrent);
            let error=result.err().map(|e|format!("{} · {e:#}",catalog::label(host)));
            if !self.config.dry_run {
                let origin=storage::Origin {harness:host.to_owned(),event:None};
                storage::log(&self.db,"index",self.summary.added-before,0,0,error.as_deref(),[&origin])?;
            }
            if let Some(reason)=error {failures.push(reason);}
        }
        ensure!(failures.is_empty(),"{}",failures.join("\n"));
        if target=="all" && self.since.is_none() && self.config.session.is_none() && !self.config.dry_run {
            let tx=self.db.transaction()?;
            tx.execute("DELETE FROM scanner",[])?;
            tx.execute("INSERT INTO scanner(version) VALUES(?)",[SCAN_VERSION])?;
            tx.commit()?;
        }
        Ok(())
    }
}

pub fn scan()->Result<Value> {execute(&History::default(),false,Import::History)}
pub fn retry()->Result<Value> {
    let db=storage::open()?;
    let raw:String=db.query_row("SELECT value FROM preferences WHERE key='retryScan'",[],|r|r.get(0))
        .context("找不到需要重试的导入任务")?;
    let (mut config,local):(History,bool)=serde_json::from_str(&raw)?;
    config.include_local=false;
    config.include_reported=false;
    config.binding=None;
    execute(&config,false,if local {Import::Local} else {Import::History})
}
pub fn scan_with(config:&History,sync:bool)->Result<Value> {
    execute(config,sync,if sync {Import::History} else {Import::Local})
}

fn execute(config:&History,sync:bool,mode:Import<'static>)->Result<Value> {
    let start=Instant::now();
    let target=catalog::history(&config.harness)?;
    if let Some(path)=&config.data_dir {
        ensure!(target!="all","自定义数据目录需要选择单个应用");
        ensure!(path.try_exists()?,"指定的数据目录不存在");
    }
    ensure!(sync || !(config.include_reported || config.include_local),"仅导入本机时请关闭同步选项");
    let since=config.since.as_deref().map(since).transpose()?;
    let concurrent=config.concurrency.unwrap_or(6);
    ensure!((1..=16).contains(&concurrent),"历史扫描并发数必须介于 1 和 16");
    let scoped=target!="all" || since.is_some() || config.session.is_some() || config.include_reported || config.include_local;
    let db=storage::open()?;
    let binding=if config.include_local {
        let name=config.upstream.as_deref().context("请指定允许同步本机专用记录的服务")?;
        let target=profiles::description(&db,name)?;
        ensure!(target["enabled"]==true && !profiles::options(&db)?.0,"请先启用所选服务并恢复同步");
        let id=target["binding"].as_str().context("服务绑定无效")?;
        ensure!(config.binding.as_deref().is_none_or(|v|v==id),"设备已变更，请重新确认同步范围");
        Some(id.to_owned())
    } else {None};
    let lock=index_lock()?;
    lock.try_lock().context("已有历史扫描正在进行")?;
    let key=storage::identity(&db,None)?;
    if !config.dry_run {
        db.execute("INSERT OR REPLACE INTO preferences VALUES('retryScan',?)",
            [serde_json::to_string(&(config,mode==Import::Local))?])?;
    }
    let mut scan=Scan{db,key,mode,config,since,summary:Summary::default()};
    let full=scoped || config.dry_run || mode==Import::Local;
    let result=scan.run(target,full,concurrent);
    let summary=scan.summary;
    if !config.dry_run {
        let error=result.as_ref().err().map(|e|format!("{e:#}"));
        checkpoint(&scan.db,if error.is_some() {"failed"} else {"done"},target,summary.added,error.as_deref())?;
        if result.is_ok() {scan.db.execute("DELETE FROM preferences WHERE key='retryScan'",[])?;}
    }
    result?;
    drop(lock);
    let ids=summary.ids.into_iter().collect::<Vec<_>>();
    let confirmed=if sync && !config.dry_run {
        sender::send(config.upstream.as_deref(),scoped.then_some(&ids),config.include_reported,None,
            config.concurrency,binding.as_deref())?
    } else {0};
    Ok(json!({"added":summary.added,"matched":ids.len(),"requests":summary.requests,"tokens":summary.tokens,
        "confirmed":confirmed,"dryRun":config.dry_run,"codexFiles":summary.files,"elapsedMs":start.elapsed().as_millis()}))
}
