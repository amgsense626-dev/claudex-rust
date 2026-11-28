// fast100 V1 lane — legacy-side wire probe.
//
// `bun src/bootstrap-entry.ts -p "hi"` stalls somewhere after startup on this
// host (see docs/rust-rewrite/fast100/feature-diff.md, D4). Source reading
// cannot tell whether the stall is *before* the Messages request or inside it,
// so this preload records the boundary:
//
//   bun --preload ./tests/fast100_legacy_fetch_probe.ts src/bootstrap-entry.ts -p hi
//
// Every fetch is appended to FAST100_FETCH_LOG (JSONL) with URL, method and
// the full request body, before being handed to the real fetch. The real
// fetch is NOT replaced, so a live mock provider still sees the request and
// the CLI gets its normal response — with one exception, below.
//
// MEASURED BLOCKER (2026-11-16): the first fetch is `HEAD https://api.anthropic.com`
// from `preconnectAnthropicApi()` (`src/utils/apiPreconnect.ts:67`), which is
// fire-and-forget and carries `AbortSignal.timeout(10_000)`. On this host the
// connect never returns, the abort never fires, and no further debug line is
// written — i.e. the HEAD blocks Bun's main thread and startup never continues.
// So a bare `-p` run cannot reach the Messages request here at all.
//
// The probe therefore answers *only* that preconnect HEAD with a synthetic
// 204 (no socket is opened). This is a test-harness workaround for a host
// network limitation, not a claim about product behaviour. Every other
// request — including the Messages POST — goes to the real fetch. If the CLI
// then reaches the API, the capture is genuine wire data.
//
// If the log stays empty, no request was ever attempted and the stall is
// upstream of the API client. That is the fact the lane report needs; the
// probe deliberately does not guess further.

import { appendFileSync } from 'node:fs'

const LOG = process.env.FAST100_FETCH_LOG ?? 'fast100-fetch.jsonl'
const realFetch = globalThis.fetch.bind(globalThis)

function bodyText(init: RequestInit | undefined, input: RequestInfo | URL): string {
  const raw = init?.body
  if (typeof raw === 'string') return raw
  if (raw == null) return ''
  // The SDK sends a string body; anything else is recorded by kind only so a
  // stream never blocks the probe.
  return `<non-string body: ${Object.prototype.toString.call(raw)} ${String(input)}>`
}

globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url
  const method = init?.method ?? 'GET'
  let record: Record<string, unknown>
  try {
    const text = bodyText(init, input)
    let parsed: unknown = text
    try {
      parsed = JSON.parse(text)
    } catch {
      // keep the raw text
    }
    record = {
      ts: new Date().toISOString(),
      url,
      method,
      body: parsed,
      envBaseUrl: process.env.ANTHROPIC_BASE_URL ?? null,
      stack: new Error('fetch').stack,
    }
  } catch (err) {
    record = { ts: new Date().toISOString(), url, method, probeError: String(err) }
  }
  try {
    appendFileSync(LOG, `${JSON.stringify(record)}\n`)
  } catch {
    // probing must never break the CLI
  }
  // The preconnect HEAD is the measured hang; answer it locally so startup can
  // proceed to the real request. Matched by method+host so a POST to the real
  // API is never faked.
  if (method === 'HEAD' && new URL(url).hostname === 'api.anthropic.com') {
    return new Response(null, { status: 204 })
  }
  return realFetch(input, init)
}) as typeof fetch

process.on('exit', code => {
  try {
    appendFileSync(LOG, `${JSON.stringify({ ts: new Date().toISOString(), exit: code })}\n`)
  } catch {
    // ignore
  }
})

// Heartbeat: proves the event loop is still turning while the CLI waits.
// If ticks stop, the main thread is blocked (and no module can be blamed).
// Gated on its own file so the default probe run stays quiet.
const MOD_LOG = process.env.FAST100_MODULE_LOG
if (MOD_LOG) {
  setInterval(() => {
    try {
      const resources = (process as unknown as { getActiveResourcesInfo?: () => string[] })
        .getActiveResourcesInfo?.() ?? []
      appendFileSync(MOD_LOG, `${new Date().toISOString()} tick ${resources.join(',')}\n`)
    } catch {
      // ignore
    }
  }, 5_000)
}
