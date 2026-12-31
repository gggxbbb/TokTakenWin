import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Button } from "@cloudflare/kumo/components/button";
import { LayerDialog } from "@cloudflare/kumo/components/layer-dialog";
import { Loader } from "@cloudflare/kumo/components/loader";
import {
  ArrowsClockwiseIcon, CloudArrowUpIcon, CloudCheckIcon, CloudWarningIcon, DatabaseIcon,
  DesktopIcon, PauseCircleIcon, PlugsConnectedIcon, WarningCircleIcon,
} from "@phosphor-icons/react";
import { ActivityLog } from "./activity";
import { dateTime, integer, type Names, type Snapshot } from "./model";

type Props = {
  data?: Snapshot; names: Names; message: string; error: string; busy: boolean;
  reload: () => void; open: (section: string) => void;
};

function ImportFailure({ reason, retry }: { reason: string; retry: () => void }) {
  return <div className="status-error">
    <LayerDialog.Root>
      <LayerDialog.Trigger render={<Button size="sm" variant="ghost" icon={<WarningCircleIcon size={16} weight="fill" />}>
        历史导入未完成
      </Button>} />
      <LayerDialog.Content size="sm" closeLabel="关闭">
        <LayerDialog.Title>历史导入未完成</LayerDialog.Title>
        <LayerDialog.Body><p className="error-details">{reason}</p></LayerDialog.Body>
        <LayerDialog.Actions dismissLabel="关闭">
          <LayerDialog.Action onClick={retry}>重新导入</LayerDialog.Action>
        </LayerDialog.Actions>
      </LayerDialog.Content>
    </LayerDialog.Root>
    <Button variant="ghost" size="sm" icon={<ArrowsClockwiseIcon size={14} />} onClick={retry}>重试</Button>
  </div>;
}

function ImportStatus({ data, names, busy, message, error, reload }: Props) {
  const [retrying, setRetrying] = useState(false);
  const [problem, setProblem] = useState("");
  const scan = data?.scan;
  async function retry() {
    setRetrying(true);
    setProblem("");
    try {
      const pending = invoke("retry_scan");
      reload();
      await pending;
    } catch (e) { setProblem(String(e)); }
    finally { setRetrying(false); reload(); }
  }
  if (error) return <Button size="sm" variant="ghost" onClick={reload} icon={<WarningCircleIcon size={16} />}>读取失败，重试</Button>;
  if (retrying || scan?.phase === "running" || !data || (!scan && data.welcome)) {
    return <div className="status-progress" role="status">
      <Loader aria-label="正在导入历史用量" />
      <span>{scan?.phase === "running"
        ? "正在读取 " + (names[scan.app] ?? scan.app) + " · 已导入 " + integer.format(scan.added) + " 条"
        : "正在准备历史导入"}</span>
    </div>;
  }
  if (scan?.phase === "failed") {
    return <ImportFailure retry={retry} reason={problem || scan.error || "请检查应用数据目录。"} />;
  }
  const count = data.indexed ? "已索引 " + integer.format(data.indexed) + " 条" : "暂无历史记录";
  const text = busy ? "正在更新用量" : message || (data.welcome && scan ? "导入完成 · " + count : count);
  return <div className="status-progress" role="status" title={scan ? "上次导入 " + dateTime.format(scan.at * 1000) : text}>
    {busy ? <Loader aria-label="正在更新" /> : <DatabaseIcon size={15} />}
    <span>{text}</span>
  </div>;
}

function SyncState({ data, open }: { data: Snapshot; open: Props["open"] }) {
  const active = data.targets.filter(t => t.enabled);
  const limited = active.some(t => t.retryAt > data.now);
  const failed = active.some(t => t.failed || data.activity.find(a => a.target === t.name &&
    (a.kind === "history" || a.kind === "realtime"))?.error);
  const connected = active.length > 0 && !data.paused;
  const name = active.length === 1 ? active[0].host : active.length + " 个服务";
  const Icon = data.paused ? PauseCircleIcon : !active.length ? DesktopIcon :
    failed || limited ? CloudWarningIcon : CloudCheckIcon;
  const service = data.paused ? "同步已暂停" : !active.length ? "本地模式" : limited ? "等待重试" :
    failed ? "同步异常" : name;
  const variant = connected ? (failed || limited ? "status-attention" : "status-ok") : "";
  const pending = data.pending + data.livePending;
  return <>
    <Button title={active.length ? active.map(t => t.name + " · " + t.host).join("\n") : "管理同步服务"}
      className={"status-service " + variant} size="sm" variant="ghost" onClick={() => open("services")}>
      <Icon size={16} /><span>{service}</span>
    </Button>
    {!!data.targets.length && <Button size="sm" variant="ghost" onClick={() => open("history")}
      title={"历史 " + integer.format(data.pending) + " 条 · 实时 " + integer.format(data.livePending) + " 条"}
      icon={<CloudArrowUpIcon size={15} />}>
      待同步 {integer.format(pending)} 条
    </Button>}
  </>;
}

export function StatusBar(props: Props) {
  const { data, open, names } = props;
  const count = data ? Object.values(data.hooks).filter(Boolean).length : 0;
  const codex = data?.hookDetails.codex;
  const pending = data?.hooks.codex && codex?.trust
    ? Object.keys(codex.trust).filter(event => !codex.seen[event]).length : 0;
  const issues = Object.keys(data?.hookErrors ?? {}).length;
  return <footer className="status-bar" aria-label="状态栏">
    <div className="status-left"><ImportStatus {...props} /></div>
    {data && <>
      <Button size="sm" variant="ghost" title="管理应用钩子" onClick={() => open("hooks")}
        className={issues ? "status-attention" : ""} icon={<PlugsConnectedIcon size={15} />}>
        {issues ? "钩子配置异常 " + issues + " 项" : pending ? "Codex 钩子待确认 " + pending + " 项" :
          count ? count + " 个应用已配置钩子" : "配置应用钩子"}
      </Button>
      <span className="status-divider" />
      <SyncState data={data} open={open} />
      <span className="status-divider" />
      <ActivityLog data={data} names={names} />
    </>}
  </footer>;
}
