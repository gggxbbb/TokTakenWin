use crate::{home, now, project_key, Collection};
use crate::usage::{self, Activity};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) fn open_db(file: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.pragma_update(None, "trusted_schema", false)?;
    Ok(db)
}

pub(crate) fn local_project(raw: &str) -> Option<String> {
    use std::path::{Component, Prefix};
    let path = Path::new(raw);
    if !path.is_absolute() {
        return None;
    }
    let Component::Prefix(prefix) = path.components().next()? else { return None };
    if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
        return None;
    }
    project_key(raw)
}

pub(crate) fn iso(ms: i64) -> Option<String> {
    (1..253_402_300_800_000).contains(&ms).then(|| usage::iso(ms))
}

pub(crate) fn elapsed(a: i64, b: i64) -> i64 {
    if a > 0 { usage::elapsed(a, b) } else { 0 }
}

pub(crate) fn timing(turn: &mut Value, activity: Activity, start: i64, end: i64) {
    if let Some(time) = iso(start) {
        turn["startedAt"] = json!(time);
    }
    turn["endedAt"] = json!(iso(end).unwrap_or_else(now));
    activity.apply(turn, start, end);
}

pub(crate) fn model_fields(
    request: &mut Value,
    raw: &str,
    explicit: &str,
    variant: &str,
    realtime: bool,
) {
    let effort = variant.trim().to_ascii_lowercase();
    let level = matches!(effort.as_str(), "none" | "low" | "medium" | "high" | "xhigh" | "max")
        .then_some(effort.as_str());
    usage::model(request, raw, Some(explicit), level);
    if realtime && let Some(fields) = request.as_object_mut() {
        fields.remove("provider");
        fields.remove("reasoningEffort");
    }
}

#[derive(Default)]
struct Counts {
    input: u64,
    output: u64,
    reasoning: u64,
    read: u64,
    write: u64,
}

impl Counts {
    fn add(&mut self, tokens: &Value) {
        let count = |n: &Value| n.as_f64().unwrap_or(0.0).round() as u64;
        self.input += count(&tokens["input"]);
        self.output += count(&tokens["output"]);
        self.reasoning += count(&tokens["reasoning"]);
        self.read += count(tokens.pointer("/cache/read").unwrap_or(&tokens["cacheRead"]));
        self.write += count(tokens.pointer("/cache/write").unwrap_or(&tokens["cacheWrite"]));
    }

    fn empty(&self) -> bool {
        self.input | self.output | self.reasoning | self.read | self.write == 0
    }

    fn usage(&self, pulse: bool) -> Value {
        // OpenCode 分开记录文字与推理用量，TokTaken 的输出总量包含两者。
        let mut data = json!({
            "inputTokens": self.input, "outputTokens": self.output + self.reasoning,
            "cacheReadTokens": self.read, "cacheWriteTokens": self.write,
        });
        if !pulse && self.reasoning > 0 {
            data["reasoningTokens"] = json!(self.reasoning);
        }
        data
    }
}

fn database_path() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/share")).join("opencode/opencode.db")
}

fn has_table(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                 [name], |r| r.get(0))
}

// 全局事件订阅可能同时接收多个项目。以事件所属会话的持久化目录核实归属。
fn pulse_project(id: &str, cwd: Option<&str>) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    let file = database_path();
    if !file.try_exists()? {
        return Ok(None);
    }
    let db = open_db(&file)?;
    for (table, sql) in [
        ("session_v2", "SELECT directory FROM session_v2 WHERE id=?1"),
        ("session", "SELECT directory FROM session WHERE id=?1"),
    ] {
        if !has_table(&db, table)? {
            continue;
        }
        if let Some(path) = db.query_row(sql, [id], |row| row.get::<_, Option<String>>(0)).optional()? {
            let key = path.as_deref().and_then(local_project);
            if let Some(claimed) = cwd.filter(|path| !path.is_empty()) && key != local_project(claimed) {
                return Ok(None);
            }
            return Ok(key);
        }
    }
    Ok(None)
}

fn pulse(input: &Value, id: &str) -> Result<Collection> {
    let mid = input["messageId"].as_str().filter(|v| !v.is_empty()).context("缺少 OpenCode 消息 ID")?;
    let mut counts = Counts::default();
    counts.add(&input["tokens"]);
    let mut result = Collection::default();
    if !counts.empty() {
        let mut item = counts.usage(true);
        item["requestId"] = json!(format!("{id}:{mid}"));
        item["occurredAt"] = json!(input["completed"].as_i64().and_then(iso).unwrap_or_else(now));
        model_fields(&mut item, input["model"].as_str().unwrap_or(""), "", "", true);
        let mut batch = json!({ "harness": "opencode", "sessionId": id, "requests": [item] });
        if let Some(key) = pulse_project(id, input["cwd"].as_str())? {
            batch["projectKey"] = json!(key);
        }
        result.pulses.push(batch);
    }
    Ok(result)
}

pub fn collect(input: &Value, event: &str) -> Result<Collection> {
    let id = input["sessionId"].as_str().filter(|v| !v.is_empty()).context("缺少 OpenCode 会话 ID")?;
    match event {
        "session.step.ended" | "session.step.failed" | "message.updated" => pulse(input, id),
        "session.idle" | "session.execution.succeeded" | "session.execution.failed"
        | "session.execution.interrupted" => read(Some(id),None),
        _ => bail!("不支持的 OpenCode 事件"),
    }
}

pub fn scan(path:Option<&Path>) -> Result<Collection> {
    read(None,path)
}

struct Session {
    id: String,
    parent: Option<String>,
    project: Option<String>,
    version: Option<String>,
    model: Value,
    idle: Option<i64>,
    outcome: Option<String>,
}

#[derive(Deserialize, Default)]
struct Part {
    #[serde(rename = "type")]
    kind: Option<String>,
    tool: Option<String>,
    state: Option<ToolState>,
    tokens: Option<Value>,
}

#[derive(Deserialize)]
struct ToolState {
    time: Option<ToolTime>,
}

#[derive(Deserialize)]
struct ToolTime {
    start: Option<i64>,
    end: Option<i64>,
}

// 仅反序列化统计数据。对话正文、工具输入和执行结果不会进入结构体。
#[derive(Deserialize)]
struct Header {
    role: Option<String>,
    time: Option<Value>,
    #[serde(rename = "modelID")]
    model_id: Option<String>,
    #[serde(rename = "providerID")]
    provider_id: Option<String>,
    model: Option<Value>,
    finish: Option<String>,
    error: Option<ErrorKind>,
    outcome: Option<String>,
    tokens: Option<Value>,
    parts: Option<Vec<Part>>,
}

#[derive(Deserialize)]
struct ErrorKind {
    #[serde(rename = "type")]
    kind: Option<String>,
    name: Option<String>,
}

#[derive(Default)]
struct Parts {
    tokens: Counts,
    tools: Vec<(i64, Option<i64>, bool)>,
}

impl Parts {
    fn add(&mut self, part: Part) {
        match part.kind.as_deref() {
            Some("step-finish") => {
                if let Some(tokens) = part.tokens {
                    self.tokens.add(&tokens);
                }
            }
            Some("tool") => {
                if let Some(time) = part.state.and_then(|s| s.time)
                    && let Some(start) = time.start.filter(|n| *n > 0) {
                    self.tools.push((start, time.end.filter(|v| *v > 0), part.tool.as_deref() == Some("question")));
                }
            }
            _ => {}
        }
    }
}

struct Turn {
    anchor: String,
    started: i64,
    end: i64,
    last_request: i64,
    activity: Activity,
    requests: Vec<Value>,
    outcome: Option<String>,
    settled: bool,
    waiting: bool,
}

impl Turn {
    fn new(anchor: String, start: i64) -> Self {
        Self {
            anchor, started: start, end: start, last_request: 0,
            activity: Activity::default(), requests: vec![],
            outcome: None, settled: false, waiting: false,
        }
    }

    fn add_request(&mut self, session: &Session, mid: &str, start: i64, header: Header, parts: Parts) {
        let clock = header.time.unwrap_or_default();
        let completed = clock["completed"].as_i64().filter(|n| *n > 0);
        let streamed = clock["streamed"].as_i64().filter(|n| *n > 0);
        self.last_request = completed.unwrap_or(start);
        self.end = self.end.max(completed.or(streamed).unwrap_or(start));
        let finish = header.finish.as_deref().unwrap_or("");
        let terminal = matches!(finish, "stop" | "error" | "length" | "content-filter" | "unknown");
        self.settled |= terminal;
        self.waiting = false;
        let mut stop = completed;
        for (index, (begin, end, human)) in parts.tools.into_iter().enumerate() {
            if begin >= start {
                stop = Some(stop.map_or(begin, |t| begin.min(t)));
            }
            self.end = self.end.max(end.unwrap_or(begin));
            let branch = format!("{mid}:{index}");
            self.activity.start(&branch, begin, human);
            if let Some(t) = end {
                self.activity.finish(&branch, t, human, None);
            } else if !terminal && header.error.is_none() {
                self.waiting = true;
            }
        }
        let duration = elapsed(start, stop.unwrap_or(0));
        self.activity.incomplete |= duration == 0;
        if start > 0 {
            self.activity.span(start, stop.or(streamed).unwrap_or(0), mid, false);
        }
        let failure = header.error.as_ref().and_then(|e| e.kind.as_deref().or(e.name.as_deref()));
        let status = match failure {
            Some("aborted" | "MessageAbortedError") => "cancelled",
            _ if header.error.is_some() || finish == "error" => "error",
            _ => "ok",
        };
        let mut request = json!({
            "requestId": format!("{}:{mid}", session.id), "sequence": self.requests.len(),
            "type": if session.parent.is_some() { "subagent" } else { "main" },
            "streaming": true, "status": status, "durationMs": duration, "usage": parts.tokens.usage(false),
        });
        if !finish.is_empty() {
            request["stopReason"] = json!(match finish {
                "stop" => "end_turn",
                "tool-calls" | "tool_calls" => "tool_use",
                "length" => "max_tokens",
                _ => "other",
            });
        }
        if let Some(time) = iso(start) {
            request["startedAt"] = json!(time);
        }
        let ttft = elapsed(start, streamed.unwrap_or(0));
        if ttft > 0 && (duration == 0 || ttft <= duration) {
            request["ttftMs"] = json!(ttft);
        }
        let model = header.model.as_ref().unwrap_or(&session.model);
        let name = header.model_id.as_deref().or_else(|| model["id"].as_str())
            .or_else(|| model["modelID"].as_str()).or_else(|| model.as_str()).unwrap_or("");
        let source = header.provider_id.as_deref().or_else(|| model["providerID"].as_str()).unwrap_or("");
        model_fields(&mut request, name, source, model["variant"].as_str().unwrap_or(""), false);
        self.requests.push(request);
    }

    fn finish(mut self, session: &Session, result: &mut Collection, latest: bool, live: bool) {
        let Some(last) = self.requests.last() else { return };
        if latest {
            if let Some(idle) = session.idle.filter(|idle| *idle >= self.last_request) {
                self.settled = true;
                self.end = self.end.max(idle);
                self.outcome = self.outcome.or_else(|| session.outcome.clone());
            }
            let interrupted = matches!(self.outcome.as_deref(), Some("failed" | "interrupted"));
            if (self.waiting && !interrupted) || (!self.settled && !live) {
                return;
            }
        }
        let status = match (self.outcome.as_deref(), last["status"].as_str()) {
            (Some("interrupted"), _) | (_, Some("cancelled")) => "cancelled",
            (Some("failed"), _) | (_, Some("error")) => "error",
            _ => "completed",
        };
        let mut turn = json!({
            "harness": "opencode", "sessionId": session.id,
            "turnId": format!("{}:{}", session.id, self.anchor), "status": status,
        });
        turn["requests"] = Value::Array(self.requests);
        if let Some(project) = &session.project {
            turn["projectKey"] = json!(project);
        }
        if let Some(version) = &session.version {
            turn["harnessVersion"] = json!(version);
        }
        timing(&mut turn, self.activity, self.started, self.end);
        result.turns.push(turn);
    }
}

fn read_session(db: &Connection, session: &Session, v2: bool, parts_exist: bool,
                live: bool, result: &mut Collection) -> Result<()> {
    let mut legacy: HashMap<String, Parts> = HashMap::new();
    if !v2 && parts_exist {
        let mut parts = db.prepare_cached(
            "SELECT message_id, data FROM part WHERE session_id=?1 ORDER BY time_created"
        )?;
        let mut rows = parts.query([&session.id])?;
        while let Some(row) = rows.next()? {
            let part: Part = serde_json::from_str(row.get_ref(1)?.as_str()?)?;
            legacy.entry(row.get(0)?).or_default().add(part);
        }
    }
    let mut messages = db.prepare_cached(if v2 {
        "SELECT id,type,time_created,data FROM session_message
         WHERE session_id=?1 AND type IN ('user','assistant','idle') ORDER BY seq"
    } else {
        "SELECT id,NULL,time_created,data FROM message WHERE session_id=?1 ORDER BY time_created,id"
    })?;
    let mut rows = messages.query([&session.id])?;
    let mut current: Option<Turn> = None;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let mut header: Header = serde_json::from_str(row.get_ref(3)?.as_str()?)?;
        let role = row.get::<_, Option<String>>(1)?.or(header.role.take());
        let created = header.time.as_ref().and_then(|v| v["created"].as_i64())
            .filter(|t| *t > 0).or(row.get::<_, Option<i64>>(2)?).unwrap_or(0);
        match role.as_deref() {
            Some("user") => {
                if let Some(previous) = current.replace(Turn::new(id, created)) {
                    previous.finish(session, result, false, live);
                }
            }
            Some("assistant") => {
                let mut parts = legacy.remove(&id).unwrap_or_default();
                for part in header.parts.take().unwrap_or_default() {
                    parts.add(part);
                }
                if let Some(tokens) = header.tokens.take() {
                    parts.tokens = Counts::default();
                    parts.tokens.add(&tokens);
                }
                if parts.tokens.empty() && header.error.is_none() && header.finish.as_deref() != Some("error") {
                    continue;
                }
                current.get_or_insert_with(|| Turn::new(id.clone(), created))
                    .add_request(session, &id, created, header, parts);
            }
            Some("idle") => {
                if let Some(active) = &mut current {
                    active.settled = true;
                    active.outcome = header.outcome;
                    active.end = active.end.max(created);
                }
            }
            _ => {}
        }
    }
    if let Some(last) = current {
        last.finish(session, result, true, live);
    }
    Ok(())
}

fn read(filter: Option<&str>,source:Option<&Path>) -> Result<Collection> {
    let mut result = Collection::default();
    let path = match source {
        Some(dir) if dir.is_dir()=>dir.join("opencode.db"),
        Some(file)=>file.to_owned(),
        None=>database_path(),
    };
    if !path.try_exists()? && filter.is_none() {
        return Ok(result);
    }
    let db = open_db(&path)?;
    let has = |name: &str| has_table(&db, name);
    let v2 = has("session_v2")? && has("session_message")?;
    let v1 = has("session")? && has("message")?;
    ensure!(v2 || v1, "无法识别 OpenCode 的数据库版本");
    let parts_exist = v1 && has("part")?;
    for modern in [true, false] {
        if (modern && !v2) || (!modern && !v1) {
            continue;
        }
        // V2 数据迁移后仍保留旧表。每个会话只读取一种格式。
        let mut sql = if modern {
            "SELECT id,parent_id,directory,version,model,time_idle,idle_outcome FROM session_v2"
        } else {
            "SELECT id,parent_id,directory,version,NULL,NULL,NULL FROM session"
        }.to_owned();
        sql.push_str(" WHERE (?1 IS NULL OR id=?1)");
        if !modern && v2 {
            sql.push_str(" AND NOT EXISTS(SELECT 1 FROM session_v2 s WHERE s.id=session.id)");
        }
        sql.push_str(" ORDER BY time_created");
        let mut stmt = db.prepare(&sql)?;
        let mut rows = stmt.query([filter])?;
        while let Some(row) = rows.next()? {
            let model = row.get::<_, Option<String>>(4)?.filter(|s| !s.is_empty())
                .map(|s| serde_json::from_str::<Value>(&s)).transpose()?.unwrap_or_default();
            let session = Session {
                id: row.get(0)?,
                parent: row.get::<_, Option<String>>(1)?.filter(|s| !s.is_empty()),
                project: row.get::<_, Option<String>>(2)?.as_deref().and_then(local_project),
                version: row.get::<_, Option<String>>(3)?.filter(|s| !s.is_empty()),
                model, idle: row.get(5)?, outcome: row.get(6)?,
            };
            read_session(&db, &session, modern, parts_exist, filter.is_some(), &mut result)?;
        }
    }
    Ok(result)
}
