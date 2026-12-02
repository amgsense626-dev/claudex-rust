// Actual source lazy-loader functions with fake filesystem/settings.
// .loop/tools/bun-v1.3.5/bun-windows-x64/bun.exe tests/lazy_instruction_loader_oracle.ts
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { posix } from 'node:path'
import { Lexer } from 'marked'
import ignore from 'ignore'
import picomatch from 'picomatch'

const sourceHashes: Record<string, string> = {}
const source = (path: string) => {
  const text = readFileSync(new URL(`../${path}`, import.meta.url), 'utf8')
  sourceHashes[path] = createHash('sha256').update(text).digest('hex')
  return text
}
const between = (text: string, start: string, end: string) => {
  const first = text.indexOf(start), last = text.indexOf(end, first)
  assert(first >= 0 && last > first, `source anchors missing: ${start}`)
  return text.slice(first, last).replace(/\bexport /g, '')
}
const evaluate = (text: string, scope: Record<string, unknown>, result: string) =>
  new Function(...Object.keys(scope), new Bun.Transpiler({ loader: 'ts' })
    .transformSync(`${text}\nreturn ${result}`))(...Object.values(scope))

const memory = source('src/utils/claudemd.ts')
const frontmatter = source('src/utils/frontmatterParser.ts')
const yaml = source('src/utils/yaml.ts')
const fsOperations = source('src/utils/fsOperations.ts')
const file = source('src/utils/file.ts')
const permissions = source('src/utils/permissions/filesystem.ts')
const attachments = source('src/utils/attachments.ts')
const parseYaml = evaluate(yaml.replace(/\bexport /g, ''), {}, 'parseYaml')
const markdown = evaluate(
  between(frontmatter, 'const YAML_SPECIAL_CHARS =', 'export function parsePositiveIntFromFrontmatter('),
  { parseYaml, logForDebugging: () => {} }, '{parseFrontmatter, splitPathInFrontmatter}',
)
const loaderSource = [
  between(fsOperations, 'export function safeResolvePath(', 'export function isDuplicatePath('),
  between(file, 'export function normalizePathForComparison(', 'export function pathsEqual('),
  between(memory, 'const TEXT_FILE_EXTENSIONS =', 'export type MemoryFileInfo'),
  between(memory, 'function parseFrontmatterPaths(', 'function handleMemoryFileReadError('),
  between(memory, 'async function safelyReadMemoryFileAsync(', 'type MarkdownToken ='),
  between(memory, 'function extractIncludePathsFromTokens(', 'export const getMemoryFiles'),
  between(memory, 'export async function getManagedAndUserConditionalRules(', 'export type ExternalClaudeMdInclude'),
  between(permissions, 'export function allWorkingDirectories(', 'function rootPathForSource('),
  between(attachments, 'export function getDirectoriesToProcess(', 'function isInstructionsMemoryType('),
  between(attachments, 'async function getNestedMemoryAttachmentsForFile(', 'async function getOpenedFileFromIDE('),
].join('\n')

type Options = {
  enabled?: string[]
  exclusions?: string[]
  additional?: string[]
  aliases?: Record<string, string>
}
const plainStat = (kind: 'file' | 'directory') => ({
  isFile: () => kind === 'file', isDirectory: () => kind === 'directory',
  isFIFO: () => false, isSocket: () => false,
  isCharacterDevice: () => false, isBlockDevice: () => false,
})
function fixture(files: Record<string, string>, options: Options = {}) {
  const roots = ['/project', ...(options.additional ?? [])]
  const enabled = new Set(options.enabled ?? ['userSettings', 'projectSettings', 'localSettings'])
  const aliases = options.aliases ?? {}
  const realpath = (path: string) => {
    path = posix.normalize(path)
    for (const [alias, real] of Object.entries(aliases)) {
      if (path === alias || path.startsWith(`${alias}/`)) return real + path.slice(alias.length)
    }
    return path
  }
  const resolvedFiles = Object.fromEntries(Object.entries(files).map(([path, body]) => [realpath(path), body]))
  const directories = new Set<string>(roots)
  for (const path of Object.keys(resolvedFiles)) {
    let directory = posix.dirname(path)
    while (!directories.has(directory)) {
      directories.add(directory)
      if (directory === '/') break
      directory = posix.dirname(directory)
    }
  }
  const missing = () => Object.assign(new Error('ENOENT'), { code: 'ENOENT' })
  const stat = (path: string) => {
    path = realpath(path)
    if (path in resolvedFiles) return plainStat('file')
    if (directories.has(path)) return plainStat('directory')
    throw missing()
  }
  const fs = {
    lstatSync: stat, stat: async (path: string) => stat(path),
    realpathSync: realpath,
    readFile: async (path: string) => {
      path = realpath(path)
      if (!(path in resolvedFiles)) throw missing()
      return resolvedFiles[path]
    },
    readdir: async (directory: string) => {
      directory = realpath(directory)
      if (!directories.has(directory)) throw missing()
      const children = new Set<string>()
      for (const path of [...Object.keys(resolvedFiles), ...directories]) {
        if (path !== directory && posix.dirname(path) === directory) children.add(path)
      }
      return [...children].sort().map(path => ({
        name: posix.basename(path), ...stat(path),
      }))
    },
  }
  const loaded = evaluate(loaderSource, {
    ...markdown, Lexer, ignore, picomatch,
    ...posix,
    getPlatform: () => 'linux',
    getOriginalCwd: () => '/project',
    getCwd: () => '/project',
    getManagedClaudeRulesDir: () => '/managed/.claude/rules',
    getUserClaudeRulesDir: () => '/native/rules',
    getClaudeConfigHomeDir: () => '/native',
    getFsImplementation: () => fs,
    getErrnoCode: (error: any) => error.code,
    getInitialSettings: () => ({ claudeMdExcludes: options.exclusions }),
    isSettingSourceEnabled: (source: string) => enabled.has(source),
    pathInOriginalCwd: (path: string) => {
      const relative = posix.relative('/project', path)
      return relative === '' || (!relative.startsWith('..') && !posix.isAbsolute(relative))
    },
    getPathsForPermissionCheck: (path: string) => [posix.resolve(path), realpath(posix.resolve(path))],
    normalizeCaseForComparison: (path: string) => path.toLowerCase(),
    relativePath: posix.relative,
    containsPathTraversal: (path: string) => /(?:^|[\\/])\.\.(?:[\\/]|$)/.test(path),
    expandPath: (path: string, base = '/project') => posix.resolve(base, path),
    memoize: (fn: Function) => fn,
    // Attachment bookkeeping is exercised by instruction_attachment_oracle.
    // This oracle returns the source loader's candidate files unchanged.
    memoryFilesToAttachments: (files: unknown[]) => files,
    getFeatureValue_CACHED_MAY_BE_STALE: () => false,
    handleMemoryFileReadError: () => {},
    logForDebugging: () => {}, logEvent: () => {}, logError: (error: Error) => { throw error },
    truncateEntrypointContent: () => { throw new Error('not an AutoMem loader') },
  }, '{getNestedMemoryAttachmentsForFile, processConditionedMdRules}')
  return {
    load: (target = '/project/src/deep/file.rs') => loaded.getNestedMemoryAttachmentsForFile(
      target, {}, {
        toolPermissionContext: { additionalWorkingDirectories: new Map((options.additional ?? []).map(path => [path, {}])) },
      },
    ),
    conditioned: (globs: string, target: string) => {
      resolvedFiles['/project/.claude/rules/match.md'] = `---\npaths: ${globs}\n---\nbody`
      directories.add('/project/.claude/rules')
      return loaded.processConditionedMdRules(target, '/project/.claude/rules', 'Project', new Set(), false)
    },
  }
}
const pathRule = (globs: string, body: string) => `---\npaths: ${globs}\n---\n${body}`
let cases = 0
const hashes: string[] = []
const receipt = (value: unknown) => {
  cases++
  hashes.push(createHash('sha256').update(JSON.stringify(value)).digest('hex'))
}
const phaseFiles = {
  '/managed/.claude/rules/a.md': pathRule('src/**', 'managed'),
  '/native/rules/a.md': pathRule('src/**', 'user'),
  '/project/src/CLAUDE.md': 'project\n',
  '/project/src/.claude/CLAUDE.md': 'dot project',
  '/project/src/CLAUDE.local.md': 'local',
  '/project/src/.claude/rules/a.md': 'unconditional',
  '/project/src/.claude/rules/b.md': pathRule('deep/**', 'conditional'),
  '/project/.claude/rules/a.md': pathRule('src/**', 'cwd conditional'),
}
const phase = await fixture(phaseFiles).load()
assert.deepEqual(phase.map((f: any) => f.content.trim()), [
  'managed', 'user', 'project', 'dot project', 'local', 'unconditional', 'conditional', 'cwd conditional',
])
assert.equal(phase[2].content, 'project\n')
assert.equal(phase[2].contentDiffersFromDisk, false)
receipt({ case: 'source-phase-order-and-unmodified-content', phase })

const gated = await fixture(phaseFiles, { enabled: [] }).load()
assert.deepEqual(gated.map((f: any) => f.content.trim()), [
  'managed', 'unconditional', 'conditional', 'cwd conditional',
])
receipt({ case: 'nested-files-gated-project-rules-ungated', gated })

const ownGlobs = await fixture({
  '/project/.claude/rules/a-parent.md': pathRule('src/**', 'parent\n@./b-plain.md\n@./c-child.md\n@./d-other.md'),
  '/project/.claude/rules/b-plain.md': 'plain',
  '/project/.claude/rules/c-child.md': pathRule('src/**', 'child'),
  '/project/.claude/rules/d-other.md': pathRule('tests/**', 'other'),
}).load()
assert.deepEqual(ownGlobs.map((f: any) => f.content), [
  'parent\n@./b-plain.md\n@./c-child.md\n@./d-other.md', 'child',
])
assert.equal(ownGlobs[1].parent, '/project/.claude/rules/a-parent.md')
assert.deepEqual(ownGlobs[1].globs, ['src'])
receipt({ case: 'include-own-globs-and-immediate-parent', ownGlobs })

const external = await fixture({
  '/managed/.claude/rules/a.md': pathRule('src/**', 'managed\n@/external/child.md'),
  '/native/rules/a.md': pathRule('src/**', 'user\n@/external/child.md'),
  '/external/child.md': pathRule('src/**', 'external child'),
  '/project/src/CLAUDE.md': 'project\n@/external/plain.md',
  '/external/plain.md': 'external plain',
}).load()
assert.deepEqual(external.map((f: any) => f.content), [
  'managed\n@/external/child.md', 'user\n@/external/child.md', 'external child', 'project\n@/external/plain.md',
])
assert.equal(external[2].type, 'User')
assert.equal(external[2].parent, '/native/rules/a.md')
receipt({ case: 'user-only-external-includes', external })

const excluded = await fixture({
  '/managed/.claude/rules/skip.md': pathRule('src/**', 'managed'),
  '/native/rules/skip.md': pathRule('src/**', 'user'),
  '/project/.claude/rules/skip.md': pathRule('src/**', 'project'),
}, { exclusions: ['**/skip.md'] }).load()
assert.deepEqual(excluded.map((f: any) => f.type), ['Managed'])
receipt({ case: 'managed-not-excluded', excluded })

for (const [target, options] of [
  ['/project-other/file.rs', {}],
  ['/project/link/file.rs', { aliases: { '/project/link': '/outside' } }],
] as Array<[string, Options]>) {
  const denied = await fixture(phaseFiles, options).load(target)
  assert.deepEqual(denied, [])
  receipt({ case: 'working-root-denial', target, options })
}
const prefixSibling = await fixture({
  '/project-other/CLAUDE.md': 'allowed prefix sibling',
}, { additional: ['/project-other'] }).load('/project-other/file.rs')
assert.equal(prefixSibling[0].content, 'allowed prefix sibling')
receipt({ case: 'source-literal-prefix-walk-after-allowed-root-gate', prefixSibling })

for (const [raw, expected, partial] of [
  ['\nplain\n\n', '\nplain\n\n', false],
  ['<!-- hidden -->\nplain', 'plain', true],
  ['---\nname: note\n---\nbody', 'body', true],
  ['```md\n<!-- kept -->\n```', '```md\n<!-- kept -->\n```', false],
] as const) {
  const result = await fixture({ '/project/src/CLAUDE.md': raw }).load()
  assert.equal(result[0].content, expected)
  assert.equal(result[0].contentDiffersFromDisk, partial)
  assert.equal(result[0].rawContent, partial ? raw : undefined)
  receipt({ case: 'source-partial-view-from-transformation-only', raw, result })
}
for (const [pattern, target, matches] of [
  ['src/*.rs', '/project/SRC/FILE.RS', true],
  ['/src', '/project/deep/src/a.rs', false],
  ['src', '/project/deep/src/a.rs', true],
  ['src/', '/project/src', false],
  ["'src/{a,b}/**'", '/project/src/a/file.rs', true],
  ['[src/**, tests/**]', '/project/tests/a.rs', true],
] as const) {
  const result = await fixture({}).conditioned(pattern, target)
  assert.equal(result.length > 0, matches)
  receipt({ case: 'source-ignore-semantics', pattern, target, matches })
}
const nonText = await fixture({
  '/project/src/CLAUDE.md': 'parent\n@./picture.png\n@./topic.txt',
  '/project/src/picture.png': 'not text',
  '/project/src/topic.txt': 'topic',
}).load()
assert.deepEqual(nonText.map((f: any) => f.content), ['parent\n@./picture.png\n@./topic.txt', 'topic'])
receipt({ case: 'text-extension-include-boundary', nonText })

console.log(JSON.stringify({
  case: 'receipt', bun: Bun.version, cases, sourceHashes,
  outputsSha256: createHash('sha256').update(hashes.join('\n')).digest('hex'),
  boundaries: [
    'Rust cancellation is atomic enhancement; source loader does not poll abort signal',
    'Source general YAML paths arrays work; current Rust loader rejects them explicitly',
    'Rust uses existing Markdown/frontmatter helpers; this is not general YAML parser acceptance',
  ],
}))
