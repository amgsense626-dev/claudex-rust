// Live-legacy driver for tests/agent_summary_wiring_fixture.rs (lane r57-agsum).
//
// Re-runs the REAL `buildSummaryPrompt` from
// src/services/AgentSummary/agentSummary.ts and reports its output bytes NOW, so
// the corpus the Rust port is pinned to is a drift pin rather than a
// transcription: if the TypeScript template is edited, this driver's answer stops
// matching the table and the fixture goes red.
//
// Why eval instead of import: `buildSummaryPrompt` is module-private —
// `agentSummary.ts:28` declares it with `function`, no `export`, and the file's
// only export is `startAgentSummarization`. So it cannot be imported. This reads
// the file as TEXT, slices the function verbatim, and drops only the two
// TypeScript annotations in the SIGNATURE (`: string | null`, `: string`), which
// are erased at runtime and cannot change the output. The BODY — the part that
// decides the bytes — is untouched, byte for byte. If the signature stops looking
// like the expected form, that is reported as an error rather than papered over,
// because a silent fallback to a hand-copied function would defeat the point.
//
// No dependency on node_modules: `readFileSync` is a builtin, so this half of the
// fixture runs against any checkout that has `src/`, even one without `bun
// install`. That is why `legacy_root()` here checks for the source file, not for
// node_modules.
//
// argv: [legacyRoot]
// stdout: {"cases":[{"input":<label>,"units":<n>,"text":<s>}],"done":true}
//   A row legacy threw on carries {"input":..,"error":..} instead, so a throw is
//   never read as an empty string.
import { readFileSync } from 'node:fs'

const [legacyRoot] = process.argv.slice(2)
if (!legacyRoot) {
  process.stderr.write('usage: driver.mjs <legacyRoot>\n')
  process.exit(2)
}

const path = legacyRoot + '/src/services/AgentSummary/agentSummary.ts'
let src
try {
  src = readFileSync(path, 'utf8')
} catch (e) {
  console.log(JSON.stringify({ error: `cannot read ${path}: ${String(e)}` }))
  process.exit(1)
}

const start = src.indexOf('function buildSummaryPrompt')
if (start < 0) {
  console.log(
    JSON.stringify({ error: 'no `function buildSummaryPrompt` in agentSummary.ts' }),
  )
  process.exit(1)
}
// The function's own closing brace is the first `}` at column 0 after `start`; no
// nested block inside it opens at column 0, so this is unambiguous.
const end = src.indexOf('\n}', start)
if (end < 0) {
  console.log(JSON.stringify({ error: 'no column-0 terminator after the signature' }))
  process.exit(1)
}
const raw = src.slice(start, end + 2)
const js = raw.replace(
  /function buildSummaryPrompt\((\w+): string \| null\): string \{/,
  'function buildSummaryPrompt($1) {',
)
if (js === raw) {
  console.log(
    JSON.stringify({
      error:
        'signature did not match the expected TS form, so the annotation-stripping ' +
        'regex did nothing. Refusing to guess. Header was: ' +
        JSON.stringify(raw.slice(0, 80)),
    }),
  )
  process.exit(1)
}

let buildSummaryPrompt
try {
  // eslint-disable-next-line no-eval
  buildSummaryPrompt = eval('(' + js + ')')
} catch (e) {
  console.log(JSON.stringify({ error: `eval of the sliced function failed: ${String(e)}` }))
  process.exit(1)
}
if (typeof buildSummaryPrompt !== 'function') {
  console.log(JSON.stringify({ error: 'sliced text did not eval to a function' }))
  process.exit(1)
}

// The corpus. `<null>` labels both JS `null` and `undefined`, which render
// identically (agentSummary.ts:29 tests truthiness); the empty string is the
// load-bearing row, because a `!== null` "fix" upstream would change it.
const CALLS = [
  { label: '<null>', arg: null },
  { label: '', arg: '' },
  { label: 'Reading runAgent.ts', arg: 'Reading runAgent.ts' },
  { label: 'has "quote" inside', arg: 'has "quote" inside' },
  { label: 'aíb—  tab', arg: 'aíb—  tab' },
  { label: 'line\nbreak', arg: 'line\nbreak' },
]

const cases = []
for (const { label, arg } of CALLS) {
  try {
    const text = buildSummaryPrompt(arg)
    if (typeof text !== 'string') {
      cases.push({ input: label, error: `returned ${typeof text}, not a string` })
      continue
    }
    // JS .length counts UTF-16 code units, which is the number the corpus pins.
    cases.push({ input: label, units: text.length, text })
  } catch (e) {
    cases.push({ input: label, error: String(e) })
  }
}
console.log(JSON.stringify({ cases, done: true }))
