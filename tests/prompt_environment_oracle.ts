// Execute source-extracted environment/model/date functions with fake local
// state. No home files, credentials, cloud calls, GUI, or shell execution.
// .loop/tools/bun-v1.3.5/bun-windows-x64/bun.exe tests/prompt_environment_oracle.ts
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'

const sourceHashes: Record<string, string> = {}
const source = (path: string) => {
  const text = readFileSync(new URL(`../${path}`, import.meta.url), 'utf8')
  sourceHashes[path] = createHash('sha256').update(text).digest('hex')
  return text.split('//# sourceMappingURL=')[0]!
}
const between = (text: string, start: string, end: string) => {
  const begin = text.indexOf(start), finish = text.indexOf(end, begin)
  assert(begin >= 0 && finish > begin, `source anchors missing: ${start}`)
  return text.slice(begin, finish).replace(/\bexport /g, '')
}
const evaluate = (text: string, scope: Record<string, unknown>, returned: string) =>
  new Function(...Object.keys(scope), new Bun.Transpiler({ loader: 'ts' })
    .transformSync(`${text}\nreturn ${returned}`))(...Object.values(scope))

const prompts = source('src/constants/prompts.ts')
const models = source('src/utils/model/model.ts')
const strings = source('src/utils/model/modelStrings.ts')
const context = source('src/utils/context.ts')
const providers = source('src/utils/model/providers.ts')
const environment = source('src/utils/envUtils.ts')
const undercover = source('src/utils/undercover.ts')
const common = source('src/constants/common.ts')

const functions = [
  between(environment, 'export function isEnvTruthy(', 'export function isEnvDefinedFalsy('),
  between(providers, 'export function getAPIProvider()', 'export function getAPIProviderForStatsig()'),
  'const MODEL_CONTEXT_SUFFIX_PATTERN = /\\[(\\d+)([km]?)\\]$/i',
  between(context, 'export function is1mContextDisabled()', 'export function stripModelContextSuffix('),
  between(strings, 'export function resolveOverriddenModel(', 'const updateBedrockModelStrings'),
  between(models, 'export function firstPartyNameToCanonical(', 'export function isClaudeModel('),
  between(models, 'function formatContextSuffixForDisplay(', 'export function normalizeModelStringForAPI('),
  between(undercover, 'export function isUndercover()', 'export function getUndercoverInstructions()'),
  between(prompts, "const FRONTIER_MODEL_NAME =", 'function getHooksSection()'),
  between(prompts, 'export function prependBullets(', 'function getSimpleIntroSection('),
  between(prompts, 'export async function computeEnvInfo(', 'export const DEFAULT_AGENT_PROMPT'),
].join('\n')

type Fixture = {
  cwd: string
  additionalWorkingDirectories?: string[]
  isGit: boolean
  isWorktree: boolean
  platform: string
  shell?: string
  osType: string
  osVersion: string
  osRelease: string
  modelId: string
  environment?: Record<string, string>
  modelOverrides?: Record<string, string>
  repoClass?: string | null
  settingsLoaded?: boolean
}
const baseline: Fixture = {
  cwd: '/fixture/project', isGit: true, isWorktree: false,
  platform: 'linux', shell: '/bin/bash',
  osType: 'Linux', osVersion: '#1 SMP', osRelease: '6.6.4',
  modelId: 'claude-sonnet-4-6',
}
let caseCount = 0
const outputHashes: string[] = []
function fixture(input: Fixture) {
  const calls: string[] = []
  const process = { env: { ...input.environment, SHELL: input.shell } }
  const fn = evaluate(functions, {
    process,
    env: { platform: input.platform },
    getInitialSettings: () => {
      assert.notEqual(input.settingsLoaded, false)
      return { modelOverrides: input.modelOverrides }
    },
    getRepoClassCached: () => input.repoClass ?? null,
    getCwd: () => input.cwd,
    getIsGit: async () => input.isGit,
    getCurrentWorktreeSession: () => input.isWorktree ? {} : null,
    osType: () => { calls.push('type'); return input.osType },
    osVersion: () => { calls.push('version'); return input.osVersion },
    osRelease: () => { calls.push('release'); return input.osRelease },
  }, '{computeEnvInfo, computeSimpleEnvInfo, getKnowledgeCutoff, getShellInfoLine, getUnameSR, getCanonicalName, getMarketingNameForModel, parseModelContextSuffix}')
  return { fn, calls }
}
function receipt(value: unknown) {
  caseCount++
  outputHashes.push(createHash('sha256').update(JSON.stringify(value)).digest('hex'))
}

const base = fixture(baseline)
const baseSimple = await base.fn.computeSimpleEnvInfo(baseline.modelId)
const family = "The most recent Claude model family is Claude 4.5/4.6. Model IDs \u2014 Opus 4.6: 'claude-opus-4-6', Sonnet 4.6: 'claude-sonnet-4-6', Haiku 4.5: 'claude-haiku-4-5-20251001'. When building AI applications, default to the latest and most capable Claude models."
const product = 'Claude Code is available as a CLI in the terminal, desktop app (Mac/Windows), web app (claude.ai/code), and IDE extensions (VS Code, JetBrains).'
const fast = 'Fast mode for Claude Code uses the same Claude Opus 4.6 model with faster output. It does NOT switch to a different model. It can be toggled with /fast.'
assert.equal(baseSimple, [
  '# Environment',
  'You have been invoked in the following environment: ',
  ' - Primary working directory: /fixture/project',
  '  - Is a git repository: true',
  ' - Platform: linux',
  ' - Shell: bash',
  ' - OS Version: Linux 6.6.4',
  ' - You are powered by the model named Sonnet 4.6. The exact model ID is claude-sonnet-4-6.',
  ' - Assistant knowledge cutoff is August 2025.',
  ` - ${family}`, ` - ${product}`, ` - ${fast}`,
].join('\n'))
const baseAgent = await base.fn.computeEnvInfo(baseline.modelId)
assert.equal(baseAgent, "Here is useful information about the environment you are running in:\n<env>\nWorking directory: /fixture/project\nIs directory a git repo: Yes\nPlatform: linux\nShell: bash\nOS Version: Linux 6.6.4\n</env>\nYou are powered by the model named Sonnet 4.6. The exact model ID is claude-sonnet-4-6.\n\nAssistant knowledge cutoff is August 2025.")
receipt({ case: 'exact-baseline', simple: baseSimple, agent: baseAgent })

const dirs = ['/fixture/other', '', '/fixture/other']
const directoryFixture = fixture({ ...baseline, additionalWorkingDirectories: dirs })
const dirsSimple = await directoryFixture.fn.computeSimpleEnvInfo(baseline.modelId, dirs)
const dirsAgent = await directoryFixture.fn.computeEnvInfo(baseline.modelId, dirs)
assert(dirsSimple.includes(' - Additional working directories:\n  - /fixture/other\n  - \n  - /fixture/other\n - Platform:'))
assert(dirsAgent.includes('Additional working directories: /fixture/other, , /fixture/other\nPlatform:'))
assert.equal(await directoryFixture.fn.computeSimpleEnvInfo(baseline.modelId, []), baseSimple)
receipt({ case: 'ordered-empty-duplicate-directories', simple: dirsSimple, agent: dirsAgent })

const worktreeWarning = 'This is a git worktree \u2014 an isolated copy of the repository. Run all commands from this directory. Do NOT `cd` to the original repository root.'
const worktreeFixture = fixture({ ...baseline, isWorktree: true, isGit: false })
const worktreeSimple = await worktreeFixture.fn.computeSimpleEnvInfo(baseline.modelId)
assert(worktreeSimple.includes(` - Primary working directory: /fixture/project\n - ${worktreeWarning}\n  - Is a git repository: false`))
assert(!(await worktreeFixture.fn.computeEnvInfo(baseline.modelId)).includes(worktreeWarning))
receipt({ case: 'worktree-session-not-git-boolean', simple: worktreeSimple })

for (const platform of ['linux', 'darwin', 'win32']) {
  for (const [shell, expected] of [
    [undefined, 'unknown'], ['', 'unknown'], ['/bin/bash-zsh', 'zsh'],
    ['/bin/bash', 'bash'], ['BASH', 'BASH'], ['pwsh.exe', 'pwsh.exe'], ['  ', '  '],
  ] as const) {
    const { fn, calls } = fixture({
      ...baseline, platform, shell,
      osType: platform === 'darwin' ? 'Darwin' : 'Windows_NT',
      osVersion: 'Windows 11 Pro', osRelease: '10.0.26100',
    })
    assert.equal(fn.getShellInfoLine(), `Shell: ${expected}${platform === 'win32' ? ' (use Unix shell syntax, not Windows \u2014 e.g., /dev/null not NUL, forward slashes in paths)' : ''}`)
    const uname = fn.getUnameSR()
    assert.equal(uname, `${platform === 'win32' ? 'Windows 11 Pro' : platform === 'darwin' ? 'Darwin' : 'Windows_NT'} 10.0.26100`)
    assert.deepEqual(calls, [platform === 'win32' ? 'version' : 'type', 'release'])
    receipt({ case: 'shell-and-uname', platform, shell, uname })
  }
}

const modelCases: Array<[string, string | undefined, string | null]> = [
  ['claude-opus-4-6', 'Opus 4.6', 'May 2025'],
  ['claude-opus-4-5-20251101', 'Opus 4.5', 'May 2025'],
  ['claude-opus-4-1-20250805', 'Opus 4.1', 'January 2025'],
  ['claude-opus-4-20250514', 'Opus 4', 'January 2025'],
  ['claude-sonnet-4-6', 'Sonnet 4.6', 'August 2025'],
  ['claude-sonnet-4-5-20250929', 'Sonnet 4.5', 'January 2025'],
  ['claude-sonnet-4-20250514', 'Sonnet 4', 'January 2025'],
  ['claude-haiku-4-5-20251001', 'Haiku 4.5', 'February 2025'],
  ['claude-3-7-sonnet-20250219', 'Claude 3.7 Sonnet', null],
  ['claude-3-5-sonnet-20241022', 'Claude 3.5 Sonnet', null],
  ['claude-3-5-haiku-20241022', 'Claude 3.5 Haiku', null],
  ['claude-3-opus-20240229', undefined, null],
  ['us.anthropic.claude-opus-4-6-v1:0', 'Opus 4.6', 'May 2025'],
  ['eu.anthropic.claude-sonnet-4-5-20250929-v1:0', 'Sonnet 4.5', 'January 2025'],
  ['arn:aws:bedrock:fixture:inference-profile/us.anthropic.claude-opus-4-6-v1:0', 'Opus 4.6', 'May 2025'],
  ['claude-sonnet-4-6@default', 'Sonnet 4.6', 'August 2025'],
  ['claude-opus-4-5@20251101', 'Opus 4.5', 'May 2025'],
  ['CLAUDE-SONNET-4-6[01M]', 'Sonnet 4.6 (with 1M context)', 'August 2025'],
  ['claude-opus-4-6[200000]', 'Opus 4.6 (with 200000 context)', 'May 2025'],
  ['claude-opus-4-6[001K]', 'Opus 4.6 (with 1K context)', 'May 2025'],
  ['claude-opus-4-6[0m]', 'Opus 4.6', 'May 2025'],
  ['claude-opus-4-6[-1m]', 'Opus 4.6', 'May 2025'],
  ['claude-opus-4-6[1.5m]', 'Opus 4.6', 'May 2025'],
  ['claude-opus-4-6[1g]', 'Opus 4.6', 'May 2025'],
  ['claude-opus-4-6[1m]tail', 'Opus 4.6', 'May 2025'],
  ['claude-sonnet-4-60', 'Sonnet 4.6', 'August 2025'],
  ['opus', undefined, null], ['sonnet', undefined, null],
  ['haiku', undefined, null], ['best', undefined, null],
  ['opusplan', undefined, null], ['PrivateDeployment', undefined, null],
  ['claude-haiku-4', undefined, null],
]
for (const [modelId, marketing, cutoff] of modelCases) {
  const { fn } = fixture({ ...baseline, modelId })
  assert.equal(fn.getMarketingNameForModel(modelId), marketing, modelId)
  assert.equal(fn.getKnowledgeCutoff(modelId), cutoff, modelId)
  const simple = await fn.computeSimpleEnvInfo(modelId)
  assert(simple.includes(marketing
    ? ` - You are powered by the model named ${marketing}. The exact model ID is ${modelId}.`
    : ` - You are powered by the model ${modelId}.`))
  receipt({ modelId, canonical: fn.getCanonicalName(modelId), marketing, cutoff })
}

for (const [model, expected] of [
  ['custom-deployment', 'custom-deployment'], ['  CUSTOM  ', '  custom  '],
  ['prefix:claude-9-2-new-model', 'claude-9-2-new'],
  ['prefix:claude-\u00e9clair', 'prefix:claude-\u00e9clair'],
] as const) {
  assert.equal(base.fn.getCanonicalName(model), expected)
  receipt({ case: 'canonical-fallback', model, expected })
}
for (const [model, suffix] of [
  ['\uFEFFclaude-sonnet-4-6 [001M] \uFEFF', '[1m]'],
  ['fixture[9007199254740993]', '[9007199254740992]'],
  ['fixture[1000000000000000000000]', '[1e+21]'],
  ['fixture[99999999999999999999999999999999999999999]', '[1e+41]'],
  [`fixture[${'9'.repeat(400)}]`, undefined],
  ['[1m]', undefined],
] as const) {
  assert.equal(base.fn.parseModelContextSuffix(model)?.suffixText, suffix)
  receipt({ case: 'numeric-suffix', model, suffix })
}
const disabled = fixture({
  ...baseline, environment: { CLAUDE_CODE_DISABLE_1M_CONTEXT: ' YES ' },
})
assert.equal(disabled.fn.getMarketingNameForModel('claude-opus-4-6[1m]'), 'Opus 4.6')
assert.equal(disabled.fn.getKnowledgeCutoff('claude-opus-4-6[1m]'), 'May 2025')
receipt({ case: 'context-disabled' })

const modelOverrides = {
  'claude-opus-4-5-20251101': 'fixture-arn',
  'claude-sonnet-4-6': 'fixture-arn',
}
const overridden = fixture({ ...baseline, modelId: 'fixture-arn', modelOverrides })
assert.equal(overridden.fn.getMarketingNameForModel('fixture-arn'), 'Opus 4.5')
assert.equal(overridden.fn.getKnowledgeCutoff('fixture-arn'), 'May 2025')
assert.equal(overridden.fn.getMarketingNameForModel('fixture-arn[1m]'), undefined)
assert.equal(overridden.fn.getKnowledgeCutoff('FIXTURE-ARN'), null)
assert.equal(fixture({ ...baseline, settingsLoaded: false }).fn.getCanonicalName('fixture-arn'), 'fixture-arn')
receipt({ case: 'overrides-first-exact-raw-match', simple: await overridden.fn.computeSimpleEnvInfo('fixture-arn') })

for (const environment of [
  { CLAUDE_CODE_USE_FOUNDRY: '1' },
  { CLAUDE_CODE_USE_FOUNDRY: '1', CLAUDE_CODE_USE_VERTEX: '1' },
  { CLAUDE_CODE_USE_FOUNDRY: '1', CLAUDE_CODE_USE_BEDROCK: '1' },
]) {
  const { fn } = fixture({ ...baseline, environment })
  const foundryOnly = !environment.CLAUDE_CODE_USE_VERTEX && !environment.CLAUDE_CODE_USE_BEDROCK
  assert.equal(fn.getMarketingNameForModel(baseline.modelId), foundryOnly ? undefined : 'Sonnet 4.6')
  assert.equal(fn.getKnowledgeCutoff(baseline.modelId), 'August 2025')
  receipt({ case: 'foundry-name-and-provider-precedence', environment })
}

for (const [environment, repoClass, hidden] of [
  [{ USER_TYPE: 'ant' }, null, true],
  [{ USER_TYPE: 'ant' }, 'external', true],
  [{ USER_TYPE: 'ant' }, 'internal', false],
  [{ USER_TYPE: 'ant', CLAUDE_CODE_UNDERCOVER: '1' }, 'internal', true],
  [{ CLAUDE_CODE_UNDERCOVER: '1' }, null, false],
] as const) {
  const { fn } = fixture({ ...baseline, environment, repoClass })
  const simple = await fn.computeSimpleEnvInfo(baseline.modelId)
  const agent = await fn.computeEnvInfo(baseline.modelId)
  assert.equal(simple.includes('powered by'), !hidden)
  assert.equal(simple.includes(product), !hidden)
  assert.equal(simple.includes(fast), !hidden)
  assert(simple.includes('Assistant knowledge cutoff is August 2025.'))
  if (hidden) assert(agent.endsWith('</env>\n\n\nAssistant knowledge cutoff is August 2025.'))
  receipt({ case: 'actual-undercover-branch-retains-cutoff', environment, repoClass, hidden, simple, agent })
}

const dateFunctions = between(common, 'export function getLocalISODate()', '// Returns "Month YYYY"')
let dateCalls = 0
const fakeProcess: { env: { CLAUDE_CODE_OVERRIDE_DATE?: string } } = { env: {} }
const dates = evaluate(dateFunctions, {
  process: fakeProcess,
  Date: class {
    constructor() { dateCalls++ }
    getFullYear() { return 2026 }
    getMonth() { return 0 }
    getDate() { return 2 }
  },
  memoize: (fn: () => unknown) => {
    let populated = false, value: unknown
    return () => {
      if (!populated) { value = fn(); populated = true }
      return value
    }
  },
}, '{getLocalISODate, getSessionStartDate}')
assert.equal(dates.getLocalISODate(), '2026-01-02')
fakeProcess.env.CLAUDE_CODE_OVERRIDE_DATE = ''
assert.equal(dates.getLocalISODate(), '2026-01-02')
fakeProcess.env.CLAUDE_CODE_OVERRIDE_DATE = 'test-date'
assert.equal(dates.getLocalISODate(), 'test-date')
assert.equal(dates.getSessionStartDate(), 'test-date')
fakeProcess.env.CLAUDE_CODE_OVERRIDE_DATE = 'changed-after-start'
assert.equal(dates.getSessionStartDate(), 'test-date')
assert.equal(dates.getLocalISODate(), 'changed-after-start')
assert.equal(dateCalls, 2)
receipt({ case: 'date-local-override-and-session-memoization' })

console.log(JSON.stringify({
  case: 'receipt', bun: Bun.version, cases: caseCount, sourceHashes,
  outputsSha256: createHash('sha256').update(outputHashes.join('\n')).digest('hex'),
  coverage: [
    'exact-simple-agent-spacing', 'ordered-duplicate-empty-additional-directories',
    'worktree-session', 'platform-shell-uname', 'canonical-and-marketing-models',
    'aws-vertex-forms', 'bare-aliases-not-resolved', 'model-overrides',
    'context-suffix-number-precision', 'context-disable', 'foundry-precedence',
    'undercover-cutoff', 'local-date-override-session-cache',
  ],
}))
