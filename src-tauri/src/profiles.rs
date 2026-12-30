use crate::{client::{Identity,Profile},storage};
use anyhow::{Context,Result,ensure};
use rusqlite::{Connection,OptionalExtension,TransactionBehavior,params};
use serde_json::{Value,json};

pub const PRIMARY: &str = "default";

pub fn migrate(db:&Connection) -> Result<()> {
    let tx=db.unchecked_transaction()?;
    tx.execute_batch("
        CREATE TABLE IF NOT EXISTS options(
            k INTEGER PRIMARY KEY CHECK(k=1),paused INTEGER DEFAULT 0,debug INTEGER DEFAULT 0);
        INSERT OR IGNORE INTO options(k) VALUES(1);
        CREATE TABLE IF NOT EXISTS targets(
            name TEXT PRIMARY KEY,device BLOB NOT NULL, enabled INTEGER NOT NULL DEFAULT 1,
            timeout_ms INTEGER NOT NULL DEFAULT 30000, auto_allow INTEGER NOT NULL DEFAULT 0,
            binding TEXT UNIQUE NOT NULL DEFAULT (lower(hex(randomblob(16)))));
        CREATE TABLE IF NOT EXISTS access(
            target TEXT REFERENCES targets(name) ON DELETE CASCADE,
            project TEXT REFERENCES projects(id) ON DELETE CASCADE,
            wire TEXT NOT NULL,allowed INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(target,project));
        CREATE TABLE IF NOT EXISTS receipts(
            target TEXT REFERENCES targets(name) ON DELETE CASCADE,
            kind TEXT NOT NULL,record TEXT NOT NULL,at INTEGER NOT NULL DEFAULT(unixepoch()),
            status INTEGER NOT NULL,error TEXT,PRIMARY KEY(target,kind,record));
        CREATE INDEX IF NOT EXISTS failed ON receipts(target,error) WHERE error IS NOT NULL;
        CREATE TRIGGER IF NOT EXISTS added_project AFTER INSERT ON projects BEGIN
            INSERT INTO access(target,project,wire,allowed)
            SELECT name,NEW.id,lower(hex(randomblob(16))),auto_allow FROM targets;
        END;
        CREATE TRIGGER IF NOT EXISTS added_device AFTER INSERT ON targets BEGIN
            INSERT INTO access(target,project,wire)
            SELECT NEW.name,id,lower(hex(randomblob(16))) FROM projects;
        END;
        CREATE TRIGGER IF NOT EXISTS remove_pulse AFTER DELETE ON live BEGIN
            DELETE FROM receipts WHERE kind='realtime' AND record=OLD.id;
        END;
        CREATE TRIGGER IF NOT EXISTS refresh_pulse AFTER UPDATE OF payload ON live BEGIN
            DELETE FROM receipts WHERE kind='realtime' AND record=OLD.id;
        END;
        CREATE INDEX IF NOT EXISTS pulse_receipt ON receipts(record) WHERE kind='realtime';
    ")?;
    if tx.query_row("PRAGMA user_version",[],|r|r.get::<_,i64>(0))?==1 {
        tx.execute_batch("
            INSERT INTO targets(name,device) SELECT 'default',value FROM secrets WHERE name='device';
            UPDATE access SET allowed=(SELECT allowed FROM projects WHERE id=project),wire=project;
            INSERT INTO receipts(target,kind,record,status)
                SELECT 'default','history',id,201 FROM turns WHERE sent=1 AND EXISTS(SELECT 1 FROM targets);
            INSERT INTO receipts(target,kind,record,status)
                SELECT 'default','realtime',id,204 FROM live WHERE sent=1 AND EXISTS(SELECT 1 FROM targets);
            DELETE FROM secrets WHERE name='device';
            UPDATE projects SET allowed=0;
            UPDATE turns SET sent=0 WHERE sent=1;
            UPDATE live SET sent=0 WHERE sent=1;
            PRAGMA user_version=2;
        ")?;
    }
    tx.commit()?;
    Ok(())
}

pub fn get(db:&Connection,name:&str) -> Result<Option<Profile>> {
    let row:Option<(Vec<u8>,u64)>=db.query_row(
        "SELECT device,timeout_ms FROM targets WHERE name=?",[name],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    row.map(|(encoded,timeout)|{
        let mut profile=Profile::unpack(&encoded)?;
        profile.timeout=timeout;
        Ok(profile)
    }).transpose()
}

pub fn enabled(db:&Connection) -> Result<Vec<String>> {
    Ok(db.prepare("SELECT name FROM targets WHERE enabled=1 AND (SELECT paused FROM options)=0 ORDER BY name")?
        .query_map([],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

pub fn description(db:&Connection,name:&str) -> Result<Value> {
    let profile=get(db,name)?.context("同步服务不存在")?;
    let (enabled,auto_allow,binding):(bool,bool,String)=db.query_row(
        "SELECT enabled,auto_allow,binding FROM targets WHERE name=?",[name],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    let (pending,live)=pending(db,name)?;
    let failures:usize=db.query_row("SELECT count(*) FROM receipts WHERE target=? AND error IS NOT NULL",
        [name],|r|r.get(0))?;
    let sent:usize=db.query_row("SELECT count(*) FROM receipts WHERE target=? AND kind='history' AND error IS NULL",
        [name],|r|r.get(0))?;
    Ok(json!({"name":name,"host":profile.host,"apiUrl":profile.endpoint,"enabled":enabled,
        "timeoutMs":profile.timeout,"autoAllow":auto_allow,"binding":binding,"pending":pending,
        "livePending":live,"history":sent,"failed":failures}))
}

pub fn list(db:&Connection) -> Result<Vec<Value>> {
    let names=db.prepare("SELECT name FROM targets ORDER BY name!='default',name")?
        .query_map([],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    names.iter().map(|name|description(db,name)).collect()
}

pub fn options(db:&Connection) -> Result<(bool,bool)> {
    Ok(db.query_row("SELECT paused,debug FROM options",[],|r|Ok((r.get(0)?,r.get(1)?)))?)
}

pub fn update_options(paused:Option<bool>,debug:Option<bool>) -> Result<()> {
    let _guard=storage::gate()?;
    storage::open()?.execute("UPDATE options SET paused=coalesce(?,paused),debug=coalesce(?,debug)",
        params![paused,debug])?;
    Ok(())
}

pub fn add(name:&str,device:Profile,identity:Option<Identity>,active:bool) -> Result<()> {
    ensure!(!name.is_empty() && name.len()<=64 && name.bytes().all(|b|
        b.is_ascii_alphanumeric() || matches!(b,b'-'|b'_'|b'.')),"服务名称只能使用英文字母、数字、点、连字符和下划线");
    ensure!((1000..=120000).contains(&device.timeout),"请求超时范围为 1000 至 120000 毫秒");
    let _guard=storage::gate()?;
    let mut db=storage::open()?;
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure!(get(&tx,name)?.is_none(),"同名服务已经存在");
    storage::identity(&tx,identity)?;
    tx.execute("INSERT INTO targets(name,device,enabled,timeout_ms) VALUES(?,?,?,?)",
        params![name,device.pack()?,active,device.timeout])?;
    tx.commit()?;
    Ok(())
}

pub fn edit(name:&str,endpoint:Option<String>,credential:Option<String>,active:Option<bool>,timeout:Option<u64>) -> Result<()> {
    let _guard=storage::gate()?;
    let mut db=storage::open()?;
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current=get(&tx,name)?.context("同步服务不存在")?;
    let limit=timeout.unwrap_or(current.timeout);
    ensure!((1000..=120000).contains(&limit),"请求超时范围为 1000 至 120000 毫秒");
    let origin=endpoint.unwrap_or_else(||current.endpoint.clone());
    ensure!(origin.trim().trim_end_matches('/')==current.endpoint || credential.is_some(),
        "变更服务地址时请同时提供新服务的设备密钥");
    let profile=Profile::new(origin,credential.unwrap_or_else(||current.credential.clone()))?;
    if current.endpoint!=profile.endpoint || current.credential!=profile.credential {
        tx.execute("DELETE FROM receipts WHERE target=?",[name])?;
        tx.execute("UPDATE access SET allowed=0,wire=lower(hex(randomblob(16))) WHERE target=?",[name])?;
        tx.execute("UPDATE targets SET auto_allow=0,binding=lower(hex(randomblob(16))) WHERE name=?",[name])?;
    }
    tx.execute("UPDATE targets SET device=?,enabled=coalesce(?,enabled),timeout_ms=? WHERE name=?",
        params![profile.pack()?,active,limit,name])?;
    tx.commit()?;
    Ok(())
}

pub fn remove(name:&str) -> Result<()> {
    let _guard=storage::gate()?;
    ensure!(storage::open()?.execute("DELETE FROM targets WHERE name=?",[name])?==1,"同步服务不存在");
    Ok(())
}

pub fn grant(name:&str,project:Option<&str>,allow:bool,binding:&str,remember:bool) -> Result<()> {
    let _guard=storage::gate()?;
    let mut db=storage::open()?;
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let matches:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM targets WHERE name=? AND binding=?)",
        [name,binding],|r|r.get(0))?;
    ensure!(matches,"设备已变更，请重新确认同步范围");
    if let Some(id)=project {
        ensure!(tx.execute("UPDATE access SET allowed=? WHERE target=? AND project=?",params![allow,name,id])?==1,
            "找不到该项目");
    } else {
        // 全部撤销也会关闭新项目自动授权。单项撤销始终优先于新项目默认值。
        if remember || !allow {
            tx.execute("UPDATE targets SET auto_allow=? WHERE name=?",params![allow,name])?;
        }
        tx.execute("UPDATE access SET allowed=? WHERE target=?",params![allow,name])?;
    }
    tx.commit()?;
    Ok(())
}

pub fn stop_default(name:&str,binding:&str)->Result<()> {
    let _guard=storage::gate()?;
    ensure!(storage::open()?.execute("UPDATE targets SET auto_allow=0 WHERE name=? AND binding=?",
        params![name,binding])?==1,"设备已变更，请重新确认同步范围");
    Ok(())
}

pub fn pending(db:&Connection,name:&str) -> Result<(usize,usize)> {
    Ok(db.query_row("SELECT
        (SELECT count(*) FROM turns t JOIN access a ON a.project=t.project
            WHERE a.allowed=1 AND a.target=?1 AND NOT EXISTS(SELECT 1 FROM receipts r
                WHERE r.target=?1 AND r.kind='history' AND r.record=t.id)),
        (SELECT count(*) FROM live t JOIN access a ON a.project=t.project
            WHERE a.allowed=1 AND a.target=?1 AND t.ended>=unixepoch()-300
            AND NOT EXISTS(SELECT 1 FROM receipts r WHERE r.target=?1 AND r.kind='realtime' AND r.record=t.id))",
        [name],|r|Ok((r.get(0)?,r.get(1)?)))?)
}
