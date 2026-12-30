use crate::opencode::{elapsed, iso, local_project, model_fields, open_db, timing};
use crate::usage::Activity;
use crate::{home, now, Collection};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use prost::Message;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use url::Url;

const HOST: &str = "antigravity-cli";

// 只声明统计所需的 Protobuf 字段。消息正文、工具参数等内容由 prost 跳过。
#[derive(Clone, Message)]
struct Timestamp {
    #[prost(int64, tag = "1")]
    seconds: i64,
    #[prost(int32, tag = "2")]
    nanos: i32,
}

impl Timestamp {
    fn ms(&self) -> Option<i64> {
        if !(1_500_000_000..=4_000_000_000).contains(&self.seconds)
            || !(0..1_000_000_000).contains(&self.nanos)
        {
            return None;
        }
        Some(self.seconds * 1000 + i64::from(self.nanos) / 1_000_000)
    }
}

#[derive(Clone, Message)]
struct Accounting {
    #[prost(uint64, optional, tag = "2")]
    input: Option<u64>,
    #[prost(uint64, optional, tag = "3")]
    output: Option<u64>,
    #[prost(uint64, optional, tag = "4")]
    write: Option<u64>,
    #[prost(uint64, optional, tag = "5")]
    read: Option<u64>,
    #[prost(uint64, optional, tag = "9")]
    reasoning: Option<u64>,
    #[prost(uint64, optional, tag = "10")]
    text: Option<u64>,
}

#[derive(Clone, Message)]
struct Detail {
    #[prost(message, optional, tag = "1")]
    start: Option<Timestamp>,
    #[prost(message, optional, tag = "6")]
    first: Option<Timestamp>,
    #[prost(message, optional, tag = "7")]
    end: Option<Timestamp>,
    #[prost(message, optional, tag = "9")]
    tokens: Option<Accounting>,
}

#[derive(Deserialize)]
struct Call {
    name: Option<String>,
}

#[derive(Deserialize)]
struct Step {
    step_index: u64,
    #[serde(rename = "type")]
    kind: String,
    created_at: Option<String>,
    model: Option<String>,
    status: Option<String>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
    tool_calls: Option<Vec<Call>>,
    #[serde(skip)]
    detail: Detail,
}

impl Step {
    fn at(&self) -> i64 {
        self.detail.start.as_ref().and_then(Timestamp::ms).or_else(|| {
            DateTime::parse_from_rfc3339(self.created_at.as_deref()?).ok().map(|t| t.timestamp_millis())
        }).unwrap_or(0)
    }

    fn end(&self) -> Option<i64> {
        self.detail.end.as_ref().and_then(Timestamp::ms)
    }

    fn first(&self) -> Option<i64> {
        self.detail.first.as_ref().and_then(Timestamp::ms)
            .filter(|t| *t >= self.at() && self.end().is_none_or(|e| *t <= e))
    }

    fn calls(&self) -> &[Call] {
        self.tool_calls.as_deref().unwrap_or_default()
    }

    fn status(&self) -> &'static str {
        match self.status.as_deref() {
            Some("CANCELED" | "CANCELLED") => "cancelled",
            Some("ERROR") => "error",
            _ => "ok",
        }
    }

    fn model<'a>(&'a self, input: &'a Value) -> &'a str {
        self.model.as_deref().filter(|m| !m.is_empty())
            .or_else(|| input["modelName"].as_str().filter(|name| *name != "auto")).unwrap_or("")
    }

    fn usage(&self, pulse: bool) -> Option<Value> {
        if self.kind != "PLANNER_RESPONSE" {
            return None;
        }
        let extra = self.detail.tokens.as_ref();
        let input = self.input_tokens.or_else(|| extra?.input);
        let output = self.output_tokens.or_else(|| extra?.output);
        if input.is_none() && output.is_none() {
            return None;
        }
        let input = input.unwrap_or(0);
        let output = output.unwrap_or(0);
        let read = self.cache_read_tokens.or_else(|| extra?.read).unwrap_or_default();
        let write = self.cache_write_tokens.or_else(|| extra?.write);
        if pulse && (input | output | read | write.unwrap_or_default()) == 0 {
            return None;
        }
        let mut usage = json!({"inputTokens":input, "outputTokens":output, "cacheReadTokens":read});
        if let Some(n) = write {
            usage["cacheWriteTokens"] = json!(n);
        }
        if !pulse {
            let thinking = self.reasoning_tokens.or_else(|| {
                let record = extra?;
                let n = record.reasoning?;
                record.text.is_none_or(|text| text.checked_add(n) == Some(output)).then_some(n)
            });
            if let Some(n) = thinking.filter(|n| *n <= output) {
                usage["reasoningTokens"] = json!(n);
            }
        }
        Some(usage)
    }

}

fn root() -> PathBuf {
    home().join(".gemini/antigravity-cli")
}

fn transcript(dir:&Path,id: &str, input: &Value) -> Result<PathBuf> {
    let logs = dir.join("brain").join(id).join(".system_generated/logs");
    let provided = input["transcriptPath"].as_str().map(Path::new);
    let full = logs.join("transcript_full.jsonl");
    let regular = logs.join("transcript.jsonl");
    let full_named = provided.is_some_and(|p| p.file_name() == full.file_name());
    if full_named || (!regular.try_exists()? && full.try_exists()?) {
        return Ok(full);
    }
    Ok(regular)
}

fn load_steps(file: &Path) -> Result<Vec<Step>> {
    let mut reader = BufReader::new(fs::File::open(file)?);
    let mut line = String::new();
    let mut steps = BTreeMap::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let step = match serde_json::from_str::<Step>(&line) {
            Ok(step) => step,
            Err(e) if e.is_eof() && !line.ends_with('\n') => break,
            Err(e) => return Err(e).context("无法读取 Antigravity 步骤"),
        };
        steps.insert(step.step_index, step);
    }
    Ok(steps.into_values().collect())
}

fn enrich(dir:&Path,id: &str, steps: &mut [Step]) -> Result<()> {
    let path = dir.join("conversations").join(format!("{id}.db"));
    if !path.try_exists()? {
        return Ok(());
    }
    let db = open_db(&path)?;
    let mut stmt = db.prepare("SELECT idx,metadata FROM steps WHERE length(metadata)>0 ORDER BY idx")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let index: u64 = row.get(0)?;
        let Ok(pos) = steps.binary_search_by_key(&index, |s| s.step_index) else { continue };
        let s = &mut steps[pos];
        let detail = Detail::decode(row.get_ref(1)?.as_blob()?)?;
        if let Some(tokens) = &detail.tokens
            && (s.input_tokens.zip(tokens.input).is_some_and(|(a, b)| a != b)
                || s.output_tokens.zip(tokens.output).is_some_and(|(a, b)| a != b))
        {
            continue;
        }
        s.detail = detail;
    }
    Ok(())
}

fn workspace(uri: &str) -> Option<String> {
    if uri.starts_with("file:") {
        let path = Url::parse(uri).ok()?.to_file_path().ok()?;
        return local_project(path.to_str()?);
    }
    local_project(uri)
}

// 会话可能挂载多个工作区。仅在所有已声明的路径指向同一项目时归属用量。
fn one_project(recorded: &Value, provided: &Value) -> Option<String> {
    let mut key: Option<String> = None;
    for paths in [recorded, provided] {
        if paths.is_null() {
            continue;
        }
        for path in paths.as_array()? {
            let project = workspace(path.as_str()?)?;
            if key.as_ref().is_some_and(|previous| previous != &project) {
                return None;
            }
            key = Some(project);
        }
    }
    key
}

#[derive(Default)]
struct Source {
    project: Option<String>,
    subagent: bool,
}

fn source(dir:&Path,id: &str, input: &Value) -> Result<Source> {
    let mut src = Source::default();
    let mut recorded = Value::Null;
    let path = dir.join("conversation_summaries.db");
    if path.try_exists()? {
        let db = open_db(&path)?;
        let summary = db.query_row(
            "SELECT workspace_uris, COALESCE(NULLIF(parent_conversation_id,''),NULLIF(spawner_conversation_id,'')) IS NOT NULL
             FROM conversation_summaries WHERE conversation_id=?1",
            [id], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, bool>(1)?))
        ).optional()?;
        if let Some((uris, subagent)) = summary {
            src.subagent = subagent;
            if let Some(raw) = uris.filter(|v| !v.trim().is_empty()) {
                recorded = serde_json::from_str(&raw)?;
            }
        }
    }
    src.project = one_project(&recorded, &input["workspacePaths"]);
    Ok(src)
}

fn pulses(id: &str, input: &Value, steps: &[Step], src: &Source, out: &mut Collection) {
    let start = steps.iter().rposition(|s| s.kind == "USER_INPUT").unwrap_or(0);
    let initial = input["initialNumSteps"].as_u64().unwrap_or(0);
    let mut items = Vec::new();
    for step in &steps[start..] {
        if step.step_index < initial {
            continue;
        }
        let Some(mut item) = step.usage(true) else { continue };
        item["requestId"] = json!(format!("{id}:step:{}", step.step_index));
        item["occurredAt"] = json!(iso(step.at()).unwrap_or_else(now));
        model_fields(&mut item, step.model(input), "", "", true);
        items.push(item);
    }
    for chunk in items.chunks(100) {
        let mut batch = json!({ "sessionId": id, "harness": HOST, "requests": chunk });
        if let Some(key) = &src.project {
            batch["projectKey"] = json!(key);
        }
        out.pulses.push(batch);
    }
}

fn turn(id: &str, steps: &[Step], src: &Source, input: &Value, latest: bool) -> Option<Value> {
    let first = steps.first()?;
    let last = steps.last()?;
    let live = latest && !input.is_null();
    if live && (input["continuationActive"] == true || input["fullyIdle"] == false) {
        return None;
    }
    let planner = steps.iter().rfind(|s| s.kind == "PLANNER_RESPONSE")?;
    if latest && !live && (last.status.as_deref() == Some("RUNNING")
        || (!planner.calls().is_empty() && last.kind != "ERROR_MESSAGE" && last.status() == "ok"))
    {
        return None;
    }
    let started = steps.iter().map(Step::at).find(|t| *t > 0).unwrap_or(0);
    let mut end = started;
    let mut activity = Activity::default();
    let mut requests = vec![];
    let mut calls = std::slice::Iter::<Call>::default();
    let mut waiting: Option<(i64, String)> = None;
    let clock = live.then(|| Utc::now().timestamp_millis());
    for (i, step) in steps.iter().enumerate() {
        let at = step.at();
        let branch = step.step_index.to_string();
        end = end.max(step.end().or_else(|| step.first()).unwrap_or(at));
        if step.kind == "PLANNER_RESPONSE" {
            if let Some((asked, key)) = waiting.take() {
                activity.wait(asked, at, Some(key));
            }
            calls = step.calls().iter();
        } else if step.kind == "GENERIC" {
            match calls.next().and_then(|call| call.name.as_deref()) {
                Some("ask_question") => waiting = Some((at, branch.clone())),
                Some(_) if step.status.as_deref() != Some("RUNNING") && at > 0 => {
                    activity.span(at, step.end().unwrap_or(0), &branch, false);
                }
                _ => activity.incomplete = true,
            }
        }
        let Some(usage) = step.usage(false) else { continue };
        let next = steps.get(i + 1);
        let question = step.calls().iter().any(|c| c.name.as_deref() == Some("ask_question"));
        let dispatch = next.filter(|n| n.kind == "GENERIC" && !step.calls().is_empty()
            && (question || n.detail.start.is_some())).map(|n| elapsed(at, n.at())).filter(|n| *n > 0);
        let measured = step.end().map(|t| elapsed(at, t)).filter(|ms| *ms > 0);
        let duration = if question && dispatch.is_none() {
            0
        } else if let Some(ms) = measured {
            ms.min(dispatch.unwrap_or(ms))
        } else {
            next.map(Step::at).or(clock).map(|t| elapsed(at, t)).filter(|ms| *ms <= 30_000).unwrap_or(0)
        };
        activity.incomplete |= duration == 0;
        activity.span(at, at + duration, &branch, measured.is_none());
        let reason = if step.status() == "error" {
            "error"
        } else if step.calls().is_empty() {
            "end_turn"
        } else {
            "tool_use"
        };
        let mut request = json!({
            "requestId": format!("{id}:step:{}", step.step_index), "sequence": requests.len(),
            "type": if src.subagent { "subagent" } else { "main" },
            "streaming": true, "status": step.status(), "stopReason": reason, "usage": usage, "durationMs":duration,
        });
        model_fields(&mut request, step.model(input), "", "", false);
        if let Some(time) = iso(at) {
            request["startedAt"] = json!(time);
        }
        if let Some(first_token) = step.first() {
            let ms = elapsed(at, first_token);
            if ms > 0 && dispatch.is_none_or(|limit| limit >= ms) {
                request["ttftMs"] = json!(ms);
                activity.span(at, first_token, &branch, false);
            }
        }
        requests.push(request);
    }
    if requests.is_empty() {
        return None;
    }
    if let Some(t) = clock.filter(|t| last.end().is_none() && (1..=30_000).contains(&elapsed(end, *t))) {
        end = t;
    }
    let cause = if live { input["terminationReason"].as_str() } else { None };
    let status = match cause {
        Some("USER_CANCELED") => "cancelled",
        Some("ERROR") => "error",
        Some("MAX_INVOCATIONS" | "MAX_FORCED_INVOCATIONS" | "MAX_TOKEN_BUDGET_EXCEEDED") => "max_steps",
        _ if last.status() == "cancelled" => "cancelled",
        _ if last.kind == "ERROR_MESSAGE" => "error",
        _ => "completed",
    };
    let mut turn = json!({
        "sessionId": id, "turnId": format!("{id}:t:{}", first.step_index), "harness": HOST, "status": status,
    });
    turn["requests"] = Value::Array(requests);
    if let Some(key) = &src.project {
        turn["projectKey"] = json!(key);
    }
    if let Some((asked, key)) = waiting {
        activity.wait(asked, end, Some(key));
    }
    timing(&mut turn, activity, started, end);
    Some(turn)
}

fn read(dir:&Path,id: &str, input: &Value, realtime: bool, result: &mut Collection) -> Result<()> {
    ensure!(!id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
            "Antigravity 会话 ID 无效");
    let file = transcript(dir,id, input)?;
    if !file.try_exists()? && input.is_null() {
        return Ok(());
    }
    let mut steps = load_steps(&file)?;
    let src = source(dir,id, input)?;
    if realtime {
        pulses(id, input, &steps, &src, result);
    } else {
        enrich(dir,id, &mut steps)?;
        let mut start = 0;
        for i in 1..=steps.len() {
            if i == steps.len() || steps[i].kind == "USER_INPUT" {
                // 回调中的工作区只表明当前回合的来源。历史回合只由主动扫描读取。
                if (input.is_null() || i == steps.len())
                    && let Some(item) = turn(id, &steps[start..i], &src, input, i == steps.len())
                {
                    result.turns.push(item);
                }
                start = i;
            }
        }
    }
    Ok(())
}

pub fn collect(input: &Value, event: &str) -> Result<Collection> {
    ensure!(matches!(event, "PostInvocation" | "Stop"), "不支持的 Antigravity 事件");
    let id = input["conversationId"].as_str().context("缺少 Antigravity 会话 ID")?;
    let mut result = Collection::default();
    read(&root(),id, input, event == "PostInvocation", &mut result)?;
    Ok(result)
}

pub fn scan(path:Option<&Path>) -> Result<Collection> {
    let mut result = Collection::default();
    let dir=path.map(Path::to_owned).unwrap_or_else(root);
    let dir=if dir.ends_with("brain") {dir.parent().context("工作目录无效")?} else {&dir};
    let brain = dir.join("brain");
    if brain.try_exists()? {
        for item in fs::read_dir(brain)? {
            let item = item?;
            let id = item.file_name();
            let Some(id) = id.to_str() else { continue };
            if item.file_type()?.is_dir() && uuid::Uuid::parse_str(id).is_ok() {
                read(dir,id, &Value::Null, false, &mut result)?;
            }
        }
    }
    Ok(result)
}
