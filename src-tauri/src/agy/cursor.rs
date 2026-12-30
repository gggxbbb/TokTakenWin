use super::{Step, read_steps};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

pub struct Cursor {
    key: Vec<u8>,
    previous: Option<(u64, Vec<u8>)>,
    position: u64,
    anchor: Vec<u8>,
}

// 比较已消费部分末尾的摘要，可识别截断后快速重写的文件。数据库只保存摘要。
fn anchor(file: &mut File, position: u64) -> Result<Vec<u8>> {
    let start = position.saturating_sub(256);
    let mut bytes = [0; 256];
    let slice = &mut bytes[..(position - start) as usize];
    file.seek(SeekFrom::Start(start))?;
    file.read_exact(slice)?;
    Ok(Sha256::digest(slice).to_vec())
}

impl Cursor {
    pub(super) fn read(db: &Connection, path: &Path) -> Result<(Vec<Step>, Option<Self>)> {
        let key = Sha256::digest(path.as_os_str().as_encoded_bytes()).to_vec();
        let previous = db.query_row(
            "SELECT position,anchor FROM agy_offsets WHERE file=?",
            [&key], |r| Ok((r.get::<_, u64>(0)?, r.get::<_, Vec<u8>>(1)?))
        ).optional()?;
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        let start = match &previous {
            Some((offset, digest)) if *offset <= len && anchor(&mut file, *offset)? == *digest => *offset,
            _ => 0,
        };
        if start == len && start > 0 { return Ok((Vec::new(), None)); }
        file.seek(SeekFrom::Start(start))?;
        let reader = BufReader::new((&mut file).take(len - start));
        let (steps, consumed) = read_steps(reader, true)?;
        let position = start + consumed;
        let anchor = anchor(&mut file, position)?;
        Ok((steps, Some(Self { key, previous, position, anchor })))
    }

    pub fn save(self, tx: &Transaction<'_>) -> Result<()> {
        // 数据和读取位置在同一个事务中提交。并发回调只能推进自己读取过的位置。
        if let Some((offset, digest)) = self.previous {
            tx.execute("UPDATE agy_offsets SET position=?,anchor=? WHERE file=? AND position=? AND anchor=?",
                params![self.position, self.anchor, self.key, offset, digest])?;
        } else {
            tx.execute("INSERT INTO agy_offsets(file,position,anchor) VALUES(?,?,?) ON CONFLICT(file) DO NOTHING",
                params![self.key, self.position, self.anchor])?;
        }
        Ok(())
    }
}
