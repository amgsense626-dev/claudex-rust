// fast100 D4 lane — locate the *second* legacy `-p` stall.
//
// `tests/fast100_legacy_fetch_probe.ts` proved that only the preconnect HEAD
// is ever issued, and that answering it synthetically does not let startup
// continue. This probe widens the instrumented surface so the next boundary
// can be named from evidence instead of source reading:
//
//   bun --preload ./tests/fast100_legacy_stall_probe.ts src/bootstrap-entry.ts -p hi
//
// What it records (JSONL, FAST100_PROBE_LOG):
//   resolve   module resolutions under the repo's src/ (the last one before a
//             stall is the module whose evaluation never finished)
//   fetch     every fetch call, its URL/method/body and the API env vars as
//             seen *inside* the process
//   timer     setTimeout/setInterval arming with the top stack frames
//   reject    unhandledRejection / uncaughtException with stacks
//   tick      every 2s: event-loop resources, pending timers, memory
//   exit      final code
//
// Two harness switches, both off by default:
//   FAST100_FAKE_PRECONNECT=1  answer HEAD api.anthropic.com with 204
//   FAST100_FAKE_MESSAGES=1    answer POST /v1/messages with a minimal
//                              non-streaming Messages body (the request is
//                              still logged verbatim — only the response is
//                              synthetic, because this host cannot reach the
//                              real API)
//   FAST100_PATCH_FILE_PERSISTENCE=1
//                              inject the one export the restored tree lost
//                              (`DEFAULT_UPLOAD_CONCURRENCY` in
//                              src/utils/filePersistence/types.ts) at module
//                              load, in memory only. Without it
//                              `import('src/cli/print.js')` rejects and the
//                              headless path dies silently; with it the rest
//                              of the request pipeline is untouched legacy
//                              code. Value only affects BYOC upload
//                              concurrency, never the tools array.
//
// Nothing here modifies product code; the probe lives entirely in tests/.

import { plugin } from 'bun'
import { appendFileSync } from 'node:fs'

const LOG = process.env.FAST100_PROBE_LOG ?? 'fast100-probe.jsonl'
const TRACE_RESOLVE = process.env.FAST100_TRACE_RESOLVE === '1'
const TRACE_TIMERS = process.env.FAST100_TRACE_TIMERS === '1'
const FAKE_PRECONNECT = process.env.FAST100_FAKE_PRECONNECT === '1'
const FAKE_MESSAGES = process.env.FAST100_FAKE_MESSAGES === '1'
const REPO = /doge-code-main[\\/]src[\\/]/
const T0 = performance.now()

function log(kind: string, data: Record<string, unknown> = {}): void {
  try {
    appendFileSync(LOG, `${JSON.stringify({ ms: Math.round(performance.now() - T0), kind, ...data })}\n`)
  } catch {
    // probing must never break the CLI
  }
}

log('start', {
  argv: process.argv.slice(2),
  bun: Bun.version,
  cwd: process.cwd(),
  env: {
    ANTHROPIC_BASE_URL: process.env.ANTHROPIC_BASE_URL ?? null,
    CODENESS_BASE_URL: process.env.CODENESS_BASE_URL ?? null,
    ANTHROPIC_API_KEY: process.env.ANTHROPIC_API_KEY ? '<set>' : null,
    CODENESS_API_KEY: process.env.CODENESS_API_KEY ? '<set>' : null,
    DOGE_API_KEY: process.env.DOGE_API_KEY ? '<set>' : null,
    DOGE_CONFIG_DIR: process.env.DOGE_CONFIG_DIR ?? null,
    CLAUDE_CONFIG_DIR: process.env.CLAUDE_CONFIG_DIR ?? null,
    HTTP_PROXY: process.env.HTTP_PROXY ?? process.env.http_proxy ?? null,
    HTTPS_PROXY: process.env.HTTPS_PROXY ?? process.env.https_proxy ?? null,
    NODE_ENV: process.env.NODE_ENV ?? null,
  },
})

// --- module graph -----------------------------------------------------------
if (TRACE_RESOLVE) {
  plugin({
    name: 'fast100-resolve-log',
    setup(build) {
      build.onResolve({ filter: /.*/ }, args => {
        if (REPO.test(args.path) || (args.importer && REPO.test(args.importer))) {
          log('resolve', { path: args.path, importer: args.importer ?? null })
        }
        return undefined
      })
    },
  })
}

// --- restored-tree link repair (test harness only) -------------------------
const PATCH_FILE_PERSISTENCE = process.env.FAST100_PATCH_FILE_PERSISTENCE === '1'
if (PATCH_FILE_PERSISTENCE) {
  const TYPES = /filePersistence[\\/]types\.ts$/
  plugin({
    name: 'fast100-file-persistence-export',
    setup(build) {
      build.onLoad({ filter: TYPES }, async args => {
        const original = await Bun.file(args.path).text()
        log('patch.filePersistence', { path: args.path, originalBytes: original.length })
        // The three runtime constants `filePersistence.ts` imports but the
        // restored `types.ts` only declares TurnStartTime. Values only affect
        // BYOC output-file persistence (never the Messages request body).
        return {
          contents:
            `${original}\nexport const DEFAULT_UPLOAD_CONCURRENCY = 4\n` +
            `export const FILE_COUNT_LIMIT = 1000\n` +
            `export const OUTPUTS_SUBDIR = 'outputs'\n`,
          loader: 'ts',
        }
      })
    },
  })
}

// --- unhandled errors -------------------------------------------------------
process.on('unhandledRejection', reason => {
  const err = reason instanceof Error ? reason : undefined
  log('reject', {
    name: err?.name ?? typeof reason,
    message: err?.message ?? String(reason).slice(0, 500),
    stack: err?.stack?.slice(0, 4000) ?? null,
  })
})
process.on('uncaughtException', error => {
  log('uncaught', { name: error.name, message: error.message, stack: error.stack?.slice(0, 4000) })
})
process.on('beforeExit', code => log('beforeExit', { code }))
process.on('exit', code => log('exit', { code }))

// --- timers -----------------------------------------------------------------
const realSetTimeout = globalThis.setTimeout
const realSetInterval = globalThis.setInterval
const realClearTimeout = globalThis.clearTimeout
const realClearInterval = globalThis.clearInterval
const pendingTimers = new Map<number, string>()

function timerLabel(): string {
  const stack = new Error('timer').stack?.split('\n').slice(2, 6).join(' | ') ?? ''
  return stack.replace(/[A-Z]:\\[^()|]*/g, m => m.split(/[\\/]/).slice(-2).join('/'))
}

if (TRACE_TIMERS) {
  globalThis.setTimeout = ((fn: TimerHandler, ms?: number, ...rest: unknown[]) => {
    const handle = realSetTimeout(fn as never, ms as never, ...(rest as never[]))
    const id = handle as unknown as number
    const label = timerLabel()
    pendingTimers.set(id, label)
    log('timer', { op: 'setTimeout', ms, label, pending: pendingTimers.size })
    return handle
  }) as typeof setTimeout
  globalThis.setInterval = ((fn: TimerHandler, ms?: number, ...rest: unknown[]) => {
    const handle = realSetInterval(fn as never, ms as never, ...(rest as never[]))
    const id = handle as unknown as number
    const label = timerLabel()
    pendingTimers.set(id, label)
    log('timer', { op: 'setInterval', ms, label, pending: pendingTimers.size })
    return handle
  }) as typeof setInterval
  globalThis.clearTimeout = ((handle?: number | ReturnType<typeof setTimeout>) => {
    if (handle != null) {
      pendingTimers.delete(handle as unknown as number)
      log('timer', { op: 'clearTimeout', id: handle, pending: pendingTimers.size })
    }
    return realClearTimeout(handle as never)
  }) as typeof clearTimeout
  globalThis.clearInterval = ((handle?: number | ReturnType<typeof setInterval>) => {
    if (handle != null) {
      pendingTimers.delete(handle as unknown as number)
      log('timer', { op: 'clearInterval', id: handle, pending: pendingTimers.size })
    }
    return realClearInterval(handle as never)
  }) as typeof clearInterval
}

// --- fetch ------------------------------------------------------------------
const realFetch = globalThis.fetch.bind(globalThis)

function fakeMessageResponse(stream: boolean): Response {
  if (stream) {
    const events = [
      ['message_start', {
        type: 'message_start',
        message: {
          id: 'msg_probe', type: 'message', role: 'assistant', model: 'probe-model',
          content: [], stop_reason: null, stop_sequence: null,
          usage: { input_tokens: 1, output_tokens: 1 },
        },
      }],
      ['content_block_start', { type: 'content_block_start', index: 0, content_block: { type: 'text', text: '' } }],
      ['content_block_delta', { type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text: 'ok' } }],
      ['content_block_stop', { type: 'content_block_stop', index: 0 }],
      ['message_delta', { type: 'message_delta', delta: { stop_reason: 'end_turn', stop_sequence: null }, usage: { output_tokens: 1 } }],
      ['message_stop', { type: 'message_stop' }],
    ] as const
    const body = events
      .map(([name, data]) => `event: ${name}\ndata: ${JSON.stringify(data)}\n\n`)
      .join('')
    return new Response(body, { status: 200, headers: { 'content-type': 'text/event-stream' } })
  }
  return new Response(
    JSON.stringify({
      id: 'msg_probe', type: 'message', role: 'assistant', model: 'probe-model',
      content: [{ type: 'text', text: 'ok' }], stop_reason: 'end_turn',
      stop_sequence: null, usage: { input_tokens: 1, output_tokens: 1 },
    }),
    { status: 200, headers: { 'content-type': 'application/json' } },
  )
}

globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url
  const method = init?.method ?? 'GET'
  const raw = init?.body
  let parsed: unknown = null
  let bodyChars = 0
  if (typeof raw === 'string') {
    bodyChars = raw.length
    try {
      parsed = JSON.parse(raw)
    } catch {
      parsed = raw.slice(0, 400)
    }
  }
  log('fetch', {
    url,
    method,
    bodyChars,
    stream: (parsed as { stream?: unknown } | null)?.stream ?? null,
    model: (parsed as { model?: unknown } | null)?.model ?? null,
    toolCount: Array.isArray((parsed as { tools?: unknown[] } | null)?.tools)
      ? (parsed as { tools: unknown[] }).tools.length
      : null,
    env: {
      ANTHROPIC_BASE_URL: process.env.ANTHROPIC_BASE_URL ?? null,
      CODENESS_BASE_URL: process.env.CODENESS_BASE_URL ?? null,
      OPENAI_BASE_URL: process.env.OPENAI_BASE_URL ?? null,
    },
  })
  if (FAKE_PRECONNECT && method === 'HEAD' && new URL(url).hostname === 'api.anthropic.com') {
    return new Response(null, { status: 204 })
  }
  if (FAKE_MESSAGES && method === 'POST' && new URL(url).pathname.endsWith('/v1/messages')) {
    const stream = (parsed as { stream?: boolean } | null)?.stream === true
    log('fetch.synthetic', { url, stream })
    return fakeMessageResponse(stream)
  }
  const started = performance.now()
  try {
    const response = await realFetch(input, init)
    log('fetch.done', { url, status: response.status, ms: Math.round(performance.now() - started) })
    return response
  } catch (error) {
    log('fetch.error', {
      url,
      ms: Math.round(performance.now() - started),
      message: error instanceof Error ? error.message : String(error),
    })
    throw error
  }
}) as typeof fetch

// --- heartbeat --------------------------------------------------------------
const heartbeat = setInterval(() => {
  const info = (process as unknown as { getActiveResourcesInfo?: () => string[] }).getActiveResourcesInfo?.() ?? []
  const mem = process.memoryUsage()
  log('tick', {
    resources: info,
    pendingTimers: pendingTimers.size,
    oldestTimers: [...pendingTimers.values()].slice(0, 5),
    rssMb: Math.round(mem.rss / 1048576),
  })
}, 2_000)
heartbeat.unref?.()