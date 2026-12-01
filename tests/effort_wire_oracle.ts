// Source-extracted request builders with fake environment and inputs.
// No imports of the legacy runtime, credentials, settings, SDKs, or network.
// .loop/tools/bun-v1.3.5/bun-windows-x64/bun.exe tests/effort_wire_oracle.ts
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'

const sourceHashes: Record<string, string> = {}
function source(path: string) {
  const text = readFileSync(new URL(`../${path}`, import.meta.url), 'utf8')
  sourceHashes[path] = createHash('sha256').update(text).digest('hex')
  return text.split('//# sourceMappingURL=')[0]!
}
function between(text: string, start: string, end: string) {
  const begin = text.indexOf(start), finish = text.indexOf(end, begin)
  assert(begin >= 0 && finish > begin, `source anchors missing: ${start}`)
  return text.slice(begin, finish).replace(/\bexport /g, '')
}
function evaluate(text: string, scope: Record<string, unknown>, returned: string) {
  const js = new Bun.Transpiler({ loader: 'ts' }).transformSync(`${text}\nreturn ${returned}`)
  return new Function(...Object.keys(scope), js)(...Object.values(scope))
}

const env: Record<string, string | undefined> = {}
let provider = 'firstParty'
const isEnvTruthy = evaluate(
  between(source('src/utils/envUtils.ts'), 'export function isEnvTruthy(', 'export function isEnvDefinedFalsy('),
  {}, 'isEnvTruthy',
)
const common = {
  process: { env }, isEnvTruthy, getAPIProvider: () => provider,
  resolveAntModel: () => undefined,
}
const modelSource = source('src/utils/model/model.ts')
const canonical = evaluate(
  between(modelSource, 'export function firstPartyNameToCanonical(', 'export function getCanonicalName('),
  {}, 'firstPartyNameToCanonical',
)
const capabilitySource = source('src/utils/model/modelSupportOverrides.ts')
const capabilityOverride = evaluate(
  capabilitySource.replace(/^import .*\r?\n/gm, '').replace(/\bexport /g, ''),
  { ...common, memoize: (fn: unknown) => fn }, 'get3PModelCapabilityOverride',
)
const effortSource = source('src/utils/effort.ts')
const [supportsEffort, supportsMax] = evaluate(
  between(effortSource, 'export function modelSupportsEffort(', 'export function isEffortLevel('),
  { ...common, get3PModelCapabilityOverride: capabilityOverride },
  '[modelSupportsEffort, modelSupportsMaxEffort]',
)
const resolveEffort = evaluate(
  between(effortSource, 'export function resolveAppliedEffort(', 'export function getDisplayedEffortLevel('),
  { getEffortEnvOverride: () => undefined, getDefaultEffortForModel: () => undefined,
    modelSupportsMaxEffort: supportsMax }, 'resolveAppliedEffort',
)
const thinkingSource = source('src/utils/thinking.ts')
const [supportsThinking, supportsAdaptive] = evaluate(
  between(thinkingSource, 'export function modelSupportsThinking(', 'export function shouldEnableThinkingByDefault('),
  { ...common, getCanonicalName: canonical, get3PModelCapabilityOverride: capabilityOverride },
  '[modelSupportsThinking, modelSupportsAdaptiveThinking]',
)
const defaultThinking = evaluate(
  thinkingSource.slice(thinkingSource.indexOf('export function shouldEnableThinkingByDefault(')).replace(/\bexport /g, ''),
  { ...common, getSettingsWithErrors: () => ({ settings: {} }) },
  'shouldEnableThinkingByDefault',
)
const mainThinkingSnippet = between(source('src/main.tsx'),
  '    let thinkingEnabled = shouldEnableThinkingByDefault();', '    logForDiagnosticsNoPII(')
const mainThinkingRows = []
for (const maxTokens of ['2048tail', '  +4096tokens', '0', '-1', 'invalid', undefined]) {
  env.MAX_THINKING_TOKENS = maxTokens
  for (const mode of [undefined, 'disabled', 'enabled', 'adaptive']) {
    const thinking = evaluate(mainThinkingSnippet, {
      ...common, shouldEnableThinkingByDefault: defaultThinking,
      options: { thinking: mode },
    }, 'thinkingConfig')
    assert.deepEqual(thinking, mode === 'disabled' ? { type: 'disabled' }
      : mode === 'enabled' || mode === 'adaptive' || maxTokens === undefined ? { type: 'adaptive' }
      : parseInt(maxTokens, 10) > 0 ? { type: 'enabled', budgetTokens: parseInt(maxTokens, 10) }
      : { type: 'disabled' })
    mainThinkingRows.push({ input: { mode, MAX_THINKING_TOKENS: maxTokens }, thinking })
  }
}
delete env.MAX_THINKING_TOKENS
const modelMaxTokens = evaluate(
  between(source('src/utils/context.ts'), 'export function getModelMaxOutputTokens(', 'export function getMaxThinkingTokensForModel('),
  { ...common, getCanonicalName: canonical, getModelCapability: () => undefined,
    MAX_OUTPUT_TOKENS_DEFAULT: 32_000, MAX_OUTPUT_TOKENS_UPPER_LIMIT: 64_000 },
  'getModelMaxOutputTokens',
)
const betaSource = source('src/constants/betas.ts')
const effortBeta = evaluate(
  between(betaSource, 'export const EFFORT_BETA_HEADER', 'export const TASK_BUDGETS_BETA_HEADER'),
  {}, 'EFFORT_BETA_HEADER',
)
assert.equal(effortBeta, 'effort-2025-11-24')
const claudeSource = source('src/services/api/claude.ts')
const configure = evaluate(
  between(claudeSource, 'function configureEffortParams(', '// output_config.task_budget'),
  { ...common, modelSupportsEffort: supportsEffort, EFFORT_BETA_HEADER: effortBeta },
  'configureEffortParams',
)
const thinkingSnippet = between(claudeSource, '    const hasThinking =', '    // Get API context management')
function anthropic(model: string, effort: string | undefined, thinkingConfig: unknown, maxOutputTokens = 32_000) {
  const appliedEffort = resolveEffort(model, effort)
  const outputConfig = {}, extraBodyParams = {}, betas: string[] = []
  configure(appliedEffort, outputConfig, extraBodyParams, betas, model)
  const thinking = evaluate(thinkingSnippet, {
    ...common, thinkingConfig, options: { model }, maxOutputTokens,
    modelSupportsThinking: supportsThinking, modelSupportsAdaptiveThinking: supportsAdaptive,
    getMaxThinkingTokensForModel: (name: string) => modelMaxTokens(name).upperLimit - 1,
  }, 'thinking')
  return { appliedEffort, outputConfig, extraBodyParams, betas, thinking }
}
const fakeBlocks = (content: unknown) =>
  typeof content === 'string' ? [{ type: 'text', text: content }] : content
const converterScope = { ...common, toBlocks: fakeBlocks, getToolDefinitions: () => undefined }
const chat = evaluate(
  between(source('src/services/api/openaiCompat.ts'), 'function toDataUrl(', 'export async function createOpenAICompatStream('),
  converterScope, 'convertAnthropicRequestToOpenAI',
)
const responses = evaluate(
  between(source('src/services/api/openaiResponsesCompat.ts'), 'function mapEffortToResponsesReasoning(', 'export async function createOpenAIResponsesStream('),
  converterScope, 'convertAnthropicRequestToOpenAIResponses',
)
const gemini = evaluate(
  between(source('src/services/api/geminiCompat.ts'), 'function getToolNameById(', 'export async function createGeminiCompatStream('),
  converterScope, 'convertAnthropicRequestToGemini',
)
const request = { model: 'fake-model', messages: [{ role: 'user', content: 'hello' }], max_tokens: 32_000 }
const converterRows = []
for (const effort of ['none', 'low', 'medium', 'high', 'max', undefined]) {
  for (const thinking of [undefined, { type: 'disabled' }, { type: 'adaptive' }, { type: 'enabled', budget_tokens: 2048 }]) {
    const input = { ...request, effort, thinking }
    const c = chat(input), r = responses(input), g = gemini(input)
    assert(!('reasoning_effort' in c), 'legacy Chat does not send reasoning_effort')
    assert.equal(c.enable_thinking, thinking?.type === 'adaptive' || thinking?.type === 'enabled')
    assert.equal(c.thinking_budget, thinking?.type === 'enabled' ? 2048 : undefined)
    const enabled = thinking?.type === 'adaptive' || thinking?.type === 'enabled'
    assert.deepEqual(r.reasoning, enabled && effort !== 'none'
      ? { effort: effort === 'max' ? 'high' : effort ?? 'medium', summary: 'auto' } : undefined)
    const budgets = { none: 0, low: 1024, medium: 4096, high: 8192, max: 8192 }
    assert.deepEqual(g.generationConfig.thinkingConfig, enabled && effort !== 'none'
      ? { includeThoughts: true, ...(effort ? { thinkingBudget: budgets[effort] } : {}) } : undefined)
    converterRows.push({ input: { effort, thinking }, chat: c, responses: r, gemini: g })
  }
}

const anthropicRows = []
for (provider of ['firstParty', 'bedrock', 'vertex']) {
  for (const model of ['claude-opus-4-6', 'claude-sonnet-4-6', 'claude-sonnet-4-5', 'claude-haiku-4-5', 'claude-3-7-sonnet', 'future-model']) {
    for (const effort of ['none', 'low', 'medium', 'high', 'max', undefined]) {
      for (const thinkingConfig of [{ type: 'disabled' }, { type: 'adaptive' }, { type: 'enabled', budgetTokens: 2048 }]) {
        const output = anthropic(model, effort, thinkingConfig)
        assert.equal(output.appliedEffort, effort === 'max' && model !== 'claude-opus-4-6' ? 'high' : effort)
        if (model === 'claude-opus-4-6') {
          assert.deepEqual(output.outputConfig, effort ? { effort } : {})
          assert.deepEqual(output.betas, [effortBeta])
        }
        if (thinkingConfig.type === 'disabled') assert.equal(output.thinking, undefined)
        if (model === 'claude-sonnet-4-5' && thinkingConfig.type === 'adaptive')
          assert.deepEqual(output.thinking, { type: 'enabled', budget_tokens: 31_999 })
        anthropicRows.push({ input: { provider, model, effort, thinkingConfig }, output })
      }
    }
  }
}
provider = 'bedrock'
env.ANTHROPIC_DEFAULT_OPUS_MODEL = 'custom-pinned-model'
env.ANTHROPIC_DEFAULT_OPUS_MODEL_SUPPORTED_CAPABILITIES = 'effort,max_effort,thinking,adaptive_thinking'
assert.deepEqual(anthropic('custom-pinned-model', 'max', { type: 'adaptive' }).thinking, { type: 'adaptive' })
assert.deepEqual(anthropic('custom-pinned-model', 'max', { type: 'adaptive' }).outputConfig, { effort: 'max' })
env.CLAUDE_CODE_DISABLE_ADAPTIVE_THINKING = '1'
assert.deepEqual(anthropic('custom-pinned-model', 'high', { type: 'enabled', budgetTokens: 2048 }).thinking,
  { type: 'enabled', budget_tokens: 2048 })
env.CLAUDE_CODE_DISABLE_THINKING = '1'
assert.equal(anthropic('custom-pinned-model', 'high', { type: 'adaptive' }).thinking, undefined)

const output = {
  sourceHashes,
  richOptionsContract: {
    thinking_mode: 'Explicit disabled/adaptive/enabled is independent of effort; a manual budget is not represented.',
    reasoning_effort: 'Without thinking_mode, selected named effort uses the historical adaptive thinking intent.',
    selectedNone: 'Without thinking_mode, none uses disabled intent; Anthropic configureEffortParams still emits effort:none when supported.',
    unset: 'Retain the Rust default: no effort or thinking configuration.',
    safety: 'Source request-shape evidence only; no real vendor acceptance or signed-history replay is asserted.',
  },
  mainThinkingRows, converterRows, anthropicRows,
}
console.log(JSON.stringify(process.argv.includes('--summary')
  ? { sourceHashes, richOptionsContract: output.richOptionsContract,
      cases: { mainThinking: mainThinkingRows.length, converters: converterRows.length, anthropic: anthropicRows.length },
      status: 'passed' }
  : output, null, 2))
