use crate::{app,catalog,client::Profile,history,integration,login,profiles,resident,sender,storage};
use anyhow::{Context,Result,bail,ensure};
use clap::{Args,Parser,Subcommand};
use serde_json::{Value,json};
use std::{io::{self,Read},path::PathBuf,thread,time::Duration};

const DEFAULT_API:&str="https://token.nullatom.com";

#[derive(Parser)]
#[command(name="ttw",version,about="TokTakenWin · Windows 本地用量统计与 TokTaken 同步")]
struct Cli {
    #[command(subcommand)]
    command:Action,
}

#[derive(Subcommand,serde::Deserialize)]
#[serde(tag="op",rename_all="camelCase",deny_unknown_fields)]
pub enum Action {
    /// 浏览器登录、安装钩子并导入本地历史
    #[command(alias="init",alias="configure")]
    #[serde(skip)]
    Setup(Login),
    /// 在默认浏览器中独立授权设备
    #[serde(skip)]
    Login(Login),
    /// 列出支持的应用
    List,
    /// 同步设置与本机数据位置
    Config { #[command(subcommand)] action:Option<Config> },
    /// 管理多套独立的服务和设备
    #[command(alias="upstreams")]
    Upstream { #[command(subcommand)] action:Option<Upstream> },
    /// 安装或接管指定应用的统计钩子
    Install(Hooks),
    /// 更新已经接管的钩子
    Update(Hooks),
    /// 卸载钩子并恢复原有配置
    Uninstall(Hooks),
    /// 查看本机状态并检查服务连通性
    Status { #[arg(long)] #[serde(default)] json:bool, #[arg(long)] #[serde(default)] offline:bool },
    /// 读取历史记录并同步已授权的用量
    Sync(history::History),
    /// 只导入到本地数据库
    Index(history::History),
    /// 发送已授权项目的待发用量
    Flush { #[arg(long)] max:Option<usize>, #[arg(long)] #[serde(default)] quiet:bool, #[arg(long)] upstream:Option<String> },
    /// 查看、启动或停止常驻后台
    #[serde(skip)]
    Relay { #[arg(default_value="status",value_parser=["status","serve","start","stop"])] action:String,
        #[arg(long)] quiet:bool, #[arg(long)] json:bool },
    /// 诊断数据库和发送队列，可将通过检查的失败记录重新加入队列
    Doctor { #[arg(long)] #[serde(default)] repair:bool, #[arg(long)] upstream:Option<String> },
    /// 设置本地别名和各服务的项目权限
    #[serde(skip)]
    Projects { #[command(subcommand)] action:Project },
    /// 客户端更新和开机自启
    #[serde(skip)]
    App { #[command(subcommand)] action:Desktop },
}

#[derive(Args)]
pub struct Login {
    #[arg(long,default_value=DEFAULT_API)]
    api_url:String,
}

#[derive(Args,serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hooks {
    #[arg(default_value="all")] harness:String,
    #[arg(long)] dir:Option<PathBuf>,
    #[arg(long)] #[serde(default)] verbose:bool,
    #[arg(long)] #[serde(default)] force:bool,
}

#[derive(Args,Default,serde::Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct Device {
    #[arg(long)] api_url:Option<String>,
    /// 使用 - 从标准输入读取密钥
    #[arg(long)] device_key:Option<String>,
    #[arg(long)] timeout_ms:Option<u64>,
}

#[derive(Subcommand,serde::Deserialize)]
#[serde(tag="op",rename_all="camelCase",rename_all_fields="camelCase",deny_unknown_fields)]
pub enum Config {
    Show,
    Path,
    Set {
        #[command(flatten)] #[serde(default)] device:Device,
        #[arg(long,action=clap::ArgAction::Set)] disabled:Option<bool>,
        #[arg(long,action=clap::ArgAction::Set)] debug:Option<bool>,
        #[arg(long)] upstream:Option<String>,
        /// 上传始终使用随机项目编号，full 为兼容写法
        #[arg(long,value_parser=["full","random"])] project_name_mode:Option<String>,
    },
}

#[derive(Subcommand,serde::Deserialize)]
#[serde(tag="op",rename_all="camelCase",deny_unknown_fields)]
pub enum Upstream {
    List,
    Add { name:String, #[command(flatten)] device:Device, #[arg(long)] #[serde(default)] disabled:bool },
    Set { name:String, #[command(flatten)] device:Device, #[arg(long,action=clap::ArgAction::Set)] enabled:Option<bool> },
    Remove {name:String},
    Enable {name:String},
    Disable {name:String},
    /// 从本机 TokTaken CLI 读取已配置的设备
    Import { #[arg(default_value="default")] name:String },
}

#[derive(Args)]
pub struct Grant {
    /// 项目编号或 all
    id:String,
    #[arg(long,default_value="default")] upstream:String,
    /// 同时允许今后识别到的新项目
    #[arg(long)] future:bool,
}

#[derive(Subcommand)]
pub enum Project {
    List { #[arg(long,default_value="default")] upstream:String },
    Alias {id:String, #[arg(required_unless_present="random")] alias:Option<String>,
        #[arg(long,conflicts_with="alias")] random:bool},
    Allow(Grant),
    Revoke(Grant),
    /// 关闭新项目的自动授权，保留已有选择
    StopDefault { #[arg(long,default_value="default")] upstream:String },
}

#[derive(Subcommand)]
pub enum Desktop {
    Settings,
    Autostart { #[arg(action=clap::ArgAction::Set)] enabled:bool },
    CheckUpdate,
    Update { version:String },
}

fn config()->Result<Value>{
    let db=storage::open()?;
    let (disabled,debug)=profiles::options(&db)?;
    Ok(json!({"disabled":disabled,"debug":debug,"projectNameMode":"random","upstreams":profiles::list(&db)?}))
}

fn device_change(name:&str,device:Device,active:Option<bool>,new:bool)->Result<()>{
    let key=match device.device_key {
        Some(s) if s=="-" => {
            let mut text=String::new();
            io::stdin().lock().take(8192).read_to_string(&mut text)?;
            Some(text.trim().to_owned())
        },
        key=>key,
    };
    if new {
        let mut p=Profile::new(device.api_url.context("请指定服务地址")?,key.context("请提供设备密钥")?)?;
        if let Some(t)=device.timeout_ms {p.timeout=t;}
        profiles::add(name,p,None,active.unwrap_or(true))
    } else {
        profiles::edit(name,device.api_url,key,active,device.timeout_ms)
    }
}

fn settings(action:Config)->Result<Value>{
    match action {
        Config::Show=>{},
        Config::Path=>return Ok(json!(integration::root().join("usage.sqlite"))),
        Config::Set{device,disabled,debug,upstream,project_name_mode}=>{
            let name=upstream.as_deref().unwrap_or(profiles::PRIMARY);
            if device.api_url.is_some() || device.device_key.is_some() || device.timeout_ms.is_some() {
                let create=profiles::get(&storage::open()?,name)?.is_none();
                device_change(name,device,None,create)?;
            } else {
                ensure!(disabled.is_some() || debug.is_some() || project_name_mode.is_some(),"请指定要更新的设置");
            }
            if disabled.is_some() || debug.is_some() {profiles::update_options(disabled,debug)?;}
        }
    }
    config()
}

fn upstream(action:Upstream)->Result<Value> {
    match action {
        Upstream::List=>{},
        Upstream::Add{name,device,disabled}=>device_change(&name,device,Some(!disabled),true)?,
        Upstream::Set{name,device,enabled}=>device_change(&name,device,enabled,false)?,
        Upstream::Enable{name}=>profiles::edit(&name,None,None,Some(true),None)?,
        Upstream::Disable{name}=>profiles::edit(&name,None,None,Some(false),None)?,
        Upstream::Remove{name}=>profiles::remove(&name)?,
        Upstream::Import{name}=>{
            let (profile,identity)=Profile::legacy()?;
            profiles::add(&name,profile,Some(identity),true)?;
        },
    }
    Ok(Value::Array(profiles::list(&storage::open()?)?))
}

fn grant(grant:Grant,allow:bool)->Result<Value>{
    let id=(grant.id!="all").then_some(grant.id.as_str());
    ensure!(!grant.future || (id.is_none() && allow),"--future 适用于 allow all");
    let target=profiles::description(&storage::open()?,&grant.upstream)?;
    profiles::grant(&grant.upstream,id,allow,target["binding"].as_str().context("授权对象无效")?,grant.future)?;
    if allow {resident::wake()?;}
    profiles::description(&storage::open()?,&grant.upstream)
}

fn hooks(action:&str,args:Hooks,desktop:bool)->Result<Value>{
    if desktop && let Some(path)=&args.dir {
        ensure!(path.is_absolute() && path.is_dir(),"请选择应用现有配置目录的完整路径");
    }
    let host=catalog::hook(&args.harness)?;
    let mut result=integration::change(host,action,args.dir.as_deref(),args.force)?;
    if args.verbose {result["directory"]=json!(integration::root());}
    Ok(result)
}

fn status(offline:bool)->Result<Value>{
    let db=storage::open()?;
    let mut result=sender::diagnostics(None,false)?;
    result["settings"]=resident::settings()?;
    result["paused"]=json!(profiles::options(&db)?.0);
    if !offline {
        for item in result["targets"].as_array_mut().context("缺少服务列表")? {
            let device=profiles::get(&db,item["name"].as_str().context("服务名无效")?)?.context("设备已断开")?;
            item["health"]=match device.health(){
                Ok(code)=>json!({"ok":true,"status":code}),
                Err(err)=>json!({"ok":false,"error":err.to_string()}),
            };
        }
    }
    Ok(result)
}

fn action(cmd:Action,desktop:bool)->Result<Value>{
    match cmd {
        Action::Setup(_) | Action::Login(_) if desktop=>bail!("请使用客户端登录按钮"),
        Action::Setup(args) | Action::Login(args)=>{
            let session=login::start(args.api_url)?;
            let id=session["id"].as_str().context("授权会话无效")?;
            eprintln!("请在系统浏览器中授权 TokTakenWin。");
            loop {
                thread::sleep(Duration::from_secs(2));
                if login::poll(id.to_owned())? {break;}
            }
            Ok(json!({"connected":true}))
        },
        Action::List=>{
            let (hooks,errors)=integration::inspect();
            Ok(json!({"realtime":catalog::hooks().chain(["antigravity-app"]).collect::<Vec<_>>(),
                "historyOnly":catalog::APPS.iter().filter(|a|a.hook.is_none()).map(|a|a.id).collect::<Vec<_>>(),
                "hooks":hooks,"hookErrors":errors}))
        }
        Action::Config{action}=>settings(action.unwrap_or(Config::Show)),
        Action::Upstream{action}=>upstream(action.unwrap_or(Upstream::List)),
        Action::Install(h)=>hooks("install",h,desktop),
        Action::Update(h)=>hooks("update",h,desktop),
        Action::Uninstall(h)=>hooks("uninstall",h,desktop),
        Action::Status{offline,..}=>status(offline),
        Action::Sync(options)=>history::scan_with(&options,true),
        Action::Index(options)=>history::scan_with(&options,false),
        Action::Flush{max,upstream,..}=>{
            ensure!(max!=Some(0),"发送上限必须大于零");
            Ok(json!({"confirmed":sender::send(upstream.as_deref(),None,false,max,None,None)?}))
        },
        Action::Relay{action,..}=>{
            if action=="stop" {resident::shutdown()?;}
            if matches!(action.as_str(),"serve"|"start") {
                resident::wake()?;
                let end=std::time::Instant::now()+Duration::from_secs(10);
                while !resident::running()? {
                    ensure!(std::time::Instant::now()<end,"启动后台超时");
                    thread::sleep(Duration::from_millis(50));
                }
            }
            Ok(json!({"running":resident::running()?,"targets":profiles::list(&storage::open()?)?}))
        },
        Action::Doctor{repair,upstream}=>sender::diagnostics(upstream.as_deref(),repair),
        Action::Projects{action}=>match action {
            Project::List{upstream}=>storage::projects(&upstream),
            Project::Alias{id,alias,..}=>{
                storage::rename(id,alias.unwrap_or_default())?;
                Ok(json!({"saved":true}))
            },
            Project::Allow(g)=>grant(g,true),
            Project::Revoke(g)=>grant(g,false),
            Project::StopDefault{upstream}=>{
                let target=profiles::description(&storage::open()?,&upstream)?;
                profiles::stop_default(&upstream,target["binding"].as_str().context("授权对象无效")?)?;
                profiles::description(&storage::open()?,&upstream)
            },
        },
        Action::App{action}=>match action {
            Desktop::Settings=>resident::settings(),
            Desktop::Autostart{enabled}=>{resident::autostart(enabled)?;resident::settings()},
            Desktop::CheckUpdate=>app::updater(None),
            Desktop::Update{version}=>app::updater(Some(version)),
        },
    }
}

fn parse(args:&[String])->Result<Cli,clap::Error>{
    Cli::try_parse_from(std::iter::once("ttw").chain(args.iter().map(String::as_str)))
}

pub fn manage(cmd:Action)->Result<Value>{
    match &cmd {
        Action::Config{action:Some(Config::Set{device,..})}
        | Action::Upstream{action:Some(Upstream::Add{device,..}|Upstream::Set{device,..})}
            => ensure!(device.device_key.as_deref()!=Some("-"),"请提供设备密钥"),
        Action::Sync(options) if options.include_local
            => ensure!(options.binding.is_some(),"请确认同步设备"),
        Action::Login(_)|Action::Setup(_)|Action::Relay{..}|Action::Projects{..}|Action::App{..}
            => bail!("请通过专用界面执行此操作"),
        _=>{}
    }
    action(cmd,true)
}

pub fn run(args:&[String])->Result<()> {
    if args==["-v"] {
        println!("ttw {}",env!("CARGO_PKG_VERSION"));
        return Ok(())
    }
    let cmd=match parse(args){
        Ok(cli)=>cli.command,
        Err(err) if err.use_stderr()=>return Err(err.into()),
        Err(err)=>{err.print()?;return Ok(())}
    };
    let setup=matches!(cmd,Action::Setup(_));
    let quiet=matches!(cmd,Action::Flush{quiet:true,..}|Action::Relay{quiet:true,..});
    let compact=matches!(cmd,Action::Status{json:true,..}|Action::Relay{json:true,..});
    let mut result=action(cmd,false)?;
    if setup {
        integration::install()?;
        result["history"]=history::scan()?;
        result["hooks"]=integration::status()?;
    }
    if !quiet {
        if let Some(text)=result.as_str(){println!("{text}");}
        else if compact {println!("{result}");}
        else {println!("{}",serde_json::to_string_pretty(&result)?);}
    }
    Ok(())
}
