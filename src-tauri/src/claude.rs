use crate::usage::{billable, count, elapsed, files, iso, json_lines, model, pulse, text, timestamp, tokens, Activity};
use crate::Collection;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{collections::HashMap, fs::File, path::{Path, PathBuf}};

const HARNESS: &str = "claude-code";

fn usage(sample: &Value) -> Value {
    let tiers = &sample["cache_creation"];
    let hour = count(&tiers["ephemeral_1h_input_tokens"]);
    let known = count(&tiers["ephemeral_5m_input_tokens"]).saturating_add(hour);
    tokens(
        count(&sample["input_tokens"]), count(&sample["output_tokens"]),
        count(&sample["cache_read_input_tokens"]), known.max(count(&sample["cache_creation_input_tokens"])),
        hour, count(&sample["output_tokens_details"]["thinking_tokens"]),
    )
}

enum UserEntry { Prompt, Interrupted, Metadata }

fn user_entry(row: &Value) -> UserEntry {
    if row["isMeta"] == true || row["isCompactSummary"] == true || row.get("toolUseResult").is_some() {
        return UserEntry::Metadata;
    }
    let content = &row["message"]["content"];
    let head = if let Some(s) = content.as_str() {
        s.trim_start()
    } else if let Some(parts) = content.as_array() {
        if parts.iter().any(|part| part["type"] == "tool_result") { return UserEntry::Metadata; }
        let first = parts.iter().filter(|p| p["type"] == "text").find_map(|p| text(&p["text"]));
        if first.is_none() && !parts.iter().any(|p| p["type"] == "image") { return UserEntry::Metadata; }
        first.unwrap_or_default()
    } else { return UserEntry::Metadata; };
    if head.starts_with("[Request interrupted by user") {
        UserEntry::Interrupted
    } else if head.starts_with("<local-command-stdout>") || head.starts_with("<local-command-caveat>") {
        UserEntry::Metadata
    } else {
        UserEntry::Prompt
    }
}

struct Response {
    request: Value,
    first: Option<i64>,
    last: Option<i64>,
    prior: Option<i64>,
    api: Option<i64>,
    settled: bool,
    identified: bool,
}

#[derive(Default)]
struct Turn {
    id: String,
    project: Option<String>,
    conflict: bool,
    start: Option<i64>,
    last_other: Option<i64>,
    end: Option<i64>,
    responses: Vec<Response>,
    indexes: HashMap<String, usize>,
    api: HashMap<String, i64>,
    activity: Activity,
    interrupted: bool,
    error: bool,
    settled: bool,
}

struct Source<'a> {
    session: &'a str,
    agent: Option<&'a str>,
    role: Option<&'a str>,
    parent: Option<&'a str>,
    finalize: bool,
    realtime: bool,
}

#[derive(Default)]
struct Metadata {
    hook_cwd: Option<String>,
    version: Option<String>,
    links: HashMap<String, String>,
    latest: Option<String>,
}

impl Turn {
    // 每个回合单独核对目录。主会话与子代理可能在不同的工作树中执行。
    fn observe_project(&mut self, cwd: Option<&str>) {
        let Some(cwd) = cwd else { return };
        let key = crate::project_key(cwd);
        if key.is_none() || (self.project.is_some() && self.project != key) {
            self.conflict = true;
        }
        self.project = key;
    }

    fn assistant(&mut self, source: &Source, row: &Value, line: usize, at: Option<i64>, previous: Option<i64>) {
        let message = &row["message"];
        if row["isApiErrorMessage"] == true || message["model"] == "<synthetic>" {
            self.error = true;
            return;
        }
        self.error = false;
        let prior = if self.activity.pending() { None } else { previous };
        if let (Some(blocks), Some(t)) = (message["content"].as_array(), at) {
            for block in blocks.iter().filter(|p| p["type"] == "tool_use") {
                if let Some(id) = text(&block["id"]) {
                    self.activity.start(id, t, matches!(text(&block["name"]), Some("AskUserQuestion" | "ExitPlanMode")));
                }
            }
        }
        let msg_id = text(&message["id"]);
        let id = match (msg_id, source.agent) {
            (Some(id), _) => format!("{}:{id}", source.session),
            (None, Some(agent)) => format!("{}:agent:{agent}:line:{line}", source.session),
            (None, None) => format!("{}:line:{line}", source.session),
        };
        let index = *self.indexes.entry(id.clone()).or_insert_with(|| {
            let index = self.responses.len();
            let kind = match source.agent {
                Some(agent) if agent.starts_with("acompact") => "compact",
                _ if source.agent.is_some() || row["isSidechain"] == true => "subagent",
                _ => "main",
            };
            let mut req = json!({
                "requestId":id, "sequence":index, "type":kind, "status":"ok", "streaming":true,
                "model":"unknown", "usage":usage(&Value::Null),
            });
            if kind == "subagent" && let Some(role) = source.role {
                req["subagentRole"] = role.into();
            }
            self.responses.push(Response {
                request:req, first:at, last:at, prior,
                api:text(&row["requestRef"]).and_then(|key| self.api.get(key).copied()),
                settled:false, identified:msg_id.is_some(),
            });
            index
        });
        let draft = &mut self.responses[index];
        if at.is_some() { draft.last = at; }
        if let Some(name) = text(&message["model"]) {
            model(&mut draft.request, name, None, text(&row["effort"]).or_else(|| text(&row["perTurnEffort"])));
        }
        if message["usage"].is_object() { draft.request["usage"] = usage(&message["usage"]); }
        if let Some(stop) = text(&message["stop_reason"]) {
            draft.settled = matches!(stop, "end_turn" | "stop_sequence" | "max_tokens" | "refusal");
            draft.request["stopReason"] = match stop {
                "end_turn" | "stop_sequence" | "max_tokens" | "tool_use" => stop,
                _ => "other",
            }.into();
        }
    }

    fn emit(mut self, source: &Source, meta: &Metadata, last: bool, out: &mut Collection) {
        if last {
            self.observe_project(meta.hook_cwd.as_deref());
        }
        if self.conflict {
            self.project = None;
        }
        let Some(tail) = self.responses.last() else { return; };
        if source.realtime {
            if !last { return; }
            let requests: Vec<Value> = self.responses.iter()
                .filter(|r| r.identified && billable(&r.request["usage"]))
                .map(|r| pulse(&r.request, r.last.map(iso).unwrap_or_else(crate::now).into()))
                .collect();
            for part in requests.chunks(100) {
                let mut batch = json!({"sessionId":source.session, "harness":HARNESS,"requests":part});
                if let Some(key) = &self.project { batch["projectKey"] = key.as_str().into(); }
                out.pulses.push(batch);
            }
            return;
        }
        let settled = self.settled || self.interrupted || self.error || tail.settled;
        if last && !settled && (!source.finalize || self.activity.pending()) { return; }
        let end = self.end.max(tail.last).max(self.last_other).unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
        let start = self.start.unwrap_or(end);
        let status = if self.interrupted { "cancelled" } else if self.error { "error" } else { "completed" };
        let mut turn = json!({
            "sessionId":source.session, "turnId":self.id, "harness":HARNESS, "status":status,
            "startedAt":iso(start), "endedAt":iso(end),
        });
        if let Some(parent) = source.parent { turn["parentTurnId"] = parent.into(); }
        if let Some(key) = &self.project { turn["projectKey"] = key.as_str().into(); }
        if let Some(ver) = &meta.version { turn["harnessVersion"] = ver.as_str().into(); }
        let mut requests = Vec::with_capacity(self.responses.len());
        for mut draft in self.responses {
            let mut latency = 0;
            if let (Some(first), Some(last)) = (draft.first, draft.last) {
                let prior = draft.prior.filter(|t| (1..=30_000).contains(&elapsed(*t, first)));
                let begin = draft.api.or(prior).unwrap_or(first);
                latency = elapsed(begin, last);
                draft.request["startedAt"] = iso(begin).into();
                let branch = text(&draft.request["requestId"]).unwrap_or("main");
                self.activity.span(draft.api.unwrap_or(first), last, branch, false);
                if draft.api.is_none() && begin < first { self.activity.span(begin, first, branch, true); }
            }
            self.activity.incomplete |= latency == 0;
            draft.request["durationMs"] = latency.into();
            requests.push(draft.request);
        }
        self.activity.apply(&mut turn, start, end);
        turn["requests"] = Value::Array(requests);
        out.turns.push(turn);
    }
}

fn read(path: &Path, source: &Source, mut meta: Metadata, out: &mut Collection) -> Result<Metadata> {
    let mut current: Option<Turn> = None;
    let mut previous = None;
    let prefix = source.agent.map_or_else(|| source.session.to_owned(), |id| format!("{}:agent:{id}", source.session));
    json_lines(path, |index, row| {
        if source.agent.is_none() && text(&row["sessionId"]).is_some_and(|id| id != source.session) { return; }
        if meta.version.is_none() { meta.version = text(&row["version"]).map(String::from); }
        let at = timestamp(&row["timestamp"]);
        let kind = text(&row["type"]).unwrap_or_default();
        let user = if kind == "user" { user_entry(row) } else { UserEntry::Metadata };
        let new_prompt = matches!(user, UserEntry::Prompt) && (source.agent.is_some() || row["isSidechain"] != true);
        if new_prompt || (kind == "assistant" && current.is_none()) {
            if let Some(old) = current.take() { old.emit(source, &meta, false, out); }
            let anchor = text(&row["uuid"]).map(String::from).unwrap_or_else(|| format!("line:{index}"));
            let id = format!("{prefix}:{anchor}");
            meta.latest = Some(id.clone());
            current = Some(Turn { id, start:at, last_other:at, ..Turn::default() });
        }
        let Some(turn) = current.as_mut() else { return; };
        turn.observe_project(text(&row["cwd"]));
        if new_prompt { previous = at; return; }
        match kind {
            "user" => {
                turn.interrupted |= matches!(user, UserEntry::Interrupted);
                if let Some(agent) = text(&row["toolUseResult"]["agentId"]) {
                    meta.links.insert(agent.into(), turn.id.clone());
                }
                if let Some(t) = at {
                    let human = row["permissionDecision"]["source"] == "user";
                    turn.activity.incomplete |= human;
                    if let Some(id) = text(&row["sourceToolUseID"]) { turn.activity.finish(id, t, human, None); }
                    if let Some(blocks) = row["message"]["content"].as_array() {
                        for part in blocks.iter().filter(|b| b["type"] == "tool_result") {
                            if let Some(id) = text(&part["tool_use_id"]) { turn.activity.finish(id, t, human, None); }
                        }
                    }
                    previous = at;
                    turn.last_other = at;
                }
            }
            "assistant" if row["message"].is_object() => {
                turn.assistant(source, row, index, at, previous);
                previous = at.or(previous);
            }
            "api-request" => {
                if let (Some(id), Some(t)) = (text(&row["id"]), at) { turn.api.insert(id.into(), t); }
            }
            "system" if row["subtype"] == "turn_duration" => {
                turn.settled = true;
                turn.end = at;
            }
            "system" if row["subtype"] == "api_error" => {
                if let (Some(t), Some(delay)) = (at, row["retryInMs"].as_i64()) {
                    turn.activity.span(t, t.saturating_add(delay), "retry", false);
                    previous = None;
                }
            }
            _ => {}
        }
    })?;
    if let Some(last) = current { last.emit(source, &meta, true, out); }
    Ok(meta)
}

fn session(path: &Path, hook: &Value, event: &str, out: &mut Collection) -> Result<()> {
    let sid = path.file_stem().and_then(|v| v.to_str()).context("Claude Code 会话路径无效")?;
    let source = Source {
        session:sid, agent:None, role:None, parent:None,
        realtime:event == "PostToolUse", finalize:matches!(event, "Stop" | "SessionEnd"),
    };
    let hook_cwd = text(&hook["session_id"]).filter(|id| *id == sid)
        .and_then(|_| text(&hook["cwd"])).map(str::to_owned);
    let meta = Metadata { hook_cwd, ..Metadata::default() };
    let main = read(path, &source, meta, out)?;
    let mut children = files(&path.with_extension("").join("subagents"), 0, ".jsonl")?;
    let explicit = text(&hook["agent_transcript_path"]).map(PathBuf::from);
    if let Some(extra) = explicit.as_ref().filter(|p| p.is_file() && !children.contains(p)) {
        children.push(extra.clone());
    }
    for child in children {
        let stem = child.file_stem().and_then(|v| v.to_str()).context("Claude Code 子代理路径无效")?;
        let direct = explicit.as_ref() == Some(&child);
        let inferred = stem.strip_prefix("agent-").unwrap_or(stem);
        let id = if direct { text(&hook["agent_id"]).unwrap_or(inferred) } else { inferred };
        let target = event == "SubagentStop" && (direct || text(&hook["agent_id"]) == Some(id));
        let parent = main.links.get(id).or(if target { main.latest.as_ref() } else { None });
        if source.realtime && parent.is_some() && parent != main.latest.as_ref() { continue; }
        let companion = child.with_extension("meta.json");
        let details: Value = if companion.try_exists()? {
            serde_json::from_reader(File::open(companion)?)?
        } else { Value::Null };
        let role = if target { text(&hook["agent_type"]) } else { None }.or_else(|| text(&details["agentType"]));
        let sub = Source {
            session:sid, agent:Some(id), parent:parent.map(String::as_str), role,
            realtime:source.realtime, finalize:target || event == "SessionEnd",
        };
        let meta = Metadata {
            hook_cwd: text(&details["cwd"]).map(str::to_owned),
            version:main.version.clone(), ..Metadata::default()
        };
        read(&child, &sub, meta, out)?;
    }
    Ok(())
}

pub fn collect(input: &Value, event: &str) -> Result<Collection> {
    let mut out = Collection::default();
    if let Some(path) = text(&input["transcript_path"]).map(Path::new) && path.try_exists()? {
        session(path, input, event, &mut out)?;
    }
    Ok(out)
}

pub fn scan(dir:Option<&Path>) -> Result<Collection> {
    let root = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty())
        .map(PathBuf::from).unwrap_or_else(|| crate::home().join(".claude")).join("projects");
    let mut out = Collection::default();
    for path in files(dir.unwrap_or(&root), 1, ".jsonl")? {
        session(&path, &Value::Null, "scan", &mut out)?;
    }
    Ok(out)
}
