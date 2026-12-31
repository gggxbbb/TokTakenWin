use crate::{Collection, sources::open_db, usage::{self, count, iso, text, timestamp}};
use anyhow::{Context,Result,ensure};
use rusqlite::types::ValueRef;
use serde_json::{Value,json};
use std::{collections::{HashSet,HashMap},path::{Path,PathBuf},env};
use walkdir::WalkDir;

pub fn root()->PathBuf {
    env::var_os("OPENCLAW_STATE_DIR").filter(|v|!v.is_empty()).map(PathBuf::from)
        .unwrap_or_else(||crate::home().join(".openclaw"))
}

fn request(msg:&Value,id:String,index:usize,at:i64)->Option<Value> {
    let u=&msg["usage"];
    if u["usageReport"]["state"]=="unavailable" || msg["model"]=="delivery-mirror" {return None}
    let field=|names:&[&str]|names.iter().find_map(|k|u[*k].as_u64()).unwrap_or(0);
    let tokens=usage::tokens(
        field(&["input","inputTokens","input_tokens","promptTokens","prompt_tokens"]),
        field(&["output","outputTokens","output_tokens","completionTokens","completion_tokens"]),
        field(&["cacheRead","cacheReadTokens","cache_read","cache_read_input_tokens"]),
        field(&["cacheWrite","cacheWriteTokens","cache_write","cache_creation_input_tokens"]),
        field(&["cacheWrite1h","cache_write_1h"]),field(&["reasoning","reasoningTokens","reasoning_tokens"]));
    if !usage::billable(&tokens) {return None}
    let duration=count(&msg["durationMs"]).min(86_400_000);
    let mut req=json!({"requestId":id,"sequence":index,"durationMs":duration,"type":"main","usage":tokens,
        "startedAt":iso((at-duration as i64).max(0))});
    usage::model(&mut req,text(&msg["model"]).unwrap_or_default(),text(&msg["provider"]),None);
    Some(req)
}

#[derive(Default)]
struct Session {
    id:String,
    cwd:Option<String>,
    workspace_conflict:bool,
    invalid:bool,
    rows:Vec<Value>,
}

impl Session {
    fn push(&mut self,row:&Value) {
        if row["type"]=="session" {
            if let Some(session)=text(&row["id"]) {
                self.invalid |= !self.id.is_empty() && self.id!=session;
                self.id=session.to_string();
            }
            if let Some(dir)=text(&row["cwd"]) {
                let key=crate::project_key(dir);
                self.workspace_conflict |= key.is_none() || (self.cwd.is_some() && self.cwd!=key);
                self.cwd=key.filter(|_|!self.workspace_conflict);
            }
            self.invalid |= matches!(text(&row["agentHarnessId"]),Some("codex"|"claude-cli"|"pi"));
            return;
        }
        if row["type"]!="message" || !row["message"].is_object() {return}
        let msg=&row["message"];
        // 仅保留统计字段和消息之间的引用。
        self.rows.push(json!({"id":row["id"],"parent":row["parentId"],
            "timestamp":timestamp(&msg["timestamp"]).or_else(||timestamp(&row["timestamp"])),
            "role":msg["role"],"provider":msg["provider"],"model":msg["model"],
            "stopReason":msg["stopReason"],"durationMs":msg["durationMs"],"usage":msg["usage"]}));
    }

    fn finish(self,out:&mut Collection) {
        if self.id.is_empty() || self.invalid || self.rows.is_empty(){return}
        let by_id:HashMap<_,_>=self.rows.iter().enumerate()
            .filter_map(|(i,r)|Some((text(&r["id"])?,i))).collect();
        let mut skip=HashSet::new();
        for (i,row) in self.rows.iter().enumerate() {
            if let Some(prev)=text(&row["parent"]).and_then(|id|by_id.get(id)) && *prev<i {
                skip.extend((*prev+1)..i);
            }
        }
        let mut group=Vec::new();
        for (idx,row) in self.rows.iter().enumerate() {
            if skip.contains(&idx){continue}
            if row["role"]=="user" && !group.is_empty() {
                self.turn(&group,out);
                group.clear();
            }
            group.push((idx,row));
        }
        self.turn(&group,out);
    }

    fn turn(&self,rows:&[(usize,&Value)],out:&mut Collection) {
        let Some((index,last))=rows.last() else{return};
        if last["role"]!="assistant" || matches!(text(&last["stopReason"]),Some("toolUse"|"tool_calls")) {return}
        let Some(end)=timestamp(&last["timestamp"]) else {return};
        let start=rows.first().and_then(|(_,r)|timestamp(&r["timestamp"])).unwrap_or(end);
        let id=match text(&last["id"]) {
            Some(id)=>format!("{}:entry:{id}",self.id),
            None=>format!("{}:seq:{index}",self.id),
        };
        let mut requests=Vec::new();
        for (_,row) in rows.iter().filter(|(_,r)|r["role"]=="assistant") {
            let rid=text(&row["id"]).map(|s|format!("{}:{s}",self.id))
                .unwrap_or_else(||format!("{id}:{}",requests.len()));
            if let Some(req)=request(row,rid,requests.len(),timestamp(&row["timestamp"]).unwrap_or(end)){
                requests.push(req);
            }
        }
        if requests.is_empty(){return}
        let status=match text(&last["stopReason"]) {
            Some("error")=>"error",Some("aborted")=>"cancelled",_=>"completed",
        };
        out.turns.push(json!({"sessionId":self.id,"turnId":id,"harness":"openclaw","status":status,
            "projectKey":self.cwd,"workspaceConflict":self.workspace_conflict,
            "startedAt":iso(start),"endedAt":iso(end),
            "durationMs":usage::elapsed(start,end),"requests":requests}));
    }
}

fn read_sqlite(path:&Path,only:Option<&str>,out:&mut Collection)->Result<()> {
    let db=open_db(path)?;
    let cols=db.prepare("PRAGMA table_info(transcript_events)")?
        .query_map([],|r|r.get::<_,String>(1))?.collect::<rusqlite::Result<HashSet<_>>>()?;
    if cols.is_empty(){return Ok(())}
    let binary=if cols.contains("event_zstd"){"event_zstd"}else{"NULL"};
    let filter=if only.is_some() {"WHERE session_id=?1"} else {""};
    let mut q=db.prepare(&format!("SELECT session_id,event_json,{binary} FROM transcript_events
        {filter} ORDER BY session_id,seq"))?;
    let mut rows=q.query(rusqlite::params_from_iter(only))?;
    let mut current=Session::default();
    while let Some(row)=rows.next()? {
        let id:String=row.get(0)?;
        if id!=current.id {
            current.finish(out);
            current=Session{id,..Session::default()};
        }
        let event:Value=match row.get_ref(1)? {
            ValueRef::Text(raw)=>serde_json::from_slice(raw)?,
            _=>serde_json::from_reader(zstd::stream::read::Decoder::new(row.get_ref(2)?.as_blob()?)?)?,
        };
        current.push(&event);
    }
    current.finish(out);
    Ok(())
}

fn history(dir:&Path,only:Option<&str>)->Result<Collection> {
    let mut out=Collection::default();
    if !dir.try_exists()? {return Ok(out)}
    for item in WalkDir::new(dir).max_depth(6) {
        let item=item?;
        if !item.file_type().is_file(){continue}
        let file=item.path();
        let name=item.file_name().to_string_lossy();
        if name.starts_with("incognito-"){continue}
        if name=="openclaw-agent.sqlite" || (dir.is_file() && (name.ends_with(".db")||name.ends_with(".sqlite"))) {
            read_sqlite(file,only,&mut out)?;
        } else if name.ends_with(".jsonl") && (dir.is_file() || file.parent().is_some_and(|p|p.ends_with("sessions"))) {
            if let Some(id) = only
                && !crate::usage::session_matches(file,id)? { continue; }
            let mut session=Session::default();
            usage::json_lines(file,|_,v|session.push(v))?;
            if only.is_none_or(|s|s==session.id){session.finish(&mut out);}
        }
    }
    crate::sources::merge_duplicates(&mut out.turns)?;
    Ok(out)
}

pub fn scan(dir:Option<&Path>,only:Option<&str>)->Result<Collection> {
    history(dir.unwrap_or(&root().join("agents")),only)
}

pub fn collect(input:&Value,event:&str)->Result<Collection> {
    let id=text(&input["sessionId"]).context("OpenClaw 缺少会话标识")?;
    ensure!(matches!(event,"agent_end"|"session_end"|"llm_output"),"OpenClaw 事件不受支持");
    let cwd=text(&input["cwd"]).and_then(crate::project_key);
    let mut out=Collection::default();
    if event=="llm_output" {
        if let Some(key)=text(&input["entryId"]).or_else(||text(&input["runId"]))
            && let Some(req)=request(input,format!("{id}:{key}"),0,chrono::Utc::now().timestamp_millis()) {
            out.pulses.push(json!({"sessionId":id,"harness":"openclaw","projectKey":cwd,
                "requests":[usage::pulse(&req,crate::now().into())]}));
        }
    } else if event=="agent_end" && let Some(messages)=input["messages"].as_array().filter(|m|!m.is_empty()) {
        let mut session=Session{id:id.to_owned(),cwd,..Session::default()};
        let start=messages.iter().rposition(|m|m["role"]=="user").unwrap_or(0);
        for (index,m) in messages.iter().enumerate().skip(start) {
            let entry=if index+1==messages.len() && input["entryId"].is_string(){&input["entryId"]}else{&m["id"]};
            session.push(&json!({"type":"message","id":entry,"message":m,"timestamp":crate::now()}));
        }
        session.finish(&mut out);
    } else {
        out=history(&root().join("agents"),Some(id))?;
    }
    Ok(out)
}
