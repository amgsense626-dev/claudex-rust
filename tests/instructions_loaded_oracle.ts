// Actual source functions evaluated with in-memory files and fake hook sinks.
// No legacy runtime imports, credentials, home reads, subprocesses, or network.
// .loop/tools/bun-v1.3.5/bun-windows-x64/bun.exe tests/instructions_loaded_oracle.ts
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { posix as path } from 'node:path'

const sourceHashes: Record<string, string> = {}
function source(name: string) {
  const text = readFileSync(new URL(`../${name}`, import.meta.url), 'utf8')
  sourceHashes[name] = createHash('sha256').update(text).digest('hex')
  return text.split('//# sourceMappingURL=')[0]!
}
function between(text: string, start: string, end: string) {
  const begin = text.indexOf(start), finish = text.indexOf(end, begin)
  assert(begin >= 0 && finish > begin, `missing source anchors: ${start}`)
  return text.slice(begin, finish).replace(/\bexport /g, '')
}
function evaluate(text: string, scope: Record<string, unknown>, returned: string) {
  const js = new Bun.Transpiler({ loader: 'ts' }).transformSync(`${text}\nreturn ${returned}`)
  return new Function(...Object.keys(scope), js)(...Object.values(scope))
}
const normalize = (name: string) => name.replace(/\\/g, '/').toLowerCase()
const memorySource = source('src/utils/claudemd.ts')
const frontmatterSource = source('src/utils/frontmatterParser.ts')
const splitPaths = evaluate(
  between(frontmatterSource, 'export function splitPathInFrontmatter(', 'export function parsePositiveIntFromFrontmatter('),
  {}, 'splitPathInFrontmatter',
)
const parsePaths = evaluate(
  between(memorySource, 'function parseFrontmatterPaths(', '/**\n * Strip block-level HTML comments'),
  { splitPathInFrontmatter: splitPaths,
    parseFrontmatter: (paths: unknown) => ({ frontmatter: { paths }, content: 'fake body' }) },
  'parseFrontmatterPaths',
)
const globCases = [
  ['src/**, docs/**/*.rs', ['src', 'docs/**/*.rs']],
  ['**', undefined],
  ['src/{a,b}/**', ['src/a', 'src/b']],
  ['{a,b}/{x,y}.rs', ['a/x.rs', 'a/y.rs', 'b/x.rs', 'b/y.rs']],
  [['src/**', '**/*.rs'], ['src', '**/*.rs']],
] as const
for (const [input, expected] of globCases) assert.deepEqual(parsePaths(input).paths, expected)
const hookSource = source('src/utils/hooks.ts')
source('src/entrypoints/sdk/coreSchemas.ts')
source('src/services/compact/postCompactCleanup.ts')
const events: any[] = []
const execute = evaluate(
  between(hookSource, 'export async function executeInstructionsLoadedHooks(', '/** Result of an elicitation hook execution'),
  {
    TOOL_HOOK_EXECUTION_TIMEOUT_MS: 600_000,
    createBaseHookInput: () => ({ session_id: 'fake-session', cwd: '/fixture/project', transcript_path: '/fixture/transcript' }),
    executeHooksOutsideREPL: ({ hookInput, matchQuery }: any) => {
      assert.equal(matchQuery, hookInput.load_reason)
      events.push(JSON.parse(JSON.stringify(hookInput)))
      return Promise.resolve()
    },
  }, 'executeInstructionsLoadedHooks',
)
const fixtures: Record<string, any> = {
  '/fixture/project/CLAUDE.md': { content: 'parent', includes: ['/fixture/project/child.md', '/outside/external.md'] },
  '/fixture/project/child.md': { content: 'child', includes: ['/fixture/project/grandchild.md'] },
  '/fixture/project/grandchild.md': { content: 'grandchild', includes: ['/fixture/project/CLAUDE.md'] },
  '/outside/external.md': { content: 'external' },
  '/fixture/user/CLAUDE.md': { content: 'user', includes: ['/outside/user-include.md'] },
  '/outside/user-include.md': { content: 'user external' },
}
const processMemory = evaluate(
  between(memorySource, 'export async function processMemoryFile(', '/**\n * Processes all .md files'),
  {
    MAX_INCLUDE_DEPTH: 5, normalizePathForComparison: normalize,
    isClaudeMdExcluded: () => false, safeResolvePath: (_fs: unknown, filePath: string) => ({ resolvedPath: filePath, isSymlink: false }),
    getFsImplementation: () => ({}),
    safelyReadMemoryFileAsync: async (filePath: string, type: string) => {
      const fixture = fixtures[filePath]
      return { info: fixture ? { path: filePath, type, content: fixture.content, globs: fixture.globs } : null,
        includePaths: fixture?.includes ?? [] }
    },
    pathInOriginalCwd: (name: string) => name.startsWith('/fixture/project/'),
  }, 'processMemoryFile',
)
let configured = true
let approved = false
const memoize = (fn: any) => {
  const cache = new Map()
  const wrapped = (key = false) => {
    if (!cache.has(key)) cache.set(key, fn(key))
    return cache.get(key)
  }
  wrapped.cache = cache
  return wrapped
}
const loader = evaluate(
  `let hasLoggedInitialLoad = false;\n${between(memorySource, 'export const getMemoryFiles = memoize(', 'export function getLargeMemoryFiles(')}`,
  {
    memoize, processMemoryFile: processMemory, processMdRules: async () => [],
    getMemoryPath: (type: string) => type === 'User' ? '/fixture/user/CLAUDE.md' : '/missing/CLAUDE.md',
    getManagedClaudeRulesDir: () => '/missing/rules', getUserClaudeRulesDir: () => '/fixture/user/rules',
    getCurrentProjectConfig: () => ({ hasClaudeMdExternalIncludesApproved: approved }),
    isSettingSourceEnabled: () => true, getOriginalCwd: () => '/fixture/project',
    findGitRoot: () => null, findCanonicalGitRoot: () => null,
    pathInWorkingPath: () => false, normalizePathForComparison: normalize,
    parse: path.parse, dirname: path.dirname, join: path.join,
    process: { env: {} }, isEnvTruthy: () => false,
    getAdditionalDirectoriesForClaudeMd: () => [], isAutoMemoryEnabled: () => false,
    feature: () => false, hasInstructionsLoadedHook: () => configured,
    executeInstructionsLoadedHooks: execute,
    logForDiagnosticsNoPII: () => {}, logEvent: () => {},
  }, '{ getMemoryFiles, clearMemoryFileCaches, resetGetMemoryFilesCache }',
)
const start = events.length
const probe = await loader.getMemoryFiles(true)
assert(probe.some((file: any) => file.path === '/outside/external.md'))
assert.equal(events.length, start, 'approval-only reads must not fire hooks')
const loaded = await loader.getMemoryFiles(false)
assert(!loaded.some((file: any) => file.path === '/outside/external.md'))
assert.deepEqual(loaded.map((file: any) => [file.path, file.parent]), [
  ['/fixture/user/CLAUDE.md', undefined],
  ['/outside/user-include.md', '/fixture/user/CLAUDE.md'],
  ['/fixture/project/CLAUDE.md', undefined],
  ['/fixture/project/child.md', '/fixture/project/CLAUDE.md'],
  ['/fixture/project/grandchild.md', '/fixture/project/child.md'],
])
const startupEvents = events.slice()
assert.deepEqual(startupEvents.map(event => event.load_reason),
  ['session_start', 'include', 'session_start', 'include', 'include'])
assert.equal(startupEvents[4].parent_file_path, '/fixture/project/child.md')
assert(!('globs' in startupEvents[0]))
await loader.getMemoryFiles(false)
assert.equal(events.length, startupEvents.length, 'cache hits do not refire')
loader.clearMemoryFileCaches()
await loader.getMemoryFiles(false)
assert.equal(events.length, startupEvents.length, 'correctness invalidation does not rearm')
loader.resetGetMemoryFilesCache('compact')
await loader.getMemoryFiles(false)
const compactEvents = events.slice(startupEvents.length)
assert.deepEqual(compactEvents.map(event => event.load_reason), ['compact', 'include', 'compact', 'include', 'include'])
configured = false
loader.resetGetMemoryFilesCache()
await loader.getMemoryFiles(false)
const consumedWithoutHooks = events.length
configured = true
loader.clearMemoryFileCaches()
await loader.getMemoryFiles(false)
assert.equal(events.length, consumedWithoutHooks, 'absence of hook config still consumes the one-shot')
loader.resetGetMemoryFilesCache()
await loader.getMemoryFiles(false)
assert.equal(events.length, consumedWithoutHooks + 5)
approved = true
loader.resetGetMemoryFilesCache('compact')
const approvedFiles = await loader.getMemoryFiles(false)
assert(approvedFiles.some((file: any) => file.path === '/outside/external.md'))

const attachmentSource = source('src/utils/attachments.ts')
const attachments = evaluate(
  between(attachmentSource, 'function isInstructionsMemoryType(', '/**\n * Loads nested memory files'),
  { hasInstructionsLoadedHook: () => true, executeInstructionsLoadedHooks: execute,
    relative: path.relative, getCwd: () => '/fixture/project' }, 'memoryFilesToAttachments',
)
const toolUseContext = { readFileState: new Map(), loadedNestedMemoryPaths: new Set() }
const nestedFiles = [
  { path: '/fixture/project/deep/CLAUDE.md', type: 'Project', content: 'nested' },
  { path: '/fixture/project/deep/include.md', type: 'Project', content: 'included',
    parent: '/fixture/project/deep/CLAUDE.md' },
  { path: '/fixture/project/.claude/rules/rs.md', type: 'Project', content: 'conditional',
    parent: '/fixture/project/deep/CLAUDE.md', globs: ['src/*.rs'] },
  { path: '/fixture/project/MEMORY.md', type: 'AutoMem', content: 'memory' },
]
const beforeNested = events.length
assert.equal(attachments(nestedFiles, toolUseContext, '/fixture/project/src/main.rs').length, 4)
const attachmentEvents = events.slice(beforeNested)
assert.deepEqual(attachmentEvents.map(event => event.load_reason), ['nested_traversal', 'include', 'path_glob_match'])
assert.equal(attachmentEvents[2].parent_file_path, nestedFiles[2]!.parent)
assert.deepEqual(attachmentEvents[2].globs, ['src/*.rs'])
assert.equal(attachmentEvents[2].trigger_file_path, '/fixture/project/src/main.rs')
toolUseContext.readFileState.clear()
assert.equal(attachments(nestedFiles, toolUseContext, '/fixture/project/src/main.rs').length, 0,
  'LRU eviction cannot cause instruction re-injection')
assert.equal(events.length, beforeNested + 3)
console.log(JSON.stringify({
  sourceHashes, status: 'passed',
  covered: ['real parent-before-include provenance', 'approval probe does not consume or fire',
    'user external includes', 'project external approval', 'startup/compact one-shot reasons',
    'ordinary invalidation stays quiet', 'no configured hook still consumes',
    'lazy glob-before-parent reason', 'trigger and parent path fields', 'LRU-independent attachment dedup',
    'AutoMem excluded from instruction hooks'],
  startupEvents, compactEvents, attachmentEvents, globCases,
  boundaries: ['The Rust flat frontmatter parser still lacks general YAML lists/quote-repair semantics.',
    'Conditional attachments are source evidence here, not proof of a wired Rust tool-triggered path.'],
}, null, 2))
