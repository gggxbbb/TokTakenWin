use crate::{client::Profile, integration, profiles, storage};
use anyhow::{bail, ensure, Context, Result};
use chrono::Utc;
use reqwest::blocking::Client;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    fs::{OpenOptions, TryLockError},
    thread,
    num::NonZeroU32,
    time::Duration,
};

const PARALLEL: usize = 4;
const HISTORY_COUNT: usize = 200;
const HISTORY_BYTES: usize = 512 * 1024;
pub fn history_limiter()->governor::DefaultDirectRateLimiter {
    let quota=governor::Quota::per_second(NonZeroU32::new(5).unwrap())
        .allow_burst(NonZeroU32::new(12).unwrap());
    governor::RateLimiter::direct(quota)
}
const LIVE_COUNT: usize = 100;
const LIVE_TTL: i64 = 300;

#[cfg(test)]
mod privacy_tests;

// 只选择本轮已授权的项目编号。路径和本地别名均不读入发送线程。
const LIVE_SQL: &str = "
    SELECT t.id, a.wire, t.payload, t.hook_event FROM live t
    JOIN access a ON a.project=t.project AND a.allowed=1 AND a.target=?1
    WHERE t.ended BETWEEN ?2 AND ?3 AND NOT EXISTS(
        SELECT 1 FROM receipts r WHERE r.target=a.target AND r.kind='realtime' AND r.record=t.id)
    ORDER BY t.ended, t.id LIMIT ?4";
const HISTORY_SQL: &str = "
    SELECT t.id, a.wire, t.payload, t.hook_event FROM turns t
    JOIN access a ON a.project=t.project AND a.allowed=1 AND a.target=?1
    WHERE NOT EXISTS(SELECT 1 FROM receipts r WHERE r.target=a.target AND r.kind='history' AND r.record=t.id)
        AND (?2=0 OR t.id IN (SELECT id FROM sync_scope))
    ORDER BY t.ended, t.id LIMIT ?3";

struct Record {
    id: String,
    project: String,
    payload: String,
    origin: storage::Origin,
}

fn valid_id(raw: &str) -> bool {
    raw.len() == 32 && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

// 即使旧版本队列中混入了本地字段，也不能把它们带到网络上。
fn allowed_shape(value: &Value) -> bool {
    let Some(fields) = value.as_object() else { return false };
    fields.iter().all(|(name, v)| match name.as_str() {
        "sessionId" | "turnId" | "requestId" | "parentTurnId" => {
            v.as_str().is_some_and(valid_id)
        }
        "requests" | "cacheWriteTiers" => v.as_array().is_some_and(|a| a.iter().all(allowed_shape)),
        "usage" => allowed_shape(v),
        "identityVersion" | "harness" | "harnessVersion" | "status" | "startedAt" | "endedAt"
        | "durationMs" | "durationSource" | "sequence" | "model" | "provider" | "type"
        | "reasoningEffort" | "ttftMs" | "streaming" | "stopReason" | "inputTokens"
        | "outputTokens" | "cacheReadTokens" | "cacheWriteTokens" | "reasoningTokens"
        | "tokens" | "ttlSeconds" | "occurredAt" => !v.is_object() && !v.is_array(),
        _ => false,
    })
}

impl Record {
    fn load(row: &rusqlite::Row<'_>) -> Result<(Self, Value)> {
        let payload: String = row.get(2)?;
        let mut value: Value = serde_json::from_str(&payload).context("队列数据格式无效")?;
        let harness = value["harness"].as_str().filter(|s| !s.is_empty()).context("队列中缺少应用名称")?;
        let record = Self { id: row.get(0)?, project: row.get(1)?, payload,
            origin: storage::Origin { harness: harness.to_owned(), event: row.get("hook_event")? } };
        ensure!(
            valid_id(&record.project) && value["identityVersion"] == 2
                && value["requests"].as_array().is_some_and(|a| !a.is_empty())
                && allowed_shape(&value),
            "队列包含无效的统计字段"
        );
        value["projectId"] = json!(record.project);
        Ok((record, value))
    }
}

#[derive(Default)]
struct Batch {
    records: Vec<Record>,
    bodies: Vec<Value>,
}

fn live_batches(conn: &Connection, target:&str, max:usize) -> Result<Vec<Batch>> {
    let now = Utc::now().timestamp();
    let mut stmt = conn.prepare_cached(LIVE_SQL)?;
    let mut rows = stmt.query(params![target, now - LIVE_TTL, now, max.min(LIVE_COUNT * PARALLEL)])?;
    let mut batches: Vec<Batch> = Vec::new();
    while let Some(row) = rows.next()? {
        let (record, mut value) = Record::load(row)?;
        ensure!(value["requests"].as_array().is_some_and(|a| a.len() == 1), "实时队列请求数量无效");
        let existing = batches.iter_mut().find(|batch| {
            batch.records.len() < LIVE_COUNT
                && batch.bodies[0]["harness"] == value["harness"]
                && batch.bodies[0]["projectId"] == value["projectId"]
        });
        if let Some(batch) = existing {
            let request = value["requests"][0].take();
            batch.bodies[0]["requests"].as_array_mut().context("实时请求格式无效")?.push(request);
            batch.records.push(record);
        } else if batches.len() < PARALLEL {
            batches.push(Batch { records: vec![record], bodies: vec![value] });
        }
    }
    Ok(batches)
}

fn history_batches(conn: &Connection,target:&str,limited:bool,max:usize,parallel:usize) -> Result<Vec<Batch>> {
    conn.execute_batch("CREATE TEMP TABLE IF NOT EXISTS sync_scope(id TEXT PRIMARY KEY)")?;
    let mut stmt = conn.prepare_cached(HISTORY_SQL)?;
    let mut rows = stmt.query(params![target,limited,max.min(parallel * HISTORY_COUNT)])?;
    let mut batches = Vec::new();
    let mut current = Batch::default();
    // 与 Profile::post 的 UTF-8 请求体一致，计入封装、逗号和随机项目编号。
    let overhead = br#"{"turns":[]}"#.len();
    let mut bytes = overhead;
    while let Some(row) = rows.next()? {
        let (record, value) = Record::load(row)?;
        let size = serde_json::to_vec(&value)?.len();
        // 超过批次目标的单轮独立压缩发送，保留请求与回合的完整关系。
        if !current.records.is_empty()
            && (current.records.len() >= HISTORY_COUNT || bytes + 1 + size > HISTORY_BYTES)
        {
            batches.push(std::mem::take(&mut current));
            if batches.len() == parallel {
                return Ok(batches);
            }
            bytes = overhead;
        }
        bytes += size + usize::from(!current.records.is_empty());
        current.records.push(record);
        current.bodies.push(value);
    }
    if !current.records.is_empty() {
        batches.push(current);
    }
    Ok(batches)
}

fn kind(live: bool) -> &'static str {
    if live { "realtime" } else { "history" }
}

fn receipt(
    conn: &Connection, target:&str, batch: &Batch, live: bool, duplicates: usize, status: u16, error:Option<&str>,
) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    // 采集进程可能在请求期间补充用量，旧回执不能确认更新后的记录。
    {
        let table=if live {"live"} else {"turns"};
        let mut update=tx.prepare_cached(&format!(
            "INSERT OR REPLACE INTO receipts(target,kind,record,status,error)
             SELECT a.target,?2,t.id,?3,?4 FROM {table} t JOIN access a ON a.project=t.project
             WHERE a.target=?1 AND t.id=?5 AND a.wire=?6 AND t.payload=?7 AND a.allowed=1"
        ))?;
        for row in &batch.records {
            update.execute(params![target,kind(live),status,error,row.id,row.project,row.payload])?;
        }
    }
    storage::log(&tx, kind(live), batch.records.len(), duplicates, status, error,
        batch.records.iter().map(|r| &r.origin))?;
    tx.commit()?;
    Ok(())
}

struct Failure {
    status: u16,
    message: &'static str,
    delay: Option<Duration>,
}

// 仅记录固定的错误类别和状态码。网络错误详情可能包含网址和响应内容。
fn classify(error: &anyhow::Error) -> Failure {
    let message = error.to_string();
    if let Some(seconds) = message.strip_prefix("HTTP 429 retry ") {
        let seconds = seconds.parse::<u64>().unwrap_or(2).clamp(1, 3600);
        return Failure {
            status: 429, message: "服务端限制了上报频率",
            delay: Some(Duration::from_secs(seconds)),
        };
    }
    let network = error.downcast_ref::<reqwest::Error>();
    let status = message.strip_prefix("HTTP ").or_else(|| message.strip_prefix("实时上报返回异常状态 "))
        .and_then(|s| s.parse::<u16>().ok())
        .or_else(|| network.and_then(|e| e.status()).map(|s| s.as_u16())).unwrap_or(0);
    let message = match status {
        401 | 403 => "服务端拒绝了设备授权",
        413 => "服务端拒绝了过大的请求体",
        400..=599 => "服务端未接受本批用量",
        _ if network.is_some_and(|e| e.is_timeout()) => "上报请求超时",
        _ if network.is_some_and(|e| !e.is_decode()) => "无法连接服务端",
        _ => "未收到有效的服务端回执",
    };
    Failure { status, message, delay: None }
}

fn http_dispatch(device:&Profile,http:&Client,live:bool,batches:&[Batch],
    history:&governor::DefaultDirectRateLimiter)->Vec<Result<(usize,u16)>>{
    thread::scope(|scope| {
        let mut jobs = Vec::with_capacity(batches.len());
        for batch in batches {
            if !live {
                tauri::async_runtime::block_on(history.until_ready());
            }
            jobs.push(scope.spawn(move || device.post(http, &batch.bodies, live)));
        }
        jobs.into_iter().map(|job| {
            job.join().unwrap_or_else(|_| Err(anyhow::anyhow!("上报线程意外终止")))
        }).collect::<Vec<_>>()
    })
}

fn acknowledge(conn:&Connection,target:&str,live:bool,batches:&[Batch],
    replies:Vec<Result<(usize,u16)>>)->Result<(Option<Duration>,usize)>{
    ensure!(replies.len()==batches.len(),"回执批次与请求数不一致");
    // 一批失败时，同轮其他批次已确认的回执仍应分别落盘。
    let mut delay = None;
    let mut confirmed=0;
    let mut failed = None;
    for (batch, result) in batches.iter().zip(replies) {
        match result {
            Ok((duplicates, status)) => {
                receipt(conn,target,batch,live,duplicates,status,None)?;
                confirmed+=batch.records.len();
            }
            Err(err) => {
                let failure = classify(&err);
                if matches!(failure.status,400|413|422) {
                    receipt(conn,target,batch,live,0,failure.status,Some(failure.message))?;
                } else {
                    storage::log(conn, kind(live), batch.records.len(), 0, failure.status, Some(failure.message),
                        batch.records.iter().map(|r| &r.origin))?;
                }
                if failure.delay.is_some() {
                    delay = delay.max(failure.delay);
                } else {
                    failed = Some(failure.message);
                }
            }
        }
    }
    if let Some(reason) = failed {
        bail!("{reason}");
    }
    Ok((delay,confirmed))
}

pub fn drain() -> Result<()> {
    transmit(None,None,false,None,PARALLEL,true,None).map(|_|())
}

pub fn background(relay:&mut crate::relay::Relay)->Result<()> {
    transmit(None,None,false,None,PARALLEL,true,Some(relay)).map(|_|())
}

pub fn diagnostics(name:Option<&str>,repair:bool)->Result<Value>{
    let _guard=if repair {Some(storage::gate()?)}else{None};
    let mut db=storage::open()?;
    let tx=db.transaction()?;
    let result:String=tx.query_row("PRAGMA quick_check",[],|row|row.get(0))?;
    ensure!(result=="ok","本地数据库未通过完整性检查");
    ensure!(!tx.prepare("PRAGMA foreign_key_check")?.exists([])?,"本地数据关联异常");
    if let Some(name)=name {ensure!(profiles::get(&tx,name)?.is_some(),"同步服务不存在");}
    let failures:usize=tx.query_row("SELECT count(*) FROM receipts WHERE error IS NOT NULL
        AND (?1 IS NULL OR target=?1)",[name],|row|row.get(0))?;
    let mut requeued=0;
    if repair {
        for (table,kind) in [("turns","history"),("live","realtime")] {
            let mut q=tx.prepare(&format!("SELECT t.id,a.wire,t.payload,r.target,t.hook_event FROM receipts r
                JOIN {table} t ON t.id=r.record JOIN access a ON a.project=t.project AND a.target=r.target
                WHERE r.kind=?1 AND r.error IS NOT NULL AND a.allowed=1 AND (?2 IS NULL OR r.target=?2)
                AND (?1='history' OR t.ended BETWEEN unixepoch()-300 AND unixepoch())"))?;
            let mut rows=q.query(params![kind,name])?;
            let mut valid=Vec::new();
            while let Some(row)=rows.next()? {
                let (record,value)=Record::load(row)?;
                if (kind=="history" && serde_json::to_vec(&json!({"turns":[value]}))?.len()<=HISTORY_BYTES)
                    || (kind=="realtime" && value["requests"].as_array().is_some_and(|req|req.len()==1)) {
                    valid.push((record.id,row.get::<_,String>(3)?));
                }
            }
            for (id,target) in valid {
                requeued+=tx.execute("DELETE FROM receipts WHERE target=? AND kind=? AND record=? AND error IS NOT NULL",
                    params![target,kind,id])?;
            }
        }
    }
    let unassigned:usize=tx.query_row("SELECT count(*) FROM turns WHERE project IS NULL",[],|row|row.get(0))?;
    let targets=profiles::list(&tx)?.into_iter().filter(|t|name.is_none_or(|n|t["name"]==n)).collect::<Vec<_>>();
    tx.commit()?;
    Ok(json!({"database":result,"targets":targets,"failed":failures-requeued,"requeued":requeued,
        "unassigned":unassigned,"hooks":integration::status()?,"running":crate::resident::running()?}))
}

pub fn send(name:Option<&str>,scope:Option<&[String]>,replay:bool,limit:Option<usize>,parallel:Option<usize>) -> Result<usize> {
    transmit(name,scope,replay,limit,parallel.unwrap_or(PARALLEL),false,None)
}

fn transmit(name:Option<&str>,scope:Option<&[String]>,replay:bool,limit:Option<usize>,parallel:usize,automatic:bool,
    mut relay:Option<&mut crate::relay::Relay>)->Result<usize>{
    let conn = storage::open()?;
    let singleton = OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(integration::root().join("sender.lock"))?;
    match singleton.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) if automatic => return Ok(0),
        Err(TryLockError::WouldBlock) => singleton.lock()?,
        Err(TryLockError::Error(e)) => return Err(e.into()),
    }
    if let Some(link)=relay.as_deref_mut(){link.maintain(&conn)?;}
    let mut names=profiles::enabled(&conn)?;
    if let Some(name)=name {
        ensure!(names.iter().any(|n|n==name),"指定服务不存在、已停用或同步已暂停");
        names.retain(|n|n==name);
    }
    if let Some(ids)=scope {
        conn.execute_batch("CREATE TEMP TABLE sync_scope(id TEXT PRIMARY KEY)")?;
        let tx=conn.unchecked_transaction()?;
        {
            let mut add=tx.prepare("INSERT OR IGNORE INTO sync_scope VALUES(?)")?;
            for id in ids {add.execute([id])?;}
        }
        tx.commit()?;
    }
    let mut sent=0;
    let mut errors=Vec::new();
    let settings=Delivery{limited:scope.is_some(),replay,limit:limit.unwrap_or(usize::MAX),parallel};
    for name in names {
        if let Err(e)=deliver(&conn,&name,settings,&mut sent,relay.as_deref_mut()) {
            errors.push(format!("{name} · {e}"));
        }
    }
    ensure!(errors.is_empty(),"{}",errors.join("，"));
    Ok(sent)
}

#[derive(Clone, Copy)]
struct Delivery {
    limited: bool,
    replay: bool,
    limit: usize,
    parallel: usize,
}

fn deliver(conn:&Connection,target:&str,settings:Delivery,sent:&mut usize,
    mut relay:Option<&mut crate::relay::Relay>) -> Result<()> {
    let Delivery{limited,mut replay,limit,parallel}=settings;
    let mut http=None;
    let history=history_limiter();
    let mut retries = 0;
    while *sent<limit {
        // 授权修改和发送共享同一把锁。等待限流结束后必须重新读取设备与项目权限。
        let gate = storage::gate()?;
        if !profiles::enabled(conn)?.iter().any(|n|n==target) {break}
        if replay {
            ensure!(limited,"重新发送需要明确的扫描范围");
            conn.execute("DELETE FROM receipts WHERE target=?1 AND kind='history' AND error IS NULL
                AND record IN (SELECT t.id FROM turns t JOIN access a ON a.project=t.project
                    JOIN sync_scope s ON s.id=t.id WHERE a.target=?1 AND a.allowed=1)",[target])?;
            replay=false;
        }
        let available=limit-*sent;
        let mut batches=if limited {Vec::new()} else {live_batches(conn,target,available)?};
        let live = !batches.is_empty();
        if !live {
            batches = history_batches(conn,target,limited,available,parallel)?;
        }
        if batches.is_empty() {
            return Ok(());
        }
        let device=profiles::get(conn,target)?.context("设备已断开")?;
        let replies=if let Some(link)=relay.as_deref_mut(){
            let binding:String=conn.query_row("SELECT binding FROM targets WHERE name=?",[target],|r|r.get(0))?;
            let values=batches.iter().map(|b|b.bodies.as_slice()).collect::<Vec<_>>();
            link.dispatch(&binding,&device,&values,live)?
        } else {
            if http.is_none() {http=Some(Profile::http()?);}
            let client=http.as_ref().context("无法初始化网络客户端")?;
            http_dispatch(&device,client,live,&batches,&history)
        };
        let (delay,confirmed)=acknowledge(conn,target,live,&batches,replies)?;
        *sent+=confirmed;
        drop(gate);
        if let Some(duration) = delay {
            retries += 1;
            if retries > 3 {
                bail!("服务端持续限流，未确认的用量已保留在本地");
            }
            thread::sleep(duration);
        } else {
            retries = 0;
        }
    }
    Ok(())
}
