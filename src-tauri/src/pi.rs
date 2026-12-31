use crate::usage::{billable, count, elapsed, files, iso, json_lines, model, pulse, text, timestamp, tokens, Activity};
use crate::Collection;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{fs::File, io::{BufRead, BufReader}, path::{Path, PathBuf}};

fn root() -> PathBuf {
    std::env::var_os("PI_CODING_AGENT_DIR").filter(|p| !p.is_empty())
        .map(PathBuf::from).unwrap_or_else(|| crate::home().join(".pi/agent")).join("sessions")
}

fn usage(sample: &Value) -> Value {
    tokens(
        count(&sample["input"]), count(&sample["output"]), count(&sample["cacheRead"]),
        count(&sample["cacheWrite"]), count(&sample["cacheWrite1h"]), count(&sample["reasoning"]),
    )
}

fn human(name: &Value) -> bool {
    matches!(text(name), Some("ask_user" | "ask_question" | "request_user_input" | "request_permission"))
}

struct Turn {
    anchor: String,
    start: Option<i64>,
    end: Option<i64>,
    requests: Vec<Value>,
    activity: Activity,
    terminal: bool,
}

impl Turn {
    fn new(anchor: &str, start: Option<i64>) -> Self {
        Self {
            anchor: anchor.into(), start, end: None, requests: Vec::new(),
            activity: Activity::default(), terminal: false,
        }
    }

    fn close(self, sid: &str, project: Option<&str>, out: &mut Collection) {
        let Some(last) = self.requests.last() else { return };
        let ended = self.end.or(self.start).or_else(|| timestamp(&last["startedAt"]));
        let ended = ended.unwrap_or(0);
        let start = self.start.or_else(|| timestamp(&self.requests[0]["startedAt"])).unwrap_or(ended);
        let status = match text(&last["status"]) {
            Some("cancelled") => "cancelled",
            Some("error") => "error",
            _ => "completed",
        };
        let mut turn = json!({
            "sessionId": sid, "turnId": format!("{sid}:{}", self.anchor), "harness":"pi",
            "startedAt":crate::sources::iso(start), "endedAt":crate::sources::iso(ended), "status":status,
        });
        if let Some(project) = project { turn["projectKey"] = project.into(); }
        self.activity.apply(&mut turn, start, ended);
        turn["requests"] = Value::Array(self.requests);
        out.turns.push(turn);
    }
}

fn session_project(header: &Value, hook: Option<&Value>) -> Option<String> {
    if header["type"] != "session" { return None; }
    let key = crate::project_key(text(&header["cwd"])?)?;
    if let Some(h) = hook {
        if text(&h["sessionId"]).is_some_and(|id| text(&header["id"]) != Some(id)) {
            return None;
        }
        if let Some(cwd) = text(&h["cwd"]) && crate::project_key(cwd)? != key {
            return None;
        }
    }
    Some(key)
}

fn live_project(hook: &Value, batch: &mut Value) -> Result<()> {
    let Some(name) = text(&hook["sessionFile"]) else {
        // 无文件会话的目录来自 Pi 当前会话上下文。
        batch["projectKey"] = json!(text(&hook["cwd"]).and_then(crate::project_key));
        return Ok(());
    };
    let path = Path::new(name);
    if !path.is_absolute() || !path.try_exists()? { return Ok(()); }
    let mut first = String::new();
    BufReader::new(File::open(path)?).read_line(&mut first)?;
    if first.trim().is_empty() { return Ok(()); }
    let header: Value = serde_json::from_str(first.trim_start_matches('\u{feff}').trim())?;
    if let Some(key) = session_project(&header, Some(hook)) {
        batch["projectKey"] = key.into();
    } else if session_project(&header, None).is_some() {
        batch["workspaceConflict"] = true.into();
    }
    Ok(())
}

fn transcript(path: &Path, hook: Option<&Value>, out: &mut Collection) -> Result<()> {
    let stem = path.file_stem().and_then(|name| name.to_str()).context("Pi 会话文件名无效")?;
    let mut session = hook.and_then(|h| text(&h["sessionId"]))
        .unwrap_or_else(|| stem.split_once('_').map_or(stem, |(_, sid)| sid)).to_owned();
    let mut project = None;
    let first_turn = out.turns.len();
    let mut workspace_conflict = false;
    let mut cutoff = None;
    let mut active_model = String::from("unknown");
    let mut provider = None;
    let mut effort = None;
    let mut segment: Option<Turn> = None;
    json_lines(path, |index, entry| {
        let at = timestamp(&entry["timestamp"]);
        let kind = text(&entry["type"]);
        match kind {
            Some("session") => {
                if let Some(id) = text(&entry["id"]) { session = id.into(); }
                let next = session_project(entry, hook);
                workspace_conflict |= (next.is_none() && session_project(entry, None).is_some())
                    || (project.is_some() && project != next);
                project = next;
                if text(&entry["parentSession"]).is_some() { cutoff = at; }
                return;
            }
            Some("model_change") => {
                if let Some(m) = text(&entry["modelId"]) { active_model = m.to_owned(); }
                if let Some(p) = text(&entry["provider"]) { provider = Some(p.to_owned()); }
                return;
            }
            Some("thinking_level_change") => {
                effort = text(&entry["thinkingLevel"]).map(String::from);
                return;
            }
            Some("message" | "compaction") => {}
            _ => return,
        }
        if cutoff.zip(at).is_some_and(|(cut, at)| at < cut) { return; }
        let compact = kind == Some("compaction");
        let msg = if compact { entry } else { &entry["message"] };
        let fallback = format!("line:{index}");
        let entry_id = text(&entry["id"]).unwrap_or(&fallback);
        let time = timestamp(&msg["timestamp"]).filter(|t| *t > 0);
        if !compact {
            match text(&msg["role"]) {
                Some("user") => {
                    if let Some(prev) = segment.take() { prev.close(&session, project.as_deref(), out); }
                    segment = Some(Turn::new(entry_id, time.or(at)));
                    return;
                }
                Some("toolResult") => {
                    if let (Some(turn), Some(id), Some(t)) = (segment.as_mut(), text(&msg["toolCallId"]), time.or(at)) {
                        turn.activity.finish(id, t, human(&msg["toolName"]), msg["durationMs"].as_i64());
                        turn.end = turn.end.max(Some(t));
                    }
                    return;
                }
                Some("assistant") => {}
                _ => return,
            }
        }
        let usage = usage(&msg["usage"]);
        let stop = if compact { Some("stop") } else { text(&msg["stopReason"]) };
        if !billable(&usage) && stop != Some("error") { return; }
        let measured = msg["durationMs"].as_i64().filter(|ms| (0..=31_622_400_000).contains(ms));
        let start = time.or_else(|| Some((at? - measured?).max(0))).or(at);
        let finish = at.or(start);
        let duration = measured.unwrap_or_else(|| start.zip(finish).map_or(0, |(a, b)| elapsed(a, b)));
        let turn = segment.get_or_insert_with(|| Turn::new(entry_id, start));
        turn.end = turn.end.max(finish);
        if !compact {
            if let (Some(start), Some(end)) = (start, finish) {
                turn.activity.span(start, end.min(start + duration), "main", false);
            }
            turn.activity.incomplete |= duration == 0;
            if let (Some(parts), Some(t)) = (msg["content"].as_array(), finish) {
                for block in parts.iter().filter(|part| part["type"] == "toolCall") {
                    if let Some(id) = text(&block["id"]) { turn.activity.start(id, t, human(&block["name"])); }
                }
            }
        }
        turn.terminal = matches!(stop, Some("stop" | "length" | "error" | "aborted"));
        let status = match stop { Some("aborted") => "cancelled", Some("error") => "error", _ => "ok" };
        let id = text(&msg["responseId"]).unwrap_or(entry_id);
        let mut request = json!({
            "requestId":format!("{session}:{id}"), "sequence":turn.requests.len(), "usage":usage,
            "durationMs":duration, "streaming":true, "status":status,
            "type":if compact { "compact" } else { "main" },
        });
        if let Some(t) = start { request["startedAt"] = iso(t).into(); }
        if let Some(reason) = stop {
            request["stopReason"] = match reason {
                "stop" => "end_turn", "toolUse" => "tool_use", "length" => "max_tokens", _ => "other",
            }.into();
        }
        model(&mut request, text(&msg["model"]).unwrap_or(&active_model),
            text(&msg["provider"]).or(provider.as_deref()),
            if compact { None } else { text(&msg["thinkingLevel"]).or(effort.as_deref()) });
        turn.requests.push(request);
    })?;
    if let Some(turn) = segment && (turn.terminal || (hook.is_some() && !turn.activity.pending())) {
        turn.close(&session, project.as_deref(), out);
    }
    if workspace_conflict {
        for turn in &mut out.turns[first_turn..] {
            turn["projectKey"] = Value::Null;
            turn["workspaceConflict"] = true.into();
        }
    }
    Ok(())
}

pub fn collect(input: &Value, event: &str) -> Result<Collection> {
    let mut out = Collection::default();
    let session = text(&input["sessionId"]);
    match event {
        "message_end" => {
            let msg = &input["message"];
            let (Some(sid), Some(id)) = (session, text(&msg["responseId"])) else { return Ok(out); };
            let usage = usage(&msg["usage"]);
            if msg["role"] != "assistant" || !billable(&usage) { return Ok(out); }
            let mut req = json!({"requestId":format!("{sid}:{id}"), "usage":usage});
            model(&mut req, text(&msg["model"]).unwrap_or("unknown"), None, None);
            let at = timestamp(&msg["timestamp"]).unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
            let mut batch = json!({"harness":"pi", "sessionId":sid, "requests":[pulse(&req, at.into())]});
            live_project(input, &mut batch)?;
            out.pulses.push(batch);
        }
        "agent_end" | "session_shutdown" => {
            let mut path = text(&input["sessionFile"]).map(PathBuf::from).filter(|p| p.is_file());
            if path.is_none() && let Some(id) = session {
                path = files(&root(), usize::MAX, ".jsonl")?.into_iter().find(|p| {
                    p.file_stem().and_then(|name| name.to_str()).is_some_and(|name| {
                        name == id || name.split_once('_').is_some_and(|(_, sid)| sid == id)
                    })
                });
            }
            if let Some(path) = path { transcript(&path, Some(input), &mut out)?; }
        }
        _ => anyhow::bail!("Pi 事件类型不受支持"),
    }
    Ok(out)
}

pub fn scan(dir:Option<&Path>,only:Option<&str>) -> Result<Collection> {
    let mut out = Collection::default();
    for file in files(dir.unwrap_or(&root()), usize::MAX, ".jsonl")? {
        if let Some(id) = only && !crate::usage::session_matches(&file,id)? { continue; }
        transcript(&file, None, &mut out)?;
    }
    Ok(out)
}
