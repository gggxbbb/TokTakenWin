import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Badge } from "@cloudflare/kumo/components/badge";
import { Button } from "@cloudflare/kumo/components/button";
import { Input } from "@cloudflare/kumo/components/input";
import { LayerCard } from "@cloudflare/kumo/components/layer-card";
import { LayerDialog } from "@cloudflare/kumo/components/layer-dialog";
import { Select } from "@cloudflare/kumo/components/select";
import { Switch } from "@cloudflare/kumo/components/switch";
import { Table } from "@cloudflare/kumo/components/table";
import { DiceFiveIcon, PencilSimpleIcon, ShieldCheckIcon } from "@phosphor-icons/react";
import { ErrorMessage, Loading, usePoll } from "./common";
import { integer, short, type Target } from "./model";

type Project = { id: string; path: string; alias: string; allowed: boolean; turns: number; tokens: number };
type Edit = { project: Project; action: "alias" | "allow" | "revoke" };
type Controls = { target: Target; projects: Project[]; reload: () => void };

function ProjectDialog({ edit, target, close, reload }: { edit: Edit; target?: Target; close: () => void; reload: () => void }) {
  const { action, project } = edit;
  const [alias, setAlias] = useState(project.alias);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const isAlias = action === "alias";
  const revoke = action === "revoke";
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
      <LayerDialog.Title>{isAlias ? "编辑本地别名" : revoke ? "撤销项目授权" : "授权项目同步"}</LayerDialog.Title>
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
            ? <p>停止向 {target?.host} 同步此项目。已经上传的用量会保留在服务端。</p>
            : <p>允许向 <strong>{target?.name} · {target?.host}</strong> 同步此项目的历史和后续用量。服务端使用随机项目编号。路径、别名和标记为仅本机的记录留在本机。</p>}
          <ErrorMessage error={error} />
        </div>
      </LayerDialog.Body>
      <LayerDialog.Actions dismissLabel="取消">
        <LayerDialog.Action type={isAlias ? "submit" : "button"} form={isAlias ? "alias" : undefined}
          variant={revoke ? "destructive" : "primary"} loading={saving} onClick={isAlias ? undefined : () => save(project.alias)}
          disabled={saving || (isAlias ? !alias.trim() : !target)}>
          {isAlias ? "保存别名" : revoke ? "确认撤销" : "授权并同步"}
        </LayerDialog.Action>
      </LayerDialog.Actions>
    </LayerDialog.Content>
  </LayerDialog.Root>;
}

const choices = {
  once: ["允许全部已识别项目同步？", "全部允许并同步"],
  always: ["默认允许所有项目上传？", "允许现有和新项目"],
  revoke: ["撤销全部项目授权？", "确认全部撤销"],
  stop: ["关闭新项目自动授权？", "关闭自动授权"],
};

function Permissions({ target, projects, reload }: Controls) {
  const [choice, setChoice] = useState<keyof typeof choices>();
  const allow = choice === "once" || choice === "always";
  const host = target.name + " · " + target.host;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const count = projects.filter(p => p.allowed).length;
  async function save() {
    setBusy(true);
    setError("");
    const device = { target: target.name, binding: target.binding };
    try {
      if (choice === "stop") await invoke("stop_default", device);
      else await invoke("set_all", { ...device, allowed: allow, remember: choice === "always" });
      reload();
      setChoice(undefined);
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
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
        <LayerDialog.Title>{choice && choices[choice][0]}</LayerDialog.Title>
        <LayerDialog.Body>
          <div className="form">
            {allow ? <>
              <p>允许向 <strong>{host}</strong> 上传全部 {projects.length} 个现有项目的历史和后续用量，包含搜索结果以外的项目。</p>
              {choice === "always" && <strong>今后识别到的新项目也将自动上传，可随时单独撤销授权。</strong>}
              <p>服务端只接收随机项目编号和用量。项目路径、别名、归属不明和仅本机的记录留在本机。</p>
            </> : choice === "stop" ? <p>新项目将默认仅在本机统计，已有授权保持不变。</p>
              : <p>全部项目将停止向 {host} 同步，同时关闭自动授权。已经上传的用量会保留在服务端。</p>}
            <ErrorMessage error={error} />
          </div>
        </LayerDialog.Body>
        <LayerDialog.Actions dismissLabel="取消">
          <LayerDialog.Action variant={allow ? "primary" : "destructive"} loading={busy} disabled={busy} onClick={save}>
            {choice && choices[choice][1]}
          </LayerDialog.Action>
        </LayerDialog.Actions>
      </LayerDialog.Content>
    </LayerDialog.Root>
  </div>;
}

export function Projects({ targets, revision, reload }: { targets: Target[]; revision: number; reload: () => void }) {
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
