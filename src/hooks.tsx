import { Badge } from "@cloudflare/kumo/components/badge";
import { Button } from "@cloudflare/kumo/components/button";
import { LayerCard } from "@cloudflare/kumo/components/layer-card";
import { PlugsConnectedIcon } from "@phosphor-icons/react";
import { ErrorMessage } from "./common";
import { dateTime, hookLabel, type Names, type Snapshot } from "./model";

const trustLabels = { trust: "等待信任", pending: "待确认", disabled: "已停用" };

export function HookStatus({ data, id }: { data: Snapshot; id: string }) {
  const details = data.hookDetails[id];
  if (data.hookErrors[id]) return <Badge variant="error" appearance="dot">配置异常</Badge>;
  if (details?.disabled) return <Badge variant="warning" appearance="dot">已停用</Badge>;
  if (!data.hooks[id]) return <Badge variant="neutral" appearance="dot">{details?.owned ? "需要修复" : "未安装"}</Badge>;
  const seen = Object.keys(details.seen);
  const missing = Object.entries(details.trust ?? {}).filter(([event]) => !seen.includes(event));
  if (missing.some(([, state]) => state === "disabled")) return <Badge variant="warning" appearance="dot">部分停用</Badge>;
  if (missing.some(([, state]) => state === "trust")) return <Badge variant="warning" appearance="dot">等待信任</Badge>;
  if (seen.length) return <Badge variant="success" appearance="dot">已收到回调</Badge>;
  return <Badge variant="neutral" appearance="dot">{id === "codex" ? "待确认" : "已写入配置"}</Badge>;
}

export function CodexTrust({ data }: { data: Snapshot }) {
  const info = data.hookDetails.codex;
  if (!data.hooks.codex || !info?.trust) return null;
  const events = Object.entries(info.trust);
  const pending = events.some(([event]) => !info.seen[event]);
  return <LayerCard className="panel trust-panel">
    <div className="panel-title"><h2>Codex 钩子</h2><span>已写入配置</span></div>
    <div className="section">
      {pending && <p>在 Codex 的「设置 → 钩子 → 用户配置」中核对下列 TokTakenWin 命令。逐项信任后打开新会话，触发相应事件即可确认。</p>}
      <ul className="trust-events">
        {events.map(([event, state]) => <li key={event}>
          <strong>{event}</strong>
          {info.seen[event] ? <span title={dateTime.format(info.seen[event] * 1000)}>
            <Badge variant="success" appearance="dot">已收到回调</Badge>
          </span> : <Badge variant={state === "pending" ? "neutral" : "warning"} appearance="dot">{trustLabels[state]}</Badge>}
        </li>)}
      </ul>
    </div>
  </LayerCard>;
}

export function Hooks({ data, names, open }: { data: Snapshot; names: Names; open: () => void }) {
  const hosts = Object.keys(data.hooks);
  const codex = data.hookDetails.codex;
  const prompt = codex?.trust && Object.keys(codex.trust).some(event => !codex.seen[event]);
  return <LayerCard className="panel">
    <div className="panel-title">
      <h2>钩子状态</h2>
      <Button size="sm" icon={PlugsConnectedIcon} variant="secondary" onClick={open}>管理钩子</Button>
    </div>
    <ErrorMessage error={data.hookErrors.settings} />
    <ul className="hooks">{hosts.map(id => <li key={id}>
      {hookLabel(names, id)} <HookStatus id={id} data={data} />
    </li>)}</ul>
    {!hosts.length && !data.hookErrors.settings && <p className="hook-tip">尚未检测到应用，可以手动选择配置目录。</p>}
    {prompt && <p className="hook-tip">在 Codex 中逐项核对钩子信任状态，再打开新会话。
      <Button variant="ghost" size="sm" onClick={open}>查看四条命令</Button>
    </p>}
  </LayerCard>;
}
