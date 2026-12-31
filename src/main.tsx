import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Button } from "@cloudflare/kumo/components/button";
import { Tabs } from "@cloudflare/kumo/components/tabs";
import { ArrowsClockwiseIcon, ChartBarIcon } from "@phosphor-icons/react";
import { LoginButton } from "./account";
import { ErrorMessage, Loading, usePoll } from "./common";
import { Preferences, useMode, WindowButtons } from "./desktop";
import { StatusBar } from "./status-bar";
import { Management } from "./management";
import type { Snapshot } from "./model";
import { Overview } from "./overview";
import { Projects } from "./projects";
import "./style.css";

const pages = [{ value: "overview", label: "用量概览" }, { value: "projects", label: "项目管理" },
  { value: "manage", label: "同步与工具" }];

function App() {
  const dark = useMode();
  const [page, setPage] = useState("overview");
  const [tab, setTab] = useState("services");
  const [period, setPeriod] = useState("14");
  const [revision, setRevision] = useState(0);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const [failure, setFailure] = useState("");
  const { data, latest, error } = usePoll(() => invoke<Snapshot>("snapshot", { days: Number(period) }),
    period, revision, state => (!state.scan && state.welcome) || state.scan?.phase === "running" || busy ? 750 : 5000);
  const reload = () => setRevision(n => n + 1);
  const names = Object.fromEntries(latest?.apps.map(app => [app.id, app.name]) ?? []);
  const scanning = busy || latest?.scan?.phase === "running";
  useEffect(() => {
    if (!message) return;
    const id = window.setTimeout(() => setMessage(""), 4200);
    return () => window.clearTimeout(id);
  }, [message]);
  async function refresh() {
    setMessage("");
    setFailure("");
    setBusy(true);
    try {
      const pending = invoke<{ added: number; confirmed: number }>("sync");
      reload();
      const stats = await pending;
      setMessage("本机新增 " + stats.added + " 条" + (stats.confirmed ? " · 服务端确认 " + stats.confirmed + " 条" : ""));
    } catch (e) { setFailure(String(e)); }
    finally { reload(); setBusy(false); }
  }
  function openTools(section: string) {
    setTab(section);
    setPage("manage");
  }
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
        {latest && !latest.host && <LoginButton reload={reload} />}
        <Preferences />
        <Button variant="primary" disabled={!data || scanning} loading={scanning} icon={ArrowsClockwiseIcon} onClick={refresh}>
          {scanning ? "更新中" : "更新用量"}
        </Button>
      </div>
      <WindowButtons report={setFailure} />
    </header>
    <main key={page} className={page + "-page"}>
      <ErrorMessage error={error || (data?.scan?.phase === "failed" ? "" : failure)} />
      {!data && !error && <Loading />}
      {data && <>
        {page === "projects" ? <Projects targets={data.targets} revision={revision} reload={reload} />
          : page === "manage" ? <Management data={data} applications={names} reload={reload} tab={tab} setTab={setTab} />
          : <Overview data={data} names={names} period={period} setPeriod={setPeriod} dark={dark} openHooks={() => openTools("hooks")} reload={reload} />}
      </>}
    </main>
    <StatusBar data={latest} names={names} reload={reload} open={openTools} busy={busy} message={message} error={error} />
  </>;
}

createRoot(document.getElementById("root")!).render(<App />);
