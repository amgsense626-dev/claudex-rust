// Live-legacy driver for `tests/commit_attribution_fixture.rs`.
//
// Re-runs the REAL `calculateCommitAttribution`
// (`src/utils/commitAttribution.ts:548-743`) over every row of
// `tests/golden/commit_attribution_oracle.jsonl` and reports what legacy returns
// NOW. That makes the corpus a live pin rather than a transcription: if the
// aggregator's arithmetic moves, the row captured from it goes red.
//
// argv: [legacyRoot, goldenPath, probeRoot]
//   legacyRoot  directory containing `src/` + `node_modules` (mainline; read-only)
//   goldenPath  the corpus to replay
//   probeRoot   fresh directory to build the throwaway git fixture repo in
//
// stdout: one JSON object per golden row — {"i":<index>,"actual":<AttributionData>}
// or {"i":<index>,"threw":<message>} — then
// {"done":true,"rows":<count>,"root":<path>,"sizes":{<rel>:<bytes>}}, and finally
// {"done":true,...}. A throw is an ANSWER, not a failure: the empty-state-list
// case is one (`states[0]!.surface`, `:629`), and reading it as `null` would
// silently pass.
//
// Why the fixture repo is rebuilt on every run: `getGitDiffSize` (`:751`) and
// `isFileDeleted` (`:793`) spawn git against the real index, so their answers
// depend on staged state. That state is an INPUT to those rows, not incidental
// context. The `sizes` line is cross-checked by the Rust fixture against the
// `fixture-spec` row stored in the golden, so a repo that drifted from the one
// the corpus was captured against fails loudly instead of producing plausible
// numbers.
//
// `{ROOT}` in a row's paths is expanded to this run's repo root, because the
// absolute-key row's whole point is a key that names the repo absolutely.

import { mkdirSync, writeFileSync, readFileSync, rmSync, statSync } from 'node:fs'
import { join } from 'node:path'
import { execFileSync } from 'node:child_process'

const [legacyRoot, goldenPath, probeRoot] = process.argv.slice(2)
if (!legacyRoot || !goldenPath || !probeRoot) {
  process.stderr.write('usage: driver.mjs <legacyRoot> <goldenPath> <probeRoot>\n')
  process.exit(2)
}

const bs = String.fromCharCode(92)
const modUrl = (p) => 'file:///' + join(legacyRoot, ...p.split('/')).replace(new RegExp(bs + bs, 'g'), '/')
const ca = await import(modUrl('src/utils/commitAttribution.js'))
const cwdMod = await import(modUrl('src/utils/cwd.js'))

const golden = readFileSync(goldenPath, 'utf8')
  .split(/\r?\n/)
  .filter((l) => l.trim())
  .map((l) => JSON.parse(l))
const spec = golden.find((r) => r.kind === 'fixture-spec')
if (!spec) {
  process.stderr.write('golden has no fixture-spec row\n')
  process.exit(2)
}

// ---- build the fixture repo from the stored spec ---------------------------
// The spec carries the EXACT CONTENT of every file, not a byte count, because
// the corpus's numbers depend on two different properties of that content:
// `stat().size` (the untracked and new-file `humanChars`, `:663`/`:666`) and the
// LINE count `git diff --cached --stat` reports (the `(ins + del) * 40` at
// `:780`). `clean.txt` is the case that separates them — it gains a single
// trailing newline when staged, which is 10 bytes' more content but two changed
// lines. Both the driver and `mod aggregate_tests` in the Rust module rebuild
// from this same content, so the two halves of the differential are guaranteed
// to be asking about the same tree.
const repo = join(probeRoot, 'fixture-repo')
rmSync(repo, { recursive: true, force: true })
for (const [rel, content] of Object.entries(spec.files)) {
  mkdirSync(join(repo, rel, '..'), { recursive: true })
  writeFileSync(join(repo, rel), content)
}
const git = (args) => execFileSync('git', args, { cwd: repo, stdio: 'pipe' })
git(['init', '-q'])
git(['config', 'user.email', 'fixture@example.invalid'])
git(['config', 'user.name', 'fixture'])
git(['add', '-A'])
git(['commit', '-qm', 'fixture base'])
// The staged transitions the deletion arm (`:637`) and the baseline arm (`:660`)
// read.
for (const t of spec.stage) {
  if (t.delete) rmSync(join(repo, t.delete))
  else writeFileSync(join(repo, t.path), t.content)
}
git(['add', '-A'])
// Written after the `git add`, so these stay untracked-but-present: the
// "new file not created by Claude" arm (`:665-667`).
for (const [rel, content] of Object.entries(spec.untrackedOnDisk)) {
  writeFileSync(join(repo, rel), content)
}

const sizeOf = (p) => {
  try {
    return statSync(p).size
  } catch {
    return null
  }
}
const sizes = {}
for (const rel of [...Object.keys(spec.files), ...Object.keys(spec.untrackedOnDisk)]) {
  sizes[rel] = sizeOf(join(repo, rel))
}
for (const t of spec.stage) {
  // Deleted-and-staged files must be ABSENT, or the deletion arm never fires.
  sizes[t.delete ?? t.path] = sizeOf(join(repo, t.delete ?? t.path))
}

// ---- replay ----------------------------------------------------------------
function expand(value) {
  if (typeof value === 'string') return value.replace(/\{ROOT\}/g, repo)
  if (Array.isArray(value)) return value.map(expand)
  if (value && typeof value === 'object') {
    const out = {}
    for (const [k, v] of Object.entries(value)) out[expand(k)] = expand(v)
    return out
  }
  return value
}

let rows = 0
for (const record of golden) {
  if (record.kind === 'fixture-spec') continue
  // Echo the row's OWN `i`, not the line index: the spec row occupies line 0 but
  // carries no `i`, so reporting the line position shifts every answer by one and
  // the harness compares row N's expectation against row N-1's result. That is the
  // exact kind of off-by-one that makes a differential harness report wholesale
  // disagreement about a port that is actually correct.
  const index = record.i
  const staged = expand(record.staged)
  const states = (record.states ?? []).map((s) => {
    const out = expand(s)
    // The golden spells both forms; `useMaps: false` leaves plain objects in
    // place, which is what the tolerance arm at `:575-601` exists for.
    if (record.useMaps !== false) {
      if (out.fileStates) out.fileStates = new Map(Object.entries(out.fileStates))
      if (out.sessionBaselines) out.sessionBaselines = new Map(Object.entries(out.sessionBaselines))
    }
    return out
  })
  let out
  try {
    const data = await cwdMod.runWithCwdOverride(repo, () => ca.calculateCommitAttribution(states, staged))
    out = { i: index, actual: data }
  } catch (e) {
    out = { i: index, threw: String(e && e.message ? e.message : e).slice(0, 200) }
  }
  process.stdout.write(JSON.stringify(out) + '\n')
  rows++
}
process.stdout.write(JSON.stringify({ done: true, rows, root: repo, sizes }) + '\n')
