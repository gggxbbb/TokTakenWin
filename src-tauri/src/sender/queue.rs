use super::{Destination,Delivery,PARALLEL};
use crate::storage;
use anyhow::{ensure,Context,Result};
use rusqlite::{Connection,params};
use serde_json::{Value,json};

pub(super) const HISTORY_COUNT:usize=200;
pub(super) const HISTORY_BYTES:usize=512*1024;
const LIVE_COUNT:usize=100;

// 发送线程只读取匿名项目编号，服务权限与本机保留范围统一由视图检查。
const LIVE_SQL:&str="
    SELECT t.id,a.wire,t.payload,t.hook_event FROM live t
    JOIN access a ON a.project=t.project AND a.allowed=1 AND a.target=?1
    WHERE t.project_conflict=0 AND t.ended BETWEEN unixepoch()-300 AND unixepoch()
        AND NOT EXISTS(SELECT 1 FROM receipts r WHERE r.target=a.target AND r.kind='realtime' AND r.record=t.id)
    ORDER BY t.ended,t.id LIMIT ?2";
const HISTORY_SQL:&str="
    SELECT t.id,t.wire,t.payload,t.hook_event FROM eligible_history t
    LEFT JOIN receipts r ON r.target=t.target AND r.kind='history' AND r.record=t.id
    LEFT JOIN sync_scope s ON s.id=t.id
    WHERE t.target=?1 AND (?2=0 OR s.id IS NOT NULL)
        AND (r.record IS NULL OR (s.replay=1 AND r.error IS NULL))
    ORDER BY t.ended,t.id LIMIT ?3";
const CREATE_SCOPE:&str="CREATE TEMP TABLE IF NOT EXISTS sync_scope(id TEXT PRIMARY KEY,replay INTEGER NOT NULL)";

pub(super) fn scope(db:&Connection,dest:&Destination,settings:Delivery<'_>)->Result<()> {
    db.execute_batch(CREATE_SCOPE)?;
    db.execute("DELETE FROM sync_scope",[])?;
    let Some(ids)=settings.ids else {
        ensure!(!settings.replay && settings.release.is_none(),"重新发送需要明确的扫描范围");
        return Ok(());
    };
    let tx=db.unchecked_transaction()?;
    {
        let mut add=tx.prepare("INSERT OR IGNORE INTO sync_scope VALUES(?,?)")?;
        for id in ids {add.execute(params![id,settings.replay])?;}
    }
    if let Some(binding)=settings.release {
        ensure!(binding==dest.binding && dest.active(&tx)?,"设备或权限已变更，请重新确认同步范围");
        tx.execute("INSERT OR IGNORE INTO releases(target,record)
            SELECT a.target,t.id FROM turns t JOIN sync_scope s ON t.id=s.id
            JOIN access a ON a.project=t.project AND a.target=? AND a.allowed=1
            WHERE t.local_only=1 AND t.project_conflict=0",[&dest.name])?;
    }
    tx.commit()?;
    Ok(())
}

pub(super) struct Record {
    pub id:String,
    pub project:String,
    pub payload:String,
    pub origin:storage::Origin,
}

pub(super) fn valid_id(raw:&str)->bool {
    raw.len()==32 && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

fn allowed_shape(value:&Value)->bool {
    let Some(fields)=value.as_object() else {return false};
    fields.iter().all(|(name,v)|match name.as_str() {
        "sessionId"|"turnId"|"requestId"|"parentTurnId"=>v.as_str().is_some_and(valid_id),
        "requests"|"cacheWriteTiers"=>v.as_array().is_some_and(|a|a.iter().all(allowed_shape)),
        "usage"=>allowed_shape(v),
        "identityVersion"|"harness"|"harnessVersion"|"status"|"startedAt"|"endedAt"
        |"durationMs"|"durationSource"|"sequence"|"model"|"provider"|"type"
        |"reasoningEffort"|"ttftMs"|"streaming"|"stopReason"|"inputTokens"
        |"outputTokens"|"cacheReadTokens"|"cacheWriteTokens"|"reasoningTokens"
        |"tokens"|"ttlSeconds"|"occurredAt"=>!v.is_object() && !v.is_array(),
        _=>false,
    })
}

impl Record {
    pub fn load(row:&rusqlite::Row<'_>,live:bool)->Result<(Self,Value)> {
        let payload:String=row.get(2)?;
        let mut value:Value=serde_json::from_str(&payload).context("队列数据格式无效")?;
        let harness=value["harness"].as_str().filter(|s|!s.is_empty()).context("队列中缺少应用名称")?;
        let record=Self{id:row.get(0)?,project:row.get(1)?,payload,
            origin:storage::Origin{harness:harness.to_owned(),event:row.get("hook_event")?}};
        ensure!(valid_id(&record.project) && valid_id(&record.id) && value["identityVersion"]==2
            && value["requests"].as_array().is_some_and(|items|!items.is_empty() &&
                items.iter().all(|r|r["requestId"].as_str().is_some_and(valid_id)))
            && allowed_shape(&value),"队列包含无效的统计字段");
        if live {
            let request=&value["requests"][0];
            ensure!(value["requests"].as_array().is_some_and(|a|a.len()==1)
                && request["requestId"]==record.id && crate::usage::timestamp(&request["occurredAt"]).is_some(),
                "实时队列中的请求编号或时间无效");
        } else {
            ensure!(value["turnId"]==record.id && value["sessionId"].as_str().is_some_and(valid_id)
                && crate::usage::timestamp(&value["endedAt"]).is_some(),
                "历史队列中的会话编号、回合编号或结束时间无效");
        }
        value["projectId"]=json!(record.project);
        Ok((record,value))
    }
}

#[derive(Default)]
pub(super) struct Batch {
    pub records:Vec<Record>,
    pub bodies:Vec<Value>,
    pub bytes:usize,
}

pub(super) fn live_batches(db:&Connection,target:&str,max:usize)->Result<Vec<Batch>> {
    let mut stmt=db.prepare_cached(LIVE_SQL)?;
    let mut rows=stmt.query(params![target,max.min(LIVE_COUNT*PARALLEL)])?;
    let mut batches:Vec<Batch>=Vec::new();
    while let Some(row)=rows.next()? {
        let (record,mut value)=Record::load(row,true)?;
        let size=record.payload.len()+64;
        let existing=batches.iter_mut().find(|batch|batch.records.len()<LIVE_COUNT
            && batch.bodies[0]["harness"]==value["harness"]
            && batch.bodies[0]["projectId"]==value["projectId"]);
        if let Some(batch)=existing {
            let request=value["requests"][0].take();
            batch.bodies[0]["requests"].as_array_mut().context("实时请求格式无效")?.push(request);
            batch.records.push(record);
            batch.bytes+=size;
        } else if batches.len()<PARALLEL {
            batches.push(Batch{records:vec![record],bodies:vec![value],bytes:size});
        }
    }
    Ok(batches)
}

pub(super) fn history_batches(db:&Connection,target:&str,limited:bool,max:usize,parallel:usize)->Result<Vec<Batch>> {
    db.execute_batch(CREATE_SCOPE)?;
    let mut stmt=db.prepare_cached(HISTORY_SQL)?;
    let mut rows=stmt.query(params![target,limited,max.min(parallel*HISTORY_COUNT)])?;
    let mut batches=Vec::new();
    const OVERHEAD:usize=br#"{"turns":[]}"#.len();
    let mut current=Batch{bytes:OVERHEAD,..Batch::default()};
    while let Some(row)=rows.next()? {
        let (record,value)=Record::load(row,false)?;
        let size=serde_json::to_vec(&value)?.len();
        if !current.records.is_empty() &&
            (current.records.len()>=HISTORY_COUNT || current.bytes+1+size>HISTORY_BYTES) {
            batches.push(current);
            if batches.len()==parallel {return Ok(batches)}
            current=Batch{bytes:OVERHEAD,..Batch::default()};
        }
        current.bytes+=size+usize::from(!current.records.is_empty());
        current.records.push(record);
        current.bodies.push(value);
    }
    if !current.records.is_empty() {batches.push(current);}
    Ok(batches)
}

pub(super) fn authorize(db:&Connection,dest:&Destination,batch:&Batch,live:bool)->Result<()> {
    let tx=db.unchecked_transaction()?;
    let changed=crate::transport::Failure::local("设备、项目授权或用量已变更，已停止本批发送");
    if !dest.active(&tx)? {return Err(changed.into())}
    {
        let sql=if live {
            "SELECT 1 FROM live t JOIN access a ON a.project=t.project
             WHERE a.target=?1 AND t.id=?2 AND a.wire=?3 AND t.payload=?4 AND a.allowed=1
             AND t.project_conflict=0 AND t.ended BETWEEN unixepoch()-300 AND unixepoch()"
        } else {
            "SELECT 1 FROM eligible_history WHERE target=?1 AND id=?2 AND wire=?3 AND payload=?4"
        };
        let mut check=tx.prepare_cached(sql)?;
        for row in &batch.records {
            if !check.exists(params![dest.name,row.id,row.project,row.payload])? {return Err(changed.into())}
        }
    }
    tx.commit()?;
    Ok(())
}
