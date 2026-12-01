// Live-legacy driver for `tests/transcript_stats_fixture.rs` (lane r58-stats).
//
// Re-runs the REAL `getEnhancedPRAttribution`
// (`src/utils/attribution.ts:297-393`) over every row of
// `tests/golden/transcript_stats_oracle.jsonl` and reports what legacy produces
// NOW. `getTranscriptStats` itself is module-private (`:251`, no `export`), and
// so are both counters (`:171`, `:225`) — grepped: the only exported symbols in
// the file are `AttributionTexts`, `getAttributionTexts`,
// `countUserPromptsInMessages` and `getEnhancedPRAttribution`. So the live half
// of this comparison goes through the CONSUMER, which is also how the feature is
// actually observed: the driver reports the whole attribution string plus the two
// counters parsed back out of it.
//
// argv: [legacyRoot, goldenPath, probeRoot]
//   legacyRoot  directory containing `src/` + `node_modules` (mainline; read-only)
//   goldenPath  the corpus to replay
//   probeRoot   fresh directory to root the synthetic config/auto-memory layout in
//
// stdout: one JSON object per corpus row —
//   {"i":<index>,"label":<string>,"text":<attribution string>,
//    "prompt_count":<n|null>,"memory_access_count":<n|null>,
//    "claude_percent":<n|null>,"short_model_name":<string|null>}
// followed by {"done":true,"rows":<count>,"model":<short model name>}.
// A row legacy threw on reports {"i":..,"error":..} — a throw is never read as 0.
//
// Why `claude_percent` is always 0 here: `appState.attribution` is set to `null`
// on every row, so `getPRAttributionData` returns `null` at `:190-192` and `:351`
// uses `?? 0`. That is deliberate — leg 3 of this wiring is
// `calculate_commit_attribution`, a different lane's function, and this corpus
// pins the two TRANSCRIPT counters only. The Rust side is handed the same
// `claude_percent: None`, so the strings are compared on equal terms.
//
// Why NODE_ENV=test and a dummy key are set: `getEnhancedPRAttribution` calls
// `getMainLoopModel()` at `:358`, which walks into `auth.ts:131` →
// `config.ts:1465`, and that throws `Config accessed before allowed.` unless
// `NODE_ENV === 'test'`, then `DOGE_API_KEY ... is required` unless a key is
// present. Both are on the MODEL-NAME path only — neither the prompt count nor
// the memory count reads config — so the env is needed to reach the counters at
// all, and the only thing it can colour is the name, which the driver reports
// per row rather than asserts. A dummy key is used; nothing here makes a request.
//
// `{CFG}`, `{AUTO}`, `{MEM}` and `{SID}` in a row's transcript lines are expanded
// by this driver, because a memory-file path is absolute and per-run.

import { mkdirSync, writeFileSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { randomUUID } from 'node:crypto'

const [legacyRoot, goldenPath, probeRoot] = process.argv.slice(2)
if (!legacyRoot || !goldenPath || !probeRoot) {
  process.stderr.write('usage: driver.mjs <legacyRoot> <goldenPath> <probeRoot>\n')
  process.exit(2)
}

const bs = String.fromCharCode(92)
const fwd = (p) => p.split(bs).join('/')
const modUrl = (p) => 'file:///' + fwd(join(legacyRoot, ...p.split('/')))

// Deterministic memory roots, re-based onto probeRoot and set BEFORE any getter
// memoizes. Same two overrides the r56-memfile driver uses, so `{MEM}` and
// `{AUTO}` mean the same thing in both corpora.
const CFG = fwd(join(probeRoot, 'cfg'))
const AUTO = join(probeRoot, 'auto') + bs
process.env.CLAUDE_CONFIG_DIR = CFG
process.env.CLAUDE_COWORK_MEMORY_PATH_OVERRIDE = AUTO
process.env.CLAUDE_CODE_SIMPLE = '0'
delete process.env.CLAUDE_CODE_DISABLE_AUTO_MEMORY
delete process.env.CLAUDE_CODE_REMOTE_MEMORY_DIR
delete process.env.CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS
delete process.env.ANTHROPIC_BASE_URL
delete process.env.CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST
delete process.env.USER_TYPE
process.env.NODE_ENV = 'test'
process.env.DOGE_API_KEY = process.env.DOGE_API_KEY || 'live-legacy-driver-dummy-key'
process.env.CLAUDE_CODE_OAUTH_TOKEN = undefined
delete process.env.CLAUDE_CODE_OAUTH_TOKEN

const st = await import(modUrl('src/bootstrap/state.js'))
const ss = await import(modUrl('src/utils/sessionStorage.js'))
const att = await import(modUrl('src/utils/attribution.js'))

// The memory files the predicates are asked about. Created for real because a
// real caller hands the predicate paths that exist; `isMemoryFileAccess` itself
// touches no fs, so their absence would not change an answer.
mkdirSync(join(CFG, 'session-memory'), { recursive: true })
mkdirSync(AUTO, { recursive: true })
const MEM = fwd(join(CFG, 'session-memory', 'note.md'))
writeFileSync(join(CFG, 'session-memory', 'note.md'), '# note\n')
writeFileSync(AUTO + 'topic.md', '# topic\n')

const rows = readFileSync(goldenPath, 'utf8')
  .split(/\r?\n/)
  .filter((l) => l.trim())
  .map((l) => JSON.parse(l))

// One regex, applied to the string legacy actually produced. `:374` builds
// `… (${claudePercent}% ${promptCount}-shotted by ${shortModelName}${memSuffix})`,
// and `memSuffix` is `, ${n} memory|memories recalled` only when n > 0 (`:370-373`).
// When the three-way AND at `:364` holds, the whole parenthetical is absent —
// that case is `null` here, and the row's `expected` says `default: true`.
const ENHANCED = /\((\d+)% (\d+)-shotted by ([^,)]+?)(?:, (\d+) memor(?:y|ies) recalled)?\)$/

let model = null
for (const [i, row] of rows.entries()) {
  if (row.kind === 'note') continue
  let out
  try {
    // A fresh session id per row, so no transcript is reused across rows.
    const sid = randomUUID()
    st.switchSession(sid)
    const path = ss.getTranscriptPath()
    mkdirSync(path.substring(0, path.lastIndexOf(bs)), { recursive: true })

    // `raw` rows carry a pre-serialized JSONL blob (malformed lines, stray
    // whitespace, an unterminated tail); otherwise the transcript is stringified
    // line by line. Marker expansion happens on the finished text so a marker
    // inside a JSON string literal is reached too.
    const blob =
      typeof row.raw === 'string'
        ? row.raw
        : (row.transcript ?? []).map((line) => JSON.stringify(line)).join('\n')
    const text = blob
      .split('{MEM}').join(fwd(MEM))
      .split('{AUTO}').join(fwd(AUTO)) // AUTO already ends in a separator
      .split('{CFG}').join(CFG)
      .split('{SID}').join(sid)
    // `unterminated` writes the file with no trailing newline: legacy's
    // `parseJSONL` and `readTranscriptForLoad` both have to cope with a file
    // whose last line is cut off (a crash mid-append).
    writeFileSync(path, row.unterminated ? text : text + '\n')

    const produced = await att.getEnhancedPRAttribution(() => ({ attribution: null }))
    const hit = ENHANCED.exec(produced)
    out = {
      i,
      label: row.label,
      text: produced,
      claude_percent: hit ? Number(hit[1]) : null,
      prompt_count: hit ? Number(hit[2]) : null,
      short_model_name: hit ? hit[3] : null,
      memory_access_count: hit && hit[4] !== undefined ? Number(hit[4]) : hit ? 0 : null,
      default_attribution: hit === null,
    }
    if (hit && !model) model = hit[3]
  } catch (e) {
    out = { i, label: row.label, error: String(e && e.message ? e.message : e).slice(0, 300) }
  }
  process.stdout.write(JSON.stringify(out) + '\n')
}
process.stdout.write(JSON.stringify({ done: true, rows: rows.length, model }) + '\n')
