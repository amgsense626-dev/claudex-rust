// Does an argv colour flag reach RENDERED bytes, or only the detector's number?
// Same staging rule as the ladder probe: must live inside mainline for the
// relative imports to resolve.
import process from 'node:process'
import os from 'node:os'
const KEYS = ['TERM','NO_COLOR','FORCE_COLOR','COLORTERM','TERM_PROGRAM','TERM_PROGRAM_VERSION','CI',
  'CI_NAME','GITHUB_ACTIONS','GITEA_ACTIONS','CIRCLECI','TRAVIS','APPVEYOR','GITLAB_CI','BUILDKITE',
  'DRONE','TEAMCITY_VERSION','TF_BUILD','AGENT_NAME','TMUX','CLAUDE_CODE_TMUX_TRUECOLOR']
for (const k of KEYS) delete process.env[k]
Object.defineProperty(process, 'platform', { value: 'linux' })
os.release = () => '5.15.0'
process.env.TERM = 'xterm-256color'
const tail = process.argv.slice(2) // e.g. ['--no-color']

const { createSupportsColor } = await import('./node_modules/chalk/source/vendor/supports-color/index.js')
const d = createSupportsColor({ isTTY: true }, {})
const chalk = (await import('chalk')).default
chalk.level = d ? d.level : 0
const { colorize } = await import('./src/ink/colorize.ts')
console.log(JSON.stringify({
  argv: tail, level: chalk.level,
  rgb: JSON.stringify(colorize('X', 'rgb(215, 119, 87)', 'foreground')),
  ansi256: JSON.stringify(colorize('X', 'ansi256(174)', 'foreground')),
}))
