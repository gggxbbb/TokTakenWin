import { invoke } from "@tauri-apps/api/core";

export type Application = { id: string; name: string; hook: string | null; history: string };
export type Target = {
  name: string; host: string; apiUrl: string; binding: string; enabled: boolean;
  timeoutMs: number; autoAllow: boolean; pending: number; livePending: number; failed: number; history: number;
  retryAt: number;
};
export type Activity = {
  at: number; kind: "history" | "realtime" | "hook" | "background" | "index"; count: number;
  duplicates: number; status: number; error: string | null; target: string | null;
  sources: { harness: string; event: string | null }[];
};
type Usage = { input: number; output: number; cache: number; tokens: number; requests: number; turns: number };
type HookInfo = {
  owned: boolean; disabled?: boolean; seen: Record<string, number>;
  trust?: Record<string, "disabled" | "trust" | "pending">;
};
type Progress = { phase: "running" | "done" | "failed"; app: string; added: number; error: string | null; at: number };
export type Snapshot = {
  host: string; now: number; pending: number; livePending: number; indexed: number; history: number;
  targets: Target[]; paused: boolean; debug: boolean; apps: Application[];
  hooks: Record<string, boolean>; hookErrors: Record<string, string>; hookDetails: Record<string, HookInfo>;
  daily: (Usage & { date: string })[]; sources: (Usage & { harness: string })[]; activity: Activity[];
  welcome: boolean; scan: Progress | null; localOnly: number;
};
export type Names = Record<string, string>;
export type HookAction = "install" | "update" | "uninstall";
type Device = { apiUrl: string; deviceKey?: string; timeoutMs: number };
type Service =
  | { op: "add" | "set"; name: string; device: Device }
  | { op: "enable" | "disable" | "remove" | "import"; name: string };
export type HistoryRequest = {
  op: "index" | "sync"; harness: string; since?: string; dataDir?: string; session?: string;
  upstream?: string; binding?: string; includeLocal: boolean; includeReported: boolean;
  concurrency: number; dryRun: boolean;
};
export type Operation =
  | HistoryRequest
  | { op: HookAction; harness: string; dir?: string; force?: boolean }
  | { op: "upstream"; action: Service }
  | { op: "config"; action: { op: "set"; disabled?: boolean; debug?: boolean } }
  | { op: "doctor"; repair: boolean; upstream?: string }
  | { op: "status"; offline?: boolean }
  | { op: "flush"; max?: number; upstream?: string };

export const manage = <T,>(operation: Operation) => invoke<T>("manage", { operation });
export const hookLabel = (names: Names, host: string) =>
  host === "antigravity-cli" ? names.antigravity : names[host] ?? host;
export const integer = new Intl.NumberFormat("zh-CN");
export const compact = new Intl.NumberFormat("en-US", { notation: "compact", maximumFractionDigits: 2 });
export const short = (n: number) => n >= 10000 ? compact.format(n) : integer.format(n);
export const dateTime = new Intl.DateTimeFormat("zh-CN", {
  month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false,
});
export const defaultEndpoint = "https://token.nullatom.com";
