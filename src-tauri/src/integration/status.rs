use super::{AGY_DIR,Backup,EVENTS,Path,Result,Value,anyhow,catalog,command,handle,json,parse_json,
    parse_toml,read,registered,root};
use anyhow::{Context,ensure};
use rusqlite::Connection;

fn load()->Result<Backup> {
    match read(&root().join("integration-backup.json"))? {
        Some(bytes)=>serde_json::from_slice(&bytes).context("本机钩子备份格式无效"),
        None=>Ok(Backup::default())
    }
}

pub(super) fn detected(host:&str,dir:&Path)->bool {
    if host=="antigravity-cli" {
        return ["antigravity","antigravity-cli",AGY_DIR].iter().any(|part|dir.join(part).is_dir());
    }
    dir.is_dir()
}

// 安装器与真正写入文件时使用相同的检查。这里仅生成内存中的变更。
pub fn detect(host:&str)->Result<&'static str> {
    ensure!(catalog::hooks().any(|id|id==host),"未知应用");
    let mut backup=load()?;
    let dir=backup.dir(host);
    if backup.owns(host) {return Ok("owned")}
    if !detected(host,&dir) {return Ok("absent")}
    if host=="openclaw" {return Ok("manual")}
    let mut changes=Vec::new();
    handle(host,&dir,&mut backup,&mut changes,false,true)?;
    let replace=match host {
        "codex"=>backup.codex.as_ref().is_some_and(|c|!c.native_only),
        "antigravity-cli"=>backup.agy.contains_key("_disabled") ||
            backup.agy.values().any(|v|!v.is_empty()),
        "claude-code"=>backup.claude.values().any(|v|!v.is_empty()),
        _=>backup.bridges.get(host).is_some_and(|b|b.original.is_some()),
    };
    Ok(if replace {"replace"} else {"new"})
}

fn codex_trust(dir:&Path)->Result<Value> {
    let bytes=read(&dir.join("hooks.json"))?.context("缺少 Codex 钩子配置")?;
    let hooks=parse_json(&bytes)?;
    let cfg=read(&dir.join("config.toml"))?.map(|bytes|parse_toml(&bytes)).transpose()?;
    let states=cfg.as_ref().and_then(|doc|doc.get("hooks")).and_then(|v|v.get("state"));
    let mut trust=json!({});
    for (event,kind) in EVENTS.into_iter().zip(["post_tool_use","stop","subagent_stop","session_end"]) {
        let target=command("codex",event);
        let groups=hooks["hooks"][event].as_array().context("Codex 事件分组无效")?;
        for (i,group) in groups.iter().enumerate() {
            let Some(entries)=group["hooks"].as_array() else {continue};
            for (j,entry) in entries.iter().enumerate() {
                if entry["command"]!=target {continue}
                let key=format!("{}:{kind}:{i}:{j}",dir.join("hooks.json").display());
                let state=states.and_then(|s|s.get(&key));
                // 信任摘要的核验由 Codex 执行。客户端仅标明缺少信任记录或已有记录待确认。
                let recorded=state.and_then(|s|s.get("trusted_hash")).and_then(|v|v.as_str()).is_some();
                let disabled=state.and_then(|s|s.get("enabled")).and_then(|v|v.as_bool())==Some(false);
                trust[event]=json!(if disabled {"disabled"} else if recorded {"pending"} else {"trust"});
            }
        }
    }
    Ok(trust)
}

fn collect(db:Option<&Connection>)->Result<(Value,Value,Value)> {
    let installed=root().join("TokTakenWin.exe").is_file();
    let backup=load()?;
    let mut hooks=json!({});
    let mut errors=json!({});
    let mut details=json!({});
    for id in catalog::hooks() {
        let dir=backup.dir(id);
        if !backup.owns(id) && !detected(id,&dir) {continue}
        let inspect=||->Result<(bool,Value)> {
            let active=registered(id,&dir)? && installed;
            let mut info=json!({"owned":backup.owns(id),"seen":{}});
            if id=="antigravity-cli" && let Some(data)=read(&dir.join(AGY_DIR).join("hooks.json"))? {
                info["disabled"]=json!(parse_json(&data)?["toktaken-telemetry"]["enabled"]==false);
            }
            if active && let Some(db)=db {
                let mut stmt=db.prepare_cached("SELECT event,at FROM hook_seen WHERE harness=? AND at>=?")?;
                let mut rows=stmt.query(rusqlite::params![id,backup.installed_at.get(id).copied().unwrap_or_default()])?;
                while let Some(row)=rows.next()? {
                    info["seen"][row.get::<_,String>(0)?]=json!(row.get::<_,i64>(1)?);
                }
                if id=="codex" {info["trust"]=codex_trust(&dir)?;}
            }
            Ok((active,info))
        };
        match inspect() {
            Ok((active,info))=>{hooks[id]=active.into();details[id]=info;}
            Err(error)=>{hooks[id]=false.into();errors[id]=format!("{error:#}").into();}
        }
    }
    Ok((hooks,errors,details))
}

pub fn details(db:&Connection)->(Value,Value,Value) {
    match collect(Some(db)) {
        Ok(value)=>value,
        Err(error)=>(json!({}),json!({"settings":format!("{error:#}")}),json!({})),
    }
}

pub fn inspect()->(Value,Value) {
    match collect(None) {
        Ok((hooks,errors,_))=>(hooks,errors),
        Err(error)=>(json!({}),json!({"settings":format!("{error:#}")})),
    }
}

pub fn status()->Result<Value> {
    let (hooks,errors)=inspect();
    if let Some(message)=errors["settings"].as_str(){return Err(anyhow!("{message}"))}
    Ok(hooks)
}
