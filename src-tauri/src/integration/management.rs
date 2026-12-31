use super::{Backup,Change,OpenOptions,Path,Result,Value,catalog,fs,handle,json,read,registered,root,status};
use anyhow::{Context,ensure};

fn apply(changes:Vec<Change>)->Result<()> {
    for (i,change) in changes.iter().enumerate() {
        if let Err(err)=change.write(false) {
            for written in changes[..i].iter().rev() {
                written.write(true).context("还原期间目标文件发生变化，已保留钩子备份")?;
            }
            return Err(err).with_context(||format!("无法写入 {}",change.path.display()));
        }
    }
    Ok(())
}

fn run(host:&str,action:&str,custom:Option<&Path>,force:bool,selection:Option<&[&str]>)->Result<Value> {
    ensure!(host=="all" || catalog::hooks().any(|id|id==host),"该应用只支持读取历史记录");
    ensure!(custom.is_none() || host!="all","自定义目录需要选择单个应用");
    ensure!(matches!(action,"install"|"update"|"uninstall"|"setup"|"restore"),"钩子操作无效");
    let undo=matches!(action,"uninstall"|"restore");
    let dir=root();
    if !undo {ensure!(dir.join("TokTakenWin.exe").is_file(),"请先安装 TokTakenWin.exe");}
    fs::create_dir_all(&dir)?;
    let lock=OpenOptions::new().write(true).create(true).truncate(false).open(dir.join("integration.lock"))?;
    lock.try_lock().context("另一个进程正在修改钩子配置")?;
    let path=dir.join("integration-backup.json");
    let before=read(&path)?;
    let mut backup:Backup=match &before {
        Some(bytes)=>serde_json::from_slice(bytes).context("本机钩子备份格式无效")?,
        None=>Backup::default(),
    };
    let mut changes=Vec::new();
    let mut handled=Vec::new();
    let mut errors=json!({});
    for id in catalog::hooks() {
        if host!="all" && id!=host {continue}
        let owns=backup.owns(id);
        let default=backup.dir(id);
        let selected=if let Some(path)=custom {
            let absolute=std::path::absolute(path)?;
            ensure!(!owns || absolute==default,"此应用已经使用其他目录，请先卸载对应钩子");
            absolute
        } else {default};
        let chosen=selection.is_some_and(|list|list.contains(&id));
        if !owns {
            if undo || action=="update" {continue}
            if host=="all" && (id=="openclaw" || !status::detected(id,&selected)) {continue}
            if action=="setup" && (before.is_some() || !chosen) {continue}
        }
        let explicit=host==id || (!owns && chosen);
        let mut next=backup.clone();
        let mut group=Vec::new();
        let mut prepare=||->Result<bool>{
            if action=="update" && !force && registered(id,&selected)? {return Ok(false)}
            handle(id,&selected,&mut next,&mut group,undo,explicit)?;
            Ok(true)
        };
        match prepare() {
            Ok(false)=>continue,
            Err(err) if host=="all" && !undo=>{
                errors[id]=format!("{err:#}").into();
                continue;
            }
            Err(err)=>return Err(err).with_context(||format!("处理 {} 钩子失败",catalog::label(id))),
            Ok(true)=>{}
        }
        if undo {
            next.custom.remove(id);
            next.installed_at.remove(id);
        } else {
            if !owns || group.iter().any(|change|change.before!=change.after) {
                next.installed_at.insert(id.to_owned(),chrono::Utc::now().timestamp());
            }
            next.custom.insert(id.to_owned(),selected);
        }
        backup=next;
        changes.extend(group);
        handled.push(id);
    }
    let count=changes.iter().filter(|c|c.before!=c.after).count();
    let clear=!catalog::hooks().any(|id|backup.owns(id)) && action=="restore";
    let after=if clear {None}else{Some(serde_json::to_vec_pretty(&backup)?)};
    let metadata=Change{path,before,after};
    if undo {changes.push(metadata);}else{changes.insert(0,metadata);}
    apply(changes)?;
    let (hooks,detected_errors)=status::inspect();
    for (id,reason) in detected_errors.as_object().context("钩子状态无效")? {
        errors[id]=reason.clone();
    }
    Ok(json!({"harnesses":handled,"changedFiles":count,"hooks":hooks,"hookErrors":errors}))
}

pub fn change(host:&str,action:&str,custom:Option<&Path>,force:bool)->Result<Value> {
    run(host,action,custom,force,None)
}

pub fn install()->Result<()> {change("all","install",None,false).map(|_|())}

pub fn setup(selection:Option<&str>)->Result<Value> {
    let list=selection.unwrap_or("none").split(',').filter(|id|*id!="none").collect::<Vec<_>>();
    ensure!(list.iter().all(|&host|host!="openclaw" && catalog::hooks().any(|id|id==host)),
        "应用列表无效。请在客户端中单独授权 OpenClaw");
    run("all","setup",None,false,Some(&list))
}

pub fn undo()->Result<()> {change("all","restore",None,false).map(|_|())}
