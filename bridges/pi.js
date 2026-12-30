// TokTakenWin 只接收用量和会话定位信息。
import { spawn } from 'node:child_process'
import { join } from 'node:path'

function report(event, ctx, message) {
  const sessionId = ctx.sessionManager?.getSessionId?.()
  const sessionFile = ctx.sessionManager?.getSessionFile?.()
  if (!sessionId && !sessionFile) return
  const exe = join(process.env.LOCALAPPDATA, 'TokTakenWin', 'TokTakenWin.exe')
  const child = spawn(exe, ['hook', 'pi', event], {
    windowsHide: true,
    detached: true,
    stdio: ['pipe', 'ignore', 'ignore'],
  })
  const failed = error => console.error('[TokTakenWin]', event, error.code)
  child.on('error', failed)
  child.stdin.on('error', failed)
  child.stdin.end(JSON.stringify({ sessionId, sessionFile, cwd: ctx.cwd, message }))
  child.unref()
}

export default function register(pi) {
  pi.on('message_end', ({ message }, ctx) => {
    if (message?.role !== 'assistant' || !message.responseId || !message.usage) return
    const { input, output, cacheRead, cacheWrite } = message.usage
    report('message_end', ctx, {
      role: message.role,
      responseId: message.responseId,
      timestamp: message.timestamp,
      model: message.model || ctx.model?.id,
      usage: { input, output, cacheRead, cacheWrite },
    })
  })
  for (const event of ['agent_end', 'session_shutdown']) {
    pi.on(event, (_, ctx) => report(event, ctx))
  }
}
