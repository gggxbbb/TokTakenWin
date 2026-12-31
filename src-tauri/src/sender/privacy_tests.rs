use super::{queue::{history_batches, valid_id, HISTORY_BYTES, HISTORY_COUNT}, PARALLEL};
use crate::{client::Profile, integration, storage, profiles};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    env, fs,
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
};
use uuid::Uuid;
use windows_sys::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
};

fn checked_copy() -> Result<Connection> {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().context("找不到仓库目录")?;
    let expected = repo.join(".work/permission-check");
    let local = PathBuf::from(env::var_os("LOCALAPPDATA").context("未指定测试目录")?);
    ensure!(local == expected && integration::root() == expected.join("TokTakenWin"),
        "只允许使用仓库 .work/permission-check 下的副本");
    let root = integration::root();
    let real_root = repo.canonicalize()?.join(".work/permission-check/TokTakenWin");
    ensure!(root.canonicalize()? == real_root, "测试目录指向其他位置");
    let path = root.join("usage.sqlite");
    ensure!(path.is_file(), "需要已建立的真实数据库副本");
    for name in ["usage.sqlite", "usage.sqlite-wal", "usage.sqlite-shm", "usage.sqlite-journal", "permission.lock"] {
        let file = root.join(name);
        if let Err(e) = fs::symlink_metadata(&file) {
            if e.kind() == std::io::ErrorKind::NotFound { continue; }
            return Err(e.into());
        }
        ensure!(file.canonicalize()? == real_root.join(name), "测试文件指向其他位置");
        let handle = fs::File::open(&file)?;
        let mut details = BY_HANDLE_FILE_INFORMATION::default();
        // 文件句柄在调用期间有效，系统只向局部结构写入文件元数据。
        let ok = unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut details) };
        ensure!(ok != 0 && details.nNumberOfLinks == 1, "测试文件必须是独立副本");
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let clean: bool = db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM targets)
            AND NOT EXISTS(SELECT 1 FROM access WHERE allowed<>0)
            AND NOT EXISTS(SELECT 1 FROM receipts)
            AND EXISTS(SELECT 1 FROM secrets WHERE name='identity')", [], |r| r.get(0))?;
    ensure!(clean, "只接受未绑定设备、未授权、未发送且已建立本地标识的副本");
    Ok(db)
}

fn alias(db: &Connection, id: &str) -> Result<String> {
    Ok(db.query_row("SELECT alias FROM projects WHERE id=?1", [id], |r| r.get(0))?)
}

// 按本地归属独立计算应入选的回合，再核实正式发送器选择的记录及请求体。
fn verify(db: &Connection, expected: &HashSet<String>) -> Result<[u8; 32]> {
    let _guard = storage::gate()?;
    let actual = db.prepare("SELECT project FROM access WHERE target='default' AND allowed=1")?
        .query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<HashSet<_>>>()?;
    ensure!(&actual == expected, "授权集合与操作不一致");
    let mut stmt = db.prepare("SELECT id,project FROM turns WHERE local_only=0 AND project_conflict=0
        AND NOT EXISTS(SELECT 1 FROM receipts WHERE target='default' AND record=turns.id AND kind='history')
        ORDER BY ended,id")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?;
    let mut eligible = Vec::new();
    for row in rows {
        let (id, project) = row?;
        if let Some(project) = project.filter(|p| expected.contains(p)) {
            eligible.push((id, project));
        }
    }
    ensure!(profiles::pending(db,"default")?.0 == eligible.len(), "待发送总数与授权范围不一致");
    eligible.truncate(PARALLEL * HISTORY_COUNT);
    let batches = history_batches(db,"default",false,usize::MAX,PARALLEL)?;
    ensure!(batches.is_empty() == eligible.is_empty() && batches.len() <= PARALLEL,
            "历史批次与授权范围不一致");
    let mut digest = Sha256::new();
    let mut index = 0;
    let mut stored = db.prepare("SELECT payload FROM turns WHERE id=?1")?;
    for batch in &batches {
        ensure!(!batch.bodies.is_empty() && batch.bodies.len() <= HISTORY_COUNT
            && batch.bodies.len() == batch.records.len(), "批次条数异常");
        let bytes = serde_json::to_vec(&json!({"turns":batch.bodies}))?;
        ensure!(bytes.len() <= HISTORY_BYTES || batch.bodies.len() == 1,
                "超过目标字节数的回合必须独立成批");
        digest.update(bytes);
        for (body, record) in batch.bodies.iter().zip(&batch.records) {
            let (id, project) = eligible.get(index).context("出现未授权回合")?;
            let wire:String=db.query_row("SELECT wire FROM access WHERE target='default' AND project=?",[project],|r|r.get(0))?;
            ensure!(&record.id == id && record.project == wire && wire!=*project && valid_id(&wire)
                && body["turnId"].as_str() == Some(id.as_str())
                && body["projectId"].as_str() == Some(wire.as_str()),
                "回合归属或请求顺序错误");
            ensure!(valid_id(project) && Uuid::parse_str(project)?.get_version_num() == 4
                && valid_id(id) && body["sessionId"].as_str().is_some_and(valid_id)
                && body["identityVersion"] == 2, "匿名标识格式错误");
            let requests = body["requests"].as_array().context("缺少请求明细")?;
            ensure!(!requests.is_empty() && requests.iter().all(|r| r["requestId"].as_str().is_some_and(valid_id)),
                    "请求包含原始标识");
            let raw: String = stored.query_row([id], |r| r.get(0))?;
            let mut original: Value = serde_json::from_str(&raw)?;
            ensure!(original.get("projectId").is_none(), "本地用量记录已包含项目编号");
            original["projectId"] = json!(wire);
            ensure!(&original == body && body.get("projectKey").is_none()
                && body.get("path").is_none() && body.get("alias").is_none(),
                "请求体包含本地项目字段或用量被改写");
            index += 1;
        }
    }
    ensure!(index == eligible.len() || batches.len() == PARALLEL, "仍有批次容量时遗漏了已授权回合");
    Ok(digest.finalize().into())
}

#[test]
#[ignore = "仅限 .work/permission-check 中的独立真实数据库备份和本机设备配置"]
fn project_permissions_on_real_copy() -> Result<()> {
    let db = checked_copy()?;
    drop(storage::open()?);
    ensure!(profiles::list(&db)?.is_empty(),"验证副本中存在其他设备");
    let all = db.prepare("SELECT id FROM projects")?.query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    ensure!(all.len() >= 2, "验证需要多个真实项目");
    let id: String = db.query_row(
        "SELECT project FROM turns WHERE project IS NOT NULL GROUP BY project
         ORDER BY COUNT(*) ASC,project LIMIT 1", [], |r| r.get(0))?;
    let previous = alias(&db, &id)?;
    let none = HashSet::new();
    let one = HashSet::from([id.clone()]);
    verify(&db, &none)?;
    let (device, identity) = Profile::legacy()?;
    let host = device.host.clone();
    ensure!(profiles::grant("default",Some(&id),true,"",false).is_err(), "未连接设备时授予了权限");
    storage::configure(Some(device), Some(identity))?;
    // 即使检查中途返回错误，也通过正式接口断开副本中的设备并恢复别名。
    let checks = (|| -> Result<()> {
        ensure!(storage::device(&db)?.is_some_and(|p| p.host == host), "连接设备失败");
        verify(&db, &none)?;
        ensure!(profiles::grant("default",Some(&id),true,"",false).is_err(), "未确认服务时授予了权限");
        verify(&db, &none)?;
        let binding:String=db.query_row("SELECT binding FROM targets WHERE name='default'",[],|r|r.get(0))?;
        profiles::grant("default",Some(&id),true,&binding,false)?;
        let first = verify(&db, &one)?;
        let custom = format!("本地项目-{}", Uuid::new_v4().simple());
        storage::rename(id.clone(), custom.clone())?;
        ensure!(alias(&db, &id)? == custom && verify(&db, &one)? == first,
                "自定义别名未生效或改变了请求体");
        storage::rename(id.clone(), String::new())?;
        let random = alias(&db, &id)?;
        ensure!(!random.is_empty() && random != custom && verify(&db, &one)? == first,
                "随机别名未生效或改变了请求体");
        profiles::grant("default",Some(&id),false,&binding,false)?;
        verify(&db, &none)?;
        profiles::grant("default",None,true,&binding,true)?;
        ensure!(profiles::description(&db,"default")?["autoAllow"]==true,"新项目自动授权未启用");
        ensure!(verify(&db, &all)? != first, "批量授权后没有新增待发送内容");
        profiles::grant("default",Some(&id),false,&binding,false)?;
        let mut rest=all.clone();
        rest.remove(&id);
        verify(&db,&rest)?;
        profiles::stop_default("default",&binding)?;
        ensure!(profiles::description(&db,"default")?["autoAllow"]==false,"关闭自动授权失败");
        verify(&db,&rest)?;
        let (second,_)=Profile::legacy()?;
        profiles::add("second",second,None,false)?;
        let second_check=(||->Result<()>{
            let (allowed,overlap):(usize,usize)=db.query_row("SELECT count(*) FILTER(WHERE b.allowed=1),
                count(*) FILTER(WHERE a.wire=b.wire) FROM access a JOIN access b ON a.project=b.project
                WHERE a.target='default' AND b.target='second'",[],|r|Ok((r.get(0)?,r.get(1)?)))?;
            ensure!(allowed==0 && overlap==0,"项目编号或授权在两个服务之间共享");
            ensure!(profiles::grant("second",None,true,&binding,true).is_err(),"跨服务确认生效");
            Ok(())
        })();
        profiles::remove("second")?;
        second_check?;
        profiles::grant("default",None,true,&binding,true)?;
        profiles::grant("default",None,false,&binding,false)?;
        ensure!(profiles::description(&db,"default")?["autoAllow"]==false,"撤销后仍在自动授权");
        verify(&db, &none)?;
        profiles::grant("default",Some(&id),true,&binding,false)?;
        ensure!(verify(&db, &one)? == first, "重新授权后标识发生变化");
        Ok(())
    })();
    let disconnected = storage::configure(None, None);
    let restored = storage::rename(id, previous);
    disconnected?;
    restored?;
    checks?;
    ensure!(storage::device(&db)?.is_none(), "断开后仍能读取设备");
    verify(&db, &none)?;
    Ok(())
}
