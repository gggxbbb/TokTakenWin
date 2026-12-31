import { useEffect, useState } from "react";
import { CodexTrust, HookStatus } from "./hooks";
import { defaultEndpoint, hookLabel, integer as number, manage, type HistoryRequest, type Names,
  type Operation, type Snapshot, type Target } from "./model";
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

type Props = { data: Snapshot; applications: Names; reload: () => void; tab: string; setTab: (value: string) => void };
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
const actions = { install: "安装", update: "更新", uninstall: "卸载" };

function EditDialog({ dialog, close, applications, reload }: {
  dialog: Dialog; close: () => void; applications: Props["applications"]; reload: () => void;
}) {
  const target = dialog.type === "hook" ? undefined : dialog.target;
  const [name, setName] = useState(target?.name ?? "");
  const [url, setUrl] = useState(target?.apiUrl ?? defaultEndpoint);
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
        await manage({ op: "upstream", action: { op: target ? "set" : "add", name: name.trim(),
          device: { apiUrl: url.trim(), deviceKey: secret.trim() || undefined, timeoutMs: Number(timeout) } } });
      } else if (dialog.type === "hook") {
        await manage({ op: dialog.action, harness: dialog.id, dir: directory.trim() || undefined, force: dialog.action === "update" });
      } else {
        await manage({ op: "upstream", action: { op: "remove", name: dialog.target.name } });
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

export function Management({ data, applications, reload, tab, setTab }: Props) {
  const names = data.apps.filter(app => app.hook === app.id).map(app => app.id);
  const historyNames = ["all", ...data.apps.filter(app => app.history === app.id).map(app => app.id)];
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
  const [includeLocal, setIncludeLocal] = useState(false);
  const [approval, setApproval] = useState<HistoryRequest>();
  const [max, setMax] = useState("");
  useEffect(() => {
    setError("");
    setResult("");
    setReport(undefined);
  }, [tab]);
  const on = !!busy;
  const destination = data.targets.find(t => t.name === target);
  const upstream = target || undefined;
  const reading = on || data.scan?.phase === "running";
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
  function toggle(operation: Operation) {
    return execute("setting", async () => { await manage(operation); return ""; });
  }
  function inspect(kind: "status" | "repair" | "doctor") {
    return execute(kind, async () => {
      const info = await manage<Report>(kind === "status" ? { op: "status" } :
        { op: "doctor", upstream, repair: kind === "repair" });
      setReport(info);
      return kind === "repair" ? "已重新加入队列 " + info.requeued + " 条" : "";
    });
  }
  function scan(mode: "index" | "sync" | "preview") {
    const sync = mode === "sync";
    const request: HistoryRequest = {
      op: sync ? "sync" : "index", harness, since: since.trim() || undefined,
      session: session.trim() || undefined, dataDir: directory.trim() || undefined, concurrency: Number(concurrency),
      upstream: sync ? upstream : undefined, binding: sync && includeLocal ? destination?.binding : undefined,
      includeLocal: sync && includeLocal, includeReported: sync && repeat, dryRun: mode === "preview",
    };
    if (!Number.isInteger(request.concurrency) || request.concurrency < 1 || request.concurrency > 16) {
      setError("扫描并发数必须是 1 至 16 之间的整数");
      return;
    }
    if (request.includeLocal || request.includeReported || (mode === "index" && data.targets.length)) {
      setApproval(request);
      return;
    }
    return start(request);
  }
  function start(request: HistoryRequest) {
    const mode = request.dryRun ? "preview" : request.op;
    setApproval(undefined);
    return execute(mode, async () => {
      const pending = manage<Scan>(request);
      if (!request.dryRun) reload();
      const info = await pending;
      if (request.includeLocal) setIncludeLocal(false);
      if (request.includeReported) setRepeat(false);
      return ["匹配 " + number.format(info.matched) + " 条", number.format(info.tokens) + " Token",
        mode === "preview" ? "预览完成" : "新增 " + info.added + " 条",
        ...(mode === "sync" ? ["服务端确认 " + info.confirmed + " 条"] : []),
        (info.elapsedMs / 1000).toFixed(2) + " 秒"].join(" · ");
    });
  }
  return <>
    <div className="heading">
      <h1>同步与工具</h1>
      <Tabs tabs={tabs} aria-label="管理选项" value={tab} onValueChange={setTab} />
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
                {t.retryAt > data.now && <div className="text-kumo-subtle">{t.retryAt - data.now} 秒后重试</div>}
                {status?.error && <div className="text-kumo-danger">{status.error}</div>}</Table.Cell>
              <Table.Cell>{number.format(t.history)}</Table.Cell>
              <Table.Cell>{number.format(t.pending + t.livePending)}</Table.Cell>
              <Table.Cell>{number.format(t.failed)}</Table.Cell>
              <Table.Cell><Switch aria-label={"启用 " + t.name} disabled={on} checked={t.enabled}
                onCheckedChange={enabled => toggle({ op: "upstream", action: { op: enabled ? "enable" : "disable", name: t.name } })} /></Table.Cell>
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
            onCheckedChange={disabled => toggle({ op: "config", action: { op: "set", disabled } })} /></div>
        <div className="pref-row"><div><strong>调试日志</strong><p>同步活动中显示未产生新用量的钩子调用</p></div>
          <Switch checked={data.debug} disabled={on} aria-label="调试日志"
            onCheckedChange={debug => toggle({ op: "config", action: { op: "set", debug } })} /></div>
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
        {data.localOnly > 0 && <div className="pref-row">
          <div><strong>包含仅本机的记录</strong>
            <p>{destination ? "只同步所选范围内已授权的记录" : "请先选择一个同步目标"}</p></div>
          <Switch checked={includeLocal} disabled={!destination || !synced} aria-label="包含仅本机的记录"
            onCheckedChange={setIncludeLocal} />
        </div>}
        <div className="action-row">
          <Button variant="ghost" disabled={reading} loading={busy === "preview"} onClick={() => scan("preview")}>预览</Button>
          <Button variant="secondary" disabled={reading} loading={busy === "index"} onClick={() => scan("index")}>仅导入本机</Button>
          <Button variant="primary" disabled={reading || !synced} loading={busy === "sync"} onClick={() => scan("sync")}>同步已授权项目</Button>
        </div>
      </LayerCard>
      <LayerCard className="section form">
        <h2>同步目标与队列</h2>
        <Select label="同步目标" value={target} onValueChange={v => { setTarget(v ?? ""); setIncludeLocal(false); setReport(undefined); }}
          items={[{ value: "", label: "全部已启用服务" }, ...data.targets.map(t => ({ value: t.name, label: t.name }))]} />
        <Input type="number" label="单次发送上限" min={1} value={max} placeholder="全部待发记录" onChange={e => setMax(e.target.value)} />
        <Button variant="secondary" disabled={on || !synced} loading={busy === "flush"} onClick={() => execute("flush", async () => {
          const reply = await manage<{ confirmed: number }>({ op: "flush", upstream, max: max ? Number(max) : undefined });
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
    {approval && <LayerDialog.Root open onOpenChange={value => { if (!value) setApproval(undefined); }}>
      <LayerDialog.Content size="sm" closeLabel="关闭">
        <LayerDialog.Title>{approval.op === "index" ? "将选中范围保留在本机？" : "确认同步范围"}</LayerDialog.Title>
        <LayerDialog.Body>
          <div className="form">
            <strong>{[applications[approval.harness] ?? "全部应用", approval.since || "全部时间",
              approval.session || "全部会话", approval.dataDir].filter(Boolean).join(" · ")}</strong>
            {approval.op === "index" ? <p>所选范围内的现有记录和本次导入的记录都将标记为仅本机。已上传的用量保留在服务端。</p> : <>
              <p>同步目标为 <strong>{destination ? destination.name + " · " + destination.host : "全部已启用服务"}</strong>。</p>
              {approval.includeLocal && <p>允许此设备同步范围内已授权项目的仅本机记录。路径和别名仍然只保存在本机。</p>}
              {approval.includeReported && <p>本次会重新发送范围内已有成功回执的记录。</p>}
            </>}
          </div>
        </LayerDialog.Body>
        <LayerDialog.Actions dismissLabel="取消">
          <LayerDialog.Action disabled={reading || (approval.op === "sync" && !synced) ||
            (approval.includeLocal && destination?.binding !== approval.binding)} onClick={() => start(approval)}>
            {approval.op === "index" ? "仅导入本机" : "确认同步"}
          </LayerDialog.Action>
        </LayerDialog.Actions>
      </LayerDialog.Content>
    </LayerDialog.Root>}
    {tab === "hooks" && <>
    {data.hookErrors.settings && <Banner variant="error" role="alert" description={data.hookErrors.settings} />}
    <LayerCard className="panel">
      <div className="panel-title">
        <h2>实时用量采集</h2>
        <Button variant="secondary" size="sm" disabled={on} loading={busy === "refresh"} onClick={() => execute("refresh", async () => {
          const response = await manage<{ changedFiles: number; hookErrors: Names }>({ op: "update", harness: "all" });
          if (Object.keys(response.hookErrors).length) {
            setError(Object.entries(response.hookErrors).map(([id, error]) => hookLabel(applications, id) + " · " + error).join("，"));
            return "";
          }
          return response.changedFiles ? "已更新 " + response.changedFiles + " 个文件" : "已安装的钩子均为最新版本";
        })}>更新全部钩子</Button>
      </div>
      <Table aria-label="应用钩子列表">
        <Table.Header><Table.Row><Table.Head>应用</Table.Head><Table.Head>状态</Table.Head><Table.Head>操作</Table.Head></Table.Row></Table.Header>
        <Table.Body>{names.map(id => <Table.Row key={id}>
          <Table.Cell>{hookLabel(applications, id)}
            {data.hookErrors[id] && <p className="hook-error">{data.hookErrors[id]}</p>}</Table.Cell>
          <Table.Cell><HookStatus data={data} id={id} /></Table.Cell>
          <Table.Cell><div className="action-row">
            {data.hookDetails[id]?.owned && <Button size="sm" variant="ghost" onClick={() => setDialog({ type: "hook", action: "uninstall", id })}>卸载</Button>}
            <Button size="sm" variant="secondary" onClick={() => setDialog({ type: "hook", action: data.hookDetails[id]?.owned ? "update" : "install", id })}>
              {data.hookDetails[id]?.disabled ? "启用" : data.hooks[id] ? "更新" : data.hookDetails[id]?.owned ? "修复" : "安装"}</Button>
          </div></Table.Cell>
        </Table.Row>)}</Table.Body>
      </Table>
    </LayerCard>
    <CodexTrust data={data} />
    </>}
    {dialog && <EditDialog applications={applications} dialog={dialog} reload={reload} close={() => setDialog(undefined)} />}
  </>;
}
