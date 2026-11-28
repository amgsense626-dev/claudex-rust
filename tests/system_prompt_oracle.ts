// Execute the real prompt functions with deterministic session inputs.
// --generate updates checked-in text assets; normal runs only verify them.
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { readFileSync, mkdirSync, writeFileSync } from 'node:fs'

const hashes: Record<string, string> = {}
const read = (path: string) => {
  const text = readFileSync(new URL(`../${path}`, import.meta.url), 'utf8')
  hashes[path] = createHash('sha256').update(text).digest('hex')
  return text.split('//# sourceMappingURL=')[0]!
}
const between = (text: string, start: string, end?: string) => {
  const a = text.indexOf(start), b = end ? text.indexOf(end, a) : text.length
  assert(a >= 0 && b > a, `missing source anchors: ${start}`)
  return text.slice(a, b).replace(/\bexport /g, '')
}
const compile = (text: string, scope: Record<string, unknown>, result: string) =>
  new Function(...Object.keys(scope), new Bun.Transpiler({ loader: 'ts' })
    .transformSync(`${text}\nreturn ${result}`))(...Object.values(scope))
const prompts = read('src/constants/prompts.ts')
const split = compile(
  between(read('src/utils/api.ts'), 'export function splitSysPromptPrefix(', 'export function appendSystemContext('),
  {
    shouldUseGlobalCacheScope: () => false, CLI_SYSPROMPT_PREFIXES: new Set(),
    SYSTEM_PROMPT_DYNAMIC_BOUNDARY: '__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__', logEvent: () => {},
  }, 'splitSysPromptPrefix',
)
assert.deepEqual(split(['guide', 'more']), [{ text: 'guide\n\nmore', cacheScope: 'org' }])
assert.deepEqual(split(['', 'more']), [{ text: 'more', cacheScope: 'org' }])
assert.deepEqual(split(['guide', '']), [{ text: 'guide', cacheScope: 'org' }])
const cyber = compile(read('src/constants/cyberRiskInstruction.ts').replace(/\bexport /g, ''),
  {}, 'CYBER_RISK_INSTRUCTION')
const macro = compile(between(read('src/bootstrapMacro.ts'), 'const defaultMacro:', 'export function ensureBootstrapMacro'),
  { pkg: {} }, 'defaultMacro')
const state = {
  ant: false, interactive: false, repl: false, embedded: false, fork: false,
  explore: false, simple: false, boundary: false, skills: false,
  outputStyle: null as any, language: undefined as string | undefined,
  memory: null as string | null, scratchpad: null as string | null,
  mcpDelta: false,
}
const scope = {
  process: { get env() { return { USER_TYPE: state.ant ? 'ant' : '', CLAUDE_CODE_SIMPLE: state.simple ? '1' : '' } } },
  MACRO: macro, CYBER_RISK_INSTRUCTION: cyber,
  ASK_USER_QUESTION_TOOL_NAME: 'AskUserQuestion', AGENT_TOOL_NAME: 'Agent',
  FILE_WRITE_TOOL_NAME: 'Write', FILE_READ_TOOL_NAME: 'Read', FILE_EDIT_TOOL_NAME: 'Edit',
  TODO_WRITE_TOOL_NAME: 'TodoWrite', TASK_CREATE_TOOL_NAME: 'TaskCreate', BASH_TOOL_NAME: 'Bash',
  GLOB_TOOL_NAME: 'Glob', GREP_TOOL_NAME: 'Grep', SKILL_TOOL_NAME: 'Skill',
  VERIFICATION_AGENT_TYPE: 'verification', EXPLORE_AGENT: { agentType: 'Explore' },
  EXPLORE_AGENT_MIN_QUERIES: 3,
  isReplModeEnabled: () => state.repl, hasEmbeddedSearchTools: () => state.embedded,
  isForkSubagentEnabled: () => state.fork,
  getIsNonInteractiveSession: () => !state.interactive,
  areExplorePlanAgentsEnabled: () => state.explore,
  feature: () => false, getFeatureValue_CACHED_MAY_BE_STALE: (_: string, fallback: any) => fallback,
  DISCOVER_SKILLS_TOOL_NAME: null, getCachedMCConfigForFRC: null,
  proactiveModule: null, BRIEF_PROACTIVE_SECTION: null, briefToolModule: null,
  isEnvTruthy: (value: unknown) => value === '1', getCwd: () => '/fixture/project',
  getSessionStartDate: () => '2026-10-12',
  getSkillToolCommands: async () => state.skills ? [{ name: 'fixture' }] : [],
  getOutputStyleConfig: async () => state.outputStyle,
  computeSimpleEnvInfo: async () => '# Environment\n - Primary working directory: /fixture/project',
  getInitialSettings: () => ({ language: state.language }),
  loadMemoryPrompt: async () => state.memory,
  isUndercover: () => false, getAntModelOverrideConfig: () => null,
  isMcpInstructionsDeltaEnabled: () => state.mcpDelta,
  isScratchpadEnabled: () => state.scratchpad !== null,
  getScratchpadDir: () => state.scratchpad,
  shouldUseGlobalCacheScope: () => state.boundary,
  SYSTEM_PROMPT_DYNAMIC_BOUNDARY: '__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__',
  systemPromptSection: (_: string, compute: any) => compute,
  DANGEROUS_uncachedSystemPromptSection: (_: string, compute: any) => compute,
  resolveSystemPromptSections: async (sections: any[]) =>
    (await Promise.all(sections.map(compute => compute()))).filter(value => value !== null),
}
const funcs = compile(
  between(prompts, 'function getHooksSection()', 'export async function computeEnvInfo(')
  + between(prompts, 'export function getScratchpadInstructions()'),
  scope,
  '{ getSimpleIntroSection, getSimpleSystemSection, getSimpleDoingTasksSection, getActionsSection, getUsingYourToolsSection, getSessionSpecificGuidanceSection, getAgentToolSection, getSimpleToneAndStyleSection, getOutputEfficiencySection, getSystemPrompt, getScratchpadInstructions, SUMMARIZE_TOOL_RESULTS_SECTION }',
)
const assets: Record<string, string> = {}
for (const ant of [false, true]) {
  state.ant = ant
  const suffix = ant ? '_ant' : ''
  assets[`doing${suffix}`] = funcs.getSimpleDoingTasksSection()
  assets[`tone${suffix}`] = funcs.getSimpleToneAndStyleSection()
  assets[`efficiency${suffix}`] = funcs.getOutputEfficiencySection()
}
state.ant = false
assets.intro = funcs.getSimpleIntroSection(null)
assets.intro_style = funcs.getSimpleIntroSection({ name: 'fixture' })
assets.system = funcs.getSimpleSystemSection()
assets.actions = funcs.getActionsSection()
assets.summarize = funcs.SUMMARIZE_TOOL_RESULTS_SECTION
for (const embedded of [false, true]) for (const repl of [false, true]) {
  state.embedded = embedded; state.repl = repl
  for (const task of ['none', 'TaskCreate', 'TodoWrite']) {
    assets[`tools_${Number(embedded)}_${Number(repl)}_${task}`] =
      funcs.getUsingYourToolsSection(new Set(task === 'none' ? [] : [task]))
  }
}
state.embedded = false; state.repl = false
const bullets = (value: string | null) => value?.split('\n').slice(1).map(line => {
  assert(line.startsWith(' - ')); return line.slice(3)
}) ?? []
assets.session_ask = bullets(funcs.getSessionSpecificGuidanceSection(new Set(['AskUserQuestion']), []))[0]!
state.interactive = true
assets.session_interactive = bullets(funcs.getSessionSpecificGuidanceSection(new Set(), []))[0]!
state.interactive = false
assets.session_agent = funcs.getAgentToolSection()
state.fork = true
assets.session_fork = funcs.getAgentToolSection()
state.fork = false; state.explore = true
for (const embedded of [false, true]) {
  state.embedded = embedded
  const lines = bullets(funcs.getSessionSpecificGuidanceSection(new Set(['Agent']), []))
  assets[`session_search_${Number(embedded)}`] = lines[1]!
  assets[`session_explore_${Number(embedded)}`] = lines[2]!
}
assets.session_skills = bullets(funcs.getSessionSpecificGuidanceSection(new Set(['Skill']), [{}]))[0]!
state.embedded = false; state.explore = false
state.scratchpad = '__DOGE_SCRATCHPAD_PATH__'
assets.scratchpad = funcs.getScratchpadInstructions()
state.scratchpad = null

const cases: any[] = []
const scenario = async (name: string, change: Partial<typeof state>, tools: string[], mcp?: any[]) => {
  Object.assign(state, { ant: false, interactive: false, repl: false, embedded: false, fork: false,
    explore: false, simple: false, boundary: false, skills: false, outputStyle: null,
    language: undefined, memory: null, scratchpad: null, mcpDelta: false }, change)
  const sections = await funcs.getSystemPrompt(tools.map(name => ({ name })), 'fixture', [], mcp)
  cases.push({ name, input: { ...state, language: state.language ?? null, tools, mcp: mcp ?? [] }, sections })
}
await scenario('normal', {}, ['TaskCreate', 'Agent'])
await scenario('all-session-guidance', { interactive: true, explore: true, skills: true },
  ['AskUserQuestion', 'Skill', 'Agent', 'TodoWrite'])
await scenario('no-tools', {}, [])
await scenario('bare', { simple: true, language: 'French', memory: 'not-visible' }, ['Agent'])
await scenario('noncoding-style', { outputStyle: { name: 'Poetry', prompt: 'Use verse.' }, language: 'French' }, [])
await scenario('coding-style', { outputStyle: { name: 'Fixture', prompt: 'Explain.', keepCodingInstructions: true } }, [])
await scenario('memory-scratchpad-mcp', { memory: '# auto memory\nfixture', scratchpad: '/fixture/scratchpad' },
  [], [{ type: 'connected', name: 'alpha', instructions: 'First.' },
    { type: 'failed', name: 'beta', instructions: 'Hidden.' },
    { type: 'connected', name: 'gamma', instructions: 'Third.' }])
await scenario('mcp-delta', { mcpDelta: true }, [], [{ type: 'connected', name: 'alpha', instructions: 'Hidden.' }])
await scenario('repl', { repl: true }, ['TodoWrite'])
await scenario('embedded', { embedded: true, explore: true }, ['Agent', 'TaskCreate'])
await scenario('fork', { fork: true, interactive: true, explore: true }, ['Agent'])
await scenario('ant', { ant: true, boundary: true }, ['TaskCreate'])

// Compare full section arrays, including empty REPL tool sections and boundary.
const generated = { assets, cases }
const target = new URL('../rust/prompts/source_sections.json', import.meta.url)
if (process.argv.includes('--generate')) {
  mkdirSync(new URL('../rust/prompts/', import.meta.url), { recursive: true })
  writeFileSync(target, JSON.stringify(generated, null, 2) + '\n')
} else {
  assert.deepEqual(JSON.parse(readFileSync(target, 'utf8')), generated)
}
console.log(JSON.stringify({ cases: cases.length, assets: Object.keys(assets).length, sourceHashes: hashes }))
