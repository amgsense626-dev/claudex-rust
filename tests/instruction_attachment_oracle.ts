// Actual retained attachment renderer, merge helpers and lazy phase walker.
// Fake loaders/cache/hook sinks only; no credentials, subprocesses or writes.
// bun tests/instruction_attachment_oracle.ts
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { posix as path } from 'node:path'
import ignore from 'ignore'

const hashes: Record<string, string> = {}
function source(name: string) {
  const raw = readFileSync(new URL(`../${name}`, import.meta.url), 'utf8')
  hashes[name] = createHash('sha256').update(raw).digest('hex')
  return raw.split('//# sourceMappingURL=')[0]!.replace(/\r\n/g, '\n')
}
function between(text: string, start: string, end: string) {
  const begin = text.indexOf(start), finish = text.indexOf(end, begin)
  assert(begin >= 0 && finish > begin, `source anchors missing: ${start}`)
  return text.slice(begin, finish).replace(/\bexport /g, '')
}
function evaluate(text: string, scope: Record<string, unknown>, returned: string) {
  return new Function(...Object.keys(scope),
    new Bun.Transpiler({ loader: 'ts' }).transformSync(`${text}\nreturn ${returned}`),
  )(...Object.values(scope))
}
const messages = source('src/utils/messages.ts')
const attachments = source('src/utils/attachments.ts')
const memorySource = source('src/utils/claudemd.ts')
const FakeDate = class { static now() { return 1000 } toISOString() { return '2026-10-12T00:00:00.000Z' } }
const createUserMessage = evaluate(between(messages, 'export function createUserMessage(', 'export function prepareUserContent('), {
  randomUUID: () => 'fake-user-id', Date: FakeDate, NO_CONTENT_MESSAGE: 'no content',
}, 'createUserMessage')
const wrap = evaluate(between(messages, 'export function wrapInSystemReminder(', 'function getPlanModeInstructions('), {}, '{wrapInSystemReminder, wrapMessagesInSystemReminder}')
const normalizeAttachmentForAPI = evaluate(between(messages, 'export function normalizeAttachmentForAPI(', 'function createToolResultMessage<'), {
  ...wrap, createUserMessage, isAgentSwarmsEnabled: () => false, feature: () => false,
}, 'normalizeAttachmentForAPI')
const merge = evaluate(
  between(messages, 'export function mergeUserMessagesAndToolResults(', '// Sometimes the API returns empty messages'),
  { last: (list: any[]) => list.at(-1), feature: () => false,
    checkStatsigFeatureGate_CACHED_MAY_BE_STALE: () => false,
    isToolReferenceBlock: (block: any) => block.type === 'tool_reference' },
  '{mergeUserMessagesAndToolResults, mergeUserMessages, mergeUserContentBlocks}',
)
const memoryFilesToAttachments = evaluate(between(attachments, 'function isInstructionsMemoryType(', '/**\n * Loads nested memory files for a given file path'), {
  hasInstructionsLoadedHook: () => false, relative: path.relative,
  getCwd: () => '/fixture/project', Date: FakeDate,
}, 'memoryFilesToAttachments')
const file = (name: string, type = 'Project', globs?: string[]) => ({
  path: name, type, content: `prepared ${path.basename(name)}`, globs,
})
const context = () => ({ readFileState: new Map(), loadedNestedMemoryPaths: new Set() })
const output: unknown[] = []
const transformed = {
  ...file('/fixture/project/src/CLAUDE.md'),
  content: 'instruction body',
  rawContent: '---\nname: example\n---\ninstruction body\n<!-- hidden -->',
  contentDiffersFromDisk: true,
}
const cache = context()
const logical = memoryFilesToAttachments([transformed], cache, '/fixture/project/src/a.rs')
const rendered = normalizeAttachmentForAPI(logical[0])
assert.equal(rendered.length, 1)
assert.equal(rendered[0].isMeta, true)
assert.equal(rendered[0].message.content,
  '<system-reminder>\nContents of /fixture/project/src/CLAUDE.md:\n\ninstruction body\n</system-reminder>')
assert.equal(cache.readFileState.get(transformed.path).content, transformed.rawContent)
assert.equal(cache.readFileState.get(transformed.path).isPartialView, true)
assert.equal(cache.readFileState.get(transformed.path).offset, undefined)
assert.equal(cache.readFileState.get(transformed.path).limit, undefined)
assert.equal(memoryFilesToAttachments([transformed], cache).length, 0)
cache.readFileState.clear()
assert.equal(memoryFilesToAttachments([transformed], cache).length, 0, 'non-evicting loaded set blocks re-injection')
output.push({ case: 'actual-nested-render-and-partial-raw-cache', wire: rendered[0].message.content })
const priorRead = context()
priorRead.readFileState.set(transformed.path, { content: 'real read' })
assert.equal(memoryFilesToAttachments([transformed], priorRead).length, 0)
assert.equal(priorRead.loadedNestedMemoryPaths.size, 0, 'a prior Read does not populate attachment loaded set')
priorRead.readFileState.clear()
assert.equal(memoryFilesToAttachments([transformed], priorRead).length, 1)
output.push({ case: 'read-cache-skip-is-not-a-loaded-set-seed' })

const tr = (id: string, content: any) => ({ type: 'tool_result', tool_use_id: id, content })
const batch = createUserMessage({ content: [tr('read', 'read text'), tr('glob', 'glob text')] })
const plain = merge.mergeUserMessagesAndToolResults(batch, rendered[0])
assert.deepEqual(plain.message.content, [
  tr('read', 'read text'),
  tr('glob', `glob text\n\n${rendered[0].message.content}`),
])
const refs = [{ type: 'tool_reference', tool_name: 'mcp__one__fixture_echo' }]
const refLast = merge.mergeUserMessagesAndToolResults(
  createUserMessage({ content: [tr('read', 'read text'), tr('search', refs)] }), rendered[0],
)
assert.deepEqual(refLast.message.content, [tr('read', 'read text'), tr('search', refs),
  { type: 'text', text: rendered[0].message.content }])
// The real normalization adds a text boundary to a tool-reference message.
const boundaryLiteral = messages.match(/const TOOL_REFERENCE_TURN_BOUNDARY = '([^']+)'/)![1]!
assert.equal(boundaryLiteral, 'Tool loaded.')
const refThenRead = merge.mergeUserMessagesAndToolResults(
  createUserMessage({ content: [tr('search', refs), tr('read', 'read text'), { type: 'text', text: boundaryLiteral }] }), rendered[0],
)
assert.deepEqual(refThenRead.message.content, [
  tr('search', refs), tr('read', 'read text'), { type: 'text', text: boundaryLiteral },
  { type: 'text', text: rendered[0].message.content },
])
output.push({ case: 'default-string-result-smoosh-after-entire-batch', blocks: plain.message.content })
output.push({ case: 'reference-array-cannot-absorb-instruction-text', lastReference: refLast.message.content, referenceThenRead: refThenRead.message.content })

const referenceTest = evaluate(between(messages, 'function contentHasToolReference(', '/**\n * Ensure all text content'), {
  isToolReferenceBlock: (block: any) => block.type === 'tool_reference',
}, 'contentHasToolReference')
const isToolResultMessage = evaluate(between(messages, 'function isToolResultMessage(', 'export function mergeUserMessages('), {}, 'isToolResultMessage')
const reorderAttachmentsForAPI = evaluate(between(messages, 'export function reorderAttachmentsForAPI(', 'export function isSystemLocalCommandMessage('), {
  isToolResultMessage,
}, 'reorderAttachmentsForAPI')
// The unrelated normalization passes are identity for this constrained corpus:
// no thinking, media, virtual messages, errors or unavailable tool references.
const identity = (value: any) => value
const normalizeMessagesForAPI = evaluate(between(messages, 'export function normalizeMessagesForAPI(', 'export function mergeUserMessagesAndToolResults('), {
  ...merge, last: (list: any[]) => list.at(-1), createUserMessage, normalizeAttachmentForAPI,
  reorderAttachmentsForAPI, isSyntheticApiErrorMessage: () => false, isSystemLocalCommandMessage: () => false,
  getPdfTooLargeErrorMessage: () => 'fake-pdf-large', getPdfPasswordProtectedErrorMessage: () => 'fake-pdf-password',
  getPdfInvalidErrorMessage: () => 'fake-pdf-invalid', getImageTooLargeErrorMessage: () => 'fake-image-large',
  getRequestTooLargeErrorMessage: () => 'fake-request-large',
  isToolSearchEnabledOptimistic: () => true, stripUnavailableToolReferencesFromUserMessage: identity,
  feature: () => false,
  checkStatsigFeatureGate_CACHED_MAY_BE_STALE: () => false,
  contentHasToolReference: referenceTest, TOOL_REFERENCE_TURN_BOUNDARY: boundaryLiteral,
  toolMatchesName: (tool: any, name: string) => tool.name === name,
  normalizeToolInputForAPI: (_tool: any, input: any) => input,
  stripCallerFieldFromAssistantMessage: identity, appendMessageTagToUserMessage: identity,
  filterOrphanedThinkingOnlyMessages: identity, filterTrailingThinkingFromLastAssistant: identity,
  filterWhitespaceOnlyAssistantMessages: identity, ensureNonEmptyAssistantContent: identity,
  sanitizeErrorToolResultContent: identity, validateImagesForAPI: () => {},
}, 'normalizeMessagesForAPI')
const normalized = normalizeMessagesForAPI([
  createUserMessage({ content: [tr('search', refs)] }),
  createUserMessage({ content: [tr('read', 'read text')] }),
  { type: 'attachment', attachment: logical[0] },
], [{ name: 'mcp__one__fixture_echo' }])
assert.deepEqual(normalized[0].message.content, refThenRead.message.content)
output.push({ case: 'actual-normalization-reference-then-ordinary-result-keeps-boundary-and-reminder-siblings',
  blocks: normalized[0].message.content })

const cwd = '/fixture/project', target = `${cwd}/src/deep/a.rs`
const graph = new Map<string, any[]>([
  ['/fixture/managed/.claude/rules', [file('/fixture/managed/.claude/rules/m.md', 'Managed', ['src'])]],
  ['/fixture/user/rules', [file('/fixture/user/rules/u.md', 'User', ['src'])]],
  [`${cwd}/src/.claude/rules`, [
    file(`${cwd}/src/.claude/rules/free.md`),
    file(`${cwd}/src/.claude/rules/scoped.md`, 'Project', ['deep']),
  ]],
  [`${cwd}/.claude/rules`, [file(`${cwd}/.claude/rules/root.md`, 'Project', ['src'])]],
])
const includePolicies: any[] = []
const loaders = evaluate(
  between(memorySource, 'export async function getManagedAndUserConditionalRules(', 'export type ExternalClaudeMdInclude'),
  {
    ...path, ignore, getOriginalCwd: () => cwd, isSettingSourceEnabled: () => true,
    getManagedClaudeRulesDir: () => '/fixture/managed/.claude/rules',
    getUserClaudeRulesDir: () => '/fixture/user/rules',
    processMemoryFile: async (name: string, type: string, _seen: any, includeExternal: boolean) => {
      includePolicies.push([name, type, includeExternal])
      return name === `${cwd}/src/CLAUDE.md` ? [file(name)] : []
    },
    processMdRules: async (opts: any) => {
      includePolicies.push([opts.rulesDir, opts.type, opts.includeExternal])
      const candidates = graph.get(opts.rulesDir) ?? []
      return opts.conditionalRule ? candidates : candidates.filter(item => !item.globs)
    },
  }, '{getManagedAndUserConditionalRules, getMemoryFilesForNestedDirectory, getConditionalRulesForCwdLevelDirectory, processConditionedMdRules}',
)
const directories = evaluate(between(attachments, 'export function getDirectoriesToProcess(', '/**\n * Converts memory files to attachments'), path, 'getDirectoriesToProcess')
const walker = evaluate(between(attachments, 'async function getNestedMemoryAttachmentsForFile(', 'async function getOpenedFileFromIDE('), {
  ...loaders, getDirectoriesToProcess: directories, getOriginalCwd: () => cwd,
  getFeatureValue_CACHED_MAY_BE_STALE: (_name: string, fallback: any) => fallback,
  pathInAllowedWorkingPath: (name: string) => name.startsWith(`${cwd}/`),
  memoryFilesToAttachments, logError: (error: any) => { throw error },
}, 'getNestedMemoryAttachmentsForFile')
const phaseContext = context()
const phased = await walker(target, phaseContext, { toolPermissionContext: {} })
assert.deepEqual(phased.map((entry: any) => entry.path), [
  '/fixture/managed/.claude/rules/m.md', '/fixture/user/rules/u.md',
  `${cwd}/src/CLAUDE.md`, `${cwd}/src/.claude/rules/free.md`,
  `${cwd}/src/.claude/rules/scoped.md`, `${cwd}/.claude/rules/root.md`,
])
assert(includePolicies.some(([name, kind, allowed]) => kind === 'User' && allowed === true))
assert(includePolicies.filter(([, kind]) => kind !== 'User').every(([, , allowed]) => allowed === false))
assert.equal((await walker('/outside/a.rs', context(), { toolPermissionContext: {} })).length, 0)
output.push({ case: 'actual-phase-order-and-lazy-external-include-policy', paths: phased.map((entry: any) => entry.path), includePolicies })

graph.set(`${cwd}/.claude/rules`, [
  file(`${cwd}/.claude/rules/parent.md`, 'Project', ['src']),
  { ...file(`${cwd}/.claude/rules/child.md`, 'Project', ['other']), parent: `${cwd}/.claude/rules/parent.md` },
  { ...file(`${cwd}/.claude/rules/match.md`, 'Project', ['src/deep']), parent: `${cwd}/.claude/rules/parent.md` },
  { ...file(`${cwd}/.claude/rules/no-glob.md`), parent: `${cwd}/.claude/rules/parent.md` },
])
const ownGlobs = await loaders.processConditionedMdRules(target, `${cwd}/.claude/rules`, 'Project', new Set(), false)
assert.deepEqual(ownGlobs.map((entry: any) => path.basename(entry.path)), ['parent.md', 'match.md'])
output.push({ case: 'each-included-file-requires-its-own-matching-globs', paths: ownGlobs.map((entry: any) => entry.path) })

const triggers = new Set([target, target, '/outside/a.rs'])
const drain = evaluate(between(attachments, 'async function getNestedMemoryAttachments(', 'async function getRelevantMemoryAttachments('), {
  getNestedMemoryAttachmentsForFile: walker,
}, 'getNestedMemoryAttachments')
const draining = { ...context(), nestedMemoryAttachmentTriggers: triggers, getAppState: () => ({ toolPermissionContext: {} }) }
const drained = await drain(draining)
assert.equal(triggers.size, 0)
assert.equal(new Set(drained.map((item: any) => item.path)).size, drained.length)
assert.equal((await drain(draining)).length, 0)
output.push({ case: 'ordered-read-trigger-set-drains-once-and-loaded-paths-dedup', paths: drained.map((entry: any) => entry.path) })

const querySource = source('src/query.ts')
const boundary = querySource.indexOf('// Be careful to do this after tool calls are done')
const attachmentLoop = querySource.indexOf('for await (const attachment of getAttachmentMessages(', boundary)
assert(boundary >= 0 && attachmentLoop > boundary)
assert(querySource.slice(attachmentLoop, attachmentLoop + 550).includes('toolResults.push(attachment)'))
source('src/tools/FileReadTool/FileReadTool.ts')
source('src/utils/queryHelpers.ts')
for (const row of output) console.log(JSON.stringify(row))
console.log(JSON.stringify({ case: 'receipt', bun: Bun.version, sourceHashes: hashes,
  bounds: 'String UTF-8 Read variants; no native PDF/image/notebook success or gated universal smoosh claim' }))
