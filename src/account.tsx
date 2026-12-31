import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Button } from "@cloudflare/kumo/components/button";
import { Input } from "@cloudflare/kumo/components/input";
import { LayerDialog } from "@cloudflare/kumo/components/layer-dialog";
import { Loader } from "@cloudflare/kumo/components/loader";
import { Tabs } from "@cloudflare/kumo/components/tabs";
import { SignInIcon } from "@phosphor-icons/react";
import { ErrorMessage } from "./common";
import { defaultEndpoint } from "./model";

export function LoginButton({ reload }: { reload: () => void }) {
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
        } else timer = window.setTimeout(poll, 5000);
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
        const { id } = await invoke<{ id: string }>("login", { endpoint: endpoint.trim() });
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
    if (!value && session) { void cancelLogin(true); return; }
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
      <LayerDialog.Description>登录后仍然仅在本机统计。请在项目管理中选择允许同步的项目。</LayerDialog.Description>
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
