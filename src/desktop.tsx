import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Button } from "@cloudflare/kumo/components/button";
import { LayerDialog } from "@cloudflare/kumo/components/layer-dialog";
import { Loader } from "@cloudflare/kumo/components/loader";
import { Switch } from "@cloudflare/kumo/components/switch";
import { CopySimpleIcon, GearIcon, MinusIcon, SquareIcon, XIcon } from "@phosphor-icons/react";
import { ErrorMessage } from "./common";

type Settings = { autostart: boolean; version: string };
type Release = { version: string; notes: string };
const colorMode = window.matchMedia("(prefers-color-scheme: dark)");

export function useMode() {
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

export function WindowButtons({ report }: { report: (message: string) => void }) {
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

export function Preferences() {
  const [settings, setSettings] = useState<Settings>();
  const [release, setRelease] = useState<Release | null>();
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  async function execute(action: "settings" | "autostart" | "check_update" | "apply_update", enabled = false) {
    setBusy(action);
    setError("");
    try {
      if (action === "settings") setSettings(await invoke<Settings>("settings"));
      else if (action === "autostart") {
        await invoke("autostart", { enabled });
        setSettings(current => current && { ...current, autostart: enabled });
      } else if (action === "check_update") {
        setRelease(undefined);
        setRelease(await invoke<Release | null>("check_update"));
      } else if (release) await invoke("apply_update", { version: release.version });
    } catch (e) {
      setError(String(e));
    } finally { setBusy(""); }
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
