use super::resolve;
use crate::{Collection, client::Identity, usage::{count,timestamp}};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq)]
pub enum Import<'a> {
    Hook(&'a str),
    Local,
    History,
}

impl Import<'_> {
    fn event(&self) -> Option<&str> {
        if let Self::Hook(event) = self { Some(event) } else { None }
    }
}

fn counters(usage: &Value) -> [u64; 3] {
    [count(&usage["inputTokens"]), count(&usage["outputTokens"]),
     count(&usage["cacheReadTokens"]) + count(&usage["cacheWriteTokens"])]
}

fn request_id(req: &Value) -> Result<&str> {
    req["requestId"].as_str().context("缺少请求编号")
}

// 只接受包含原有全部请求并且每项计数均未减少的补录。较早的副本不能覆盖新数据。
fn enrichment(old: &Value, new: &Value) -> Result<Option<bool>> {
    ensure!(old["sessionId"] == new["sessionId"] && old["harness"] == new["harness"],
        "回合编号对应的会话或来源不同");
    let before = old["requests"].as_array().context("历史请求记录无效")?;
    let after = new["requests"].as_array().context("请求记录无效")?;
    if before.len() > after.len() { return Ok(None); }
    let by_id = after.iter().map(|req| Ok((request_id(req)?, &req["usage"])))
        .collect::<Result<HashMap<_,_>>>()?;
    let mut richer = after.len() > before.len();
    for item in before {
        let Some(usage) = by_id.get(request_id(item)?) else { return Ok(None) };
        for field in ["inputTokens","outputTokens","cacheReadTokens","cacheWriteTokens","reasoningTokens"] {
            let prior = count(&item["usage"][field]);
            let next = count(&usage[field]);
            if next < prior { return Ok(None); }
            richer |= next > prior;
        }
    }
    Ok(Some(richer))
}

fn record_turn(db: &Connection, key: &Identity, turn: &Value, mode: Import<'_>) -> Result<usize> {
    let body = key.encode(turn,false)?;
    let id = body["turnId"].as_str().context("缺少回合编号")?;
    let ended = timestamp(&body["endedAt"]).context("缺少有效的回合结束时间")?/1000;
    let items = body["requests"].as_array().context("缺少请求")?;
    let mut project = resolve(db,turn)?;
    let mut conflict = turn["workspaceConflict"] == true;
    let mut totals = [0u64;3];
    let mut check = db.prepare_cached("SELECT 1 FROM evidence WHERE id=?1 AND
        (conflict OR (project IS NOT NULL AND ?2 IS NOT NULL AND project<>?2))")?;
    for item in items {
        for (total, amount) in totals.iter_mut().zip(counters(&item["usage"])) { *total += amount; }
        if !conflict { conflict = check.exists(params![request_id(item)?,project])?; }
    }
    if conflict { project = None; }
    let local = mode == Import::Local;
    let encoded = body.to_string();
    let inserted = db.prepare_cached("INSERT INTO turns(id,project,harness,ended,input,output,cache,requests,
            payload,hook_event,project_conflict,local_only)
        VALUES (?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO NOTHING")?
        .execute(params![id,project,body["harness"].as_str(),ended,totals[0],totals[1],totals[2],
            items.len(),encoded,mode.event(),conflict,local])?;
    if inserted == 0 {
        if local {
            db.prepare_cached("UPDATE turns SET local_only=1 WHERE id=? AND local_only=0")?.execute([id])?;
            db.prepare_cached("DELETE FROM releases WHERE record=?")?.execute([id])?;
        }
        db.prepare_cached("UPDATE turns SET project=NULL,project_conflict=1 WHERE id=?1 AND project_conflict=0
                AND (?2 OR (project IS NOT NULL AND ?3 IS NOT NULL AND project<>?3))")?
            .execute(params![id,conflict,project])?;
        let confirmed = turn["confirmedWorkspace"] == true && project.is_some();
        let saved: Option<String> = db.prepare_cached("SELECT payload FROM turns WHERE id=?1
            AND (payload<>?2 OR (?3 AND project IS NULL AND project_conflict=0))")?
            .query_row(params![id,encoded,confirmed], |r|r.get(0)).optional()?;
        let Some(old) = saved else { return Ok(0) };
        let Some(richer) = enrichment(&serde_json::from_str(&old)?,&body)? else { return Ok(0) };
        if confirmed {
            db.prepare_cached("UPDATE turns SET project=?2 WHERE id=?1 AND project_conflict=0 AND project IS NULL
                AND NOT EXISTS(SELECT 1 FROM receipts WHERE kind='history' AND record=?1)")?
                .execute(params![id,project])?;
        }
        if !richer { return Ok(0); }
        db.prepare_cached("UPDATE turns SET ended=max(ended,?2),input=?3,output=?4,cache=?5,requests=?6,
            payload=?7,hook_event=coalesce(?8,hook_event) WHERE id=?1")?
            .execute(params![id,ended,totals[0],totals[1],totals[2],items.len(),encoded,mode.event()])?;
        // 保留服务端已经确认的回执。更新后的失败记录重新进入授权检查。
        db.prepare_cached("DELETE FROM receipts WHERE record=? AND kind='history' AND error IS NOT NULL")?
            .execute([id])?;
    }
    let mut settle = db.prepare_cached("INSERT INTO settled(id,turn_id) VALUES (?,?)
        ON CONFLICT(id) DO UPDATE SET turn_id=excluded.turn_id WHERE settled.turn_id IS NULL")?;
    let mut remove = db.prepare_cached("DELETE FROM live WHERE id=?")?;
    let mut retire = db.prepare_cached("DELETE FROM evidence WHERE id=?")?;
    for item in items {
        let rid = request_id(item)?;
        settle.execute([rid,id])?;
        remove.execute([rid])?;
        retire.execute([rid])?;
    }
    Ok(inserted)
}

fn record_pulse(db: &Connection, key: &Identity, pulse: &Value, mode: Import<'_>) -> Result<usize> {
    let body = key.encode(pulse,true)?;
    let project = resolve(db,pulse)?;
    let conflict = pulse["workspaceConflict"] == true;
    let mut added = 0;
    for item in body["requests"].as_array().context("缺少实时用量")? {
        let rid = request_id(item)?;
        if let Some(turn) = db.prepare_cached("SELECT turn_id FROM settled WHERE id=?")?
            .query_row([rid], |r| r.get::<_,Option<String>>(0)).optional()? {
            if let Some(turn) = turn {
                db.prepare_cached("UPDATE turns SET project=NULL,project_conflict=1 WHERE id=?1
                    AND (?2 OR (project IS NOT NULL AND ?3 IS NOT NULL AND project<>?3))")?
                    .execute(params![turn,conflict,project])?;
            }
            continue;
        }
        let [input,output,cache] = counters(item);
        let ended = timestamp(&item["occurredAt"]).context("缺少有效的实时请求时间")?/1000;
        let blocked: bool = db.prepare_cached("INSERT INTO evidence(id,project,conflict) VALUES(?1,?2,?3)
            ON CONFLICT(id) DO UPDATE SET project=coalesce(evidence.project,excluded.project),
                conflict=evidence.conflict OR excluded.conflict OR
                    (evidence.project IS NOT NULL AND excluded.project IS NOT NULL AND evidence.project<>excluded.project)
            RETURNING conflict")?.query_row(params![rid,project,conflict], |r|r.get(0))?;
        let assigned = project.as_deref().filter(|_| !blocked);
        let payload = json!({"harness":body["harness"],"identityVersion":2,"requests":[item]});
        added += db.prepare_cached("INSERT INTO live(id,project,harness,ended,input,output,cache,payload,hook_event,project_conflict)
            VALUES (?,?,?,?,?,?,?,?,?,?)
            ON CONFLICT(id) DO UPDATE SET project=CASE WHEN live.project IS excluded.project THEN live.project END,
                project_conflict=excluded.project_conflict,ended=excluded.ended,input=excluded.input,
                output=excluded.output,cache=excluded.cache,payload=excluded.payload,hook_event=excluded.hook_event
            WHERE excluded.input+excluded.output+excluded.cache>live.input+live.output+live.cache
                OR live.project IS NOT excluded.project OR live.project_conflict<>excluded.project_conflict")?
            .execute(params![rid,assigned,body["harness"].as_str(),ended,input,output,cache,
                payload.to_string(),mode.event(),blocked])?;
    }
    Ok(added)
}

pub fn insert(db: &mut Connection, key: &Identity, data: Collection, mode: Import<'_>) -> Result<usize> {
    if data.turns.is_empty() && data.pulses.is_empty()
        && data.agy_cursor.is_none() && data.codex_cursor.is_none() { return Ok(0); }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut added = 0;
    tx.execute("DELETE FROM live WHERE ended < unixepoch()-1800",[])?;
    for turn in &data.turns { added += record_turn(&tx,key,turn,mode)?; }
    for pulse in &data.pulses { added += record_pulse(&tx,key,pulse,mode)?; }
    if let Some(cursor) = data.agy_cursor { cursor.save(&tx)?; }
    if let Some(cursor) = data.codex_cursor { cursor.save(&tx)?; }
    tx.commit()?;
    Ok(added)
}
