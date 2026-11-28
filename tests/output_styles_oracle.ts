// Actual retained loaders with injected filesystem/cache/settings. No user
// config, credentials, network, or terminal interaction.
// bun tests/output_styles_oracle.ts [--write-assets]
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'
import { basename, dirname, join, resolve, sep } from 'node:path'
import figures, { mainSymbols, fallbackSymbols } from 'figures'

const hashes: Record<string, string> = {}
function source(path: string) {
  const raw = readFileSync(new URL(`../${path}`, import.meta.url), 'utf8')
  hashes[path] = createHash('sha256').update(raw).digest('hex')
  return raw.split('//# sourceMappingURL=')[0]!.replace(/\r\n/g, '\n')
}
const strip = (text: string) => text
  .replace(/^import[\s\S]*?from\s+['"][^'"]+['"];?\n/gm, '')
  .replace(/^export /gm, '')
function between(text: string, start: string, end: string) {
  const begin = text.indexOf(start), finish = text.indexOf(end, begin)
  assert(begin >= 0 && finish > begin, `missing source anchor: ${start}`)
  return strip(text.slice(begin, finish))
}
function evaluate(text: string, scope: Record<string, unknown>, returned: string) {
  return new Function(...Object.keys(scope),
    new Bun.Transpiler({ loader: 'ts' }).transformSync(`${text}\nreturn ${returned}`),
  )(...Object.values(scope))
}
const memoize = (fn: any) => fn
const parserSource = source('src/utils/frontmatterParser.ts')
const parseFrontmatter = evaluate(between(parserSource, 'const YAML_SPECIAL_CHARS', '/**\n * Splits a comma-separated'), {
  parseYaml: (text: string) => Bun.YAML.parse(text), logForDebugging: () => {},
}, 'parseFrontmatter')
const coerceDescriptionToString = evaluate(between(parserSource, 'export function coerceDescriptionToString(', '/**'), {
  logForDebugging: () => {},
}, 'coerceDescriptionToString')
const markdownSource = source('src/utils/markdownConfigLoader.ts')
const extractDescriptionFromMarkdown = evaluate(between(markdownSource, 'export function extractDescriptionFromMarkdown(', '/**\n * Parses tools'), {}, 'extractDescriptionFromMarkdown')
const fixture = resolve('C:/output-style-fixture')
const home = join(fixture, 'home'), repo = join(fixture, 'repo'), cwd = join(repo, 'child')
const managed = join(fixture, 'managed'), plugin = join(fixture, 'plugin')
const managedDir = join(managed, '.claude/output-styles')
const userDir = join(home, '.doge/output-styles')
const childDir = join(cwd, '.claude/output-styles')
const ancestorDir = join(repo, '.claude/output-styles')
const defaultPluginDir = join(plugin, 'output-styles')
const files = new Map<string, string>([
  [join(managedDir, 'shared.md'), '---\nname: Shared\nkeep-coding-instructions: false\n---\nmanaged'],
  [join(userDir, 'shared.md'), '---\nname: Shared\nkeep-coding-instructions: true\nforce-for-plugin: true\n---\nuser'],
  [join(childDir, 'shared.md'), '---\nname: Shared\n---\nchild'],
  [join(ancestorDir, 'shared.md'), '---\nname: Shared\n---\nancestor'],
  [join(defaultPluginDir, 'a.md'), '---\nname: Alpha\nkeep-coding-instructions: true\nforce-for-plugin: true\n---\nplugin alpha'],
  [join(defaultPluginDir, 'z.MD'), '---\nforce-for-plugin: "true"\n---\nplugin uppercase'],
])
const dirs = new Set([managedDir, userDir, childDir, ancestorDir, defaultPluginDir])
let enabledSources = new Set(['userSettings', 'projectSettings'])
let fixtureGitRoot = repo, fixtureCanonicalRoot = repo
const identityOverrides = new Map<string, string>()
const calls: string[] = []
const getProjectDirsUpToHome = evaluate(
  between(markdownSource, 'function resolveStopBoundary(', '/**\n * Loads markdown files from managed'),
  {
    resolve, dirname, join, sep, homedir: () => home, getProjectRoot: () => repo,
    findGitRoot: (path: string) => path === repo ? repo : fixtureGitRoot,
    findCanonicalGitRoot: () => fixtureCanonicalRoot,
    normalizePathForComparison: (path: string) => resolve(path).toLowerCase(),
    statSync: (path: string) => { if (!dirs.has(path)) throw Object.assign(Error('missing'), { code: 'ENOENT' }); return {} },
    isFsInaccessible: (error: any) => error.code === 'ENOENT',
  }, 'getProjectDirsUpToHome',
)
assert.deepEqual(getProjectDirsUpToHome('output-styles', cwd), [childDir, ancestorDir])
const loadMarkdownFilesForSubdir = evaluate(
  between(markdownSource, 'export const loadMarkdownFilesForSubdir = memoize(', '/**\n * Native implementation'),
  {
    memoize, join, getClaudeConfigHomeDir: () => join(home, '.doge'),
    getManagedFilePath: () => managed, getProjectDirsUpToHome,
    findGitRoot: () => fixtureGitRoot, findCanonicalGitRoot: () => fixtureCanonicalRoot,
    normalizePathForComparison: (path: string) => resolve(path).toLowerCase(),
    isSettingSourceEnabled: (name: string) => enabledSources.has(name),
    loadMarkdownFiles: async (dir: string) => {
      calls.push(dir)
      return [...files].filter(([path]) => dirname(path) === dir).map(([filePath, text]) => ({
        filePath, ...parseFrontmatter(text, filePath),
      }))
    },
    getFileIdentity: async (path: string) => identityOverrides.get(path) ?? path,
    logForDebugging: () => {}, logEvent: () => {},
  }, 'loadMarkdownFilesForSubdir',
)
const customLoader = evaluate(strip(source('src/outputStyles/loadOutputStylesDir.ts')), {
  memoize, basename, logForDebugging: () => {}, logError: () => {},
  coerceDescriptionToString, extractDescriptionFromMarkdown, loadMarkdownFilesForSubdir,
}, 'getOutputStyleDirStyles')
const fakeFs = {
  readFile: async (path: string) => { const text = files.get(path); if (text === undefined) throw Error('missing'); return text },
  readdir: async (dir: string) => [...files.keys()].filter(path => dirname(path) === dir)
    .map(path => ({ name: basename(path), isFile: () => true, isDirectory: () => false })),
  stat: async (path: string) => ({ isDirectory: () => dirs.has(path), isFile: () => files.has(path) }),
}
const walkPluginMarkdown = evaluate(strip(source('src/utils/plugins/walkPluginMarkdown.ts')), {
  join, logForDebugging: () => {}, getFsImplementation: () => fakeFs,
}, 'walkPluginMarkdown')
const pluginLoader = evaluate(strip(source('src/utils/plugins/loadPluginOutputStyles.ts')), {
  memoize, basename, logForDebugging: () => {}, getPluginErrorMessage: () => '',
  coerceDescriptionToString, parseFrontmatter, extractDescriptionFromMarkdown, walkPluginMarkdown,
  getFsImplementation: () => fakeFs,
  isDuplicatePath: (_fs: any, path: string, seen: Set<string>) => {
    if (seen.has(path)) return true
    seen.add(path); return false
  },
  loadAllPluginsCacheOnly: async () => ({
    enabled: [{ name: 'fixture', outputStylesPath: defaultPluginDir, outputStylesPaths: [join(defaultPluginDir, 'a.md')] }],
    errors: [],
  }),
}, 'loadPluginOutputStyles')
const constantSource = strip(source('src/constants/outputStyles.ts'))
let selected = 'Shared'
function constants(symbols: any) {
  return evaluate(constantSource, {
    figures: symbols, memoize, getOutputStyleDirStyles: customLoader,
    loadPluginOutputStyles: pluginLoader, getCwd: () => cwd,
    logForDebugging: () => {}, getSettings_DEPRECATED: () => ({ outputStyle: selected }),
  }, '{OUTPUT_STYLE_CONFIG, getAllOutputStyles, getOutputStyleConfig}')
}
const output: unknown[] = []
const assets = { main: constants(mainSymbols).OUTPUT_STYLE_CONFIG, fallback: constants(fallbackSymbols).OUTPUT_STYLE_CONFIG }
if (process.argv.includes('--write-assets')) {
  writeFileSync(new URL('../rust/prompts/output_styles.json', import.meta.url), JSON.stringify(assets, null, 2) + '\n')
}
assert.deepEqual(JSON.parse(readFileSync(new URL('../rust/prompts/output_styles.json', import.meta.url), 'utf8')), assets)
const current = constants(figures)
const pluginStyles = await pluginLoader()
assert.equal(pluginStyles.length, 2, 'duplicate default/additional path must not load twice')
assert.equal(pluginStyles[0].name, 'fixture:Alpha')
assert.equal(pluginStyles[0].keepCodingInstructions, undefined)
assert.equal(pluginStyles[1].name, 'fixture:z.MD')
output.push({ case: 'plugin-namespace-force-keep-ignored-and-path-dedup', styles: pluginStyles })
let all = await current.getAllOutputStyles(cwd)
assert.equal(all.Shared.prompt, 'managed')
assert.equal(all.Shared.keepCodingInstructions, false)
assert.equal((await current.getOutputStyleConfig()).name, 'fixture:Alpha')
output.push({ case: 'managed-precedence-and-first-forced-plugin', custom: all.Shared, selected: await current.getOutputStyleConfig() })
files.delete(join(managedDir, 'shared.md'))
all = await current.getAllOutputStyles(cwd)
assert.equal(all.Shared.prompt, 'ancestor', 'source walks specific first but later ancestor overwrites')
output.push({ case: 'ancestor-project-overrides-nearer-project', selected: all.Shared, calls: [...calls] })
files.set(join(userDir, 'plugin-override.md'), '---\nname: fixture:Alpha\nkeep-coding-instructions: "true"\nforce-for-plugin: true\n---\nuser override')
selected = 'default'
assert.equal((await current.getOutputStyleConfig()).name, 'fixture:z.MD')
files.set(join(userDir, 'second-override.md'), '---\nname: fixture:z.MD\n---\nsecond override')
assert.equal(await current.getOutputStyleConfig(), null)
selected = 'fixture:Alpha'
assert.equal((await current.getOutputStyleConfig()).prompt, 'user override')
assert.equal((await current.getOutputStyleConfig()).keepCodingInstructions, true)
output.push({ case: 'custom-shadow-removes-plugin-force-only-plugin-force-applies', selected: await current.getOutputStyleConfig() })
enabledSources = new Set()
files.set(join(managedDir, 'only.md'), '---\nname: ManagedOnly\n---\npolicy always')
selected = 'ManagedOnly'
assert.equal((await current.getAllOutputStyles(cwd)).ManagedOnly.prompt, 'policy always')
output.push({ case: 'managed-always-loaded-with-all-user-project-sources-disabled', selected: (await current.getAllOutputStyles(cwd)).ManagedOnly })
const booleanCases = []
for (const raw of ['true', '"true"', 'TRUE', '"TRUE"', 'false', '"false"', 'yes', '1', 'true\t# ignored', '"true" # ignored', '"TRUE" # ignored']) {
  files.clear()
  files.set(join(managedDir, 'flag.md'), `---\nkeep-coding-instructions: ${raw}\n---\nbody`)
  const style = (await customLoader(cwd))[0]
  booleanCases.push([raw, style.keepCodingInstructions ?? null])
}
assert.deepEqual(booleanCases, [
  ['true', true], ['"true"', true], ['TRUE', true], ['"TRUE"', null],
  ['false', false], ['"false"', false], ['yes', null], ['1', null],
  ['true\t# ignored', true], ['"true" # ignored', true], ['"TRUE" # ignored', null],
])
output.push({ case: 'actual-yaml-boolean-and-string-flags', cases: booleanCases })
files.clear()
files.set(join(managedDir, 'bom.md'), '\uFEFF---\nname: NotApplied\n---\nbody')
let parsedStyles = await customLoader(cwd)
assert.equal(parsedStyles[0].name, 'bom')
assert.equal(parsedStyles[0].prompt, '---\nname: NotApplied\n---\nbody')
files.clear()
files.set(join(managedDir, 'empty.md'), '---\nname: Empty\n---\n')
assert.equal((await customLoader(cwd))[0].prompt, '')
output.push({ case: 'bom-does-not-recognize-frontmatter-and-empty-prompts-survive', bom: parsedStyles[0] })

files.clear()
enabledSources = new Set(['projectSettings'])
fixtureGitRoot = join(fixture, 'worktree')
fixtureCanonicalRoot = repo
files.set(join(ancestorDir, 'fallback.md'), 'main worktree fallback')
parsedStyles = await customLoader(fixtureGitRoot)
assert.equal(parsedStyles[0].prompt, 'main worktree fallback')
dirs.add(join(fixtureGitRoot, '.claude/output-styles'))
assert.equal((await customLoader(fixtureGitRoot)).length, 0)
output.push({ case: 'actual-loader-main-worktree-fallback-only-when-style-directory-absent', first: parsedStyles[0] })

fixtureGitRoot = repo
fixtureCanonicalRoot = repo
files.clear()
enabledSources = new Set(['userSettings'])
const firstIdentityFile = join(managedDir, 'physical.md'), aliasIdentityFile = join(userDir, 'physical.md')
files.set(firstIdentityFile, 'same physical fixture')
files.set(aliasIdentityFile, 'same physical fixture')
identityOverrides.set(firstIdentityFile, 'device:inode')
identityOverrides.set(aliasIdentityFile, 'device:inode')
const physical = await loadMarkdownFilesForSubdir('output-styles', cwd)
assert.equal(physical.length, 1)
assert.equal(physical[0].source, 'policySettings')
output.push({ case: 'source-file-identity-dedup-retains-managed-before-user', files: physical.map((file: any) => ({ path: file.filePath, source: file.source })) })

const pluginPathsSource = source('src/utils/plugins/pluginLoader.ts')
const detectionExpression = pluginPathsSource.match(/!manifest\.outputStyles\s*\? pathExists\(join\(pluginPath, 'output-styles'\)\)\s*: false/)![0]
const defaultDetection = []
for (const manifest of [{}, { outputStyles: 'extra.md' }, { outputStyles: [] }]) {
  const detect = evaluate(`async function detect() { return ${detectionExpression} }`, {
    manifest, pathExists: async () => true, join, pluginPath: plugin,
  }, 'detect')
  defaultDetection.push(await detect())
}
assert.deepEqual(defaultDetection, [true, false, false])
output.push({ case: 'actual-plugin-manifest-output-paths-suppress-default-directory-detection', detected: defaultDetection })
for (const variant of ['main', 'fallback'] as const) {
  for (const name of ['Explanatory', 'Learning'] as const) {
    const style = assets[variant][name]
    assert.equal(style.keepCodingInstructions, true)
    output.push({ case: 'builtin-receipt', variant, name, bytes: Buffer.byteLength(style.prompt),
      promptHash: createHash('sha256').update(style.prompt).digest('hex') })
  }
}
source('node_modules/figures/index.js')
source('node_modules/is-unicode-supported/index.js')
for (const entry of output) console.log(JSON.stringify(entry))
console.log(JSON.stringify({ case: 'receipt', bun: Bun.version, sourceHashes: hashes }))
