// Real source handlers with in-memory files, fake media results and no I/O.
// .loop/tools/bun-v1.3.5/bun-windows-x64/bun.exe tests/read_instruction_state_oracle.ts
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { posix as path } from 'node:path'

const sourceHashes: Record<string, string> = {}
function source(name: string) {
  const raw = readFileSync(new URL(`../${name}`, import.meta.url), 'utf8')
  sourceHashes[name] = createHash('sha256').update(raw).digest('hex')
  return raw.split('//# sourceMappingURL=')[0]!
}
function between(text: string, start: string, end: string) {
  const a = text.indexOf(start), b = text.indexOf(end, a)
  assert(a >= 0 && b > a, `source anchors missing: ${start}`)
  return text.slice(a, b).replace(/\bexport /g, '')
}
function evaluate(text: string, scope: Record<string, unknown>, returned: string) {
  const js = new Bun.Transpiler({ loader: 'ts' }).transformSync(`${text}\nreturn ${returned}`)
  return new Function(...Object.keys(scope), js)(...Object.values(scope))
}
const rawContent = '---\npaths: src/**\n---\nbody\n'
let fail: string | undefined
let deny = false
const fs = {
  stat: async () => ({ size: 10, mtimeMs: 100 }),
  readFileBytes: async () => Buffer.from(rawContent),
}
const common = {
  path, isAbsolute: path.isAbsolute, expandPath: (value: string) => value,
  getFsImplementation: () => fs, getCwd: () => '/fixture',
  matchingRuleForInput: () => deny ? {} : null,
  checkTeamMemSecrets: () => null, isENOENT: () => false,
  getFileModificationTime: () => 100,
}
const readSource = source('src/tools/FileReadTool/FileReadTool.ts')
const mediaScope = {
  ...common, IMAGE_EXTENSIONS: new Set(['png', 'jpg', 'jpeg', 'gif', 'webp']),
  isPDFExtension: (extension: string) => extension.replace(/^\./, '') === 'pdf',
  PDF_MAX_PAGES_PER_READ: 20, PDF_AT_MENTION_INLINE_THRESHOLD: 20,
  PDF_EXTRACT_SIZE_THRESHOLD: 1000,
  readNotebook: async () => {
    if (fail === 'notebook') throw new Error('fake notebook failure')
    return [{ cell_type: 'code', source: 'pass' }]
  },
  jsonStringify: JSON.stringify, formatFileSize: String, BASH_TOOL_NAME: 'Bash',
  validateContentTokens: async () => {
    if (fail === 'tokens') throw new Error('fake token failure')
  },
  readImageWithTokenBudget: async () => {
    if (fail === 'image') throw new Error('fake image failure')
    return { type: 'image', file: { base64: 'FAKE', dimensions: null } }
  },
  parsePDFPageRange: () => ({ firstPage: 1, lastPage: 1 }),
  extractPDFPages: async () => ({ success: true,
    data: { type: 'pdf_pages', file: { count: 1, originalSize: 10, outputDir: '/fake/pages' } } }),
  readdir: async () => ['page.jpg'], readFileAsync: async () => Buffer.from('fake'),
  maybeResizeAndDownsampleImageBuffer: async (buffer: Buffer) => ({ buffer, mediaType: 'jpeg' }),
  getPDFPageCount: async () => 1, isPDFSupported: () => true,
  readPDF: async () => ({ success: true, data: { type: 'pdf', file: { base64: 'FAKE' } } }),
  readFileInRange: async (_path: string, offset: number, limit: number | undefined, _bytes: unknown, signal: any) => {
    if (signal.aborted || fail === 'text') throw new Error('fake read failure')
    const lines = rawContent.split(/(?<=\n)/)
    return { content: lines.slice(offset, limit === undefined ? undefined : offset + limit).join(''),
      lineCount: lines.length, totalLines: lines.length, totalBytes: rawContent.length,
      readBytes: rawContent.length, mtimeMs: 100 }
  },
  fileReadListeners: [], isAutoMemFile: () => false, memoryFileMtimes: new WeakMap(),
  detectSessionFileType: () => null, getFileExtensionForAnalytics: () => 'md',
  createUserMessage: (value: unknown) => value, logFileOperation: () => {}, logEvent: () => {},
}
const callRead = evaluate(
  between(readSource, 'async function callInner(', '/**\n * Reads an image file'),
  mediaScope, 'callInner',
)
const validateRead = evaluate(
  `const tool = {${between(readSource, '  async validateInput(', '  async call(')}}`,
  { ...mediaScope, hasBinaryExtension: () => false, isBlockedDevicePath: () => false },
  'tool.validateInput',
)
const validators = {
  ...common, MAX_EDIT_FILE_SIZE: 1_000_000, formatFileSize: String,
  NOTEBOOK_EDIT_TOOL_NAME: 'NotebookEdit', FILE_NOT_FOUND_CWD_NOTE: 'fake note',
  findActualString: (content: string, old: string) => content.includes(old) ? old : null,
  validateInputForSettingsFileEdit: () => null,
}
const validateEdit = evaluate(
  `const tool = {${between(source('src/tools/FileEditTool/FileEditTool.ts'), '  async validateInput(', '  async call(')}}`,
  validators, 'tool.validateInput',
)
const validateWrite = evaluate(
  `const tool = {${between(source('src/tools/FileWriteTool/FileWriteTool.ts'), '  async validateInput(', '  async call(')}}`,
  validators, 'tool.validateInput',
)
const attachmentSource = source('src/utils/attachments.ts')
const inject = evaluate(
  between(attachmentSource, 'function isInstructionsMemoryType(', '/**\n * Loads nested memory files'),
  { hasInstructionsLoadedHook: () => false, relative: path.relative, getCwd: () => '/fixture' },
  'memoryFilesToAttachments',
)
const context = () => ({
  readFileState: new Map<string, any>(), nestedMemoryAttachmentTriggers: new Set<string>(),
  loadedNestedMemoryPaths: new Set<string>(), abortController: { signal: { aborted: false } },
  getAppState: () => ({ toolPermissionContext: {} }),
})
const rows = []
for (const [extension, pages, triggers] of [
  ['md', undefined, true], ['ipynb', undefined, true], ['png', undefined, true],
  ['pdf', undefined, false], ['pdf', '1', false],
] as const) {
  const ctx = context(), filename = `/fixture/read.${extension}`
  const result = await callRead(filename, filename, filename, extension, 1, undefined, pages,
    1_000_000, 100_000, ctx.readFileState, ctx, undefined)
  assert.equal(ctx.nestedMemoryAttachmentTriggers.has(filename), triggers)
  rows.push({ extension, pages, resultType: result.data.type,
    triggers: [...ctx.nestedMemoryAttachmentTriggers], statePresent: ctx.readFileState.has(filename) })
}
for (const failure of ['text', 'tokens', 'notebook', 'image']) {
  fail = failure
  const ctx = context()
  const extension = failure === 'notebook' ? 'ipynb' : failure === 'image' ? 'png' : 'md'
  await assert.rejects(callRead('/fixture/read', '/fixture/read', '/fixture/read', extension,
    1, undefined, undefined, 1_000_000, 100_000, ctx.readFileState, ctx, undefined))
  assert.equal(ctx.nestedMemoryAttachmentTriggers.size, 0)
  assert.equal(ctx.readFileState.size, 0)
}
fail = undefined
const cancelled = context()
cancelled.abortController.signal.aborted = true
await assert.rejects(callRead('/fixture/read', '/fixture/read', '/fixture/read', 'md',
  1, undefined, undefined, 1_000_000, 100_000, cancelled.readFileState, cancelled, undefined))
assert.equal(cancelled.nestedMemoryAttachmentTriggers.size, 0)
deny = true
const denied = context()
assert.equal((await validateRead({ file_path: '/fixture/read.md' }, denied)).result, false)
assert.equal(denied.nestedMemoryAttachmentTriggers.size, 0)
assert.equal(denied.readFileState.size, 0)
deny = false

const filename = '/fixture/rules/CLAUDE.md'
const ctx = context()
assert.equal(inject([{ path: filename, type: 'Project', content: 'body',
  contentDiffersFromDisk: true, rawContent }], ctx).length, 1)
assert.equal(ctx.readFileState.get(filename).content, rawContent)
assert.equal(ctx.readFileState.get(filename).isPartialView, true)
assert.equal(ctx.nestedMemoryAttachmentTriggers.size, 0, 'injection is not a Read trigger')
const editInput = { file_path: filename, old_string: 'body', new_string: 'changed' }
const writeInput = { file_path: filename, content: 'changed' }
const deniedEdit = await validateEdit(editInput, ctx)
const deniedWrite = await validateWrite(writeInput, ctx)
assert.equal(deniedEdit.result, false)
assert.equal(deniedWrite.result, false)
assert.equal(deniedEdit.message, 'File has not been read yet. Read it first before writing to it.')
assert.equal(deniedWrite.message, deniedEdit.message)
await callRead(filename, filename, filename, 'md', 1, undefined, undefined,
  1_000_000, 100_000, ctx.readFileState, ctx, undefined)
assert.notEqual(ctx.readFileState.get(filename).isPartialView, true)
assert.equal((await validateEdit(editInput, ctx)).result, true)
assert.equal((await validateWrite(writeInput, ctx)).result, true)
await callRead(filename, filename, filename, 'md', 4, 1, undefined,
  1_000_000, 100_000, ctx.readFileState, ctx, undefined)
assert.notEqual(ctx.readFileState.get(filename).isPartialView, true,
  'explicit ranged Read is not a transformed auto-injection partial view')
assert.equal((await validateEdit(editInput, ctx)).result, true)
assert.equal(ctx.nestedMemoryAttachmentTriggers.size, 1, 'Read targets are a Set within the batch')

console.log(JSON.stringify({
  sourceHashes, status: 'passed', rows,
  partialEditError: deniedEdit.message,
  evidence: ['text/notebook/image successful Read enqueue', 'PDF inline/pages never enqueue',
    'failed/cancelled/denied Read does not enqueue', 'attachment caches raw transformed bytes as partial',
    'partial blocks Edit and Write', 'real full/ranged Read clears partial',
    'attachment does not enqueue', 'successful targets are batch-deduplicated'],
  boundaries: ['Fake media results exercise actual source branches, not native media support.',
    'Native image/PDF/structured-notebook Read variants and cached unchanged Read stubs remain separate work.',
    'Permission validation and cancellation here use fake rule/signal inputs, never real files or credentials.'],
}, null, 2))
