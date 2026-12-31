import { Button } from "@cloudflare/kumo/components/button";
import { Badge } from "@cloudflare/kumo/components/badge";
import { LayerDialog } from "@cloudflare/kumo/components/layer-dialog";
import { Table } from "@cloudflare/kumo/components/table";
import { ClockCounterClockwiseIcon } from "@phosphor-icons/react";
import { dateTime, integer, type Names, type Snapshot } from "./model";

const kinds = { history: "历史同步", realtime: "实时同步", hook: "钩子", background: "后台服务", index: "历史导入" };

export function ActivityLog({ data, names }: { data: Snapshot; names: Names }) {
  return <LayerDialog.Root>
    <LayerDialog.Trigger render={<Button title="查看同步活动" size="sm" variant="ghost" icon={<ClockCounterClockwiseIcon size={15} />}>
      同步活动
    </Button>} />
    <LayerDialog.Content size="lg" closeLabel="关闭">
      <LayerDialog.Title>同步活动</LayerDialog.Title>
      <LayerDialog.Description>{data.targets.length ? data.targets.length + " 个同步服务" : "仅在本机统计"} · 已索引 {integer.format(data.indexed)} 条 · 待同步 {integer.format(data.pending)} 条 · 实时待处理 {integer.format(data.livePending)} 条</LayerDialog.Description>
      <LayerDialog.Body>
        {data.activity.length ? <Table className="events" layout="fixed" aria-label="同步活动记录">
          <colgroup>
            <col className="activity-time" /><col className="activity-kind" /><col />
            <col className="activity-count" /><col className="activity-result" />
          </colgroup>
          <Table.Header sticky><Table.Row>
            <Table.Head>时间</Table.Head><Table.Head>活动</Table.Head><Table.Head>应用与钩子</Table.Head>
            <Table.Head>条数</Table.Head><Table.Head>状态</Table.Head>
          </Table.Row></Table.Header>
          {data.activity.map((item, i) => <Table.Body key={i}>
            <Table.Row>
              <Table.Cell><time>{dateTime.format(item.at * 1000)}</time></Table.Cell>
              <Table.Cell><strong>{kinds[item.kind]}</strong>{item.target && <small title={item.target}>{item.target}</small>}</Table.Cell>
              <Table.Cell>
                {item.sources.length ? item.sources.map(({ harness, event }) =>
                  <div className="activity-source" key={harness + "/" + event}>
                    <span>{names[harness] ?? harness}</span>
                    {event && <small>{event}</small>}
                  </div>) : <span className="text-kumo-subtle">—</span>}
              </Table.Cell>
              <Table.Cell>{integer.format(item.count)}
                {item.duplicates > 0 && <small>重复 {integer.format(item.duplicates)}</small>}
              </Table.Cell>
              <Table.Cell><div className="activity-status">
                {item.status > 0 && <small>HTTP {item.status}</small>}
                <Badge variant={item.error ? "error" : "success"}>{item.error ? "失败" : "成功"}</Badge>
              </div></Table.Cell>
            </Table.Row>
            {item.error && <Table.Row className="activity-error">
              <Table.Cell colSpan={5} className="text-kumo-danger">{item.error}</Table.Cell>
            </Table.Row>}
          </Table.Body>)}
        </Table> : <div className="placeholder">暂无同步活动</div>}
      </LayerDialog.Body>
    </LayerDialog.Content>
  </LayerDialog.Root>;
}
