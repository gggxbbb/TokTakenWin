import { useEffect, useState } from "react";
import { Banner } from "@cloudflare/kumo/components/banner";
import { Loader } from "@cloudflare/kumo/components/loader";

export function usePoll<T>(load: () => Promise<T>, key: string, revision: number, interval?: (data: T) => number) {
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
      let delay = 5000;
      try {
        const data = await load();
        if (!stopped) {
          setResult({ key, data });
          setError("");
          if (interval) delay = interval(data);
        }
      } catch (e) {
        if (!stopped) setError(String(e));
      } finally {
        loading = false;
        if (!stopped && !document.hidden) timer = window.setTimeout(refresh, delay);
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
  return { data: result?.key === key ? result.data : undefined, latest: result?.data, error };
}

export function Loading() {
  return <div className="placeholder"><Loader aria-label="正在读取本地用量" /></div>;
}

export function ErrorMessage({ error }: { error?: string | null }) {
  return error ? <Banner role="alert" variant="error" size="sm" description={error} /> : null;
}
