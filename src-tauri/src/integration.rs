use std::{
    collections::BTreeMap,
    env,
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use toml_edit::DocumentMut;

const CODEX_PLUGIN: &str = "toktaken@toktaken-reporter";
const EVENTS: [&str; 4] = ["PostToolUse", "Stop", "SubagentStop", "SessionEnd"];
const AGY_EVENTS: [&str; 2] = ["PostInvocation", "Stop"];
pub const HOSTS:[&str;6]=["codex","antigravity-cli","claude-code","opencode","pi","openclaw"];
const CLAW_ID:&str="toktaken-telemetry";
const CLAW_DIR:&str="extensions/toktaken-telemetry";
const AGY_DIR:&str="config/plugins/toktaken-reporter";

struct Bridge {
    name: &'static str,
    path: &'static str,
    marker: &'static str,
    bytes: &'static [u8],
}

const BRIDGES: [Bridge; 2] = [
    Bridge {
        name: "opencode",
        path: "plugins/toktaken-telemetry.js",
        marker: "// TOKTAKEN_OPENCODE_PLUGIN_V1",
        bytes: include_bytes!("../../bridges/opencode.js"),
    },
    Bridge {
        name: "pi",
        path: "extensions/toktaken-telemetry.js",
        marker: "// TOKTAKEN_PI_EXTENSION_V1",
        bytes: include_bytes!("../../bridges/pi.js"),
    },
];

pub fn root() -> PathBuf {
    PathBuf::from(env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA is required")).join("TokTakenWin")
}

fn command(host: &str, event: &str) -> String {
    let exe = root().join("TokTakenWin.exe");
    let exe = exe.to_string_lossy();
    let program = match host {
        "codex" => format!("& '{}'", exe.replace('\'', "''")),
        "antigravity-cli" => r#"@"%LOCALAPPDATA%\TokTakenWin\TokTakenWin.exe""#.to_owned(),
        "claude-code" => format!("'{}'", exe.replace('\\', "/").replace('\'', "'\\''")),
        _ => unreachable!(),
    };
    format!("{program} hook {host} {event}")
}

// 只备份由安装器接管的字段。账户、凭据和其他插件配置留在各自的原始文件中。
#[derive(Default, Serialize, Deserialize)]
struct Backup {
    codex: Option<CodexBackup>,
    agy: BTreeMap<String, String>,
    claude: BTreeMap<String, String>,
    bridges: BTreeMap<String, BridgeBackup>,
    #[serde(default)]
    custom:BTreeMap<String,PathBuf>,
    #[serde(default)]
    files:BTreeMap<String,BridgeBackup>,
    #[serde(default)]
    openclaw:Option<Value>,
}

#[derive(Serialize, Deserialize)]
struct CodexBackup {
    created_file: bool,
    created_hooks: bool,
    created_events: Vec<String>,
    #[serde(default)]
    native_only:bool,
}

#[derive(Serialize, Deserialize)]
struct BridgeBackup {
    original: Option<String>,
    installed_sha256: String,
}

fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn without_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)
}

fn parse_toml(bytes: &[u8]) -> Result<DocumentMut> {
    std::str::from_utf8(without_bom(bytes))?
        .parse()
        .map_err(|_| anyhow!("无法解析 Codex 配置"))
}

fn parse_json(bytes: &[u8]) -> Result<Value> {
    serde_json::from_slice(without_bom(bytes)).map_err(|_| anyhow!("无法解析钩子配置"))
}

fn encode(before: &[u8], content: String) -> Vec<u8> {
    let mut output = Vec::new();
    if before.starts_with(b"\xef\xbb\xbf") {
        output.extend_from_slice(b"\xef\xbb\xbf");
    }
    let mut text = content.replace("\r\n", "\n");
    if before.ends_with(b"\n") && !text.ends_with('\n') {
        text.push('\n');
    }
    if before.windows(2).any(|pair| pair == b"\r\n") {
        text = text.replace('\n', "\r\n");
    }
    output.extend_from_slice(text.as_bytes());
    output
}

struct Change {
    path: PathBuf,
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
}

impl Change {
    fn write(&self, restore: bool) -> Result<()> {
        let (old, new) = if restore {
            (&self.after, &self.before)
        } else {
            (&self.before, &self.after)
        };
        if old == new {
            return Ok(());
        }
        ensure!(&read(&self.path)? == old, "安装期间目标文件发生变化，请重新检查");
        if let Some(bytes) = new {
            let parent=self.path.parent().context("缺少配置目录")?;
            fs::create_dir_all(parent)?;
            let mut temp = NamedTempFile::new_in(parent)?;
            temp.write_all(bytes)?;
            temp.as_file().sync_all()?;
            temp.persist(&self.path)?;
        } else {
            fs::remove_file(&self.path)?;
        }
        Ok(())
    }
}

fn switch_codex_plugin(config:PathBuf,changes: &mut Vec<Change>, installed: bool, undo: bool) -> Result<bool> {
    let Some(before) = read(&config)? else { return Ok(undo) };
    let mut doc = parse_toml(&before)?;
    let Some(flag) = doc.get_mut("plugins").and_then(|p| p.get_mut(CODEX_PLUGIN))
        .and_then(|p| p.get_mut("enabled")).and_then(|v| v.as_value_mut())
    else { return Ok(undo) };
    let enabled = flag.as_bool().context("Codex 插件启用状态无效")?;
    if !enabled && !installed {
        return Ok(false);
    }
    if enabled != undo {
        let decor = flag.decor().clone();
        *flag = toml_edit::Value::from(undo);
        *flag.decor_mut() = decor;
        changes.push(Change {
            path: config, after: Some(encode(&before, doc.to_string())), before: Some(before),
        });
    }
    Ok(true)
}

fn codex(dir:&Path,changes: &mut Vec<Change>, backup: &mut Backup, undo: bool) -> Result<()> {
    let installed = backup.codex.is_some();
    if undo && !installed {
        return Ok(());
    }
    let known_native=backup.codex.as_ref().is_some_and(|b|b.native_only);
    let plugin=!(undo && known_native) && switch_codex_plugin(dir.join("config.toml"),changes,installed && !known_native,undo)?;
    let path = dir.join("hooks.json");
    let before = read(&path)?;
    if undo && before.is_none() {
        return Ok(());
    }
    let raw = before.as_deref().unwrap_or(b"{}");
    let mut doc = parse_json(raw)?;
    let original = doc.clone();
    let first = backup.codex.is_none();
    let saved = backup.codex.get_or_insert_with(|| CodexBackup {
        created_file: before.is_none(),
        created_hooks: doc.get("hooks").is_none(),
        created_events: Vec::new(),
        native_only: !plugin,
    });
    let root = doc.as_object_mut().context("Codex 钩子配置格式无效")?;
    if undo && !root.contains_key("hooks") {
        return Ok(());
    }
    let hooks = root.entry("hooks").or_insert_with(|| json!({}))
        .as_object_mut().context("Codex 事件表格式无效")?;
    for event in EVENTS {
        if !hooks.contains_key(event) {
            if undo {
                continue;
            }
            if first {
                saved.created_events.push(event.to_owned());
            }
        }
        let groups = hooks.entry(event).or_insert_with(|| json!([]))
            .as_array_mut().context("Codex 事件分组无效")?;
        let cmd = command("codex", event);
        let ours = |hook: &Value| hook["command"].as_str() == Some(cmd.as_str());
        if undo {
            groups.retain_mut(|group| {
                let Some(entries) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                    return true;
                };
                let count = entries.len();
                entries.retain(|entry| !ours(entry));
                count == entries.len() || !entries.is_empty()
            });
            if groups.is_empty() && saved.created_events.iter().any(|key| key == event) {
                hooks.remove(event);
            }
        } else {
            let found = groups.iter().flat_map(|group| group["hooks"].as_array().into_iter().flatten())
                .filter(|entry| ours(entry)).count();
            ensure!(found <= 1 && !(first && found == 1), "发现已有的 Codex 原生钩子，无法确认其来源");
            let timeout = if event == "SessionEnd" { 3 } else { 15 };
            if found == 0 {
                groups.push(json!({"hooks":[{"type":"command","command":cmd,"timeout":timeout}]}));
            } else {
                for group in groups {
                    if let Some(entries)=group.get_mut("hooks").and_then(Value::as_array_mut) {
                        for entry in entries.iter_mut().filter(|entry|ours(entry)) {
                            entry["timeout"]=json!(timeout);
                        }
                    }
                }
            }
        }
    }
    if undo && saved.created_hooks && hooks.is_empty() {
        root.remove("hooks");
    }
    let remove = undo && saved.created_file && root.is_empty();
    if doc != original || remove {
        let after = if remove { None } else { Some(encode(raw, serde_json::to_string_pretty(&doc)?)) };
        changes.push(Change { path, before, after });
    }
    Ok(())
}

fn commands(
    doc: &mut Value,
    host: &str,
    event: &str,
    mut visit: impl FnMut(&mut String),
) {
    let agy = host == "antigravity-cli";
    let section = if agy { "toktaken-telemetry" } else { "hooks" };
    let Some(groups) = doc.get_mut(section).and_then(|s| s.get_mut(event)).and_then(Value::as_array_mut)
    else { return };
    for group in groups {
        let hooks = if agy {
            std::slice::from_mut(group)
        } else if let Some(hooks) = group.get_mut("hooks").and_then(Value::as_array_mut) {
            hooks.as_mut_slice()
        } else {
            continue;
        };
        for entry in hooks {
            if entry["type"] == "command" && let Some(Value::String(cmd)) = entry.get_mut("command") {
                visit(cmd);
            }
        }
    }
}

fn replace_commands(
    path: PathBuf,
    changes: &mut Vec<Change>,
    saved: &mut BTreeMap<String, String>,
    host: &str,
    undo: bool,
) -> Result<()> {
    if undo && saved.is_empty() {
        return Ok(());
    }
    let agy = host == "antigravity-cli";
    let before=read(&path)?;
    if undo && before.is_none(){return Ok(())}
    let raw=before.as_deref().unwrap_or(b"{}");
    let mut doc = parse_json(raw)?;
    let section=if agy {"toktaken-telemetry"}else{"hooks"};
    if !undo {
        if before.is_none(){saved.insert("_created".into(),String::new());}
        if doc.get(section).is_none(){
            doc[section]=if agy {json!({"enabled":true})}else{json!({})};
            saved.insert("_section".into(),String::new());
        }
        ensure!(doc[section].is_object(),"钩子配置必须是对象");
    }
    let mut changed = false;
    let events = if agy { &AGY_EVENTS[..] } else { &EVENTS[..] };
    for &event in events {
        let native = command(host, event);
        if undo && saved.get(event).is_some_and(String::is_empty) {
            if let Some(groups)=doc[section][event].as_array_mut(){
                let original=groups.len();
                groups.retain_mut(|g|{
                    if agy {return g["command"]!=native}
                    let Some(items)=g.get_mut("hooks").and_then(Value::as_array_mut) else{return true};
                    let count=items.len();
                    items.retain(|item|item["command"]!=native);
                    changed |= items.len()!=count;
                    count==items.len() || !items.is_empty()
                });
                changed |= groups.len()!=original;
                if groups.is_empty() && saved.contains_key(&format!("_{event}")) {
                    doc[section].as_object_mut().context("钩子配置无效")?.remove(event);
                }
            }
            continue;
        }
        let suffix = if agy {
            format!("/toktaken-reporter/hooks/toktaken-hook.mjs\" {event}")
        } else {
            format!("/hooks/toktaken-claude-code-hook.sh' {event}")
        };
        let mut matches = 0;
        commands(&mut doc, host, event, |cmd| {
            if undo {
                if *cmd == native && let Some(old) = saved.get(event) {
                    cmd.clone_from(old);
                    changed = true;
                }
            } else if *cmd == native {
                matches += 1;
            } else if cmd.replace('\\', "/").ends_with(&suffix) {
                matches += 1;
                saved.entry(event.to_owned()).or_insert_with(|| cmd.clone());
                cmd.clone_from(&native);
                changed = true;
            }
        });
        ensure!(matches < 2, "{host} 的 {event} 事件存在重复钩子");
        if !undo && matches==0 {
            let group=doc[section].as_object_mut().context("缺少事件配置")?;
            if !group.contains_key(event) {saved.insert(format!("_{event}"),String::new());}
            let entries=group.entry(event).or_insert_with(||json!([])).as_array_mut().context("无效事件分组")?;
            let hook=json!({"type":"command","command":native,"timeout":if event=="PostInvocation"{5}else{15}});
            entries.push(if agy {hook} else {json!({"hooks":[hook]})});
            saved.insert(event.into(),String::new());
            changed=true;
        }
    }
    if undo && saved.contains_key("_section") &&
        (doc[section]==json!({}) || (agy && doc[section]==json!({"enabled":true}))) {
        doc.as_object_mut().context("钩子配置格式无效")?.remove(section);
        changed=true;
    }
    if changed {
        let after=if undo && saved.contains_key("_created") && doc==json!({}){None}
            else{Some(encode(raw,serde_json::to_string_pretty(&doc)?))};
        changes.push(Change { path, before, after });
    }
    Ok(())
}

fn digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn managed(changes:&mut Vec<Change>,files:&mut BTreeMap<String,BridgeBackup>,name:&str,
    path:PathBuf,bytes:&[u8],marker:&str,undo:bool)->Result<()> {
    let before=read(&path)?;
    let saved = if let Some(saved) = files.get_mut(name) {
        ensure!(
            before.as_ref().is_none_or(|raw|Some(raw.as_slice())==saved.original.as_deref().map(str::as_bytes)
                || digest(raw)==saved.installed_sha256),
            "{} 扩展已由其他程序修改，已保留当前文件", name
        );
        saved
    } else {
        if undo {return Ok(())}
        ensure!(before.as_ref().is_none_or(|raw|!marker.is_empty() && without_bom(raw).starts_with(marker.as_bytes())),
            "{name} 目标文件已存在，无法确认归属");
        files.entry(name.to_owned()).or_insert(BridgeBackup {
            original: before.clone().map(String::from_utf8).transpose().context("扩展文件编码无效")?,
            installed_sha256: digest(bytes),
        })
    };
    let after = if undo {
        saved.original.as_ref().map(|v|v.as_bytes().to_vec())
    } else {
        saved.installed_sha256 = digest(bytes);
        Some(bytes.to_vec())
    };
    changes.push(Change { path, before, after });
    Ok(())
}

fn base(host:&str)->PathBuf {
    let from_env=|var:&str,relative:&str|env::var_os(var).filter(|s|!s.is_empty()).map(PathBuf::from)
        .unwrap_or_else(||crate::home().join(relative));
    match host {
        "codex"=>from_env("CODEX_HOME",".codex"),
        "antigravity-cli"=>crate::home().join(".gemini"),
        "claude-code"=>from_env("CLAUDE_CONFIG_DIR",".claude"),
        "opencode"=>from_env("XDG_CONFIG_HOME",".config").join("opencode"),
        "pi"=>from_env("PI_CODING_AGENT_DIR",".pi/agent"),
        "openclaw"=>crate::openclaw::root(),
        _=>unreachable!(),
    }
}

impl Backup {
    fn owns(&self,host:&str)->bool {
        match host {
            "codex"=>self.codex.is_some(),
            "antigravity-cli"=>!self.agy.is_empty() || self.files.contains_key("antigravity-cli"),
            "claude-code"=>!self.claude.is_empty(),
            "openclaw"=>self.openclaw.is_some(),
            _=>self.bridges.contains_key(host),
        }
    }

    fn dir(&self,host:&str)->PathBuf {
        self.custom.get(host).cloned().unwrap_or_else(||base(host))
    }
}

fn claw_files()->Result<[(&'static str,Vec<u8>);3]> {
    let version=env!("CARGO_PKG_VERSION");
    let package=json!({"name":"@toktakenwin/openclaw-telemetry-plugin","version":version,"private":true,
        "type":"module","openclaw":{"extensions":["./dist/index.js"],"compat":{"pluginApi":">=2026.11.0"}}});
    let manifest=json!({"id":CLAW_ID,"name":"TokTakenWin","version":version,
        "activation":{"onStartup":true},"contracts":{"conversationAccess":["read"]},
        "configSchema":{"type":"object","properties":{}}});
    Ok([("dist/index.js",include_bytes!("../../bridges/openclaw.js").to_vec()),
        ("package.json",serde_json::to_vec_pretty(&package)?),
        ("openclaw.plugin.json",serde_json::to_vec_pretty(&manifest)?)])
}

fn claw_config(path:PathBuf,changes:&mut Vec<Change>,saved:&mut Option<Value>,undo:bool)->Result<()> {
    use jsonc_parser::cst::{CstRootNode,CstObject};
    let before=read(&path)?;
    if undo && before.is_none(){return Ok(())}
    let raw=before.as_deref().unwrap_or(b"{}");
    let text=std::str::from_utf8(without_bom(raw))?;
    let original:Value=json5::from_str(text).map_err(|_|anyhow!("无法解析 OpenClaw 配置"))?;
    let doc=CstRootNode::parse(text,&Default::default()).map_err(|_|anyhow!("无法保留 OpenClaw 配置的原有格式"))?;
    let root=doc.object_value().context("OpenClaw 配置必须是对象")?;
    let p=&original["plugins"];
    let current=&p["entries"][CLAW_ID];
    let allow=p.get("allow").map(|v|v.as_array().context("OpenClaw plugins.allow 必须是数组")).transpose()?;
    if !undo {
        ensure!(p["enabled"]!=false,"OpenClaw 已停用所有插件");
        ensure!(p.get("deny").is_none_or(|v|v.as_array().is_some_and(|a|!a.iter().any(|item|item==CLAW_ID))),
            "OpenClaw plugins.deny 禁止加载此插件或配置格式无效");
    }
    let saved=saved.get_or_insert_with(||json!({
        "file":before.is_none(),"plugins":original.get("plugins").is_none(),
        "entries":p.get("entries").is_none(),"entry":p["entries"].get(CLAW_ID).is_none(),
        "hooks":current.get("hooks").is_none(),"enabled":current["enabled"],
        "grant":current["hooks"]["allowConversationAccess"],
        "allow":allow.is_some_and(|a|a.iter().all(|item|item!=CLAW_ID))
    }));
    let plugins=root.object_value_or_create("plugins").context("OpenClaw plugins 必须是对象")?;
    let entries=plugins.object_value_or_create("entries").context("OpenClaw entries 必须是对象")?;
    let entry=entries.object_value_or_create(CLAW_ID).context("OpenClaw 插件配置必须是对象")?;
    let hooks=entry.object_value_or_create("hooks").context("OpenClaw hooks 必须是对象")?;
    let set=|object:&CstObject,key:&str,prior:&Value|->Result<()> {
        if let Some(prop)=object.get(key) {
            let value=prop.value().and_then(|v|v.as_boolean_lit()).context("插件权限值应为布尔值")?;
            if undo {
                if value.value() {
                    if let Some(old)=prior.as_bool(){value.set_value(old)}else{prop.remove()}
                }
            } else {value.set_value(true)}
        } else if !undo {object.append(key,true.into());}
        Ok(())
    };
    set(&entry,"enabled",&saved["enabled"])?;
    set(&hooks,"allowConversationAccess",&saved["grant"])?;
    if let Some(list)=plugins.array_value("allow") {
        if undo && saved["allow"]==true {
            for item in list.elements() {
                if item.as_string_lit().and_then(|s|s.decoded_value().ok()).as_deref()==Some(CLAW_ID) {
                    item.remove();
                }
            }
        } else if !undo && allow.is_some_and(|a|a.iter().all(|item|item!=CLAW_ID)) {
            list.append(CLAW_ID.into());
            saved["allow"]=json!(true);
        }
    }
    if undo {
        for (parent,key,child,flag) in [(&entry,"hooks",&hooks,"hooks"),(&entries,CLAW_ID,&entry,"entry"),
            (&plugins,"entries",&entries,"entries"),(&root,"plugins",&plugins,"plugins")] {
            if saved[flag]==true && child.properties().is_empty() {
                parent.get(key).context("无法还原 OpenClaw 配置")?.remove();
            }
        }
    }
    let result=doc.to_string();
    let checked:Value=json5::from_str(&result).map_err(|_|anyhow!("OpenClaw 插件配置验证失败"))?;
    if !undo {
        let enabled=&checked["plugins"]["entries"][CLAW_ID];
        ensure!(enabled["enabled"]==true && enabled["hooks"]["allowConversationAccess"]==true,"OpenClaw 授权验证失败");
    }
    let after=if undo && saved["file"]==true && checked==json!({}) {None}
        else if checked==original {before.clone()} else {Some(encode(raw,result))};
    changes.push(Change{path,before,after});
    Ok(())
}

fn handle(host:&str,dir:&Path,backup:&mut Backup,changes:&mut Vec<Change>,undo:bool)->Result<()> {
    match host {
        "codex"=>{
            codex(dir,changes,backup,undo)?;
            if undo {backup.codex=None}
        }
        "antigravity-cli"=>{
            let folder=dir.join(AGY_DIR);
            let file=folder.join("plugin.json");
            if !file.try_exists()? || backup.files.contains_key(host) {
                let manifest=json!({"name":"toktaken-reporter","description":"TokTakenWin",
                    "version":env!("CARGO_PKG_VERSION"),"author":{"name":"TokTakenWin"}});
                managed(changes,&mut backup.files,host,file,&serde_json::to_vec_pretty(&manifest)?,"",undo)?;
            }
            replace_commands(folder.join("hooks.json"),changes,&mut backup.agy,host,undo)?;
            if undo {backup.agy.clear();backup.files.remove(host);}
        }
        "claude-code"=>{
            replace_commands(dir.join("settings.json"),changes,&mut backup.claude,host,undo)?;
            if undo {backup.claude.clear();}
        }
        "openclaw"=>{
            let folder=dir.join(CLAW_DIR);
            let marker="// toktaken-openclaw-plugin";
            let legacy=read(&folder.join("dist/index.js"))?.is_some_and(|v|without_bom(&v).starts_with(marker.as_bytes()));
            for (file,content) in claw_files()? {
                let path=folder.join(file);
                let name=format!("openclaw/{file}");
                if legacy && file!="dist/index.js" && !backup.files.contains_key(&name)
                    && let Some(bytes)=read(&path)? {
                    let meta=parse_json(&bytes)?;
                    ensure!((file=="package.json" && meta["name"]=="@toktaken/openclaw-telemetry-plugin")
                        || (file=="openclaw.plugin.json" && meta["id"]==CLAW_ID),"无法确认 OpenClaw 插件归属");
                    backup.files.insert(name.clone(),BridgeBackup{
                        installed_sha256:digest(&bytes),original:Some(String::from_utf8(bytes)?)});
                }
                managed(changes,&mut backup.files,&name,path,&content,marker,undo)?;
                if undo {backup.files.remove(&name);}
            }
            claw_config(dir.join("openclaw.json"),changes,&mut backup.openclaw,undo)?;
            if undo {backup.openclaw=None;}
        }
        _=>{
            let js=BRIDGES.iter().find(|js|js.name==host).context("仅支持读取该应用的历史记录")?;
            managed(changes,&mut backup.bridges,host,dir.join(js.path),js.bytes,js.marker,undo)?;
            if undo {backup.bridges.remove(host);}
        }
    }
    Ok(())
}

pub fn change(host:&str,action:&str,custom:Option<&Path>,force:bool)->Result<Value> {
    ensure!(host=="all" || HOSTS.contains(&host),"该应用只支持读取历史记录");
    ensure!(custom.is_none() || host!="all","自定义目录需要选择单个应用");
    ensure!(matches!(action,"install"|"update"|"uninstall"|"setup"|"restore"),"钩子操作无效");
    let undo=matches!(action,"uninstall"|"restore");
    let dir = root();
    if !undo {
        ensure!(dir.join("TokTakenWin.exe").is_file(), "请先安装 TokTakenWin.exe");
    }
    fs::create_dir_all(&dir)?;
    let lock = OpenOptions::new().write(true).create(true).truncate(false)
        .open(dir.join("integration.lock"))?;
    lock.try_lock().context("另一个进程正在修改钩子配置")?;
    let path = dir.join("integration-backup.json");
    let before = read(&path)?;
    let mut backup = match &before {
        Some(bytes) => serde_json::from_slice(bytes).context("本机钩子备份格式无效")?,
        None => Backup::default(),
    };
    let mut changes = Vec::new();
    let mut handled=Vec::new();
    for id in HOSTS {
        if host!="all" && id!=host {continue}
        let owns=backup.owns(id);
        let default=backup.dir(id);
        let selected=if let Some(path)=custom {
            let absolute=std::path::absolute(path)?;
            ensure!(!owns || absolute==default,"此应用已经使用其他目录，请先卸载对应钩子");
            absolute
        } else {default};
        if !owns {
            if undo || action=="update" {continue}
            if host=="all" && (!selected.is_dir() ||
                (id=="openclaw" && !selected.join(CLAW_DIR).join("dist/index.js").is_file())) {continue}
            if action=="setup" && before.is_some(){continue}
        }
        if action=="update" && !force && registered(id,&selected)? {continue}
        handle(id,&selected,&mut backup,&mut changes,undo).with_context(||format!("处理 {id} 钩子失败"))?;
        if undo {backup.custom.remove(id);}else{backup.custom.insert(id.to_owned(),selected);}
        handled.push(id);
    }
    let count=changes.iter().filter(|c|c.before!=c.after).count();
    let clear=!HOSTS.iter().any(|id|backup.owns(id)) && (before.is_none() || action=="restore");
    let after=if clear {None}else{Some(serde_json::to_vec_pretty(&backup)?)};
    let metadata=Change{path,before,after};
    if undo {changes.push(metadata);}else{changes.insert(0,metadata);}
    for (i, change) in changes.iter().enumerate() {
        if let Err(err) = change.write(false) {
            for written in changes[..i].iter().rev() {
                written.write(true).context("还原期间目标文件发生变化，已保留钩子备份")?;
            }
            return Err(err);
        }
    }
    Ok(json!({"harnesses":handled,"changedFiles":count,"hooks":status()?}))
}

pub fn install() -> Result<()> {
    change("all","install",None,false).map(|_|())
}

pub fn setup() -> Result<()> {
    change("all","setup",None,false).map(|_|())
}

pub fn undo() -> Result<()> {
    change("all","restore",None,false).map(|_|())
}

fn registered(host:&str,dir:&Path)->Result<bool>{
    if let Some(js)=BRIDGES.iter().find(|js|js.name==host) {
        return Ok(read(&dir.join(js.path))?.as_deref()==Some(js.bytes))
    }
    if host=="openclaw" {
        for (name,content) in claw_files()? {
            if read(&dir.join(CLAW_DIR).join(name))?.as_ref()!=Some(&content){return Ok(false)}
        }
        let Some(config)=read(&dir.join("openclaw.json"))? else{return Ok(false)};
        let doc:Value=json5::from_str(std::str::from_utf8(without_bom(&config))?)
            .map_err(|_|anyhow!("无法解析 OpenClaw 配置"))?;
        let p=&doc["plugins"];
        let e=&p["entries"][CLAW_ID];
        return Ok(e["enabled"]==true && e["hooks"]["allowConversationAccess"]==true && p["enabled"]!=false
            && p["deny"].as_array().is_none_or(|a|a.iter().all(|v|v!=CLAW_ID))
            && p["allow"].as_array().is_none_or(|a|a.iter().any(|v|v==CLAW_ID)))
    }
    let (file,events)=match host {
        "codex"=>(dir.join("hooks.json"),&EVENTS[..]),
        "antigravity-cli"=>(dir.join(AGY_DIR).join("hooks.json"),&AGY_EVENTS[..]),
        "claude-code"=>(dir.join("settings.json"),&EVENTS[..]),
        _=>return Ok(false)
    };
    let Some(raw) = read(&file)? else { return Ok(false) };
    let mut doc = parse_json(&raw)?;
    if host == "antigravity-cli" && (doc["toktaken-telemetry"]["enabled"] == false || !dir.join(AGY_DIR).join("plugin.json").is_file()) {
        return Ok(false);
    }
    if host == "codex" && let Some(cfg)=read(&dir.join("config.toml"))? {
        let cfg = parse_toml(&cfg)?;
        if cfg.get("plugins").and_then(|p| p.get(CODEX_PLUGIN))
            .and_then(|p| p.get("enabled")).and_then(|v| v.as_bool()) == Some(true) {
            return Ok(false);
        }
    }
    Ok(events.iter().all(|event| {
        let target = command(host, event);
        let mut count = 0;
        commands(&mut doc, host, event, |cmd| {
            if *cmd == target {
                count += 1;
            }
        });
        count == 1
    }))
}

pub fn status() -> Result<Value> {
    let installed = root().join("TokTakenWin.exe").is_file();
    let backup:Backup=match read(&root().join("integration-backup.json"))? {
        Some(bytes)=>serde_json::from_slice(&bytes).context("本机钩子备份格式无效")?,
        None=>Backup::default()
    };
    let mut state=json!({});
    for id in HOSTS {
        let dir=backup.dir(id);
        if backup.owns(id) || dir.is_dir() {
            state[id]=json!(installed && registered(id,&dir)?);
        }
    }
    Ok(state)
}
