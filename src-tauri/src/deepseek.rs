use crate::usage::{elapsed, files, iso, text, timestamp, Activity};
use crate::Collection;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};

const HARNESS: &str = "deepseek-harness";

struct Turn {
    seq: u64,
    number: Option<u64>,
    start: i64,
    requests: Vec<Value>,
    activity: Activity,
    retries: HashMap<String, (i64, Option<i64>)>,
    approvals: HashMap<String, (i64, Option<String>)>,
}

impl Turn {
    fn new(seq: u64, start: i64, number: Option<u64>) -> Self {
        Self {
            seq, number, start, requests: Vec::new(), activity: Activity::default(),
            retries: HashMap::new(), approvals: HashMap::new(),
        }
    }

    fn observe(&mut self, kind: &str, data: &Value, at: i64, session: &str) {
        let activity = &mut self.activity;
        match kind {
            "tool/call" => {
                if let Some(id) = text(&data["callId"]) {
                    let human = matches!(text(&data["name"]), Some("ask_user_question" | "exit_plan_mode"));
                    activity.start(id, at, human);
                }
            }
            "tool/result" => {
                if let Some(id) = text(&data["message"]["toolCallId"]) {
                    activity.finish(id, at, false, None);
                }
            }
            "approval/asked" => {
                if let Some(id) = text(&data["id"]) {
                    self.approvals.insert(id.into(), (at, text(&data["callId"]).map(String::from)));
                }
            }
            "approval/decided" => {
                if let Some((start, branch)) = text(&data["id"]).and_then(|id| self.approvals.remove(id)) {
                    activity.wait(start, at, branch);
                } else {
                    activity.incomplete = true;
                }
            }
            "llm/retry" => {
                if let Some(id) = text(&data["retryId"]) {
                    let delay = data["delayMs"].as_f64().map(|v| v.ceil() as i64);
                    self.retries.insert(id.into(), (at, delay));
                }
            }
            "llm/retry-started" => {
                if let Some((start, planned)) = text(&data["retryId"]).and_then(|id| self.retries.remove(id)) {
                    let gap = elapsed(start, at);
                    activity.span(start, start + planned.unwrap_or(gap).clamp(0, gap), "retry", false);
                } else {
                    activity.incomplete = true;
                }
            }
            "job/settled" if data["owner"] == session => {
                if let (Some(left), Some(right)) = (timestamp(&data["startedAt"]), timestamp(&data["finishedAt"]))
                    && left >= self.start && right <= at {
                    activity.span(left, right, text(&data["toolCall"]["rootCallId"]).unwrap_or("main"), false);
                }
            }
            _ => {}
        }
    }

    fn finish(mut self, session: &str, at: i64, status: &str, cut: Option<u64>, out: &mut Vec<Value>) {
        if self.requests.is_empty() { return; }
        let start = if cut.is_some_and(|seq| self.seq <= seq) {
            timestamp(&self.requests[0]["startedAt"]).unwrap_or(self.start)
        } else { self.start };
        self.activity.incomplete |= !self.retries.is_empty() || !self.approvals.is_empty();
        for (_, (time, branch)) in self.approvals {
            self.activity.wait(time, at, branch);
        }
        let mut turn = json!({
            "harness": HARNESS, "sessionId":session, "turnId":format!("{session}-{}-0", self.seq),
            "status":status, "startedAt":iso(start), "endedAt":iso(at),
        });
        self.activity.apply(&mut turn, start, at);
        turn["requests"] = Value::Array(self.requests);
        out.push(turn);
    }
}

fn span(stream: &[Value]) -> Option<(i64, i64)> {
    let first = stream.first()?;
    let start = timestamp(&first["time"]).or_else(|| timestamp(&first["time0"]))?;
    let mut end = start;
    for item in stream {
        let at = timestamp(&item["time"]).or_else(|| timestamp(&item["time0"]))?;
        if at < end { return None; }
        end = at;
        if item.get("time").is_none() {
            for delta in item["dt"].as_array()? {
                end = end.checked_add(delta.as_i64().filter(|ms| *ms >= 0)?)?;
                if end < at || end - start > 31_622_400_000 { return None; }
            }
        }
    }
    Some((start, end))
}

fn valid_id(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.:+/@-".contains(&b))
}

fn record(turn: &mut Turn, event: &Value, route: &Value, subagent: bool, at: i64, compact: Option<i64>) -> Result<()> {
    let data = &event["data"];
    let stream = data["stream"].as_array().map(Vec::as_slice).unwrap_or_default();
    let timed = compact.map(|start| (start, at)).or_else(|| span(stream));
    let (start, end) = timed.unwrap_or((at, at));
    let ms = elapsed(start, end);
    if ms > 0 {
        turn.activity.span(start, end, "main", false);
    } else {
        turn.activity.incomplete = true;
        if timed.is_some() && stream.len() == 1 && stream[0]["chunk"]["type"] == "block-start" && elapsed(start, at) <= 30_000 {
            turn.activity.span(start, at, "main", true);
        }
    }
    let last = |kind: &str| stream.iter().rev().find(|v| v["chunk"]["type"] == kind).map(|v| &v["chunk"]);
    let sample = data.get("usage").filter(|v| !v.is_null()).or_else(|| last("usage")?.get("usage"));
    let Some(sample) = sample else { return Ok(()); };
    let mut total = 0u64;
    let mut usage = json!({});
    for name in ["inputTokens", "outputTokens", "cacheReadTokens", "cacheWriteTokens"] {
        let n = match sample.get(name) {
            Some(v) => v.as_u64().context("DeepSeek 用量数值无效")?,
            None if name.starts_with("cache") => 0,
            None => bail!("DeepSeek 缺少用量数值"),
        };
        total = total.checked_add(n).context("DeepSeek 用量数值溢出")?;
        usage[name] = n.into();
    }
    if !sample["totalTokens"].is_null() { ensure!(sample["totalTokens"] == total, "DeepSeek 总用量与明细不一致"); }
    if !sample["reasoningTokens"].is_null() {
        let n = sample["reasoningTokens"].as_u64().context("DeepSeek 推理用量无效")?;
        ensure!(n <= usage["outputTokens"].as_u64().unwrap_or(0), "DeepSeek 推理用量超过输出用量");
        usage["reasoningTokens"] = n.into();
    }
    if total == 0 { return Ok(()); }
    let source = if compact.is_some() { data } else { &data["message"]["source"] };
    let id = |name: &str| text(&source[name]).or_else(|| text(&route[name]));
    let model = id("model").filter(|m| valid_id(m, 128)).context("DeepSeek 缺少有效模型名称")?;
    let request_type = if compact.is_some() { "compact" } else if subagent { "subagent" } else { "main" };
    let mut req = json!({
        "requestId":event["seq"].to_string(), "sequence":turn.requests.len(), "model":model,
        "startedAt":iso(start), "durationMs":ms, "type":request_type, "usage":usage,
    });
    if let Some(provider) = id("provider").filter(|p| valid_id(p, 64)) { req["provider"] = provider.into(); }
    if event["type"] == "assistant/attempt" {
        let cancelled = last("finish").is_some_and(|v| v["reason"]["kind"] == "aborted");
        req["status"] = if cancelled { "cancelled" } else { "error" }.into();
    } else if data["interrupted"] == true {
        req["status"] = "cancelled".into();
    }
    turn.requests.push(req);
    Ok(())
}

struct Compact {
    at: i64,
    id: Option<String>,
    standalone: Option<Turn>,
}

fn read(path: &Path) -> Result<Vec<Value>> {
    let stream = zstd::stream::read::Decoder::new(File::open(path)?)?;
    let mut rows = BufReader::new(stream).lines();
    let header: Value = serde_json::from_str(&rows.next().context("DeepSeek 缺少会话头")??)?;
    ensure!(header["type"] == "session" && header["version"] == 4, "DeepSeek 会话格式不受支持");
    let session = text(&header["id"]).context("DeepSeek 缺少会话标识")?;
    let sub = header["origin"] == "subagent" || header["delegationDepth"].as_u64().unwrap_or(0) > 0;
    let mut turns = Vec::new();
    let mut current: Option<Turn> = None;
    let mut compact: Option<Compact> = None;
    let mut route = Value::Null;
    let mut next = None;
    let mut cut = None;
    for row in rows {
        let line = row?;
        if line.trim().is_empty() { continue; }
        let event: Value = serde_json::from_str(&line)?;
        let at = timestamp(&event["time"]).context("DeepSeek 缺少时间戳")?;
        let kind = text(&event["type"]).context("DeepSeek 缺少事件名称")?;
        let seq = event["seq"].as_u64().context("DeepSeek 事件序号无效")?;
        ensure!(next.is_none() || next == Some(seq), "DeepSeek 事件序号不连续");
        next = seq.checked_add(1);
        let data = &event["data"];
        ensure!(data.is_object(), "DeepSeek 事件数据无效");
        let number = data["turn"].as_u64();
        if let (Some(a), Some(b)) = (current.as_ref().and_then(|t| t.number), number)
            && matches!(kind.split('/').next(), Some("turn" | "step" | "assistant" | "tool" | "compaction" | "llm")) {
            ensure!(a == b, "DeepSeek 回合编号不一致");
        }
        let compact_id = text(&data["compactionId"]);
        match kind {
            "session/end-seed" => {
                if data["inherited"] == true {
                    cut = Some(seq);
                    turns.clear();
                    current = current.map(|t| Turn::new(t.seq, at, t.number));
                }
                compact = None;
            }
            "request/context" | "model/selection" => {
                route = json!({"model":data["model"], "provider":data["provider"]});
            }
            "turn/start" => {
                ensure!(current.is_none() && compact.is_none(), "DeepSeek 回合尚未结束");
                current = Some(Turn::new(seq, at, number));
            }
            "compaction/start" => {
                ensure!(compact.is_none(), "DeepSeek 上下文压缩尚未结束");
                compact = Some(Compact { at, id: compact_id.map(String::from), standalone: None });
            }
            "compaction/summary" => {
                let context = compact.get_or_insert_with(|| Compact { at, id: compact_id.map(String::from), standalone: None });
                ensure!(context.id.as_deref() == compact_id, "DeepSeek 上下文压缩标识不一致");
                let begin = context.at;
                let turn = current.as_mut().unwrap_or_else(|| context.standalone.get_or_insert_with(|| Turn::new(seq, begin, number)));
                record(turn, &event, &route, sub, at, Some(begin))?;
            }
            "compaction/end" => {
                if let Some(mut context) = compact.take() {
                    ensure!(context.id.as_deref() == compact_id, "DeepSeek 上下文压缩标识不一致");
                    if let Some(turn) = current.as_mut().or(context.standalone.as_mut()) {
                        turn.activity.span(context.at, at, "main", false);
                    }
                    if let Some(turn) = context.standalone {
                        let status = if data["error"].is_null() { "completed" } else { "error" };
                        turn.finish(session, at, status, cut, &mut turns);
                    }
                }
            }
            "assistant/message" | "assistant/attempt" => {
                let turn = current.as_mut().context("DeepSeek 缺少回合开始事件")?;
                record(turn, &event, &route, sub, at, None)?;
            }
            "turn/end" => {
                let status = match text(&data["reason"]["kind"]) {
                    Some("error") => "error",
                    Some("interrupted" | "cancelled" | "aborted" | "forked") => "cancelled",
                    _ => "completed",
                };
                current.take().context("DeepSeek 缺少回合开始事件")?.finish(session, at, status, cut, &mut turns);
                compact = None;
            }
            _ => if let Some(t) = current.as_mut() { t.observe(kind, data, at, session); },
        }
    }
    ensure!(header["isSeeded"] != true || cut.is_some(), "DeepSeek 缺少继承记录的结束标记");
    // 每个派生会话以自身会话头为准，避免继承上级会话的项目授权。
    if let Some(key) = text(&header["cwd"]).and_then(crate::project_key) {
        for turn in &mut turns {
            turn["projectKey"] = json!(key);
        }
    }
    Ok(turns)
}

pub fn scan(source:Option<&Path>) -> Result<Collection> {
    let dir = std::env::var_os("DSH_HOME").filter(|p| !p.is_empty())
        .map(PathBuf::from).unwrap_or_else(|| crate::home().join(".dsh")).join("sessions");
    let mut seen = HashMap::<String, usize>::new();
    let mut out = Collection::default();
    for path in files(source.unwrap_or(&dir), usize::MAX, "session.v4.jsonl.zstd")? {
        if path.file_name().and_then(|p| p.to_str()) == Some("session.v4.jsonl.zstd") {
            for turn in read(&path)? {
                let id = text(&turn["turnId"]).context("DeepSeek 缺少回合标识")?;
                if let Some(&index) = seen.get(id) {
                    if out.turns[index]["projectKey"] != turn["projectKey"]
                        && let Some(fields) = out.turns[index].as_object_mut() {
                        fields.remove("projectKey");
                    }
                } else {
                    seen.insert(id.to_owned(), out.turns.len());
                    out.turns.push(turn);
                }
            }
        }
    }
    Ok(out)
}
