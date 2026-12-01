// Lane r56-colour probe. Two oracles, both against the REAL legacy code path:
//
//  (1) LADDER: `createSupportsColor` from chalk's vendored supports-color, then
//      src/ink/colorize.ts's module-scope boost/clamp — one FRESH process per row,
//      because `flagForceColor` is a module-level `let` in the detector (a second case
//      in one process reads stale state) and because bun defines a `Deno` global so the
//      detector's hasFlag would sniff the wrong argv.
//
//  (2) BYTES: what chalk/ansi-styles actually emit for each colour kind at each level.
//      The Rust `encode` claims truecolor DOWNGRADES (38;2; → 38;5; → a bare 3Xm) while
//      Indexed PASSES THROUGH at level 1. That asymmetry is not obvious and is not
//      something to assert from reading; measure it.
//
// Run via probe.sh, which stages this INSIDE mainline (node_modules resolution is
// relative to the file) and writes results into the lane tree.
import process from 'node:process'
import os from 'node:os'

const KEYS = ['TERM', 'NO_COLOR', 'FORCE_COLOR', 'COLORTERM', 'TERM_PROGRAM', 'TERM_PROGRAM_VERSION',
  'CI', 'CI_NAME', 'GITHUB_ACTIONS', 'GITEA_ACTIONS', 'CIRCLECI', 'TRAVIS', 'APPVEYOR',
  'GITLAB_CI', 'BUILDKITE', 'DRONE', 'TEAMCITY_VERSION', 'TF_BUILD', 'AGENT_NAME', 'TMUX',
  'CLAUDE_CODE_TMUX_TRUECOLOR']
for (const k of KEYS) delete process.env[k]

const raw = process.argv.slice(2)
const cut = raw.indexOf('@@')
const envArgs = cut < 0 ? raw : raw.slice(0, cut)
const argvArgs = cut < 0 ? [] : raw.slice(cut + 1)

const steer = (p) => envArgs.find((a) => a.startsWith(p))?.slice(p.length)
const plat = steer('PLAT=') ?? 'linux'
const release = steer('RELEASE=') ?? '5.15.0'
const isTTY = steer('TTY=') === '1'
const setLevel = steer('LEVEL=')
Object.defineProperty(process, 'platform', { value: plat })
os.release = () => release

for (const spec of envArgs) {
  if (/^(PLAT|RELEASE|TTY|LEVEL)=/.test(spec)) continue
  const i = spec.indexOf('=')
  if (i < 0) process.env[spec] = '1'
  else process.env[spec.slice(0, i)] = spec.slice(i + 1)
}
// node put the trailing flags in process.argv already; for the BYTES mode we want a
// clean argv so the detector sees no colour flags unless the case supplies them.
if (setLevel != null && argvArgs.length === 0) process.argv = [process.argv[0], process.argv[1]]

const det = (await import('./node_modules/chalk/source/vendor/supports-color/index.js')).createSupportsColor
const chalk = (await import('chalk')).default

if (setLevel != null) {
  // ---- BYTES mode ----
  chalk.level = Number(setLevel)
  const out = {
    level: chalk.level,
    rgb: chalk.rgb(215, 119, 87)('X'),
    hex: chalk.hex('#d77757')('X'),
    ansi256: chalk.ansi256(174)('X'),
    cyan: chalk.cyan('X'),
    whiteBright: chalk.whiteBright('X'),
    bold: chalk.bold('X'),
    boldRgb: chalk.bold.rgb(215, 119, 87)('X'),
    dim: chalk.dim('X'),
    resetOnly: chalk.reset('X'),
  }
  const esc = (s) => JSON.stringify(s)
  console.log(JSON.stringify(Object.fromEntries(Object.entries(out).map(([k, v]) => [k, esc(v)]))))
} else {
  // ---- LADDER mode ----
  const d = det({ isTTY }, {})
  chalk.level = d ? d.level : 0
  const detectorLevel = chalk.level
  await import('./src/ink/colorize.ts')
  console.log(JSON.stringify({
    level: chalk.level,
    detector: detectorLevel,
    argv: process.argv.slice(2).filter((a) => a.startsWith('--')),
  }))
}
