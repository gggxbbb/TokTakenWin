use super::{Rollout, new_state, read_lines, read_rollout};
use crate::{Collection, client::protect, sources::fingerprint, usage::text};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs::File, io::{Read, Seek, SeekFrom}, path::Path};

#[cfg(test)]
#[path="cursor_tests.rs"]
mod tests;

struct Checkpoint {
    position: u64,
    anchor: Vec<u8>,
    line: usize,
    state: Vec<u8>,
}

pub struct Cursor {
    file: Vec<u8>,
    previous: Option<(u64, Vec<u8>)>,
    next: Checkpoint,
}

impl Cursor {
    // 与用量一起提交。较早的并发回调不能覆盖后来已经提交的读取位置。
    pub fn save(self, db: &Connection) -> Result<()> {
        let next = self.next;
        if let Some((position, anchor)) = self.previous {
            db.execute("UPDATE codex_offsets SET position=?,anchor=?,line=?,state=?
                WHERE file=? AND position=? AND anchor=?",
                params![next.position,next.anchor,next.line,next.state,self.file,position,anchor])?;
        } else {
            db.execute("INSERT INTO codex_offsets(file,position,anchor,line,state)
                VALUES (?,?,?,?,?) ON CONFLICT(file) DO NOTHING",
                params![self.file,next.position,next.anchor,next.line,next.state])?;
        }
        Ok(())
    }
}

fn snapshot(state: &Rollout) -> Result<Vec<u8>> {
    // 仅保留当前回合的计数、计时信息与项目归属，不保存对话内容。
    let active = state.active.or_else(|| state.turns.len().checked_sub(1));
    let mut next = Rollout {
        session: state.session.clone(),
        header_seen: state.header_seen,
        previous_total: state.previous_total,
        foreign: state.foreign,
        ..Rollout::default()
    };
    if let Some(pos) = active {
        let turn = &state.turns[pos];
        next.ids.insert(turn.id.clone(), 0);
        next.active = state.active.map(|_| 0);
        next.responses.extend(turn.requests.iter().filter_map(|r| r.response.clone()));
        next.turns.push(turn.clone());
    }
    let bytes = zstd::stream::encode_all(serde_json::to_vec(&next)?.as_slice(), 1)?;
    protect(&bytes, true)
}

pub fn collect(db: &Connection, path: &Path, input: &Value, event: &str) -> Result<Collection> {
    let file = Sha256::digest(path.as_os_str().as_encoded_bytes()).to_vec();
    let saved = db.query_row("SELECT position,anchor,line,state FROM codex_offsets WHERE file=?",
        [&file], |r| Ok(Checkpoint {
            position:r.get(0)?, anchor:r.get(1)?, line:r.get(2)?, state:r.get(3)?,
        })).optional()?;
    let mut source = File::open(path).context("无法打开 Codex 会话文件")?;
    let length = source.metadata()?.len();
    let (mut state, start, first_line) = match &saved {
        Some(old) if old.position <= length && fingerprint(&mut source,old.position)? == old.anchor => {
            let decoded = zstd::stream::decode_all(protect(&old.state,false)?.as_slice())?;
            (serde_json::from_slice::<Rollout>(&decoded)?, old.position, old.line)
        }
        _ => (new_state(path,input,event), 0, 0),
    };
    let old_mixed = state.session.mixed;
    let previous_cwd = state.turns.first().and_then(|turn| turn.cwd.clone());
    state.session.agent |= event == "SubagentStop";
    source.seek(SeekFrom::Start(start))?;
    let (bytes,line) = read_lines(&mut state, (&mut source).take(length-start), first_line, true)
        .with_context(||format!("读取 Codex 会话失败 {}",path.display()))?;
    if start > 0 && event != "SubagentStop"
        && let Some(wanted) = text(&input["turn_id"])
        && !state.ids.contains_key(wanted) {
        return read_rollout(path,input,event);
    }
    let position = start + bytes;
    let cursor = if bytes > 0 {
        Some(Cursor {
            file, previous: saved.map(|old| (old.position,old.anchor)),
            next: Checkpoint {position,anchor:fingerprint(&mut source,position)?,line,state:snapshot(&state)?},
        })
    } else { None };
    if event == "PostToolUse" && old_mixed == state.session.mixed {
        for turn in &mut state.turns {
            if !turn.conflicting_cwd && previous_cwd == turn.cwd {
                turn.requests.retain(|request| request.index >= first_line);
            }
        }
    }
    let mut result = state.finish(input,event,false);
    result.codex_cursor = cursor;
    Ok(result)
}
