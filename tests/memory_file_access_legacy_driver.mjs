// Live legacy driver for `tests/memory_file_wiring_fixture.rs`.
//
// Re-runs the REAL `isMemoryFileAccess` (`src/utils/sessionFileAccessHooks.ts:123`)
// over every row of `tests/golden/memory_file_access_oracle.jsonl` and reports
// what legacy answers NOW, keyed by golden-file line index. That makes the
// corpus a live pin rather than a transcription: if the composition in legacy
// moves, the row it was captured from goes red.
//
// Why this can run at all from a lane worktree, which has no `node_modules`:
// the import specifiers below are absolute into the legacy tree, and bun
// resolves an import's own dependencies (`zod/v4`, reached transitively through
// the tool schemas) relative to the IMPORTING file, not to cwd. Verified from
// this lane's root before it was relied on.
//
// argv: [legacyRoot, goldenPath, probeRoot]
//   legacyRoot  directory containing `src/` (mainline; read-only)
//   goldenPath  the corpus to replay
//   probeRoot   fresh directory to root the synthetic memory layout in
//
// stdout: one JSON object per golden row, {"i":<index>,"expected":<boolean>},
// plus a final {"done":true,"rows":<count>}. Rows it cannot answer report
// {"i":..,"error":..} so a throw is never silently read as `false`.

import { readFileSync } from 'node:fs'
import { mkdirSync } from 'node:fs'
import { join } from 'node:path'

const [legacyRoot, goldenPath, probeRoot] = process.argv.slice(2)
if (!legacyRoot || !goldenPath || !probeRoot) {
  process.stderr.write('usage: driver.mjs <legacyRoot> <goldenPath> <probeRoot>\n')
  process.exit(2)
}

// Same roots `.lane/probe/ismem2.mjs` measured, re-based onto `probeRoot`, and
// the same pins: the auto-memory directory comes from the env override so
// `getAutoMemPath()` is deterministic, and the config home from
// CLAUDE_CONFIG_DIR. Both are read before the getters memoize.
const CFG = join(probeRoot, 'cfg').replace(/\\/g, '/')
const AUTO = join(probeRoot, 'auto') + (process.platform === 'win32' ? '\\' : '/')
process.env.CLAUDE_CONFIG_DIR = CFG
process.env.CLAUDE_COWORK_MEMORY_PATH_OVERRIDE = AUTO
delete process.env.CLAUDE_CODE_DISABLE_AUTO_MEMORY
delete process.env.CLAUDE_CODE_SIMPLE
delete process.env.CLAUDE_CODE_REMOTE_MEMORY_DIR

const hooksUrl = new URL(
  'file:///' + join(legacyRoot, 'src', 'utils', 'sessionFileAccessHooks.js').replace(/\\/g, '/'),
)
const { isMemoryFileAccess } = await import(hooksUrl.href)

const MARKERS = {
  '{MEM}': CFG + '/session-memory/note.md',
  '{TREC}': CFG + '/projects/proj/s1.jsonl',
  '{AUTO}': AUTO,
}

for (const dir of ['session-memory', join('projects', 'proj')]) {
  mkdirSync(join(CFG, dir), { recursive: true })
}
mkdirSync(AUTO, { recursive: true })

const text = readFileSync(goldenPath, 'utf8')
let rows = 0
for (const [i, line] of text.split(/\r?\n/).entries()) {
  if (!line.trim()) continue
  const record = JSON.parse(line)
  let expanded = JSON.stringify(record.input)
  for (const [marker, real] of Object.entries(MARKERS)) {
    // Replace inside the JSON string form, so a native separator survives.
    expanded = expanded.split(JSON.stringify(marker).slice(1, -1)).join(JSON.stringify(real).slice(1, -1))
  }
  const input = JSON.parse(expanded)
  let out
  try {
    const answer = isMemoryFileAccess(record.tool, input)
    out = typeof answer === 'boolean' ? { i, expected: answer } : { i, error: `non-boolean: ${String(answer)}` }
  } catch (e) {
    out = { i, error: String(e && e.message ? e.message : e).slice(0, 200) }
  }
  process.stdout.write(JSON.stringify(out) + '\n')
  rows += 1
}
process.stdout.write(JSON.stringify({ done: true, rows }) + '\n')
