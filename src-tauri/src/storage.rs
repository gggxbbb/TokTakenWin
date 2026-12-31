use crate::{client::{Identity,Profile,protect}, integration, profiles, usage::count};
use anyhow::{Result, ensure};
use rusqlite::{Connection,OptionalExtension,params};
use serde_json::{Value,json};
use std::{fs::{self,File},time::Duration};
use uuid::Uuid;

mod schema;
mod records;
pub use records::{insert, Import};

#[cfg(test)]
pub fn isolated()->Result<Connection> {
    let db=Connection::open_in_memory()?;
    db.pragma_update(None,"foreign_keys",true)?;
    schema::migrate(&db,0)?;
    Ok(db)
}

pub fn gate() -> Result<File> {
    let dir = integration::root();
    fs::create_dir_all(&dir)?;
    let lock = File::options().create(true).truncate(false).write(true).open(dir.join("permission.lock"))?;
    lock.lock()?;
    Ok(lock)
}

pub fn open() -> Result<Connection> {
    let dir = integration::root();
    fs::create_dir_all(&dir)?;
    let db = Connection::open(dir.join("usage.sqlite"))?;
    db.busy_timeout(Duration::from_secs(10))?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;")?;
    let version=||db.query_row("PRAGMA user_version",[],|r|r.get::<_,i64>(0));
    let initial=version()?;
    ensure!(initial<=schema::VERSION,"数据库来自更新版本，请先更新 TokTakenWin");
    if initial==schema::VERSION {return Ok(db)}
    let init=File::options().write(true).create(true).truncate(false).open(dir.join("database.lock"))?;
    init.lock()?;
    schema::migrate(&db,version()?)?;
    Ok(db)
}

pub fn device(db:&Connection) -> Result<Option<Profile>> {
    profiles::get(db,profiles::PRIMARY)
}

pub fn identity(db:&Connection, legacy:Option<Identity>) -> Result<Identity> {
    let read = || db.query_row("SELECT value FROM secrets WHERE name='identity'",[],|r|r.get::<_,Vec<u8>>(0));
    if read().optional()?.is_none() {
        let key = match legacy {
            Some(value) => value.0,
            None => {
                let mut secret=[0u8;32];
                getrandom::fill(&mut secret).map_err(|e|anyhow::anyhow!("{e}"))?;
                secret
            }
        };
        db.execute("INSERT OR IGNORE INTO secrets VALUES ('identity',?)",[protect(&key,true)?])?;
    }
    let raw = protect(&read()?,false)?;
    Identity::load(db, raw.try_into().map_err(|_|anyhow::anyhow!("本地标识密钥无效"))?)
}

pub fn configure(profile:Option<Profile>, legacy:Option<Identity>) -> Result<()> {
    if let Some(profile) = profile {
        profiles::add(profiles::PRIMARY,profile,legacy,true)
    } else {
        profiles::remove(profiles::PRIMARY)
    }
}

fn random_name() -> String {
    format!("项目-{}", &Uuid::new_v4().simple().to_string()[..8])
}

fn resolve(db:&Connection, row:&Value) -> Result<Option<String>> {
    let Some(path) = row["projectKey"].as_str().and_then(crate::project_key) else { return Ok(None) };
    if matches!(row["harness"].as_str(), Some("antigravity-app" | "antigravity-cli")) {
        let mut query = db.prepare_cached("SELECT id FROM projects
            WHERE path IN (?1,lower(substr(?1,1,1))||substr(?1,2))")?;
        let mut matches = query.query([&path])?;
        if let Some(first) = matches.next()? {
            let id = first.get(0)?;
            return Ok(if matches.next()?.is_none() { Some(id) } else { None });
        }
    } else if let Some(id) = db.prepare_cached("SELECT id FROM projects WHERE path=?")?
        .query_row([&path], |r|r.get(0)).optional()? {
        return Ok(Some(id));
    }
    let id = Uuid::new_v4().simple().to_string();
    db.execute("INSERT INTO projects(id,path,alias) VALUES(?,?,?)",params![id,path,random_name()])?;
    Ok(Some(id))
}

pub fn rename(id:String,name:String) -> Result<()> {
    let name = name.trim();
    ensure!(name.chars().count()<=64 && !name.chars().any(char::is_control),"别名最多 64 个字符");
    let alias = if name.is_empty() {random_name()} else {name.to_owned()};
    let n = open()?.execute("UPDATE projects SET alias=? WHERE id=?",params![alias,id])?;
    ensure!(n==1,"找不到该项目");
    Ok(())
}

#[derive(serde::Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Origin {
    pub harness: String,
    pub event: Option<String>,
}

pub fn log<'a>(db:&Connection,kind:&str,n:usize,duplicates:usize,status:u16,error:Option<&str>,
    origins:impl IntoIterator<Item=&'a Origin>) -> Result<()> {
    log_delivery(db,None,kind,n,duplicates,status,error,origins)
}

#[allow(clippy::too_many_arguments)]
pub fn log_delivery<'a>(db:&Connection,target:Option<&str>,kind:&str,n:usize,duplicates:usize,status:u16,
    error:Option<&str>,origins:impl IntoIterator<Item=&'a Origin>)->Result<()> {
    let sources = origins.into_iter().collect::<std::collections::BTreeSet<_>>();
    db.execute("INSERT INTO activity(at,target,kind,n,duplicates,status,error,sources) VALUES(unixepoch(),?,?,?,?,?,?,?)",
        params![target,kind,n,duplicates,status,error,serde_json::to_string(&sources)?])?;
    db.execute("DELETE FROM activity WHERE rowid <= (SELECT MAX(rowid) FROM activity)-1000",[])?;
    Ok(())
}

fn recent_activity(db:&Connection) -> Result<Vec<Value>> {
    let mut q = db.prepare("SELECT at,kind,n,duplicates,status,error,sources,target FROM activity ORDER BY rowid DESC LIMIT 20")?;
    let mut rows = q.query([])?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        let kind: String = row.get(1)?;
        let error: Option<String> = row.get(5)?;
        let mut message = error.as_deref();
        let mut sources: Vec<Value> = serde_json::from_str(&row.get::<_,String>(6)?)?;
        // 旧记录只在失败时包含命令名，Antigravity 的共享命令无法区分两个产品。
        if kind == "hook" && sources.is_empty()
            && let Some((host, detail)) = message.and_then(|s| s.split_once(" · "))
            && let Some((event, reason)) = detail.split_once(" · ")
        {
            let harness = if host == "antigravity-cli" { "antigravity" } else { host };
            sources.push(json!({"harness":harness, "event":event}));
            message = Some(reason);
        }
        entries.push(json!({"at":row.get::<_,i64>(0)?,"target":row.get::<_,Option<String>>(7)?,"kind":kind,"count":row.get::<_,i64>(2)?,
            "duplicates":row.get::<_,i64>(3)?,"status":row.get::<_,u16>(4)?,"error":message,"sources":sources}));
    }
    Ok(entries)
}

pub fn projects(target:&str) -> Result<Value> {
    let db = open()?;
    let mut q = db.prepare("SELECT p.id,p.path,p.alias,coalesce(a.allowed,0),coalesce(u.turns,0),coalesce(u.tokens,0)
        FROM projects p LEFT JOIN access a ON a.target=? AND a.project=p.id
        LEFT JOIN (SELECT project,sum(turns) turns,sum(input+output+cache) tokens,
        max(ended) recent FROM usage GROUP BY project) u ON u.project=p.id ORDER BY recent DESC,p.path")?;
    let rows = q.query_map([target],|r|Ok(json!({
        "id":r.get::<_,String>(0)?,"path":r.get::<_,String>(1)?,"alias":r.get::<_,String>(2)?,
        "allowed":r.get::<_,bool>(3)?,"turns":r.get::<_,i64>(4)?,"tokens":r.get::<_,i64>(5)?
    })))?.collect::<rusqlite::Result<Vec<Value>>>()?;
    Ok(Value::Array(rows))
}

pub fn snapshot(days:i64) -> Result<Value> {
    ensure!((1..=3660).contains(&days),"统计天数无效");
    let db = open()?;
    let targets=profiles::list(&db)?;
    let host=targets.iter().find(|t|t["name"]==profiles::PRIMARY)
        .and_then(|t|t["host"].as_str()).unwrap_or_default();
    let (paused,debug)=profiles::options(&db)?;
    let sum=|key:&str|targets.iter().map(|t|count(&t[key])).sum::<u64>();
    let indexed=db.query_row("SELECT count(*) FROM turns",[],|r|r.get::<_,usize>(0))?;
    let since = (chrono::Local::now().date_naive()-chrono::Duration::days(days-1)).to_string();
    let groups = |key:&str,column:&str,order:&str| -> Result<Vec<Value>> {
        let mut q = db.prepare(&format!("SELECT {column},sum(input),sum(output),sum(cache),
            sum(requests),sum(turns),sum(input+output+cache) FROM usage
            WHERE ended>=unixepoch(?1,'utc') AND ended<=unixepoch()+60 GROUP BY 1 ORDER BY {order}"))?;
        Ok(q.query_map([&since],|r| Ok(json!({
            (key): r.get::<_,String>(0)?,"input":r.get::<_,i64>(1)?,"output":r.get::<_,i64>(2)?,
            "cache":r.get::<_,i64>(3)?,"requests":r.get::<_,i64>(4)?,
            "turns":r.get::<_,i64>(5)?,"tokens":r.get::<_,i64>(6)?
        })))?.collect::<rusqlite::Result<_>>()?)
    };
    let daily = groups("date","date(ended,'unixepoch','localtime')","1")?;
    let sources = groups("harness","harness","7 DESC")?;
    let activity = recent_activity(&db)?;
    let (hooks,errors,details)=integration::details(&db);
    let welcome:bool=db.query_row("SELECT NOT EXISTS(SELECT 1 FROM preferences WHERE key='welcome' AND value='done')",[],|r|r.get(0))?;
    let local_only:usize=db.query_row("SELECT count(*) FROM turns WHERE local_only=1",[],|r|r.get(0))?;
    Ok(json!({"host":host,"now":chrono::Utc::now().timestamp(),"pending":sum("pending"),"livePending":sum("livePending"),
        "targets":targets,"paused":paused,"debug":debug,"indexed":indexed,"history":sum("history"),
        "welcome":welcome,"scan":crate::history::progress(&db)?,"localOnly":local_only,"apps":crate::catalog::APPS,
        "hooks":hooks,"hookErrors":errors,"hookDetails":details,"daily":daily,"sources":sources,"activity":activity}))
}
