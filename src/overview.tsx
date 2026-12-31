import { useMemo } from "react";
import { Chart, ChartPalette, type KumoChartOption } from "@cloudflare/kumo/components/chart";
import { LayerCard } from "@cloudflare/kumo/components/layer-card";
import { Meter } from "@cloudflare/kumo/components/meter";
import { Table } from "@cloudflare/kumo/components/table";
import { Tabs } from "@cloudflare/kumo/components/tabs";
import * as echarts from "echarts/core";
import { BarChart } from "echarts/charts";
import { GridComponent, TooltipComponent } from "echarts/components";
import { CanvasRenderer } from "echarts/renderers";
import { compact, integer, short, type Names, type Snapshot } from "./model";
import { Hooks } from "./hooks";
import { Welcome } from "./first-run";

echarts.use([BarChart, GridComponent, TooltipComponent, CanvasRenderer]);
const periods = [7, 14, 30].map(days => ({ value: String(days), label: days + " 天" }));
const calendar = new Intl.DateTimeFormat("sv-SE", { year: "numeric", month: "2-digit", day: "2-digit" });

function Trend({ data, days, dark }: { data: Snapshot; days: number; dark: boolean }) {
  const end = calendar.format(data.now * 1000);
  const totals = { tokens: 0, input: 0, output: 0, cache: 0, requests: 0 };
  for (const row of data.daily) {
    for (const key of Object.keys(totals) as (keyof typeof totals)[]) totals[key] += row[key];
  }
  const series = useMemo(() => [
    { key: "input", name: "输入", color: ChartPalette.categorical(0, dark) },
    { key: "output", name: "输出", color: ChartPalette.categorical(2, dark) },
    { key: "cache", name: "缓存", color: ChartPalette.categorical(1, dark) },
  ] as const, [dark]);
  const options = useMemo<KumoChartOption>(() => {
    const byDate = new Map(data.daily.map(row => [row.date, row]));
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
  }, [days, dark, end, series, data.daily]);
  const empty = data.scan?.phase === "running" ? "正在导入历史用量" : data.scan?.phase === "failed"
    ? "部分历史用量尚未导入" : data.indexed ? "这段时间没有用量记录" : "暂无历史记录，使用应用后即可查看用量";
  return <LayerCard className="trend">
    <dl className="metrics">
      <div><dt>总 Token</dt><dd>{integer.format(totals.tokens)}</dd></div>
      {series.map(({ key, name, color }) => <div key={key}>
        <dt><i style={{ backgroundColor: color }} />{name}</dt>
        <dd title={integer.format(totals[key])}>{short(totals[key])}</dd>
      </div>)}
      <div><dt>请求次数</dt><dd>{integer.format(totals.requests)}</dd></div>
    </dl>
    {totals.tokens ? <Chart echarts={echarts} options={options} height={182} isDarkMode={dark} />
      : <div className="placeholder">{empty}</div>}
  </LayerCard>;
}

function Sources({ sources, names }: { sources: Snapshot["sources"]; names: Names }) {
  const total = sources.reduce((sum, row) => sum + row.tokens, 0);
  return <LayerCard className="panel">
    <div className="panel-title"><h2>应用用量</h2><span>{sources.length} 个应用</span></div>
    <Table className="sources" aria-label="应用用量">
      <Table.Header><Table.Row>
        <Table.Head>应用</Table.Head><Table.Head>Token</Table.Head><Table.Head>占比</Table.Head>
        <Table.Head>请求</Table.Head><Table.Head>回合</Table.Head>
      </Table.Row></Table.Header>
      <Table.Body>{sources.map(row => {
        const share = total ? row.tokens / total * 100 : 0;
        const name = names[row.harness] ?? row.harness;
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

type Props = {
  data: Snapshot; names: Names; period: string; setPeriod: (value: string) => void; dark: boolean;
  openHooks: () => void; reload: () => void;
};

export function Overview({ data, names, period, setPeriod, dark, openHooks, reload }: Props) {
  return <>
    <Welcome data={data} open={openHooks} reload={reload} />
    <div className="heading">
      <h1>本地用量</h1>
      <span>{data.targets.some(t => t.enabled) && !data.paused ? "仅同步已授权项目" : "按日统计"}</span>
      <Tabs tabs={periods} value={period} onValueChange={setPeriod} aria-label="统计时段" />
    </div>
    <Trend data={data} days={Number(period)} dark={dark} />
    <div className="panels">
      <Sources sources={data.sources} names={names} />
      <Hooks data={data} names={names} open={openHooks} />
    </div>
  </>;
}
