import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Badge } from "@cloudflare/kumo/components/badge";
import { Banner } from "@cloudflare/kumo/components/banner";
import { Button } from "@cloudflare/kumo/components/button";
import { Input } from "@cloudflare/kumo/components/input";
import { LayerCard } from "@cloudflare/kumo/components/layer-card";
import { LayerDialog } from "@cloudflare/kumo/components/layer-dialog";
import { Select } from "@cloudflare/kumo/components/select";
import { Switch } from "@cloudflare/kumo/components/switch";
import { Table } from "@cloudflare/kumo/components/table";
import { Tabs } from "@cloudflare/kumo/components/tabs";
import { PlusIcon, StethoscopeIcon } from "@phosphor-icons/react";

export type Target = {
  name: string; host: string; apiUrl: string; binding: string; enabled: boolean;
  timeoutMs: number; autoAllow: boolean; pending: number; livePending: number; failed: number; history: number;
};
type Data = { targets: Target[]; paused: boolean; debug: boolean; hooks: Record<string, boolean> };
type Props = { data: Data; applications: Record<string, string>; reload: () => void };
type Report = { unassigned: number; failed: number; requeued: number; running: boolean; database: string;
  targets: (Target & { health?: { ok: boolean; error?: string; status?: number } })[] };
type Scan = { added: number; matched: number; confirmed: number; tokens: number; requests: number; elapsedMs: number };
type Dialog = { type: "service"; target?: Target } |
  { type: "remove"; target: Target } |
  { type: "hook"; id: string; action: "install" | "update" | "uninstall" };
const tabs = [
  { value: "services", label: "同步服务" }, { value: "history", label: "历史与队列" },
  { value: "hooks", label: "应用钩子" },
];
const names = ["codex", "antigravity-cli", "claude-code", "opencode", "pi", "openclaw"];
const historyNames = ["all", ...names.flatMap(id => id === "antigravity-cli" ? ["antigravity-app", id] : [id]), "deepseek-harness"];
export const hookLabel = (apps: Props["applications"], id: string) =>
  id === "antigravity-cli" ? apps.antigravity : apps[id] ?? id;
const actions = { install: "安装", update: "更新", uninstall: "卸载" };
const number = new Intl.NumberFormat("zh-CN");
const manage = <T,>(args: string[]) => invoke<T>("manage", { args });
const option = (name: string, value: string) => value.trim() ? ["--" + name, value.trim()] : [];

function EditDialog({ dialog, close, applications, reload }: {
  dialog: Dialog; close: () => void; applications: Props["applications"]; reload: () => void;
}) {
  const target = dialog.type === "hook" ? undefined : dialog.target;
  const [name, setName] = useState(target?.name ?? "");
  const [url, setUrl] = useState(target?.apiUrl ?? "https://token.nullatom.com");
  const [secret, setSecret] = useState("");
  const [timeout, setTimeoutMs] = useState(String(target?.timeoutMs ?? 30000));
  const [directory, setDirectory] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const title = dialog.type === "service" ? (target ? "编辑同步服务" : "添加同步服务")
    : dialog.type === "remove" ? "移除同步服务" : actions[dialog.action] + " " + hookLabel(applications, dialog.id) + " 钩子";
  async function save() {
    setError("");
    setBusy(true);
    try {
      if (dialog.type === "service") {
        await manage(["upstream", target ? "set" : "add", name.trim(), "--api-url", url.trim(),
          ...option("device-key", secret), "--timeout-ms", timeout]);
      } else if (dialog.type === "hook") {
        await manage([dialog.action, dialog.id, ...option("dir", directory), ...(dialog.action === "update" ? ["--force"] : [])]);
      } else {
        await manage(["upstream", "remove", dialog.target.name]);
      }
      reload();
      close();
    } catch (e) {
      setError(String(e));
    } finally {
      setSecret("");
      setBusy(false);
    }
  }
  const remove = dialog.type === "remove" || (dialog.type === "hook" && dialog.action === "uninstall");
  return <LayerDialog.Root open dismissDisabled={busy} onOpenChange={open => { if (!open) close(); }}>
    <LayerDialog.Content size="sm" closeLabel="关闭">
      <LayerDialog.Title>{title}</LayerDialog.Title>
      <LayerDialog.Body>
        <form className="form" id="manage-edit" onSubmit={e => { e.preventDefault(); if (!busy) void save(); }}>
          {dialog.type === "service" ? <>
            <Input label="服务名称" value={name} disabled={!!target} required maxLength={64} pattern="[a-zA-Z0-9_.\-]+"
              onChange={e => setName(e.target.value)} />
            <Input label="服务地址" type="url" value={url} required onChange={e => setUrl(e.target.value)} />
            <Input label="设备密钥" type="password" value={secret} autoComplete="off"
              placeholder={target ? "留空保留当前密钥" : "tt_dev_…"} required={!target || url.trim() !== target.apiUrl}
              onChange={e => setSecret(e.target.value)} />
            <Input label="超时毫秒数" type="number" min={1000} max={120000} required value={timeout} onChange={e => setTimeoutMs(e.target.value)} />
            {target && (secret || url.trim() !== target.apiUrl) && <Banner variant="alert" size="sm"
              description="更换设备或服务地址后，此服务的项目编号和同步授权将重置。" />}
          </> : dialog.type === "hook" ? <>
            <p>{remove ? "卸载将恢复接管前的统计钩子。" :
              "应用将在本机记录用量，上传范围由项目管理中的授权决定。"}</p>
            {dialog.id === "openclaw" && !remove && <p>安装会授予 OpenClaw 插件读取会话的权限。</p>}
            {dialog.action === "install" && <Input label="配置目录" placeholder="使用应用默认目录" value={directory}
              onChange={e => setDirectory(e.target.value)} />}
          </> : <p>将断开 {name} · {target?.host} 并清除此服务的项目授权和同步回执。本地用量记录会保留。</p>}
          {error && <Banner variant="error" size="sm" role="alert" description={error} />}
        </form>
      </LayerDialog.Body>
      <LayerDialog.Actions dismissLabel="取消">
        <LayerDialog.Action form="manage-edit" type="submit" variant={remove ? "destructive" : "primary"} loading={busy} disabled={busy}>
          {dialog.type === "hook" ? actions[dialog.action] : remove ? "确认移除" : "保存"}
        </LayerDialog.Action>
      </LayerDialog.Actions>
    </LayerDialog.Content>
  </LayerDialog.Root>;
}

export function Management({ data, applications, reload }: Props) {
  const [tab, setTab] = useState("services");
  const [dialog, setDialog] = useState<Dialog>();
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [result, setResult] = useState("");
  const [report, setReport] = useState<Report>();
  const [harness, setHarness] = useState("all");
  const [target, setTarget] = useState("");
  const [since, setSince] = useState("");
  const [session, setSession] = useState("");
  const [directory, setDirectory] = useState("");
  const [concurrency, setConcurrency] = useState("6");
  const [repeat, setRepeat] = useState(false);
  const [max, setMax] = useState("");
  const on = !!busy;
  const destination = option("upstream", target);
  const synced = !data.paused && data.targets.some(t => t.enabled && (!target || t.name === target));
  async function execute(command: string, request: () => Promise<string>) {
    setBusy(command);
    setError("");
    setResult("");
    try {
      setResult(await request());
    } catch (e) {
      setError(String(e));
    } finally {
      reload();
      setBusy("");
    }
  }
  function toggle(args: string[]) {
    return execute("setting", async () => { await manage(args); return ""; });
  }
  function inspect(kind: "status" | "repair" | "doctor") {
    return execute(kind, async () => {
      const info = await manage<Report>(kind === "status" ? ["status", "--json"] :
        ["doctor", ...destination, ...(kind === "repair" ? ["--repair"] : [])]);
      setReport(info);
      return kind === "repair" ? "已重新加入队列 " + info.requeued + " 条" : "";
    });
  }
  function scan(mode: "index" | "sync" | "preview") {
    return execute(mode, async () => {
      const info = await manage<Scan>([mode === "sync" ? "sync" : "index", harness,
        ...option("since", since), ...option("session", session), ...option("data-dir", directory),
        "--concurrency", concurrency, ...(mode === "sync" ? destination : []),
        ...(repeat && mode === "sync" ? ["--include-reported"] : []), ...(mode === "preview" ? ["--dry-run"] : [])]);
      return ["匹配 " + number.format(info.matched) + " 条", number.format(info.tokens) + " Token",
        mode === "preview" ? "预览完成" : "新增 " + info.added + " 条",
        ...(mode === "sync" ? ["服务端确认 " + info.confirmed + " 条"] : []),
        (info.elapsedMs / 1000).toFixed(2) + " 秒"].join(" · ");
    });
  }
  return <>
    <div className="heading">
      <h1>同步与工具</h1>
      <Tabs tabs={tabs} aria-label="管理选项" value={tab} onValueChange={value => {
        setTab(value); setError(""); setResult(""); setReport(undefined);
      }} />
    </div>
    {error && <Banner role="alert" size="sm" variant="error" description={error} />}
    {result && <Banner role="status" size="sm" variant="secondary" description={result} />}
    {tab === "services" && <>
      <LayerCard className="panel">
        <div className="panel-title">
          <h2>同步服务</h2>
          <div className="action-row">
            <Button variant="secondary" size="sm" icon={StethoscopeIcon} loading={busy === "status"}
              disabled={on || !data.targets.length} onClick={() => inspect("status")}>检查连接</Button>
            <Button variant="primary" size="sm" icon={PlusIcon} onClick={() => setDialog({ type: "service" })}>添加服务</Button>
          </div>
        </div>
        {!!data.targets.length && <Table aria-label="同步服务列表">
          <Table.Header><Table.Row>{["服务名称与地址", "已同步", "待发送", "失败", "启用", "操作"].map(h => <Table.Head key={h}>{h}</Table.Head>)}</Table.Row></Table.Header>
          <Table.Body>{data.targets.map(t => {
            const status = report?.targets.find(r => r.binding === t.binding)?.health;
            return <Table.Row key={t.name}>
              <Table.Cell><div className="alias"><strong>{t.name}</strong>
                {status && <Badge variant={status.ok ? "success" : "error"}>{status.ok ? "连接正常" : "连接失败"}</Badge>}</div>
                <div className="project-path" title={t.apiUrl}>{t.host}</div>
                {status?.error && <div className="text-kumo-danger">{status.error}</div>}</Table.Cell>
              <Table.Cell>{number.format(t.history)}</Table.Cell>
              <Table.Cell>{number.format(t.pending + t.livePending)}</Table.Cell>
              <Table.Cell>{number.format(t.failed)}</Table.Cell>
              <Table.Cell><Switch aria-label={"启用 " + t.name} disabled={on} checked={t.enabled}
                onCheckedChange={enabled => toggle(["upstream", enabled ? "enable" : "disable", t.name])} /></Table.Cell>
              <Table.Cell><div className="action-row">
                <Button size="sm" variant="secondary" onClick={() => setDialog({ type: "service", target: t })}>编辑</Button>
                <Button size="sm" variant="ghost" onClick={() => setDialog({ type: "remove", target: t })}>移除</Button>
              </div></Table.Cell>
            </Table.Row>;
          })}</Table.Body>
        </Table>}
        {!data.targets.length && <div className="placeholder">当前仅在本机统计，可通过标题栏登录 TokTaken</div>}
      </LayerCard>
      <LayerCard className="form section">
        <div className="pref-row"><div><strong>暂停同步</strong><p>本机仍会继续记录用量</p></div>
          <Switch checked={data.paused} disabled={on} aria-label="暂停同步"
            onCheckedChange={v => toggle(["config", "set", "--disabled", String(v)])} /></div>
        <div className="pref-row"><div><strong>调试日志</strong><p>同步活动中显示未产生新用量的钩子调用</p></div>
          <Switch checked={data.debug} disabled={on} aria-label="调试日志"
            onCheckedChange={v => toggle(["config", "set", "--debug", String(v)])} /></div>
      </LayerCard>
    </>}
    {tab === "history" && <div className="panels tools">
      <LayerCard className="section form">
        <h2>导入历史用量</h2>
        <div className="two-fields">
          <Select label="应用" value={harness} onValueChange={value => { if (value) { setHarness(value); setDirectory(""); } }}
            items={historyNames.map(id => ({ value: id, label: applications[id] ?? "全部应用" }))} />
          <Input label="起始时间" value={since} placeholder="24h、7d 或 YYYY-MM-DD" onChange={e => setSince(e.target.value)} />
          <Input label="会话编号" value={session} placeholder="全部会话" onChange={e => setSession(e.target.value)} />
          <Input label="扫描并发数" type="number" value={concurrency} min={1} max={16} onChange={e => setConcurrency(e.target.value)} />
        </div>
        <Input label="数据目录" value={directory} disabled={harness === "all"} placeholder={harness === "all" ? "选择单个应用后可指定" : "使用应用默认目录"}
          onChange={e => setDirectory(e.target.value)} />
        <Switch label="重新发送已上报的历史记录" checked={repeat} disabled={!synced} onCheckedChange={setRepeat} />
        <div className="action-row">
          <Button variant="ghost" disabled={on} loading={busy === "preview"} onClick={() => scan("preview")}>预览</Button>
          <Button variant="secondary" disabled={on} loading={busy === "index"} onClick={() => scan("index")}>仅导入本机</Button>
          <Button variant="primary" disabled={on || !synced} loading={busy === "sync"} onClick={() => scan("sync")}>同步已授权项目</Button>
        </div>
      </LayerCard>
      <LayerCard className="section form">
        <h2>同步目标与队列</h2>
        <Select label="同步目标" value={target} onValueChange={v => { setTarget(v ?? ""); setReport(undefined); }}
          items={[{ value: "", label: "全部已启用服务" }, ...data.targets.map(t => ({ value: t.name, label: t.name }))]} />
        <Input type="number" label="单次发送上限" min={1} value={max} placeholder="全部待发记录" onChange={e => setMax(e.target.value)} />
        <Button variant="secondary" disabled={on || !synced} loading={busy === "flush"} onClick={() => execute("flush", async () => {
          const reply = await manage<{ confirmed: number }>(["flush", ...destination, ...option("max", max)]);
          return "服务端确认 " + reply.confirmed + " 条";
        })}>发送待处理用量</Button>
        <div className="pref-row">
          <Button size="sm" variant="secondary" icon={StethoscopeIcon} loading={busy === "doctor"} disabled={on} onClick={() => inspect("doctor")}>诊断</Button>
          <Button size="sm" variant="secondary" loading={busy === "repair"} disabled={on || !report?.failed} onClick={() => inspect("repair")}>修复队列</Button>
        </div>
        {report && <div className="report" role="status">
          <span>{report.database === "ok" ? "数据库正常" : report.database}</span><span>{report.running ? "后台运行中" : "后台已停止"}</span>
          <span>失败 {report.failed} 条</span><span>无项目归属 {report.unassigned} 条</span>
        </div>}
      </LayerCard>
    </div>}
    {tab === "hooks" && <LayerCard className="panel">
      <div className="panel-title">
        <h2>实时用量采集</h2>
        <Button variant="secondary" size="sm" disabled={on} loading={busy === "refresh"} onClick={() => execute("refresh", async () => {
          const response = await manage<{ changedFiles: number }>(["update", "all"]);
          return response.changedFiles ? "已更新 " + response.changedFiles + " 个文件" : "已安装的钩子均为最新版本";
        })}>更新全部钩子</Button>
      </div>
      <Table aria-label="应用钩子列表">
        <Table.Header><Table.Row><Table.Head>应用</Table.Head><Table.Head>状态</Table.Head><Table.Head>操作</Table.Head></Table.Row></Table.Header>
        <Table.Body>{names.map(id => <Table.Row key={id}>
          <Table.Cell>{hookLabel(applications, id)}</Table.Cell>
          <Table.Cell><Badge variant={data.hooks[id] ? "success" : "neutral"} appearance="dot">{data.hooks[id] ? "已安装" : "未安装"}</Badge></Table.Cell>
          <Table.Cell><div className="action-row">
            {data.hooks[id] && <Button size="sm" variant="ghost" onClick={() => setDialog({ type: "hook", action: "uninstall", id })}>卸载</Button>}
            <Button size="sm" variant="secondary" onClick={() => setDialog({ type: "hook", action: data.hooks[id] ? "update" : "install", id })}>
              {data.hooks[id] ? "更新" : "安装"}</Button>
          </div></Table.Cell>
        </Table.Row>)}</Table.Body>
      </Table>
    </LayerCard>}
    {dialog && <EditDialog applications={applications} dialog={dialog} reload={reload} close={() => setDialog(undefined)} />}
  </>;
}
