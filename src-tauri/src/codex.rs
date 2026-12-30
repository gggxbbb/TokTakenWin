use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{Collection, usage::{Activity, model, pulse, text}};

#[cfg(test)]
mod history_tests;

fn compressed(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("zst"))
}

fn file_session(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let bare = name.trim_end_matches(".zst").trim_end_matches(".jsonl");
    bare.get(bare.len().saturating_sub(36)..)
        .filter(|id| uuid::Uuid::try_parse(id).is_ok())
        .unwrap_or(bare)
        .to_owned()
}

fn find_rollout(id: &str) -> Result<Option<PathBuf>> {
    let home = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::home().join(".codex"));
    let mut dirs = vec![home.join("archived_sessions"), home.join("sessions")];
    let mut archived = None;
    while let Some(dir) = dirs.pop() {
        if !dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            if ty.is_dir() {
                dirs.push(entry.path());
            } else if ty.is_file() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !(name.ends_with(".jsonl") || name.ends_with(".jsonl.zst"))
                    || file_session(&entry.path()) != id
                {
                    continue;
                }
                if !compressed(&entry.path()) {
                    return Ok(Some(entry.path()));
                }
                archived = Some(entry.path());
            }
        }
    }
    Ok(archived)
}

fn existing_path(path: &str) -> Option<PathBuf> {
    let path = PathBuf::from(path);
    if path.is_file() {
        return Some(path);
    }
    let mut name = path.into_os_string();
    name.push(".zst");
    let archive = PathBuf::from(name);
    archive.is_file().then_some(archive)
}

pub fn collect(input: &Value, event: &str) -> Result<Collection> {
    let event = text(&input["hook_event_name"]).unwrap_or(event);
    if !matches!(event, "PostToolUse" | "Stop" | "SessionEnd" | "SubagentStop") {
        return Ok(Collection::default());
    }
    let child = event == "SubagentStop";
    let (file, id) = if child {
        ("agent_transcript_path", "agent_id")
    } else {
        ("transcript_path", "session_id")
    };
    let mut path = match text(&input[file]).and_then(existing_path) {
        Some(path) => Some(path),
        None => match text(&input[id]) {
            Some(id) => find_rollout(id)?,
            None => None,
        },
    };
    // 子代理回调的 session_id 和 turn_id 指向父会话。
    if child && path.is_none() {
        path = text(&input["transcript_path"]).and_then(existing_path).filter(|candidate| {
            text(&input["agent_id"]).is_some_and(|agent| agent == file_session(candidate))
        });
    }
    let Some(path) = path else {
        return Ok(Collection::default());
    };
    if event == "PostToolUse" && compressed(&path) {
        return Ok(Collection::default());
    }
    read_rollout(&path, input, event)
}

pub fn scan_file(path: &Path) -> Result<Collection> {
    read_rollout(path, &Value::Null, "")
}

// 只解码统计字段，serde 跳过对话、工具参数和工具返回值。
#[derive(Deserialize)]
struct Line {
    timestamp: Option<String>,
    ordinal: Option<u64>,
    #[serde(rename = "type")]
    kind: String,
    payload: Fields,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Fields {
    #[serde(rename = "type")]
    kind: String,
    id: Option<String>,
    session_id: Option<String>,
    thread_id: Option<String>,
    forked_from_id: Option<String>,
    parent_thread_id: Option<String>,
    subagent_history_start_ordinal: Option<u64>,
    source: Value,
    originator: Option<String>,
    cli_version: Option<String>,
    turn_id: Option<String>,
    root_turn_id: Option<String>,
    response_id: Option<String>,
    call_id: Option<String>,
    name: Option<String>,
    model: Option<String>,
    model_provider: Option<String>,
    effort: Option<String>,
    collaboration_mode: Value,
    cwd: Option<String>,
    started_at: Option<f64>,
    completed_at: Option<f64>,
    started_at_ms: Option<i64>,
    completed_at_ms: Option<i64>,
    time_to_first_token_ms: Option<i64>,
    item: Option<ActivityItem>,
    reason: Option<String>,
    usage: Value,
    info: Option<Counts>,
}

#[derive(Deserialize)]
struct ActivityItem {
    #[serde(rename = "type")]
    kind: String,
    id: Option<String>,
    call_id: Option<String>,
}

#[derive(Deserialize)]
struct Counts {
    #[serde(default)]
    last_token_usage: Value,
    #[serde(default)]
    total_token_usage: Value,
}

fn counts(value: &Value) -> [u64; 6] {
    [
        "input_tokens",
        "cached_input_tokens",
        "cache_write_input_tokens",
        "output_tokens",
        "reasoning_output_tokens",
        "total_tokens",
    ]
    .map(|key| value[key].as_u64().unwrap_or(0))
}

fn usage(fields: [u64; 6]) -> Option<Value> {
    let [raw, read, write, output, reasoning, total] = fields;
    if raw == 0 && read == 0 && write == 0 && output == 0 {
        return None;
    }
    let cached = read.saturating_add(write);
    let input = if total > 0 && raw.saturating_add(cached).saturating_add(output) == total {
        raw
    } else if raw >= cached {
        raw - cached
    } else {
        raw.checked_sub(read).unwrap_or(raw)
    };
    let mut usage = json!({
        "inputTokens": input, "cacheReadTokens": read, "cacheWriteTokens": write,
        "outputTokens": output
    });
    if reasoning > 0 && output > 0 {
        usage["reasoningTokens"] = json!(reasoning.min(output));
    }
    Some(usage)
}

fn epoch_ms(value: f64) -> i64 {
    if value > 1e12 { value as i64 } else { (value * 1000.0) as i64 }
}

fn iso(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|d| d.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_else(crate::now)
}

fn token(s: &str) -> bool {
    s.len() <= 64 && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

#[derive(Default)]
struct Session {
    id: String,
    app: bool,
    version: Option<String>,
    agent: bool,
    role: Option<String>,
    parent: Option<String>,
    model: String,
    provider: Option<String>,
    history_start: Option<u64>,
    forked: bool,
    mixed: bool,
    effort: Option<String>,
    cwd: Option<String>,
}

impl Session {
    fn context(&mut self, p: &Fields) {
        let settings = &p.collaboration_mode["settings"];
        if let Some(model) = p.model.as_deref().or_else(|| text(&settings["model"])) {
            self.model = model.trim().to_owned();
        }
        if let Some(effort) = p.effort.as_deref().or_else(|| text(&settings["reasoning_effort"])) {
            self.effort = Some(effort.to_ascii_lowercase());
        }
    }

    fn header(&mut self, p: &Fields) {
        self.context(p);
        // 工作区列表可以包含父目录及其他项目。会话起点与每轮的 cwd 分开保存。
        self.cwd = p.cwd.clone();
        self.forked = p.forked_from_id.is_some();
        self.history_start = p.subagent_history_start_ordinal;
        if let Some(id) = p.id.as_ref().or(p.session_id.as_ref()).filter(|s| !s.trim().is_empty()) {
            self.id = id.trim().to_owned();
        }
        self.version = p.cli_version.clone();
        self.provider = p.model_provider.clone();
        let origin = p.originator.as_deref().unwrap_or_default().to_ascii_lowercase();
        let source = text(&p.source).unwrap_or_default().to_ascii_lowercase();
        self.app = matches!(source.as_str(), "app" | "vscode" | "desktop" | "gui" | "ide" | "app-server" | "app_server")
            || ["desktop", "vscode", "codex_app", "codex-app", "app-server", "app_server", "cursor", "windsurf", "ide"]
                .iter().any(|s| origin.contains(*s));
        let sub = &p.source["subagent"];
        if sub.is_object() || sub.is_string() || p.subagent_history_start_ordinal.is_some() {
            self.agent = true;
            let spawn = sub.get("thread_spawn").unwrap_or(sub);
            let role = text(sub).or_else(|| text(&spawn["agent_role"]))
                .or_else(|| text(&spawn["agent_nickname"])).or_else(|| text(&spawn["role"]));
            if self.role.is_none() {
                self.role = role.filter(|s| token(s)).map(str::to_owned);
            }
            self.parent = text(&spawn["parent_thread_id"]).or_else(|| text(&spawn["parent_session_id"]))
                .or(p.parent_thread_id.as_deref()).map(str::to_owned);
        }
    }
}

struct Request {
    response: Option<String>,
    index: usize,
    explicit: bool,
    ambiguous_origin: bool,
    model: String,
    effort: Option<String>,
    at: Option<i64>,
    occurred: Option<i64>,
    previous: Option<i64>,
    usage: Value,
}

#[derive(Default)]
struct Turn {
    id: String,
    root: Option<String>,
    cwd: Option<String>,
    conflicting_cwd: bool,
    start: Option<i64>,
    end: Option<i64>,
    status: Option<&'static str>,
    activity: Activity,
    waits: HashMap<String, i64>,
    boundary: Option<i64>,
    dispatch: Option<i64>,
    ttft: Option<i64>,
    requests: Vec<Request>,
}

#[derive(Default)]
struct Rollout {
    session: Session,
    turns: Vec<Turn>,
    ids: HashMap<String, usize>,
    active: Option<usize>,
    responses: HashSet<String>,
    previous_total: Option<[u64; 6]>,
    header_seen: bool,
    foreign: bool,
}

impl Rollout {
    fn ingest(&mut self, line: Line, index: usize) {
        let p = line.payload;
        if line.kind == "session_meta" {
            let source_id = p.id.as_deref().or(p.session_id.as_deref());
            self.foreign = source_id.is_some_and(|id| id != self.session.id)
                && (self.header_seen || uuid::Uuid::try_parse(&self.session.id).is_ok());
            if !self.foreign && !self.header_seen {
                self.session.header(&p);
                self.header_seen = true;
            } else if !self.foreign && p.cwd.is_some() && p.cwd != self.session.cwd {
                self.session.mixed = true;
            }
            return;
        }
        let ordinal=line.ordinal.unwrap_or(index as u64);
        // 子会话可以先写入自己的头部，再内嵌父会话的头部和历史。
        // 到达子会话起点时恢复当前线程，独立的用量记录以其线程编号为准。
        if self.foreign && self.header_seen && self.session.history_start.is_some_and(|start|ordinal>=start) {
            self.foreign=false;
        }
        if p.thread_id.as_deref().is_some_and(|id| id != self.session.id)
            || self.foreign && (!self.header_seen || p.thread_id.is_none()) {
            return;
        }
        let kind = match line.kind.as_str() {
            "turn_context" => {
                self.session.context(&p);
                "turn_context"
            }
            "event_msg" | "response_item" => p.kind.as_str(),
            "token_usage_record" => "usage",
            _ => return,
        };
        // 分页子代理的历史起点可以位于文件末尾。本线程的请求和回合元数据仍然有效。
        // 仅当用量事件缺少线程标识时，才按历史起点排除继承的用量。
        if matches!(kind, "usage" | "token_count") && p.thread_id.is_none()
            && self.session.history_start.is_some_and(|start| ordinal < start) {
            return;
        }
        let records_directory = matches!(kind, "task_started" | "turn_context" | "usage" | "token_count");
        if records_directory && p.cwd.is_some() && self.session.cwd != p.cwd {
            self.session.mixed = true;
        }
        let explicit = kind == "usage";
        let tokens = match kind {
            "usage" if p.usage.is_object() => usage(counts(&p.usage)),
            "token_count" => {
                let Some(info) = p.info.as_ref() else { return };
                let Some(mapped) = usage(counts(&info.last_token_usage)) else { return };
                if info.total_token_usage.is_object() {
                    let total = counts(&info.total_token_usage);
                    if self.previous_total == Some(total) {
                        return;
                    }
                    self.previous_total = Some(total);
                }
                Some(mapped)
            }
            "turn_context" | "task_started" | "task_complete" | "turn_aborted"
            | "function_call" | "custom_tool_call" | "function_call_output" | "custom_tool_call_output"
            | "exec_command_begin" | "exec_command_end" | "patch_apply_begin" | "patch_apply_end"
            | "exec_approval_request" | "apply_patch_approval_request" | "request_user_input" | "request_permissions"
            | "mcp_tool_call_begin" | "mcp_tool_call_end" | "item_completed" => None,
            _ => return,
        };
        let stamp = line.timestamp.as_deref().and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.timestamp_millis());
        let mut id = p.turn_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if id.is_none() && kind != "task_started" {
            id = self.active.map(|pos| self.turns[pos].id.as_str());
        }
        if id.is_none() && tokens.is_none() && kind != "task_started" {
            return;
        }
        let key = id.map(str::to_owned).unwrap_or_else(|| format!("line:{index}"));
        let pos = if let Some(&known) = self.ids.get(&key) {
            known
        } else {
            let pos = self.turns.len();
            self.ids.insert(key.clone(), pos);
            self.turns.push(Turn {
                id: key,
                start: p.started_at.map(epoch_ms).or(stamp),
                boundary: stamp,
                ..Turn::default()
            });
            pos
        };
        let turn = &mut self.turns[pos];
        if records_directory && let Some(cwd) = p.cwd {
            if let Some(known) = &turn.cwd {
                turn.conflicting_cwd |= known != &cwd;
            } else {
                turn.cwd = Some(cwd);
            }
        }
        if turn.root.is_none() {
            turn.root = p.root_turn_id;
        }
        match kind {
            "task_started" | "turn_context" => {
                self.active = Some(pos);
            }
            "task_complete" | "turn_aborted" => {
                turn.status = Some(if kind == "task_complete" {
                    "completed"
                } else if matches!(p.reason.as_deref(), Some("cancelled" | "user" | "interrupted")) {
                    "cancelled"
                } else {
                    "error"
                });
                turn.end = stamp.or_else(|| p.completed_at.map(epoch_ms));
                turn.ttft = p.time_to_first_token_ms;
            }
            "item_completed" => {
                if let (Some(from), Some(to), Some(item)) = (p.started_at_ms, p.completed_at_ms, p.item)
                    && from > 0 && to > from && matches!(item.kind.as_str(),
                        "Reasoning" | "AgentMessage" | "CommandExecution" | "McpToolCall" | "FileChange"
                        | "ImageView" | "ContextCompaction" | "WebSearch" | "CollabAgentToolCall") {
                    let branch = p.call_id.or(item.call_id).or(item.id);
                    turn.activity.span(from, to, branch.as_deref().unwrap_or("main"), false);
                    if turn.dispatch.is_none() && !matches!(item.kind.as_str(), "Reasoning" | "AgentMessage") {
                        turn.boundary = stamp;
                    }
                }
            }
            "usage" | "token_count" => {
                let Some(usage) = tokens else { return };
                // 一次会话可跨越 Codex 版本，逐轮选择用量来源，避免重复计算同一次请求。
                if !explicit && turn.requests.first().is_some_and(|r| r.explicit) {
                    return;
                }
                let response = p.response_id.map(|v| v.trim().to_owned()).filter(|s| !s.is_empty());
                if explicit && let Some(id) = &response && !self.responses.insert(id.clone()) { return; }
                if explicit && turn.requests.first().is_some_and(|r| !r.explicit) {
                    turn.requests.clear();
                }
                let ambiguous_origin = self.session.forked && self.session.history_start.is_none()
                    && p.thread_id.is_none();
                let previous = if turn.dispatch.is_some() || !turn.activity.pending() {
                    turn.boundary
                } else { None };
                turn.requests.push(Request {
                    response, index, explicit, ambiguous_origin,
                    at: turn.dispatch.take().or(stamp), occurred: stamp, previous, usage,
                    model: p.model.unwrap_or_else(|| self.session.model.clone()),
                    effort: p.effort.or_else(|| self.session.effort.clone()),
                });
                turn.boundary = stamp;
                if explicit {
                    self.active = Some(pos);
                }
            }
            "exec_approval_request" | "apply_patch_approval_request" | "request_user_input" | "request_permissions" => {
                if let Some(at) = stamp {
                    turn.waits.entry(p.call_id.unwrap_or_default()).or_insert(at);
                }
            }
            _ => {
                if let (Some(id), Some(at)) = (p.call_id, stamp) {
                    if let Some(start) = turn.waits.remove(&id) {
                        turn.activity.wait(start, at, Some(id.clone()));
                    }
                    if kind.ends_with("_begin") || kind.ends_with("_call") {
                        if kind.ends_with("_call") && !turn.activity.pending() {
                            turn.dispatch = stamp;
                        }
                        let human = matches!(p.name.as_deref(), Some("request_user_input" | "request_permissions"));
                        turn.activity.start(&id, at, human);
                    } else {
                        turn.activity.finish(&id, at, false, None);
                        turn.dispatch = None;
                        turn.boundary = stamp;
                    }
                }
            }
        }
    }

    fn finish(self, input: &Value, event: &str, archive: bool) -> Collection {
        let mut output = Collection::default();
        let realtime = event == "PostToolUse";
        let meta = self.session;
        let harness = if meta.app { "codex-app" } else { "codex-cli" };
        let last = self.turns.len().saturating_sub(1);
        let wanted = if event == "SubagentStop" { None } else { text(&input["turn_id"]) };
        let mut projects = HashMap::<String, Option<String>>::new();
        for (pos, mut turn) in self.turns.into_iter().enumerate() {
            if !event.is_empty() && !wanted.map_or(pos == last, |id| id == turn.id) {
                continue;
            }
            // 只有归档记录、已结束的回合和终止钩子可以结算最后一轮。
            if !realtime && turn.status.is_none() && pos == last
                && ((!archive && event.is_empty()) || turn.activity.pending() || !turn.waits.is_empty()) {
                continue;
            }
            if realtime {
                turn.requests.retain(|r| r.response.is_some());
            }
            if turn.requests.is_empty() {
                continue;
            }
            let id = format!("{}:{}", meta.id, turn.id);
            let start = turn.start.or(turn.requests[0].at);
            let end = turn.end.or_else(|| turn.requests.last()?.at).or(start);
            // 目录或来源不确定的用量保留在本机，避免借用相邻回合或父代理的授权。
            let mut record = json!({"harness":harness, "sessionId":meta.id});
            let cwd = turn.cwd.or_else(|| {
                if meta.mixed || meta.forked { None } else { meta.cwd.clone() }
            });
            if !turn.conflicting_cwd && !turn.requests.iter().any(|r| r.ambiguous_origin)
                && let Some(cwd) = cwd.filter(|dir| Path::new(dir).is_absolute())
                && let Some(project) = projects.entry(cwd).or_insert_with_key(|dir| crate::project_key(dir)).as_ref() {
                record["projectKey"] = json!(project);
            }
            let mut requests = Vec::with_capacity(turn.requests.len());
            for (sequence, request) in turn.requests.into_iter().enumerate() {
                let rid = match request.response {
                    Some(response) => format!("{}:{response}", meta.id),
                    None => format!("{id}:line:{}", request.index),
                };
                let mut req = json!({"requestId":rid,"usage":request.usage});
                model(&mut req, &request.model, meta.provider.as_deref(), request.effort.as_deref());
                if realtime {
                    requests.push(pulse(&req, json!(request.occurred.map(iso).unwrap_or_else(crate::now))));
                    continue;
                }
                req["type"] = json!(if meta.agent { "subagent" } else { "main" });
                if let Some(role) = &meta.role {
                    req["subagentRole"] = json!(role);
                }
                req["sequence"] = json!(sequence);
                req["status"] = json!("ok");
                req["streaming"] = json!(true);
                req["durationMs"] = json!(0);
                if let Some(to) = request.at {
                    let from = request.previous.unwrap_or(to);
                    let gap = to.saturating_sub(from);
                    if sequence == 0 && let Some(ms) = turn.ttft.filter(|ms| *ms >= 0 && *ms <= gap) {
                        req["ttftMs"] = json!(ms);
                        turn.activity.span(from, from + ms, "inference", false);
                    }
                    if (1..=30_000).contains(&gap) {
                        turn.activity.span(from, to, "inference", true);
                        req["durationMs"] = json!(gap);
                        req["startedAt"] = json!(iso(from));
                    } else {
                        req["startedAt"] = json!(iso(to));
                    }
                }
                requests.push(req);
            }
            if realtime {
                for batch in requests.chunks(100) {
                    record["requests"] = json!(batch);
                    output.pulses.push(record.clone());
                }
                continue;
            }
            record["requests"] = Value::Array(requests);
            record["turnId"] = json!(id);
            record["status"] = json!(turn.status.unwrap_or("completed"));
            record["endedAt"] = json!(end.map(iso).unwrap_or_else(crate::now));
            if let Some(ms) = start {
                record["startedAt"] = json!(iso(ms));
            }
            if let Some(version) = &meta.version {
                record["harnessVersion"] = json!(version);
            }
            if let Some(parent) = &meta.parent {
                record["tags"] = json!({"parentThreadId":parent});
            }
            if event == "SubagentStop" && let (Some(session), Some(parent)) =
                (text(&input["session_id"]), text(&input["turn_id"])) {
                record["parentTurnId"] = json!(format!("{session}:{parent}"));
            } else if let Some(root) = turn.root.filter(|root| root != &turn.id) {
                record["parentTurnId"] = json!(format!("{}:{root}", meta.id));
            }
            for (branch, from) in turn.waits {
                turn.activity.wait(from, end.unwrap_or(from), (!branch.is_empty()).then_some(branch));
            }
            turn.activity.apply(&mut record, start.unwrap_or(0), end.unwrap_or(0));
            output.turns.push(record);
        }
        output
    }
}

fn read_rollout(path: &Path, input: &Value, event: &str) -> Result<Collection> {
    let file = File::open(path).context("无法打开 Codex 会话文件")?;
    let archive = compressed(path);
    let source: Box<dyn Read> = if archive {
        Box::new(zstd::stream::read::Decoder::new(file)?)
    } else {
        Box::new(file)
    };
    let child = event == "SubagentStop";
    let mut state = Rollout::default();
    state.session.id = file_session(path);
    state.session.agent = child;
    if child {
        state.session.role = text(&input["agent_type"]).filter(|s| token(s)).map(str::to_owned);
    }
    state.session.model = text(&input["model"]).unwrap_or("unknown").to_owned();
    let mut input_stream = BufReader::with_capacity(128 * 1024, source);
    let mut buffer = Vec::new();
    let mut index = 0;
    loop {
        buffer.clear();
        if input_stream.read_until(b'\n', &mut buffer)? == 0 {
            break;
        }
        // 历史记录的请求 ID 使用从零开始的物理行号，空行和残缺行也计入。
        let raw = buffer.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&buffer);
        if let Ok(line) = serde_json::from_slice::<Line>(raw) {
            state.ingest(line, index);
        }
        index += 1;
    }
    Ok(state.finish(input, event, archive))
}
