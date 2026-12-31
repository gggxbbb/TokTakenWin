import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Button } from "@cloudflare/kumo/components/button";
import { LayerCard } from "@cloudflare/kumo/components/layer-card";
import { ChartBarIcon, XIcon } from "@phosphor-icons/react";
import { ErrorMessage } from "./common";
import type { Snapshot } from "./model";

type Props = { data: Snapshot; reload: () => void; open: () => void };

export function Welcome({ data, reload, open }: Props) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  async function dismiss(hooks = false) {
    setBusy(true);
    try {
      await invoke("dismiss_welcome");
      if (hooks) open();
      reload();
    } catch (e) { setError(String(e)); setBusy(false); }
  }
  if (!data.welcome) return null;
  return <LayerCard className="welcome" aria-label="首次使用">
    <div className="welcome-title">
      <ChartBarIcon size={27} weight="fill" />
      <h2>欢迎使用 TokTakenWin</h2>
      <Button variant="ghost" size="sm" shape="square" title="跳过引导" icon={XIcon} disabled={busy} onClick={() => dismiss()} />
    </div>
    <div className="welcome-content">
      <div>
        <h3>先在本机统计</h3>
        <p>历史用量自动导入。启用应用钩子后，新用量会实时计入。关闭窗口后可从系统托盘打开。</p>
      </div>
      <div>
        <h3>按需同步到 TokTaken</h3>
        <p>登录后在项目管理中授权。“全部允许”仅限现有项目，“默认允许全部上传”也包含新项目。项目名和路径仅保存在本机。</p>
      </div>
    </div>
    <ErrorMessage error={error} />
    <div className="welcome-actions">
      <Button variant="primary" disabled={busy} onClick={() => dismiss()}>开始使用</Button>
      <Button variant="secondary" disabled={busy} onClick={() => dismiss(true)}>查看钩子</Button>
    </div>
  </LayerCard>;
}
