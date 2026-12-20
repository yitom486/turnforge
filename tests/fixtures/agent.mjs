// Small deterministic ACP peer. The history file is the peer's memory across launches.
import { createInterface } from 'node:readline'
import { appendFileSync, readFileSync, writeFileSync } from 'node:fs'
import { randomUUID } from 'node:crypto'
import { join } from 'node:path'
const dir = process.argv[2]
const send = (packet) => console.log(JSON.stringify({ jsonrpc: '2.0', ...packet }))
const sessions = new Map()
const pending = new Map()
const approvals = new Map()
const chunk = (sessionId, text) =>
  send({
    method: 'session/update',
    params: {
      sessionId,
      update: {
        sessionUpdate: 'agent_message_chunk',
        content: { type: 'text', text },
      },
    },
  })
appendFileSync(
  join(dir, 'processes'),
  JSON.stringify({ bridge: process.ppid, agent: process.pid }) + '\n',
)
for await (const line of createInterface({ input: process.stdin })) {
  const { id, method, params, result } = JSON.parse(line)
  if (!method && approvals.has(id)) {
    const { sessionId, prompt } = approvals.get(id)
    approvals.delete(id)
    const selection = result?.outcome?.optionId
    chunk(sessionId, selection ?? 'denied')
    send({ id: prompt, result: { stopReason: 'end_turn' } })
    continue
  }
  const sessionId = method === 'session/new' ? randomUUID() : params?.sessionId
  const waiting = pending.get(sessionId)
  if (method === 'session/cancel' && waiting) {
    appendFileSync(join(dir, 'calls'), method + '\n')
    if (id !== undefined) send({ id, result: {} })
    send({ id: waiting.id, result: { stopReason: waiting.reason } })
    pending.delete(sessionId)
    continue
  }
  if (id === undefined) continue
  const reply = (result) => send({ id, result })
  appendFileSync(join(dir, 'calls'), method + '\n')
  switch (method) {
    case 'initialize':
      reply({
        protocolVersion: 1,
        agentCapabilities: {
          loadSession: true,
          promptCapabilities: { image: true, audio: true },
          ...(process.argv[3] === 'ptc'
            ? { _meta: { toolsMode: { values: ['native', 'ptc'] } } }
            : {}),
          sessionCapabilities: { close: {} },
        },
        authMethods: [],
      })
      break
    case 'session/new':
      writeFileSync(join(dir, 'mode'), params._meta?.toolsMode ?? 'native')
      writeFileSync(join(dir, 'latest'), sessionId)
      sessions.set(sessionId, [])
      writeFileSync(join(dir, sessionId), '[]')
      reply({ sessionId })
      break
    case 'session/load':
      if (!/^[0-9a-f-]{36}$/.test(sessionId)) throw new Error('unexpected session')
      try {
        sessions.set(sessionId, JSON.parse(readFileSync(join(dir, sessionId), 'utf8')))
        reply({})
      } catch {
        send({ id, error: { code: -32000, message: 'session missing' } })
      }
      break
    case 'session/prompt': {
      const messages = sessions.get(sessionId)
      if (!messages) throw new Error('wrong session')
      const text = params.prompt.find((block) => block.type === 'text')?.text
      if (text === 'photo' || text === 'listen' || text === undefined) {
        chunk(
          sessionId,
          params.prompt
            .filter((b) => b.type === (text === 'listen' ? 'audio' : 'image'))
            .map((b) => b.data)
            .join('|') || 'missing',
        )
        reply({ stopReason: 'end_turn' })
        break
      }
      if (text === 'probe-usage') {
        chunk(sessionId, 'private-reply')
        reply({
          stopReason: 'end_turn',
          usage: { inputTokens: 17, outputTokens: 6, cachedReadTokens: 0, totalTokens: 23, metadata: 'private-usage' },
        })
        break
      }
      if (text === 'stream') {
        for (const update of [
          {
            sessionUpdate: 'tool_call',
            toolCallId: 'lookup',
            status: 'pending',
            title: 'Lookup',
            kind: 'read',
          },
          { sessionUpdate: 'tool_call_update', toolCallId: 'lookup', status: 'completed' },
          { sessionUpdate: 'usage_update', used: 12, size: 1024 },
        ])
          send({ method: 'session/update', params: { sessionId, update } })
        chunk(sessionId, 'partial')
        pending.set(sessionId, { id, reason: 'cancelled' })
        break
      }
      if (text === 'approve') {
        chunk(sessionId, 'before:')
        const permissionId = randomUUID()
        approvals.set(permissionId, { sessionId, prompt: id })
        send({
          id: permissionId,
          method: 'session/request_permission',
          params: {
            sessionId,
            toolCall: {
              toolCallId: permissionId,
              title: 'Review',
              kind: 'read',
              status: 'pending',
            },
            options: [
              { optionId: 'yes', kind: 'allow_once', name: 'Allow once' },
              { optionId: 'no', kind: 'reject_once', name: 'Reject once' },
            ],
          },
        })
        break
      }
      if (text === 'wait' || text === 'late') {
        pending.set(sessionId, { id, reason: text === 'wait' ? 'cancelled' : 'end_turn' })
        writeFileSync(join(dir, 'waiting'), 'ready')
        break
      }
      messages.push(text)
      writeFileSync(join(dir, sessionId), JSON.stringify(messages))
      send({
        method: 'session/update',
        params: {
          sessionId,
          update: {
            sessionUpdate: 'agent_message_chunk',
            content: { type: 'text', text: messages.join('|') },
          },
        },
      })
      reply({ stopReason: text === 'truncate' ? 'max_tokens' : 'end_turn' })
      break
    }
    case 'session/close':
      sessions.delete(sessionId)
      reply({})
      break
    default:
      send({ id, error: { code: -32601, message: 'unsupported method' } })
  }
}
