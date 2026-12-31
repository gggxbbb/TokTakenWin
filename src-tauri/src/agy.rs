use crate::sources::{elapsed, iso, local_project, model_fields, open_db, timing};
use crate::usage::Activity;
use crate::{home, Collection};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use prost::Message;
use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use url::Url;

mod cursor;
#[cfg(test)]
mod tests;
pub use cursor::Cursor;

#[derive(Clone, Copy)]
pub struct Product {
    pub harness: &'static str,
    folder: &'static str,
}

pub const DESKTOP: Product = Product { harness: "antigravity-app", folder: "antigravity" };
pub const CLI: Product = Product { harness: "antigravity-cli", folder: "antigravity-cli" };
const PRODUCTS: [Product; 2] = [DESKTOP, CLI];

impl Product {
    fn root(self) -> PathBuf {
        home().join(".gemini").join(self.folder)
    }
}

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

const REGULAR: &str = "transcript.jsonl";
const FULL: &str = "transcript_full.jsonl";

fn transcript(folder: &Path, preferred: Option<&str>) -> Result<Option<PathBuf>> {
    let logs = folder.join(".system_generated").join("logs");
    for name in [REGULAR, FULL] {
        if preferred.is_some_and(|p| p != name) { continue; }
        let file = logs.join(name);
        if file.try_exists()? {
            ensure!(same_path(&file.canonicalize()?, &std::path::absolute(&file)?),
                "Antigravity 会话记录指向了其他目录");
            return Ok(Some(file));
        }
    }
    Ok(None)
}

fn hint(value: &Value) -> Result<Option<PathBuf>> {
    if value.is_null() { return Ok(None); }
    let raw = value.as_str().context("Antigravity 会话路径格式无效")?.trim();
    if raw.is_empty() {
        return Ok(None);
    };
    let path = if raw.starts_with("file:") {
        Url::parse(raw)?.to_file_path().map_err(|_| anyhow::anyhow!("会话文件地址无效"))?
    } else {
        PathBuf::from(raw)
    };
    ensure!(path.is_absolute(), "Antigravity 需要绝对会话路径");
    Ok(Some(path))
}

fn same_path(a: &Path, b: &Path) -> bool {
    let normalize = |p: &Path| p.to_str().and_then(crate::project_key);
    normalize(a).zip(normalize(b)).is_some_and(|(a, b)| a.eq_ignore_ascii_case(&b))
}

pub struct Session<'a> {
    pub product: Product,
    dir: PathBuf,
    id: &'a str,
    file: PathBuf,
}

pub fn resolve(input: &Value) -> Result<Session<'_>> {
    let id = input["conversationId"].as_str().context("缺少 Antigravity 会话 ID")?.trim();
    ensure!(!id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
        "Antigravity 会话 ID 无效");
    let path = hint(&input["transcriptPath"])?;
    let artifact = if path.is_none() { hint(&input["artifactDirectoryPath"])? } else { None };
    // 两个产品共用同一组命令。回调路径只用于辨认来源，文件始终从对应的会话目录打开。
    let mut found = None;
    for product in PRODUCTS {
        let dir = product.root();
        let folder = dir.join("brain").join(id);
        let selected = if let Some(file) = &path {
            let logs = folder.join(".system_generated").join("logs");
            let Some(name) = [REGULAR, FULL].into_iter().find(|name| same_path(file, &logs.join(name)))
                else { continue };
            Some(name)
        } else {
            if artifact.as_ref().is_some_and(|p| !same_path(p, &folder)) { continue; }
            None
        };
        if let Some(file) = transcript(&folder, selected)? {
            ensure!(found.is_none(), "桌面版和 CLI 均存在该会话，缺少可区分来源的记录路径");
            found = Some(Session { product, dir, id, file });
        }
    }
    found.context("未在 Antigravity 桌面版或 CLI 的会话目录中找到对应记录")
}

fn read_steps(mut reader: impl BufRead, incremental: bool) -> Result<(Vec<Step>, u64)> {
    let mut line = Vec::new();
    let mut consumed = 0;
    let mut steps = BTreeMap::new();
    loop {
        line.clear();
        let bytes = reader.read_until(b'\n', &mut line)?;
        if bytes == 0 || (incremental && !line.ends_with(b"\n")) {
            break;
        }
        consumed += bytes as u64;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let step = match serde_json::from_slice::<Step>(&line) {
            Ok(step) => step,
            Err(e) if e.is_eof() && !line.ends_with(b"\n") => break,
            Err(e) => return Err(e).with_context(||format!("Antigravity 记录格式无效，字节位置 {}",consumed-bytes as u64)),
        };
        if !incremental || matches!(step.kind.as_str(), "USER_INPUT" | "PLANNER_RESPONSE") {
            steps.insert(step.step_index, step);
        }
    }
    Ok((steps.into_values().collect(), consumed))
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
    let mut project = if uri.starts_with("file:") {
        let path = Url::parse(uri).ok()?.to_file_path().ok()?;
        local_project(path.to_str()?)?
    } else {
        local_project(uri)?
    };
    // Windows 盘符忽略大小写，目录名保留原样。
    project.get_mut(..1)?.make_ascii_uppercase();
    Some(project)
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

struct Source {
    harness: &'static str,
    project: Option<String>,
    subagent: bool,
    confirmed: bool,
    conflict: bool,
}

impl Source {
    fn assign(&self, record: &mut Value) {
        if let Some(key) = &self.project {
            record["projectKey"] = json!(key);
        }
        if self.confirmed { record["confirmedWorkspace"] = json!(true); }
        if self.conflict { record["workspaceConflict"] = json!(true); }
    }
}

struct Summaries {
    db: Connection,
    query: String,
}

impl Summaries {
    fn open(dir: &Path) -> Result<Option<Self>> {
        let path = dir.join("conversation_summaries.db");
        if !path.try_exists()? { return Ok(None); }
        let db = open_db(&path)?;
        let columns = db.prepare("SELECT name FROM pragma_table_info('conversation_summaries')")?
            .query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        ensure!(columns.iter().any(|s| s == "conversation_id"), "Antigravity 会话摘要缺少会话编号");
        let field = |name: &'static str| if columns.iter().any(|s| s == name) { name } else { "NULL" };
        let query = format!(
            "SELECT {}, COALESCE(NULLIF(TRIM({}),''),NULLIF(TRIM({}),'')) FROM conversation_summaries
             WHERE conversation_id=?1", field("workspace_uris"), field("parent_conversation_id"),
            field("spawner_conversation_id")
        );
        Ok(Some(Self { db, query }))
    }

    fn lookup(&self, id: &str) -> Result<Summary> {
        let row = self.db.prepare_cached(&self.query)?.query_row([id], |r|
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?))
        ).optional()?;
        let Some((workspaces, parent)) = row else { return Ok(Summary::default()) };
        let workspaces = workspaces.filter(|s| !s.trim().is_empty()).as_deref()
            .map(serde_json::from_str).transpose()?.unwrap_or(Value::Null);
        Ok(Summary { workspaces, parent })
    }
}

#[derive(Default)]
struct Summary {
    workspaces: Value,
    parent: Option<String>,
}

impl Summary {
    fn source(&self, session: &Session<'_>, input: &Value) -> Source {
        let provided = &input["workspacePaths"];
        let project = one_project(&self.workspaces, provided);
        let declared = |v: &Value| !v.is_null() && !v.as_array().is_some_and(Vec::is_empty);
        let conflict = project.is_none() && (declared(&self.workspaces) || declared(provided));
        let confirmed = project.is_some() && declared(&self.workspaces)
            && same_path(&session.dir, &session.product.root());
        Source { harness: session.product.harness, project, subagent: self.parent.is_some(), confirmed, conflict }
    }
}

fn pulses(id: &str, input: &Value, steps: &[Step], src: &Source, out: &mut Collection) {
    let mut items = Vec::new();
    for step in steps {
        let Some(mut item) = step.usage(true) else { continue };
        item["requestId"] = json!(format!("{id}:step:{}", step.step_index));
        item["occurredAt"] = json!(iso(step.at()));
        model_fields(&mut item, step.model(input), "", "", true);
        items.push(item);
    }
    for chunk in items.chunks(100) {
        let mut batch = json!({ "sessionId": id, "harness": src.harness, "requests": chunk });
        src.assign(&mut batch);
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
        "sessionId": id, "turnId": format!("{id}:t:{}", first.step_index), "harness": src.harness, "status": status,
    });
    turn["requests"] = Value::Array(requests);
    src.assign(&mut turn);
    if let Some((asked, key)) = waiting {
        activity.wait(asked, end, Some(key));
    }
    timing(&mut turn, activity, started, end);
    Some(turn)
}

fn read(session: &Session<'_>, input: &Value, summaries: Option<&Summaries>, result: &mut Collection) -> Result<()> {
    let id = session.id;
    let (mut steps, _) = read_steps(BufReader::new(fs::File::open(&session.file)?), false)
        .with_context(||format!("读取 {} 失败",session.file.display()))?;
    let summary = summaries.map(|s| s.lookup(id)).transpose()?.unwrap_or_default();
    let history = summary.source(session, &Value::Null);
    let current = summary.source(session, input);
    enrich(&session.dir, id, &mut steps)?;
    let mut start = 0;
    for i in 1..=steps.len() {
        let latest = i == steps.len();
        if latest || steps[i].kind == "USER_INPUT" {
            // 当前回调的工作区与终止原因只能用于最后一轮。
            let (source, metadata) = if latest { (&current, input) } else { (&history, &Value::Null) };
            if let Some(item) = turn(id, &steps[start..i], source, metadata, latest) {
                result.turns.push(item);
            }
            start = i;
        }
    }
    Ok(())
}

pub fn collect(db: &Connection, session: &Session<'_>, input: &Value, event: &str) -> Result<Collection> {
    ensure!(matches!(event, "PostInvocation" | "Stop"), "不支持的 Antigravity 事件");
    let mut result = Collection::default();
    if event == "PostInvocation" {
        let (steps, cursor) = Cursor::read(db, &session.file)
            .with_context(||format!("读取 {} 失败",session.file.display()))?;
        result.agy_cursor = cursor;
        if !steps.is_empty() {
            let summary = Summaries::open(&session.dir)?.map(|s| s.lookup(session.id)).transpose()?.unwrap_or_default();
            let boundary = steps.iter().rposition(|step| step.kind == "USER_INPUT").unwrap_or(0);
            let (previous,current) = steps.split_at(boundary);
            if !previous.is_empty() {
                pulses(session.id,&Value::Null,previous,&summary.source(session,&Value::Null),&mut result);
            }
            pulses(session.id,input,current,&summary.source(session,input),&mut result);
        }
    } else {
        read(session, input, Summaries::open(&session.dir)?.as_ref(), &mut result)?;
    }
    Ok(result)
}

fn scan_root(product: Product, dir: &Path, only: Option<&str>, result: &mut Collection) -> Result<()> {
    let brain = dir.join("brain");
    if brain.try_exists()? {
        if let Some(id) = only {
            if uuid::Uuid::parse_str(id).is_err() { return Ok(()); }
            if let Some(file) = transcript(&brain.join(id),None)? {
                let session = Session { product, dir:dir.to_owned(), id, file };
                read(&session,&Value::Null,Summaries::open(dir)?.as_ref(),result)
                    .with_context(||format!("读取 {} 会话 {id} 失败",product.harness))?;
            }
            return Ok(());
        }
        let summaries = Summaries::open(dir)?;
        for item in fs::read_dir(brain)? {
            let item = item?;
            let id = item.file_name();
            let Some(id) = id.to_str() else { continue };
            if item.file_type()?.is_dir() && uuid::Uuid::parse_str(id).is_ok()
                && let Some(file) = transcript(&item.path(), None)?
            {
                let session = Session { product, dir: dir.to_owned(), id, file };
                read(&session, &Value::Null, summaries.as_ref(), result)
                    .with_context(|| format!("读取 {} 会话 {id} 失败", product.harness))?;
            }
        }
    }
    Ok(())
}

pub fn scan(target: &str, path: Option<&Path>, only: Option<&str>) -> Result<Collection> {
    let mut result = Collection::default();
    if let Some(dir) = path {
        let dir = if dir.ends_with("brain") { dir.parent().context("工作目录无效")? } else { dir };
        let desktop = target == DESKTOP.harness || (target == "antigravity"
            && dir.file_name().is_some_and(|name| name.eq_ignore_ascii_case(DESKTOP.folder)));
        scan_root(if desktop { DESKTOP } else { CLI }, dir, only, &mut result)?;
    } else {
        for product in PRODUCTS {
            if matches!(target, "all" | "antigravity") || target == product.harness {
                scan_root(product, &product.root(), only, &mut result)?;
            }
        }
    }
    Ok(result)
}
