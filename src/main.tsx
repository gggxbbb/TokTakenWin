import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Badge } from "@cloudflare/kumo/components/badge";
import { Banner } from "@cloudflare/kumo/components/banner";
import { Button } from "@cloudflare/kumo/components/button";
import { Chart, ChartPalette, type KumoChartOption } from "@cloudflare/kumo/components/chart";
import { Input } from "@cloudflare/kumo/components/input";
import { LayerCard } from "@cloudflare/kumo/components/layer-card";
import { LayerDialog } from "@cloudflare/kumo/components/layer-dialog";
import { Loader } from "@cloudflare/kumo/components/loader";
import { Meter } from "@cloudflare/kumo/components/meter";
import { Select } from "@cloudflare/kumo/components/select";
import { Switch } from "@cloudflare/kumo/components/switch";
import { Table } from "@cloudflare/kumo/components/table";
import { Tabs } from "@cloudflare/kumo/components/tabs";
import {
  ArrowsClockwiseIcon, ChartBarIcon, ClockCounterClockwiseIcon, DiceFiveIcon,
  GearIcon, MinusIcon, PencilSimpleIcon, PlugsConnectedIcon, ShieldCheckIcon,
  CopySimpleIcon, SignInIcon, SquareIcon, XIcon,
} from "@phosphor-icons/react";
import * as echarts from "echarts/core";
import { BarChart } from "echarts/charts";
import { GridComponent, TooltipComponent } from "echarts/components";
import { CanvasRenderer } from "echarts/renderers";
import { hookLabel, Management, type Target } from "./management";
import "./style.css";

echarts.use([BarChart, GridComponent, TooltipComponent, CanvasRenderer]);

type Usage = { input: number; output: number; cache: number; tokens: number; requests: number; turns: number };
type Activity = {
  at: number; kind: "history" | "realtime" | "hook" | "background"; count: number;
  duplicates: number; status: number; error: string | null;
  sources: { harness: string; event: string | null }[];
};
type Snapshot = {
  host: string; now: number; pending: number; livePending: number; indexed: number; history: number;
  targets: Target[]; paused: boolean; debug: boolean;
  hooks: Record<string, boolean>; daily: (Usage & { date: string })[];
  sources: (Usage & { harness: string })[]; activity: Activity[];
};
type Project = {
  id: string; path: string; alias: string; allowed: boolean; turns: number; tokens: number;
};
type Edit = { project: Project; action: "alias" | "allow" | "revoke" };
type Settings = { autostart: boolean; version: string };
type Release = { version: string; notes: string };
type Login = { id: string };
const defaultEndpoint = "https://token.nullatom.com";

const applications: Record<string, string> = {
  codex: "Codex", opencode: "OpenCode", "claude-code": "Claude Code", pi: "Pi",
  "codex-app": "Codex App", "codex-cli": "Codex CLI",
  antigravity: "Antigravity", "antigravity-app": "Antigravity 桌面版",
  "antigravity-cli": "Antigravity CLI", "deepseek-harness": "DeepSeek Harness", openclaw: "OpenClaw",
};
const periods = [7, 14, 30].map(days => ({ value: String(days), label: days + " 天" }));
const pages = [{ value: "overview", label: "用量概览" }, { value: "projects", label: "项目管理" },
  { value: "manage", label: "同步与工具" }];
const kinds = { history: "历史同步", realtime: "实时同步", hook: "钩子", background: "后台服务" };
const integer = new Intl.NumberFormat("zh-CN");
const compact = new Intl.NumberFormat("en-US", { notation: "compact", maximumFractionDigits: 2 });
const dateTime = new Intl.DateTimeFormat("zh-CN", {
  month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false,
});
const calendar = new Intl.DateTimeFormat("sv-SE", { year: "numeric", month: "2-digit", day: "2-digit" });
const colorMode = window.matchMedia("(prefers-color-scheme: dark)");
const today = (seconds: number) => calendar.format(seconds * 1000);
const short = (n: number) => n >= 10000 ? compact.format(n) : integer.format(n);

function useMode() {
  const [dark, setDark] = useState(colorMode.matches);
  useEffect(() => {
    function update() {
      document.documentElement.dataset.mode = colorMode.matches ? "dark" : "light";
      setDark(colorMode.matches);
    }
    update();
    colorMode.addEventListener("change", update);
    return () => colorMode.removeEventListener("change", update);
  }, []);
  return dark;
}

function usePoll<T>(load: () => Promise<T>, key: string, revision: number) {
  const [result, setResult] = useState<{ key: string; data: T }>();
  const [error, setError] = useState("");
  useEffect(() => {
    let stopped = false;
    let loading = false;
    let timer: number;
    async function refresh() {
      window.clearTimeout(timer);
      if (document.hidden || stopped || loading) return;
      loading = true;
      try {
        const data = await load();
        if (!stopped) {
          setResult({ key, data });
          setError("");
        }
      } catch (e) {
        if (!stopped) setError(String(e));
      } finally {
        loading = false;
        if (!stopped && !document.hidden) timer = window.setTimeout(refresh, 5000);
      }
    }
    document.addEventListener("visibilitychange", refresh);
    void refresh();
    return () => {
      stopped = true;
      document.removeEventListener("visibilitychange", refresh);
      window.clearTimeout(timer);
    };
  }, [key, revision]);
  return { data: result?.key === key ? result.data : undefined, error };
}

function Loading() {
  return <div className="placeholder"><Loader aria-label="正在读取本地用量" /></div>;
}

function ErrorMessage({ error }: { error: string }) {
  return error ? <Banner role="alert" variant="error" size="sm" description={error} /> : null;
}

function WindowButtons({ report }: { report: (message: string) => void }) {
  const [maximized, setMaximized] = useState(false);
  useEffect(() => {
    let disposed = false;
    let timer: number;
    async function syncSize() {
      try {
        const value = await getCurrentWindow().isMaximized();
        if (!disposed) setMaximized(value);
      } catch (e) {
        if (!disposed) report(String(e));
      }
    }
    function resized() {
      window.clearTimeout(timer);
      timer = window.setTimeout(syncSize, 80);
    }
    void syncSize();
    window.addEventListener("resize", resized);
    return () => {
      disposed = true;
      window.clearTimeout(timer);
      window.removeEventListener("resize", resized);
    };
  }, [report]);
  return <div className="window-buttons">
    <Button shape="square" variant="ghost" title="最小化" icon={<MinusIcon size={16} />}
      onClick={() => getCurrentWindow().minimize().catch(e => report(String(e)))} />
    <Button shape="square" variant="ghost" title={maximized ? "还原" : "最大化"}
      icon={maximized ? <CopySimpleIcon size={14} /> : <SquareIcon size={14} />}
      onClick={() => getCurrentWindow().toggleMaximize().catch(e => report(String(e)))} />
    <Button shape="square" variant="ghost" className="window-close" title="关闭到系统托盘" icon={<XIcon size={15} />}
      onClick={() => getCurrentWindow().close().catch(e => report(String(e)))} />
  </div>;
}

function Preferences() {
  const [settings, setSettings] = useState<Settings>();
  const [release, setRelease] = useState<Release | null>();
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  async function execute(action: "settings" | "autostart" | "check_update" | "apply_update", enabled = false) {
    setBusy(action);
    setError("");
    try {
      if (action === "settings") {
        setSettings(await invoke<Settings>("settings"));
      } else if (action === "autostart") {
        await invoke("autostart", { enabled });
        setSettings(current => current && { ...current, autostart: enabled });
      } else if (action === "check_update") {
        setRelease(undefined);
        setRelease(await invoke<Release | null>("check_update"));
      } else if (release) {
        await invoke("apply_update", { version: release.version });
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy("");
    }
  }
  return <LayerDialog.Root dismissDisabled={!!busy} onOpenChange={value => {
    if (value) {
      setRelease(undefined);
      setSettings(undefined);
      void execute("settings");
    }
  }}>
    <LayerDialog.Trigger render={<Button title="偏好设置" shape="square" variant="secondary" icon={GearIcon} />} />
    <LayerDialog.Content size="sm" closeLabel="关闭">
      <LayerDialog.Title>{release ? "安装新版本？" : "偏好设置"}</LayerDialog.Title>
      <LayerDialog.Body>
        <div className="form">
          {release ? <>
            <strong>TokTakenWin {settings?.version} → {release.version}</strong>
            {release.notes && <p className="release-notes">{release.notes}</p>}
            <p>确认后将下载并安装更新，应用会自动退出。</p>
          </> : settings ? <>
            <div className="pref-row">
              <div><strong>开机时静默启动</strong><p>登录 Windows 后在系统托盘中运行</p></div>
              <Switch aria-label="开机时静默启动" checked={settings.autostart} disabled={!!busy}
                onCheckedChange={enabled => execute("autostart", enabled)} />
            </div>
            <div className="pref-row">
              <div><strong>TokTakenWin {settings.version}</strong>{release === null && <p role="status">已是最新版本</p>}</div>
              <Button variant="secondary" loading={busy === "check_update"} disabled={!!busy}
                onClick={() => execute("check_update")}>检查更新</Button>
            </div>
          </> : busy && <Loader aria-label="正在读取偏好设置" />}
          <ErrorMessage error={error} />
        </div>
      </LayerDialog.Body>
      {release && <LayerDialog.Actions dismissLabel="取消">
        <LayerDialog.Action loading={busy === "apply_update"} disabled={!!busy} onClick={() => execute("apply_update")}>
          {busy ? "正在安装" : "下载并安装"}
        </LayerDialog.Action>
      </LayerDialog.Actions>}
    </LayerDialog.Content>
  </LayerDialog.Root>;
}

function Trend({ snapshot, days, dark }: { snapshot: Snapshot; days: number; dark: boolean }) {
  const end = today(snapshot.now);
  const totals = { tokens: 0, input: 0, output: 0, cache: 0, requests: 0 };
  for (const row of snapshot.daily) {
    for (const key of Object.keys(totals) as (keyof typeof totals)[]) totals[key] += row[key];
  }
  const series = useMemo(() => [
    { key: "input", name: "输入", color: ChartPalette.categorical(0, dark) },
    { key: "output", name: "输出", color: ChartPalette.categorical(2, dark) },
    { key: "cache", name: "缓存", color: ChartPalette.categorical(1, dark) },
  ] as const, [dark]);
  const options = useMemo<KumoChartOption>(() => {
    const byDate = new Map(snapshot.daily.map(row => [row.date, row]));
    const dates = Array.from({ length: days }, (_, i) => {
      const date = new Date(end + "T12:00:00");
      date.setDate(date.getDate() - days + 1 + i);
      return calendar.format(date);
    });
    const label = { color: ChartPalette.text("primary", dark), fontSize: 11 };
    return {
      animation: false, backgroundColor: "transparent",
      grid: { left: 2, right: 4, top: 10, bottom: 0, containLabel: true },
      tooltip: {
        trigger: "axis", confine: true, axisPointer: { type: "shadow" },
        valueFormatter: n => integer.format(Number(n)),
      },
      xAxis: {
        type: "category", data: dates, axisTick: { show: false }, axisLine: { show: false },
        axisLabel: { ...label, margin: 12, hideOverlap: true, formatter: date => date.slice(5).replace("-", "/") },
      },
      yAxis: {
        type: "value", splitNumber: 4, minInterval: 1,
        axisLabel: { ...label, formatter: n => compact.format(n) },
        splitLine: { lineStyle: { type: "dashed", color: ChartPalette.text("secondary", dark), opacity: 0.28 } },
      },
      series: series.map(({ key, color, name }) => ({
        type: "bar", stack: "tokens", name, barMaxWidth: 58, barWidth: "58%",
        itemStyle: { color, borderRadius: key === "cache" ? [4, 4, 0, 0] : 0 },
        data: dates.map(date => byDate.get(date)?.[key] ?? 0),
      })),
    };
  }, [days, dark, end, series, snapshot.daily]);
  return <LayerCard className="trend">
    <dl className="metrics">
      <div><dt>总 Token</dt><dd>{integer.format(totals.tokens)}</dd></div>
      {series.map(({ key, name, color }) => <div key={key}>
        <dt><i style={{ backgroundColor: color }} />{name}</dt>
        <dd title={integer.format(totals[key])}>{short(totals[key])}</dd>
      </div>)}
      <div><dt>请求次数</dt><dd>{integer.format(totals.requests)}</dd></div>
    </dl>
    {totals.tokens
      ? <Chart echarts={echarts} options={options} height={182} isDarkMode={dark} />
      : <div className="placeholder">这段时间没有用量记录</div>}
  </LayerCard>;
}

function Sources({ sources }: { sources: Snapshot["sources"] }) {
  const total = sources.reduce((sum, row) => sum + row.tokens, 0);
  return <LayerCard className="panel">
    <div className="panel-title"><h2>应用用量</h2><span>{sources.length} 个应用</span></div>
    <Table className="sources" aria-label="应用用量">
      <Table.Header><Table.Row>
        <Table.Head>应用</Table.Head><Table.Head>Token</Table.Head><Table.Head>占比</Table.Head>
        <Table.Head>请求</Table.Head><Table.Head>回合</Table.Head>
      </Table.Row></Table.Header>
      <Table.Body>{[...sources].sort((a, b) => b.tokens - a.tokens).map(row => {
        const share = total ? row.tokens / total * 100 : 0;
        const name = applications[row.harness] ?? row.harness;
        return <Table.Row key={row.harness}>
          <Table.Cell>{name}</Table.Cell>
          <Table.Cell title={integer.format(row.tokens)}>{short(row.tokens)}</Table.Cell>
          <Table.Cell><div className="share">
            <Meter label={name + " 用量占比"} className="share-meter" trackClassName="h-1.5" showValue={false} value={share} />
            {share > 0 && share < 0.1 ? "<0.1" : share.toFixed(1)}%
          </div></Table.Cell>
          <Table.Cell>{integer.format(row.requests)}</Table.Cell><Table.Cell>{integer.format(row.turns)}</Table.Cell>
        </Table.Row>;
      })}</Table.Body>
    </Table>
    {!sources.length && <div className="placeholder">暂无应用记录</div>}
  </LayerCard>;
}

function Hooks({ hooks, busy, install }: { hooks: Snapshot["hooks"]; busy: string; install: () => void }) {
  const entries = Object.entries(hooks);
  const complete = entries.length > 0 && entries.every(([, value]) => value);
  return <LayerCard className="panel">
    <div className="panel-title">
      <h2>钩子状态</h2>
      <Button size="sm" icon={PlugsConnectedIcon} variant="secondary" disabled={!!busy}
        loading={busy === "install"} onClick={install}>{complete ? "重新安装" : "安装钩子"}</Button>
    </div>
    <ul className="hooks">{entries.map(([name, active]) => <li key={name}>
      {hookLabel(applications, name)}
      <Badge appearance="dot" variant={active ? "success" : "neutral"}>{active ? "已安装" : "未安装"}</Badge>
    </li>)}</ul>
  </LayerCard>;
}

function ActivityLog({ data }: { data: Snapshot }) {
  return <LayerDialog.Root>
    <LayerDialog.Trigger render={<Button title="同步活动" shape="square" variant="secondary" icon={ClockCounterClockwiseIcon} />} />
    <LayerDialog.Content size="lg" closeLabel="关闭">
      <LayerDialog.Title>同步活动</LayerDialog.Title>
      <LayerDialog.Description>{data.targets.length ? data.targets.length + " 个同步服务" : "仅在本机统计"} · 已索引 {integer.format(data.indexed)} 条 · 待同步 {integer.format(data.pending)} 条 · 实时待处理 {integer.format(data.livePending)} 条</LayerDialog.Description>
      <LayerDialog.Body>
        {data.activity.length ? <Table className="events" layout="fixed" aria-label="同步活动记录">
          <colgroup>
            <col className="activity-time" /><col className="activity-kind" /><col />
            <col className="activity-count" /><col className="activity-result" />
          </colgroup>
          <Table.Header sticky><Table.Row>
            <Table.Head>时间</Table.Head><Table.Head>活动</Table.Head><Table.Head>应用与钩子</Table.Head>
            <Table.Head>条数</Table.Head><Table.Head>状态</Table.Head>
          </Table.Row></Table.Header>
          {data.activity.map((item, i) => <Table.Body key={i}>
            <Table.Row>
              <Table.Cell><time>{dateTime.format(item.at * 1000)}</time></Table.Cell>
              <Table.Cell><strong>{kinds[item.kind]}</strong></Table.Cell>
              <Table.Cell>
                {item.sources.length ? item.sources.map(({ harness, event }) =>
                  <div className="activity-source" key={harness + "/" + event}>
                    <span>{applications[harness] ?? harness}</span>
                    {event && <small>{event}</small>}
                  </div>) : <span className="text-kumo-subtle">—</span>}
              </Table.Cell>
              <Table.Cell>
                {integer.format(item.count)}
                {item.duplicates > 0 && <small>重复 {integer.format(item.duplicates)}</small>}
              </Table.Cell>
              <Table.Cell><div className="activity-status">
                {item.status > 0 && <small>HTTP {item.status}</small>}
                <Badge variant={item.error ? "error" : "success"}>{item.error ? "失败" : "成功"}</Badge>
              </div></Table.Cell>
            </Table.Row>
            {item.error && <Table.Row className="activity-error">
              <Table.Cell colSpan={5} className="text-kumo-danger">{item.error}</Table.Cell>
            </Table.Row>}
          </Table.Body>)}
        </Table> : <div className="placeholder">暂无同步活动</div>}
      </LayerDialog.Body>
    </LayerDialog.Content>
  </LayerDialog.Root>;
}

function LoginButton({ reload }: { reload: () => void }) {
  const [open, setOpen] = useState(false);
  const [method, setMethod] = useState("login");
  const [session, setSession] = useState("");
  const [endpoint, setEndpoint] = useState(defaultEndpoint);
  const [credential, setCredential] = useState("");
  const [pending, setPending] = useState("");
  const [error, setError] = useState("");
  const cancelling = pending === "login_cancel";
  useEffect(() => {
    if (!session || !open || cancelling) return;
    let cancelled = false;
    let timer = window.setTimeout(poll, 5000);
    async function poll() {
      try {
        const connected = await invoke<boolean>("login_poll", { id: session });
        if (cancelled) return;
        if (connected) {
          setSession("");
          setOpen(false);
          reload();
        } else {
          timer = window.setTimeout(poll, 5000);
        }
      } catch (e) {
        if (cancelled) return;
        setSession("");
        setError(String(e));
      }
    }
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [session, open, cancelling]);
  async function cancelLogin(close: boolean) {
    setPending("login_cancel");
    setError("");
    try {
      await invoke("login_cancel", { id: session });
      if (close) setOpen(false);
    } catch (e) {
      setError(String(e));
    } finally {
      setSession("");
      setPending("");
    }
  }
  async function connect(command: "login" | "connect" | "import_device") {
    setPending(command);
    setError("");
    try {
      if (command === "login") {
        const { id } = await invoke<Login>("login", { endpoint: endpoint.trim() });
        setSession(id);
        return;
      }
      await invoke(command, command === "connect" ? { endpoint: endpoint.trim(), credential: credential.trim() } : undefined);
      setOpen(false);
      reload();
    } catch (e) {
      setError(String(e));
    } finally {
      setCredential("");
      setPending("");
    }
  }
  return <LayerDialog.Root open={open} dismissDisabled={!!pending} onOpenChange={value => {
    if (!value && session) {
      void cancelLogin(true);
      return;
    }
    setCredential("");
    setEndpoint(defaultEndpoint);
    setSession("");
    setMethod("login");
    setError("");
    setOpen(value);
  }}>
    <LayerDialog.Trigger render={<Button icon={SignInIcon} variant="secondary">登录</Button>} />
    <LayerDialog.Content size="sm" closeLabel="关闭">
      <LayerDialog.Title>登录 TokTaken</LayerDialog.Title>
      <LayerDialog.Description>
        本地统计可离线使用。连接服务后，在项目管理中授权同步。
      </LayerDialog.Description>
      <LayerDialog.Body>
        <div className="form">
          {session ? <div className="login-wait" role="status">
            <Loader aria-label="等待登录" />
            <strong>请在系统浏览器中确认登录</strong>
            <Button variant="secondary" size="sm" disabled={cancelling} loading={cancelling}
              onClick={() => cancelLogin(false)}>取消登录</Button>
          </div> : <>
            <Tabs aria-label="登录方式" tabs={[
              { value: "login", label: "浏览器登录", disabled: !!pending },
              { value: "connect", label: "设备密钥", disabled: !!pending },
            ]} value={method} onValueChange={value => {
              setError("");
              setCredential("");
              setMethod(value);
            }} />
            <form id="device" className="form" onSubmit={event => {
              event.preventDefault();
              if (!pending) void connect(method === "login" ? "login" : "connect");
            }}>
              <Input label="服务地址" type="url" required disabled={!!pending} value={endpoint} onChange={e => setEndpoint(e.target.value)} />
              {method === "connect" &&
                <Input label="设备密钥" type="password" autoComplete="off" required disabled={!!pending} value={credential} onChange={e => setCredential(e.target.value)} />}
            </form>
            <Button variant="secondary" onClick={() => connect("import_device")} disabled={!!pending} loading={pending === "import_device"}>从本机 TokTaken 导入设备</Button>
          </>}
          <ErrorMessage error={error} />
        </div>
      </LayerDialog.Body>
      {!session && <LayerDialog.Actions dismissLabel="取消">
        <LayerDialog.Action type="submit" form="device" loading={pending === method}
          disabled={!!pending || !endpoint.trim() || (method === "connect" && !credential.trim())}>
          {method === "login" ? "在浏览器中登录" : "连接设备"}
        </LayerDialog.Action>
      </LayerDialog.Actions>}
    </LayerDialog.Content>
  </LayerDialog.Root>;
}

function ProjectDialog({ edit, target, close, reload }: { edit: Edit; target?: Target; close: () => void; reload: () => void }) {
  const host = target?.host;
  const { action, project } = edit;
  const [alias, setAlias] = useState(project.alias);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const isAlias = action === "alias";
  const revoke = action === "revoke";
  const title = isAlias ? "编辑本地别名" : revoke ? "撤销项目授权" : "授权项目同步";
  async function save(value: string) {
    setSaving(true);
    setError("");
    try {
      if (isAlias) await invoke("rename_project", { id: project.id, alias: value });
      else await invoke("save_project", { id: project.id, allowed: !revoke, target: target?.name, binding: target?.binding });
      reload();
      close();
    } catch (e) {
      setError(String(e));
      setSaving(false);
    }
  }
  return <LayerDialog.Root open dismissDisabled={saving} onOpenChange={value => { if (!value) close(); }}>
    <LayerDialog.Content size="sm" closeLabel="关闭">
      <LayerDialog.Title>{title}</LayerDialog.Title>
      <LayerDialog.Body>
        <div className="form">
          <div className="path"><strong>{project.alias}</strong><p>{project.path}</p></div>
          {isAlias ? <>
            <form id="alias" onSubmit={event => { event.preventDefault(); void save(alias.trim()); }}>
              <Input label="项目别名" value={alias} required maxLength={64} onChange={e => setAlias(e.target.value)}
                description="别名仅保存在本机，修改后仍使用同一项目编号。" />
            </form>
            <Button variant="secondary" icon={DiceFiveIcon} disabled={saving} onClick={() => save("")}>生成并保存随机别名</Button>
          </> : revoke
            ? <p>停止向 {host} 同步此项目。已经上传的用量会保留在服务端。</p>
            : <p>允许向 <strong>{target?.name} · {host}</strong> 同步此项目的历史和后续用量。服务端使用随机项目编号，真实名称、路径和别名仅保存在本机。</p>}
          <ErrorMessage error={error} />
        </div>
      </LayerDialog.Body>
      <LayerDialog.Actions dismissLabel="取消">
        <LayerDialog.Action type={isAlias ? "submit" : "button"} form={isAlias ? "alias" : undefined}
          variant={revoke ? "destructive" : "primary"} loading={saving}
          onClick={isAlias ? undefined : () => save(project.alias)}
          disabled={saving || (isAlias ? !alias.trim() : !revoke && !host)}>
          {isAlias ? "保存别名" : revoke ? "确认撤销" : "授权并同步"}
        </LayerDialog.Action>
      </LayerDialog.Actions>
    </LayerDialog.Content>
  </LayerDialog.Root>;
}

function Permissions({ target, projects, reload }: { target: Target; projects: Project[]; reload: () => void }) {
  const [choice, setChoice] = useState<"once" | "always" | "revoke" | "stop">();
  const allow = choice === "once" || choice === "always";
  const host = target.name + " · " + target.host;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const count = projects.filter(p => p.allowed).length;
  async function save() {
    setBusy(true);
    setError("");
    try {
      if (choice === "stop") await invoke("stop_default", { target: target.name, binding: target.binding });
      else await invoke("set_all", { allowed: allow, target: target.name, binding: target.binding, remember: choice === "always" });
      reload();
      setChoice(undefined);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  return <div className="bulk">
    <Switch label="默认允许全部上传" checked={target.autoAllow} disabled={busy}
      onCheckedChange={enabled => setChoice(enabled ? "always" : "stop")} />
    <span>已授权 {count} / {projects.length}</span>
    <Button variant="secondary" size="sm" disabled={!count && !target.autoAllow} onClick={() => setChoice("revoke")}>全部撤销</Button>
    <Button variant="secondary" size="sm" disabled={count === projects.length} onClick={() => setChoice("once")}>全部允许</Button>
    <LayerDialog.Root open={choice !== undefined} dismissDisabled={busy} onOpenChange={value => {
      if (!value) { setChoice(undefined); setError(""); }
    }}>
      <LayerDialog.Content size="sm" closeLabel="关闭">
        <LayerDialog.Title>{choice === "always" ? "默认允许所有项目上传？" : choice === "stop" ? "关闭新项目自动授权？" :
          allow ? "允许全部已识别项目同步？" : "撤销全部项目授权？"}</LayerDialog.Title>
        <LayerDialog.Body>
          <div className="form">
            {allow ? <>
              <p>允许向 <strong>{host}</strong> 上传全部 {projects.length} 个现有项目的历史和后续用量，包含搜索结果以外的项目。</p>
              {choice === "always" && <strong>今后识别到的新项目也将自动上传，可随时单独撤销授权。</strong>}
              <p>服务端只接收随机项目编号和用量。项目路径、别名及无法确定归属的用量仅保存在本机。</p>
            </> : choice === "stop" ? <p>新项目将默认仅在本机统计，已有授权保持不变。</p>
              : <p>全部项目将停止向 {host} 同步，同时关闭自动授权。已经上传的用量会保留在服务端。</p>}
            <ErrorMessage error={error} />
          </div>
        </LayerDialog.Body>
        <LayerDialog.Actions dismissLabel="取消">
          <LayerDialog.Action variant={allow ? "primary" : "destructive"} loading={busy} disabled={busy || (allow && !host)} onClick={save}>
            {choice === "always" ? "允许现有和新项目" : choice === "stop" ? "关闭自动授权" : allow ? "全部允许并同步" : "确认全部撤销"}
          </LayerDialog.Action>
        </LayerDialog.Actions>
      </LayerDialog.Content>
    </LayerDialog.Root>
  </div>;
}

function Projects({ targets, revision, reload }: { targets: Target[]; revision: number; reload: () => void }) {
  const [selected, setSelected] = useState("default");
  const target = targets.find(item => item.name === selected) ?? targets[0];
  const name = target?.name ?? "default";
  const [query, setQuery] = useState("");
  const [edit, setEdit] = useState<Edit>();
  useEffect(() => setEdit(undefined), [target?.binding]);
  const { data, error } = usePoll(() => invoke<Project[]>("projects", { target: name }), target?.binding ?? "projects", revision);
  const search = query.trim().toLowerCase();
  const list = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => { list.current?.scrollTo(0, 0); }, [search, target?.binding]);
  const rows = data?.filter(p => p.path.toLowerCase().includes(search) || p.alias.toLowerCase().includes(search));
  return <>
    <div className="heading">
      <h1>项目管理</h1>
      {targets.length > 1 && <Select aria-label="授权目标" value={name} onValueChange={n => n && setSelected(n)}
        items={targets.map(t => ({ value: t.name, label: t.name + " · " + t.host }))} />}
      <Input type="search" aria-label="搜索项目" placeholder="搜索项目名称、路径或别名" value={query} onChange={e => setQuery(e.target.value)} className="search" />
    </div>
    <ErrorMessage error={error} />
    <LayerCard className="panel project-panel">
      <div className="panel-title permissions">
        <div className="privacy"><ShieldCheckIcon size={17} />{target ? target.host : "登录后可授权项目同步"}</div>
        {data && target && <Permissions key={target.binding} target={target} projects={data} reload={reload} />}
      </div>
      <div className="project-list" ref={list} role="region" aria-label="项目列表" tabIndex={0}>
        <Table layout="fixed" className="projects" aria-label="项目同步授权">
          <Table.Header sticky><Table.Row>
            <Table.Head>本地别名与项目路径</Table.Head><Table.Head>总 Token</Table.Head>
            <Table.Head>回合</Table.Head><Table.Head>同步权限</Table.Head><Table.Head>操作</Table.Head>
          </Table.Row></Table.Header>
          <Table.Body>{rows?.map(p => <Table.Row key={p.id}>
            <Table.Cell>
              <div className="alias"><strong>{p.alias}</strong>
                <Button title="编辑别名" shape="square" size="sm" icon={PencilSimpleIcon} variant="ghost" onClick={() => setEdit({ project: p, action: "alias" })} />
              </div>
              <div className="project-path" title={p.path}>{p.path}</div>
            </Table.Cell>
            <Table.Cell title={integer.format(p.tokens)}>{short(p.tokens)}</Table.Cell><Table.Cell>{integer.format(p.turns)}</Table.Cell>
            <Table.Cell><Badge appearance="dot" variant={p.allowed ? "success" : "neutral"}>{p.allowed ? "已授权" : "仅本机"}</Badge></Table.Cell>
            <Table.Cell><Button variant="secondary" size="sm" disabled={!target}
              onClick={() => setEdit({ project: p, action: p.allowed ? "revoke" : "allow" })}>{p.allowed ? "撤销授权" : "授权同步"}</Button></Table.Cell>
          </Table.Row>)}</Table.Body>
        </Table>
        {!data && !error && <Loading />}
        {rows?.length === 0 && <div className="placeholder">{search ? "没有匹配的项目" : "暂无本地项目记录"}</div>}
      </div>
    </LayerCard>
    {edit && <ProjectDialog edit={edit} target={target} close={() => setEdit(undefined)} reload={reload} />}
  </>;
}

function App() {
  const dark = useMode();
  const [page, setPage] = useState("overview");
  const [period, setPeriod] = useState("14");
  const [revision, setRevision] = useState(0);
  const [busy, setBusy] = useState("");
  const [message, setMessage] = useState("");
  const [failure, setFailure] = useState("");
  const { data, error } = usePoll(() => invoke<Snapshot>("snapshot", { days: Number(period) }), period, revision);
  const reload = () => setRevision(n => n + 1);
  useEffect(() => {
    if (!message) return;
    const id = window.setTimeout(() => setMessage(""), 4200);
    return () => window.clearTimeout(id);
  }, [message]);
  async function run(command: "sync" | "install") {
    setMessage("");
    setFailure("");
    setBusy(command);
    try {
      await invoke(command);
      setMessage(command === "install" ? "钩子安装完成" : "本地扫描完成");
    } catch (e) {
      setFailure(String(e));
    } finally {
      reload();
      setBusy("");
    }
  }
  const failed = data?.activity.find(item => item.kind !== "hook")?.error;
  const connected = data?.targets.some(t => t.enabled);
  const service = !connected ? "本地模式" : data?.paused ? "同步已暂停" : failed ? "同步异常" :
    data && data.targets.length > 1 ? data.targets.length + " 个服务" : data?.targets[0]?.host;
  return <>
    <header className="toolbar" onMouseDown={event => {
      const target = event.target;
      if (event.button !== 0 || !(target instanceof Element) || !event.currentTarget.contains(target)) return;
      if (target.closest("button, [role=tablist], .window-buttons")) return;
      const appWindow = getCurrentWindow();
      const move = event.detail === 2 ? appWindow.toggleMaximize() : appWindow.startDragging();
      void move.catch(e => setFailure(String(e)));
    }}>
      <div className="brand"><ChartBarIcon size={27} weight="fill" />TokTakenWin</div>
      <Tabs variant="underline" tabs={pages} value={page} onValueChange={setPage} aria-label="页面" />
      <div className="controls">
        {data && <>
          <span className="service" title={service}>
            <Badge appearance="dot" variant={error || (connected && failed) ? "warning" : connected && !data.paused ? "success" : "neutral"}>
              {error ? "读取失败" : service}
            </Badge>
          </span>
          <ActivityLog data={data} />
          {!data.host && <LoginButton reload={reload} />}
        </>}
        <Preferences />
        <Button variant="primary" disabled={!data || !!busy} loading={busy === "sync"} icon={ArrowsClockwiseIcon} onClick={() => run("sync")}>
          {busy === "sync" ? "更新中" : "更新用量"}
        </Button>
      </div>
      <WindowButtons report={setFailure} />
    </header>
    <main>
      <ErrorMessage error={error || failure} />
      {message && <Banner variant="secondary" role="status" size="sm" description={message} />}
      {!data && !error && <Loading />}
      {data && <>
        {page === "projects" ? <Projects targets={data.targets} revision={revision} reload={reload} />
          : page === "manage" ? <Management data={data} applications={applications} reload={reload} /> : <>
          <div className="heading">
            <h1>本地用量</h1>
            <span>{connected && !data.paused ? "仅同步已授权项目" : "按日统计"}</span>
            <Tabs tabs={periods} value={period} onValueChange={setPeriod} aria-label="统计时段" />
          </div>
          <Trend snapshot={data} days={Number(period)} dark={dark} />
          <div className="panels">
            <Sources sources={data.sources} />
            <Hooks hooks={data.hooks} busy={busy} install={() => run("install")} />
          </div>
        </>}
      </>}
    </main>
  </>;
}

createRoot(document.getElementById("root")!).render(<App />);
