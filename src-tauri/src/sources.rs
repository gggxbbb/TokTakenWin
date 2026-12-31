use crate::usage::{self, Activity};
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs::File, io::{Read,Seek,SeekFrom}, path::Path, time::Duration};

// 同时校验文件开头和上次读取位置，避免文件重写后沿用旧会话的进度。
pub fn fingerprint(file: &mut File, position: u64) -> Result<Vec<u8>> {
    let mut digest = anchor(file, position.min(256))?;
    digest.extend(anchor(file, position)?);
    Ok(digest)
}

fn anchor(file: &mut File, position: u64) -> Result<Vec<u8>> {
    let start = position.saturating_sub(256);
    let mut bytes = [0; 256];
    let slice = &mut bytes[..(position - start) as usize];
    file.seek(SeekFrom::Start(start))?;
    file.read_exact(slice)?;
    Ok(Sha256::digest(slice).to_vec())
}

pub fn open_db(file: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.pragma_update(None, "trusted_schema", false)?;
    Ok(db)
}

pub use crate::project_key as local_project;

// 同一回合可能同时保存在数据库和归档文件中。归属不一致时保留统计和冲突证据。
pub fn merge_duplicates(rows: &mut Vec<Value>) -> Result<()> {
    let mut seen = std::collections::HashMap::<String,usize>::new();
    let mut merged: Vec<Value> = Vec::with_capacity(rows.len());
    for row in rows.drain(..) {
        let id = usage::text(&row["turnId"]).context("回合缺少编号")?;
        if let Some(&index) = seen.get(id) {
            let current = &mut merged[index];
            let conflict = current["workspaceConflict"] == true || row["workspaceConflict"] == true
                || current["projectKey"] != row["projectKey"];
            if row["requests"].as_array().map(Vec::len) > current["requests"].as_array().map(Vec::len) {
                *current = row;
            }
            if conflict {
                current["projectKey"] = Value::Null;
                current["workspaceConflict"] = true.into();
            }
        } else {
            seen.insert(id.to_owned(),merged.len());
            merged.push(row);
        }
    }
    *rows = merged;
    Ok(())
}

pub fn iso(ms: i64) -> Option<String> {
    (1..253_402_300_800_000).contains(&ms).then(|| usage::iso(ms))
}

pub fn elapsed(a: i64, b: i64) -> i64 {
    if a > 0 { usage::elapsed(a, b) } else { 0 }
}

pub fn timing(turn: &mut Value, activity: Activity, start: i64, end: i64) {
    if let Some(time) = iso(start) { turn["startedAt"] = json!(time); }
    turn["endedAt"] = json!(iso(end));
    activity.apply(turn, start, end);
}

pub fn model_fields(request: &mut Value, raw: &str, explicit: &str, variant: &str, realtime: bool) {
    let effort = variant.trim().to_ascii_lowercase();
    let level = matches!(effort.as_str(), "none" | "low" | "medium" | "high" | "xhigh" | "max")
        .then_some(effort.as_str());
    usage::model(request, raw, Some(explicit), level);
    if realtime && let Some(fields) = request.as_object_mut() {
        fields.remove("provider");
        fields.remove("reasoningEffort");
    }
}
