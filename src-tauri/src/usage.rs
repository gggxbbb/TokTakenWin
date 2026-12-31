use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};

pub(crate) fn text(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}

pub(crate) fn count(v: &Value) -> u64 {
    v.as_f64().unwrap_or_default().round().max(0.0) as u64
}

pub(crate) fn timestamp(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| {
        DateTime::parse_from_rfc3339(text(v)?).ok().map(|t| t.timestamp_millis())
    }).filter(|n| (0..253_402_300_800_000).contains(n))
}

pub(crate) fn iso(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .expect("时间超过 ISO 日期范围")
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(crate) fn elapsed(start: i64, end: i64) -> i64 {
    end.checked_sub(start).filter(|ms| (0..=31_622_400_000).contains(ms)).unwrap_or(0)
}

pub(crate) fn files(root: &Path, depth: usize, suffix: &str) -> Result<Vec<PathBuf>> {
    let mut pending = vec![(root.to_owned(), depth)];
    let mut result = Vec::new();
    while let Some((dir, remaining)) = pending.pop() {
        if !dir.try_exists()? {
            continue;
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() && remaining > 0 {
                pending.push((entry.path(), remaining - 1));
            } else if kind.is_file() && entry.file_name().to_string_lossy().ends_with(suffix) {
                result.push(entry.path());
            }
        }
    }
    result.sort();
    Ok(result)
}

pub fn session_matches(path: &Path, id: &str) -> Result<bool> {
    let mut line = String::new();
    BufReader::new(File::open(path)?).read_line(&mut line)?;
    if line.trim().is_empty() { return Ok(false); }
    let header: Value = serde_json::from_str(line.trim_start_matches('\u{feff}'))
        .with_context(||format!("读取会话头失败 {}",path.display()))?;
    Ok(header["id"] == id)
}

pub(crate) fn json_lines(path: &Path, mut visit: impl FnMut(usize, &Value)) -> Result<()> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut line = String::new();
    let mut index = 0;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let raw = line.trim_start_matches('\u{feff}').trim();
        if !raw.is_empty() {
            match serde_json::from_str::<Value>(raw) {
                Ok(value) => visit(index, &value),
                Err(error) if error.is_eof() && !line.ends_with('\n') => break,
                Err(error) => return Err(error).with_context(||format!("{} 第 {} 行格式无效",path.display(),index+1)),
            }
        }
        index += 1;
    }
    Ok(())
}

pub(crate) fn tokens(input: u64, output: u64, read: u64, write: u64, hour: u64, reasoning: u64) -> Value {
    let mut usage = json!({
        "inputTokens": input, "outputTokens": output,
        "cacheReadTokens": read, "cacheWriteTokens": write,
    });
    let hour = hour.min(write);
    if write > 0 {
        let tiers: Vec<Value> = [(300, write - hour), (3600, hour)].into_iter()
            .filter(|(_, n)| *n > 0)
            .map(|(ttl, n)| json!({"ttlSeconds":ttl, "tokens":n})).collect();
        usage["cacheWriteTiers"] = Value::Array(tiers);
    }
    if reasoning.min(output) > 0 {
        usage["reasoningTokens"] = reasoning.min(output).into();
    }
    usage
}

pub(crate) fn billable(usage: &Value) -> bool {
    ["inputTokens", "outputTokens", "cacheReadTokens", "cacheWriteTokens"]
        .iter().any(|key| count(&usage[*key]) > 0)
}

fn provider(name: &str) -> Option<&'static str> {
    let name = name.to_ascii_lowercase();
    let family = name.split('-').next()?;
    Some(match family {
        "claude" | "anthropic" => "anthropic",
        "google" | "vertex" | "gemini" | "gemma" => "google",
        "openai" | "gpt" | "o1" | "o3" | "o4" | "codex" => "openai",
        "kimi" | "moonshot" => "moonshot",
        "deepseek" => "deepseek",
        "xai" | "grok" => "xai",
        "openrouter" => "openrouter",
        "bedrock" => "bedrock",
        "mistral" => "mistral",
        "azure" => "azure",
        "qwen" | "alibaba" | "dashscope" => "alibaba",
        "zhipu" | "glm" => "zhipu",
        "minimax" => "minimax",
        _ if name == "remote-claudecode" => "anthropic",
        _ if name == "amazon-bedrock" => "bedrock",
        _ => return None,
    })
}

pub(crate) fn model(req: &mut Value, raw: &str, source: Option<&str>, effort: Option<&str>) {
    let name = raw.split("::").next().unwrap_or(raw).trim();
    let (vendor, name) = name.split_once('/').unwrap_or(("", name));
    let mut clean = name.trim();
    let mut level = effort.map(str::to_ascii_lowercase);
    let suffix = clean.strip_suffix(')').and_then(|s| s.rsplit_once('('))
        .or_else(|| clean.rsplit_once('-').filter(|(head, _)| head.len() >= 3));
    if let Some((base, value)) = suffix {
        let token = value.to_ascii_lowercase();
        if matches!(token.as_str(), "none" | "low" | "medium" | "high" | "xhigh" | "max") {
            clean = base.trim();
            level.get_or_insert(token);
        }
    }
    if let Some(v) = source.and_then(provider).or_else(|| provider(vendor)).or_else(|| provider(clean)) {
        req["provider"] = v.into();
    }
    if let Some(v) = level {
        let level = if matches!(v.as_str(), "off" | "disabled") { "none" } else { &v };
        req["reasoningEffort"] = level.chars().take(32).collect::<String>().into();
    }
    req["model"] = if clean.is_empty() { "unknown".into() } else { clean.chars().take(128).collect::<String>().into() };
}

pub(crate) fn pulse(req: &Value, at: Value) -> Value {
    let usage = &req["usage"];
    let mut value = json!({
        "requestId": req["requestId"], "model": req["model"], "occurredAt": at,
        "inputTokens": usage["inputTokens"], "outputTokens": usage["outputTokens"],
    });
    for key in ["cacheReadTokens", "cacheWriteTokens"] {
        if count(&usage[key]) > 0 {
            value[key] = usage[key].clone();
        }
    }
    value
}

// 先扣除各工具等待用户操作的时间，再合并并行执行的区间。
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct Activity {
    work: Vec<(i64, i64, String, bool)>,
    waits: Vec<(i64, i64, Option<String>)>,
    tools: HashMap<String, (i64, bool)>,
    complete: HashSet<String>,
    pub incomplete: bool,
}

impl Activity {
    pub fn pending(&self) -> bool {
        !self.tools.is_empty()
    }

    pub fn span(&mut self, start: i64, end: i64, branch: &str, estimate: bool) {
        if elapsed(start, end) > 0 {
            self.work.push((start, end, branch.to_owned(), estimate));
        } else if start != end {
            self.incomplete = true;
        }
    }

    pub fn wait(&mut self, start: i64, end: i64, branch: Option<String>) {
        self.waits.push((start, end, branch));
    }

    pub fn start(&mut self, id: &str, time: i64, human: bool) {
        self.tools.entry(id.to_owned()).or_insert((time, human));
    }

    pub fn finish(&mut self, id: &str, time: i64, human: bool, measured: Option<i64>) {
        let start = self.tools.remove(id);
        if !self.complete.insert(id.to_owned()) && start.is_none() {
            return;
        }
        if human || start.is_some_and(|(_, human)| human) {
            self.wait(start.map_or(0, |v| v.0), time, Some(id.into()));
        } else if let Some(ms) = measured.filter(|ms| (0..=31_622_400_000).contains(ms)) {
            self.span(start.map_or(0, |v| v.0).max(time - ms), time, id, false);
        } else if let Some((start, _)) = start {
            self.span(start, time, id, false);
        } else {
            self.incomplete = true;
        }
    }

    pub fn apply(mut self, turn: &mut Value, start: i64, end: i64) {
        let mut partial = self.incomplete || self.pending();
        for (id, (left, human)) in self.tools {
            if human {
                self.waits.push((left, end, Some(id)));
            }
        }
        self.waits.sort_unstable();
        let mut intervals = Vec::new();
        for (left, right, branch, estimate) in self.work {
            let mut left = left.max(start);
            let right = right.min(end);
            for (a, b, target) in &self.waits {
                if *a >= right { break; }
                if *b <= left || (!estimate && target.as_ref().is_some_and(|id| id != &branch)) {
                    continue;
                }
                if *a > left { intervals.push((left, *a, estimate)); }
                left = left.max(*b);
            }
            if right > left { intervals.push((left, right, estimate)); }
        }
        intervals.sort_unstable();
        let mut covered = start;
        let mut total = 0;
        for (a, b, estimate) in intervals {
            if b > covered {
                partial |= estimate || a - covered > 30_000;
                total += b - a.max(covered);
                covered = b;
            }
        }
        let duration = elapsed(0, total);
        let source = if duration == 0 { "unknown" } else if partial || end - covered > 30_000 { "estimated" } else { "derived" };
        turn["durationMs"] = duration.into();
        turn["durationSource"] = source.into();
    }
}
