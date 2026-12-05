// Source-extracted default external auto-memory. Fake fs/settings only.
// .loop/tools/bun-v1.3.5/bun-windows-x64/bun.exe tests/prompt_memory_oracle.ts
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { posix, win32 } from 'node:path'
import { Lexer } from 'marked'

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
const memdir = source('src/memdir/memdir.ts')
const paths = source('src/memdir/paths.ts')
const taxonomy = source('src/memdir/memoryTypes.ts')
const env = source('src/utils/envUtils.ts')
const format = source('src/utils/format.ts')
const git = source('src/utils/git.ts')
const storage = source('src/utils/sessionStoragePortable.ts')
const hash = source('src/utils/hash.ts')
const claudemd = source('src/utils/claudemd.ts')
const frontmatter = source('src/utils/frontmatterParser.ts')
const yaml = source('src/utils/yaml.ts')

const builderSource = [
  taxonomy.replace(/\bexport /g, ''),
  between(memdir, "export const ENTRYPOINT_NAME =", '/* eslint-disable @typescript-eslint/no-require-imports */\nconst teamMemPrompts'),
  between(memdir, 'export const DIR_EXISTS_GUIDANCE =', 'export async function ensureMemoryDirExists'),
  between(memdir, 'export function buildMemoryLines(', 'export function buildMemoryPrompt('),
  between(format, 'export function formatFileSize(', 'export function formatSecondsShort('),
].join('\n')
const builders = evaluate(builderSource, {
  buildSearchingPastContextSection: () => [],
}, '{buildMemoryLines, truncateEntrypointContent, DIR_EXISTS_GUIDANCE}')
const fullLines: string[] = builders.buildMemoryLines(
  '__CODENESS_MEMORY_DISPLAY_NAME__', '__CODENESS_MEMORY_DIRECTORY__',
  ['__CODENESS_MEMORY_EXTRA_GUIDELINES__'],
)
const skipLines: string[] = builders.buildMemoryLines(
  '__CODENESS_MEMORY_DISPLAY_NAME__', '__CODENESS_MEMORY_DIRECTORY__',
  ['__CODENESS_MEMORY_EXTRA_GUIDELINES__'], true,
)
const section = (lines: string[]) => lines.slice(
  lines.indexOf('## How to save memories'), lines.indexOf('## When to access memories'),
)
const generated = {
  default_lines: fullLines,
  skip_index_how_to_save: section(skipLines),
}
if (process.argv.includes('--emit-sections')) {
  console.log(JSON.stringify(generated, null, 2))
  process.exit(0)
}
const saved = JSON.parse(readFileSync(new URL('../rust/prompts/memory_sections.json', import.meta.url), 'utf8'))
assert.deepEqual(saved, generated, 'memory prompt asset must match actual source extraction')

let cases = 0
const outputHashes: string[] = []
const receipt = (value: unknown) => {
  cases++
  outputHashes.push(createHash('sha256').update(JSON.stringify(value)).digest('hex'))
}
receipt({ case: 'exact-prompt-assets', lines: fullLines.length, skipSection: generated.skip_index_how_to_save.length })
for (const skipIndex of [false, true]) {
  const lines: string[] = builders.buildMemoryLines('auto memory', '/fixture/memory/', ['first\nsecond'], skipIndex)
  assert(lines.includes('You have a persistent, file-based memory system at `/fixture/memory/`. This directory already exists \u2014 write to it directly with the Write tool (do not run mkdir or check for its existence).'))
  assert.equal(lines.some(line => line.startsWith('**Step 2**')), !skipIndex)
  assert(lines.includes('first\nsecond'))
  assert.equal(lines.at(-1), '')
  receipt({ case: 'build-memory-lines', skipIndex, promptHash: createHash('sha256').update(lines.join('\n')).digest('hex') })
}

const pathFunctions = [
  between(env, 'export function isEnvTruthy(', '/**\n * --bare'),
  between(paths, 'export function isAutoMemoryEnabled()', 'export function isExtractModeActive()'),
  between(paths, 'export function getMemoryBaseDir()', 'const AUTO_MEM_DIRNAME'),
  between(paths, 'function validateMemoryPath(', 'export function hasAutoMemPathOverride()'),
  between(paths, 'function getAutoMemBase()', 'export function getAutoMemDailyLogPath('),
  "const AUTO_MEM_DIRNAME = 'memory'",
  between(storage, 'export const MAX_SANITIZED_LENGTH =', 'export function getProjectsDir()'),
  between(hash, 'export function djb2Hash(', 'export function hashContent('),
].join('\n')
function pathFixture(
  windows: boolean,
  environment: Record<string, string> = {},
  settings: Record<string, unknown> = {},
  sources: Record<string, any> = {},
  canonicalRoot: string | null = null,
) {
  const path = windows ? win32 : posix
  return evaluate(pathFunctions, {
    process: { env: environment },
    Bun: undefined,
    join: path.join, normalize: path.normalize, isAbsolute: path.isAbsolute, sep: path.sep,
    homedir: () => windows ? 'C:\\Users\\fixture' : '/home/fixture',
    getClaudeConfigHomeDir: () => windows ? 'C:\\fixture\\native' : '/fixture/native',
    getInitialSettings: () => settings,
    getSettingsForSource: (source: string) => sources[source],
    getProjectRoot: () => windows ? 'C:\\fixture\\project' : '/fixture/project',
    findCanonicalGitRoot: () => canonicalRoot,
    memoize: (fn: Function) => fn,
  }, '{isAutoMemoryEnabled, validateMemoryPath, getAutoMemPath, getAutoMemPathSetting, getAutoMemPathOverride}')
}
for (const [environment, settings, expected] of [
  [{}, {}, true],
  [{}, { autoMemoryEnabled: false }, false],
  [{ CLAUDE_CODE_DISABLE_AUTO_MEMORY: ' YES ' }, { autoMemoryEnabled: true }, false],
  [{ CLAUDE_CODE_DISABLE_AUTO_MEMORY: ' OFF ', CLAUDE_CODE_SIMPLE: '1', CLAUDE_CODE_REMOTE: '1' }, { autoMemoryEnabled: false }, true],
  [{ CLAUDE_CODE_DISABLE_AUTO_MEMORY: '', CLAUDE_CODE_SIMPLE: '1' }, {}, false],
  [{ CLAUDE_CODE_DISABLE_AUTO_MEMORY: 'invalid' }, {}, true],
  [{ CLAUDE_CODE_REMOTE: '1' }, {}, false],
  [{ CLAUDE_CODE_REMOTE: '1', CLAUDE_CODE_REMOTE_MEMORY_DIR: '' }, {}, false],
  [{ CLAUDE_CODE_REMOTE: '1', CLAUDE_CODE_REMOTE_MEMORY_DIR: '/persistent' }, {}, true],
] as Array<[Record<string, string>, Record<string, unknown>, boolean]>) {
  assert.equal(pathFixture(false, environment, settings).isAutoMemoryEnabled(), expected)
  receipt({ case: 'enable-priority', environment, settings, expected })
}
for (const windows of [false, true]) {
  const fn = pathFixture(windows)
  const good = windows ? 'C:\\fixture\\memory' : '/fixture/memory'
  for (const bad of ['', '.', '..', '../memory', '~', '~/', '~/..', '~/foo/..', '~/foo/../..', 'memory', '\\\\server\\share', ...(windows ? ['//server/share'] : []), `${good}\0`]) {
    assert.equal(fn.validateMemoryPath(bad, true), undefined, `${windows}: ${bad}`)
    receipt({ case: 'dangerous-path', windows, bad })
  }
  for (const bad of windows ? ['C:\\', 'C:', '\\'] : ['/', '/a']) {
    assert.equal(fn.validateMemoryPath(bad, false), undefined)
    receipt({ case: 'root-path', windows, bad })
  }
  assert.equal(fn.validateMemoryPath(good + (windows ? '\\\\' : '//'), false), good + (windows ? '\\' : '/'))
  assert.equal(fn.validateMemoryPath('~/notes', false), undefined)
  assert.equal(fn.validateMemoryPath('~/notes', true), windows ? 'C:\\Users\\fixture\\notes\\' : '/home/fixture/notes/')
  if (!windows) assert.equal(fn.validateMemoryPath('//server/share', false), '/server/share/')
  receipt({ case: 'valid-path-and-tilde', windows })
}
const sourcePriority = {
  policySettings: { autoMemoryDirectory: '/policy/memory' },
  flagSettings: { autoMemoryDirectory: '/flag/memory' },
  localSettings: { autoMemoryDirectory: '/local/memory' },
  userSettings: { autoMemoryDirectory: '/user/memory' },
  projectSettings: { autoMemoryDirectory: '/project/malicious' },
}
assert.equal(pathFixture(false, {}, {}, sourcePriority).getAutoMemPath(), '/policy/memory/')
assert.equal(pathFixture(false, { CLAUDE_COWORK_MEMORY_PATH_OVERRIDE: '/env/memory' }, {}, sourcePriority).getAutoMemPath(), '/env/memory/')
assert.equal(pathFixture(false, {}, {}, { ...sourcePriority, policySettings: { autoMemoryDirectory: '../bad' } }).getAutoMemPath(), '/fixture/native/projects/-fixture-project/memory/')
assert.equal(pathFixture(false, {}, {}, { projectSettings: sourcePriority.projectSettings }).getAutoMemPath(), '/fixture/native/projects/-fixture-project/memory/')
assert.equal(pathFixture(false, {}, {}, {}, '/shared/repository').getAutoMemPath(), '/fixture/native/projects/-shared-repository/memory/')
receipt({ case: 'trusted-source-priority-env-invalid-policy-project-exclusion' })
// getAutoMemPathSetting reads trusted sources directly, not through the
// enabled-settings merge. The fake effective settings deliberately omit user.
assert.equal(pathFixture(false, {}, {}, {
  userSettings: { autoMemoryDirectory: '/user/excluded-from-merge' },
}).getAutoMemPath(), '/user/excluded-from-merge/')
receipt({ case: 'trusted-override-reads-excluded-user-source' })

const canonicalSource = between(git, 'const resolveCanonicalRoot =', 'export const findCanonicalGitRoot')
function canonicalFixture(backlink = '/worktree/.git', common = '/repo/.git') {
  const files: Record<string, string> = {
    '/worktree/.git': 'gitdir: /repo/.git/worktrees/one',
    '/repo/.git/worktrees/one/commondir': common,
    '/repo/.git/worktrees/one/gitdir': backlink,
  }
  return evaluate(canonicalSource, {
    memoizeWithLRU: (fn: Function) => fn,
    readFileSync: (path: string) => { assert(path in files); return files[path] },
    realpathSync: (path: string) => path,
    join: posix.join, dirname: posix.dirname, basename: posix.basename, resolve: posix.resolve,
  }, 'resolveCanonicalRoot')('/worktree')
}
assert.equal(canonicalFixture(), '/repo')
assert.equal(canonicalFixture('/wrong/.git'), '/worktree')
assert.equal(canonicalFixture('/worktree/.git', '/unrelated'), '/worktree')
receipt({ case: 'canonical-worktree-security-backlink-and-common-parent' })

for (const raw of [
  '', ' \n first \n ', '\uFEFFtopic\uFEFF', 'a\r\nb',
  Array.from({ length: 201 }, (_, index) => `line${index}`).join('\n'),
  'x'.repeat(25_001), 'x'.repeat(25_000),
  'short\n' + 'x'.repeat(25_000),
  Array(201).fill('x'.repeat(150)).join('\n'),
  '\u{1F642}'.repeat(12_500), '\u{1F642}'.repeat(12_501),
  'x'.repeat(24_999) + '\u{1F642}',
]) {
  const t = builders.truncateEntrypointContent(raw)
  assert.equal(t.byteCount, raw.trim().length)
  assert.equal(t.wasLineTruncated, raw.trim().split('\n').length > 200)
  assert.equal(t.wasByteTruncated, raw.trim().length > 25_000)
  if (raw === 'x'.repeat(25_001)) {
    assert(t.content.endsWith('> WARNING: MEMORY.md is 24.4KB (limit: 24.4KB) \u2014 index entries are too long. Only part of it was loaded. Keep index entries to one line under ~200 chars; move detail into topic files.'))
  }
  if (raw === 'x'.repeat(24_999) + '\u{1F642}') {
    assert.equal(t.content.charCodeAt(24_999), 0xd83d)
    assert.equal(t.content.charCodeAt(25_000), 10)
  }
  receipt({ case: 'utf16-line-and-character-truncation', lineCount: t.lineCount, byteCount: t.byteCount, truncated: t.wasLineTruncated || t.wasByteTruncated, outputHash: createHash('sha256').update(JSON.stringify(t)).digest('hex') })
}
const parseYaml = evaluate(yaml.replace(/\bexport /g, ''), {}, 'parseYaml')
const markdown = evaluate(
  between(frontmatter, 'const YAML_SPECIAL_CHARS =', 'export function parsePositiveIntFromFrontmatter('),
  { parseYaml, logForDebugging: () => {} }, '{parseFrontmatter, splitPathInFrontmatter}',
)
const parseIndex = evaluate(
  between(claudemd, 'function parseFrontmatterPaths(', 'function handleMemoryFileReadError('),
  {
    ...markdown, Lexer, extname: posix.extname,
    TEXT_FILE_EXTENSIONS: new Set(['.md']),
    truncateEntrypointContent: builders.truncateEntrypointContent,
    logForDebugging: () => {},
  }, 'parseMemoryFileContent',
)
for (const [raw, expected] of [
  [`---\nname: index\n---\n<!-- ${'x'.repeat(26_000)} -->\n- visible\n\`\`\`md\n<!-- kept -->\n\`\`\``, '- visible\n```md\n<!-- kept -->\n```'],
  ['---\nname: index\n---\n- [Topic](topic.md)', '- [Topic](topic.md)'],
  ['- visible <!-- inline kept -->\n\n<!-- hidden -->\n- next', '- visible <!-- inline kept -->\n\n- next'],
  ['---\r\nname: index\r\n---\r\n- visible\r\n- next', '- visible\r\n- next'],
] as const) {
  const result = parseIndex(raw, '/fixture/MEMORY.md', 'AutoMem')
  assert.equal(result.info.content, expected)
  assert.deepEqual(result.includePaths, [])
  receipt({ case: 'actual-index-frontmatter-comment-truncation-order', content: result.info.content })
}
console.log(JSON.stringify({
  case: 'receipt', bun: Bun.version, cases, sourceHashes,
  outputsSha256: createHash('sha256').update(outputHashes.join('\n')).digest('hex'),
}))
