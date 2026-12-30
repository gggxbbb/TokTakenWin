// TokTakenWin 多版本 OpenCode 事件入口。只传递统计字段。
import { spawn } from 'node:child_process'
import { join } from 'node:path'

const finished = new Set([
  'session.idle',
  'session.execution.succeeded',
  'session.execution.failed',
  'session.execution.interrupted',
])

function notify(event, payload) {
  const target = join(process.env.LOCALAPPDATA, 'TokTakenWin', 'TokTakenWin.exe')
  const child = spawn(target, ['hook', 'opencode', event], {
    windowsHide: true,
    detached: true,
    stdio: ['pipe', 'ignore', 'ignore'],
  })
  const report = err => console.error('[TokTakenWin]', event, err.code)
  child.on('error', report)
  child.stdin.on('error', report)
  child.stdin.end(JSON.stringify(payload))
  child.unref()
}

function listener() {
  const models = new Map()
  return event => {
    const type = event.type
    const data = event.data ?? event.properties ?? {}
    const info = type === 'message.updated' ? data.info ?? event.info ?? data : data
    const sessionId = info.sessionID ?? info.sessionId ?? event.sessionID ?? event.sessionId
    if (!sessionId) return
    if (finished.has(type)) {
      notify(type, { sessionId })
      return
    }
    if (type === 'message.updated') {
      if ((info.role ?? info.type) !== 'assistant') return
    } else if (!['session.step.started', 'session.step.ended', 'session.step.failed'].includes(type)) {
      return
    }
    const messageId = info.assistantMessageID ?? info.id ?? info.messageID
    if (!messageId) return
    const key = sessionId + ':' + messageId
    if (type === 'session.step.started') {
      if (models.size >= 512) models.delete(models.keys().next().value)
      models.set(key, info.model)
      return
    }
    const model = info.model ?? models.get(key)
    models.delete(key)
    const tokens = info.tokens
    if (!tokens) return
    notify(type, {
      sessionId, messageId,
      model: typeof model === 'string' ? model : model?.id ?? model?.modelID ?? info.modelID,
      cwd: event.location?.directory ?? info.directory,
      completed: info.time?.completed ?? event.created,
      tokens: {
        input: tokens.input, output: tokens.output, reasoning: tokens.reasoning,
        cacheRead: tokens.cache?.read ?? tokens.cacheRead,
        cacheWrite: tokens.cache?.write ?? tokens.cacheWrite,
      },
    })
  }
}

export default {
  id: 'toktaken-telemetry',
  setup(ctx) {
    const handler = listener()
    const controller = new AbortController()
    const stream = ctx.event.subscribe({ signal: controller.signal })
    ;(async () => {
      for await (const event of stream) handler(event)
    })().catch(err => {
      if (!controller.signal.aborted) console.error('[TokTakenWin] OpenCode', err.name)
    })
    return () => controller.abort()
  },
}
