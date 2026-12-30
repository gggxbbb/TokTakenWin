// TokTakenWin OpenClaw
import { definePluginEntry } from 'openclaw/plugin-sdk/plugin-entry'
import { spawn } from 'node:child_process'
import { join } from 'node:path'

function send(event, input) {
  const exe = join(process.env.LOCALAPPDATA, 'TokTakenWin', 'TokTakenWin.exe')
  const child = spawn(exe, ['hook', 'openclaw', event], {
    windowsHide: true, detached: true, stdio: ['pipe', 'ignore', 'ignore'],
  })
  const report = e => console.error('[TokTakenWin]', event, e.code)
  child.on('error', report)
  child.stdin.on('error', report)
  child.stdin.end(JSON.stringify(input))
  child.unref()
}

function usage(u) {
  if (!u || u.usageReport?.state === 'unavailable') return undefined
  return {
    input: u.input ?? u.inputTokens ?? u.promptTokens ?? u.input_tokens,
    output: u.output ?? u.outputTokens ?? u.completionTokens ?? u.output_tokens,
    cacheRead: u.cacheRead ?? u.cacheReadTokens ?? u.cache_read_input_tokens,
    cacheWrite: u.cacheWrite ?? u.cacheWriteTokens ?? u.cache_creation_input_tokens,
    reasoning: u.reasoning ?? u.reasoningTokens,
  }
}

export default definePluginEntry({
  id: 'toktaken-telemetry',
  name: 'TokTakenWin',
  register(api) {
    for (const type of ['agent_end', 'llm_output', 'session_end']) {
      api.on(type, (data, context) => {
        const sessionId = context.completedTurn?.sessionId ?? context.sessionId ?? data.sessionId
        if (!sessionId || ['codex', 'claude-cli', 'pi'].includes(context.agentHarnessId)) return
        const messages = (data.messages ?? []).map(m => ({
          role: m.role, id: m.id, timestamp: m.timestamp, model: m.model,
          provider: m.provider, usage: usage(m.usage), stopReason: m.stopReason,
        }))
        send(type, {
          sessionId, cwd: context.workspaceDir, entryId: context.completedTurn?.entryId,
          model: data.model ?? context.modelId, provider: data.provider ?? context.modelProviderId,
          runId: data.runId ?? context.runId, usage: usage(data.usage), messages,
        })
      })
    }
  },
})
