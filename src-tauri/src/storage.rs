use crate::{client::{Identity,Profile,protect}, integration, profiles, usage::{count,timestamp}, Collection};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection,OptionalExtension,TransactionBehavior,params};
use serde_json::{Value,json};
use std::{fs::{self,File},time::Duration};
use uuid::Uuid;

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
    ensure!(initial<=3,"数据库来自更新版本，请先更新 TokTakenWin");
    if initial==3 {return Ok(db)}
    let init=File::options().write(true).create(true).truncate(false).open(dir.join("database.lock"))?;
    init.lock()?;
    if version()? == 0 {
        db.execute_batch("
            PRAGMA journal_mode=WAL;
            BEGIN IMMEDIATE;
            CREATE TABLE IF NOT EXISTS secrets(name TEXT PRIMARY KEY, value BLOB NOT NULL);
            CREATE TABLE IF NOT EXISTS projects(
                id TEXT PRIMARY KEY, path TEXT NOT NULL UNIQUE, alias TEXT NOT NULL,
                allowed INTEGER NOT NULL DEFAULT 0 CHECK(allowed IN (0,1)));
            CREATE TABLE IF NOT EXISTS turns(
                id TEXT PRIMARY KEY, project TEXT REFERENCES projects(id), harness TEXT NOT NULL,
                ended INTEGER NOT NULL, input INTEGER NOT NULL, output INTEGER NOT NULL,
                cache INTEGER NOT NULL, requests INTEGER NOT NULL,
                payload TEXT NOT NULL, sent INTEGER NOT NULL DEFAULT 0);
            CREATE INDEX IF NOT EXISTS turns_ended ON turns(ended);
            CREATE INDEX IF NOT EXISTS turns_project ON turns(project,sent);
            CREATE TABLE IF NOT EXISTS settled(id TEXT PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS live(
                id TEXT PRIMARY KEY, project TEXT REFERENCES projects(id), harness TEXT NOT NULL,
                ended INTEGER NOT NULL, input INTEGER NOT NULL, output INTEGER NOT NULL,
                cache INTEGER NOT NULL, payload TEXT NOT NULL, sent INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE IF NOT EXISTS activity(
                at INTEGER NOT NULL,kind TEXT NOT NULL,n INTEGER NOT NULL,
                duplicates INTEGER NOT NULL,status INTEGER NOT NULL,error TEXT);
            CREATE VIEW IF NOT EXISTS usage AS
                SELECT project,harness,ended,input,output,cache,requests,1 AS turns FROM turns
                UNION ALL SELECT project,harness,ended,input,output,cache,1,0 FROM live
                    WHERE ended >= unixepoch()-1800;
            PRAGMA user_version=1;
            COMMIT;")?;
    }
    if version()? < 2 {
        profiles::migrate(&db)?;
    }
    if version()? == 2 {
        let tx = db.unchecked_transaction()?;
        tx.execute_batch("
            ALTER TABLE activity ADD COLUMN sources TEXT NOT NULL DEFAULT '[]';
            ALTER TABLE turns ADD COLUMN hook_event TEXT;
            ALTER TABLE live ADD COLUMN hook_event TEXT;
            ALTER TABLE turns ADD COLUMN project_conflict INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE live ADD COLUMN project_conflict INTEGER NOT NULL DEFAULT 0;
            CREATE TABLE agy_offsets(file BLOB PRIMARY KEY, position INTEGER NOT NULL, anchor BLOB NOT NULL);
            PRAGMA user_version=3;")?;
        tx.commit()?;
    }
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
    Ok(Identity(raw.try_into().map_err(|_|anyhow::anyhow!("本地标识密钥无效"))?))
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

fn counters(usage:&Value) -> [u64;3] {
    [count(&usage["inputTokens"]),count(&usage["outputTokens"]),
     count(&usage["cacheReadTokens"])+count(&usage["cacheWriteTokens"])]
}

// 仅用同一会话、同一批请求的工作区证据补齐空归属。保留已有的授权、匿名编号和回执。
fn restore_project(db:&Connection, id:&str, project:&str, body:&Value, totals:[u64;3]) -> Result<()> {
    let mut q = db.prepare_cached("SELECT payload FROM turns
        WHERE id=?1 AND project IS NULL AND project_conflict=0 AND harness=?2
        AND input=?3 AND output=?4 AND cache=?5
        AND NOT EXISTS(SELECT 1 FROM receipts WHERE kind='history' AND record=?1)")?;
    let previous: Option<String> = q.query_row(
        params![id, body["harness"].as_str(), totals[0], totals[1], totals[2]], |r| r.get(0)
    ).optional()?;
    let Some(previous) = previous else { return Ok(()) };
    let stored: Value = serde_json::from_str(&previous)?;
    let old = stored["requests"].as_array().context("历史请求记录无效")?;
    let new = body["requests"].as_array().context("请求记录无效")?;
    if stored["sessionId"] == body["sessionId"] && old.len() == new.len()
        && old.iter().zip(new).all(|(a,b)| a["requestId"] == b["requestId"])
    {
        db.execute("UPDATE turns SET project=? WHERE id=?", params![project,id])?;
    }
    Ok(())
}

pub fn insert(db:&mut Connection, key:&Identity, data:Collection, event:Option<&str>) -> Result<usize> {
    if data.turns.is_empty() && data.pulses.is_empty() && data.agy_cursor.is_none() {return Ok(0)}
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut added = 0;
    tx.execute("DELETE FROM live WHERE ended < unixepoch()-1800",[])?;
    for turn in data.turns {
        let body = key.encode(&turn,false)?;
        let id = body["turnId"].as_str().context("缺少回合编号")?;
        let mut project = resolve(&tx,&turn)?;
        let agy = matches!(body["harness"].as_str(), Some("antigravity-app" | "antigravity-cli"));
        let mut conflict = turn["workspaceConflict"] == true;
        let ended = timestamp(&body["endedAt"]).context("缺少结束时间")?/1000;
        let items = body["requests"].as_array().context("缺少请求")?;
        let mut totals = [0u64;3];
        for item in items {
            for (total,value) in totals.iter_mut().zip(counters(&item["usage"])) { *total += value; }
            if agy && !conflict {
                conflict = tx.prepare_cached("SELECT 1 FROM live WHERE id=?1 AND
                    (project_conflict=1 OR (project IS NOT NULL AND ?2 IS NOT NULL AND project<>?2))")?
                    .exists(params![item["requestId"].as_str(),project])?;
            }
        }
        if conflict { project = None; }
        let inserted = tx.prepare_cached("INSERT INTO turns(id,project,harness,ended,input,output,cache,requests,payload,hook_event,project_conflict)
            VALUES (?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO NOTHING")?
            .execute(params![id,project,body["harness"].as_str(),ended,totals[0],totals[1],totals[2],items.len(),body.to_string(),event,conflict])?;
        if inserted==0 {
            tx.prepare_cached("UPDATE turns SET project=NULL,project_conflict=1 WHERE id=?1 AND
                (?2 OR (project IS NOT NULL AND project IS NOT ?3 AND (?3 IS NOT NULL OR NOT ?4)))")?
                .execute(params![id,conflict,project,agy])?;
            if turn["confirmedWorkspace"] == true && let Some(project) = &project {
                restore_project(&tx,id,project,&body,totals)?;
            }
            continue;
        }
        added += 1;
        for item in items {
            let rid = item["requestId"].as_str().context("缺少请求编号")?;
            tx.prepare_cached("INSERT OR IGNORE INTO settled VALUES (?)")?.execute([rid])?;
            tx.prepare_cached("DELETE FROM live WHERE id=?")?.execute([rid])?;
        }
    }
    for pulse in data.pulses {
        let body = key.encode(&pulse,true)?;
        let project = resolve(&tx,&pulse)?;
        for item in body["requests"].as_array().context("缺少实时用量")? {
            let rid = item["requestId"].as_str().context("缺少实时请求编号")?;
            let [input,output,cache] = counters(item);
            let ended = timestamp(&item["occurredAt"]).context("缺少实时请求时间")?/1000;
            let payload = json!({"harness":body["harness"],"identityVersion":2,"requests":[item]});
            added += tx.prepare_cached("INSERT INTO live(id,project,harness,ended,input,output,cache,payload,hook_event,project_conflict)
                SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10 WHERE NOT EXISTS(SELECT 1 FROM settled WHERE id=?1)
                ON CONFLICT(id) DO UPDATE SET project=CASE WHEN live.project IS excluded.project THEN live.project END,
                    project_conflict=live.project_conflict OR excluded.project_conflict OR
                        (live.project IS NOT NULL AND excluded.project IS NOT NULL AND live.project<>excluded.project),
                    ended=excluded.ended,input=excluded.input,output=excluded.output,cache=excluded.cache,
                    payload=excluded.payload,hook_event=excluded.hook_event,sent=0 WHERE excluded.input+excluded.output+excluded.cache
                    >live.input+live.output+live.cache OR live.project IS NOT excluded.project OR excluded.project_conflict")?
                .execute(params![rid,project,body["harness"].as_str(),ended,input,output,cache,payload.to_string(),event,pulse["workspaceConflict"]==true])?;
        }
    }
    if let Some(cursor) = data.agy_cursor { cursor.save(&tx)?; }
    tx.commit()?;
    Ok(added)
}

#[derive(serde::Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Origin {
    pub harness: String,
    pub event: Option<String>,
}

pub fn log<'a>(db:&Connection,kind:&str,n:usize,duplicates:usize,status:u16,error:Option<&str>,
    origins:impl IntoIterator<Item=&'a Origin>) -> Result<()> {
    let sources = origins.into_iter().collect::<std::collections::BTreeSet<_>>();
    db.execute("INSERT INTO activity(at,kind,n,duplicates,status,error,sources) VALUES(unixepoch(),?,?,?,?,?,?)",
        params![kind,n,duplicates,status,error,serde_json::to_string(&sources)?])?;
    db.execute("DELETE FROM activity WHERE rowid <= (SELECT MAX(rowid) FROM activity)-1000",[])?;
    Ok(())
}

fn recent_activity(db:&Connection) -> Result<Vec<Value>> {
    let mut q = db.prepare("SELECT at,kind,n,duplicates,status,error,sources FROM activity ORDER BY rowid DESC LIMIT 20")?;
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
        entries.push(json!({"at":row.get::<_,i64>(0)?,"kind":kind,"count":row.get::<_,i64>(2)?,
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
    Ok(json!({"host":host,"now":chrono::Utc::now().timestamp(),"pending":sum("pending"),"livePending":sum("livePending"),
        "targets":targets,"paused":paused,"debug":debug,"indexed":indexed,"history":sum("history"),
        "hooks":integration::status()?,"daily":daily,"sources":sources,"activity":activity}))
}
