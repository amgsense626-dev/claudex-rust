// Source-extracted handlers with deterministic fake hooks; no credentials,
// settings files, network, or terminal side effects.
// bun tests/model_picker_oracle.ts
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'

const sourceHashes: Record<string, string> = {}
const source = (path: string) => {
  const text = readFileSync(new URL(`../${path}`, import.meta.url), 'utf8')
  sourceHashes[path] = createHash('sha256').update(text).digest('hex')
  return text.split('//# sourceMappingURL=')[0]!
}
const compile = (text: string, tsx = false) =>
  new Bun.Transpiler({
    loader: tsx ? 'tsx' : 'ts',
    tsconfig: { compilerOptions: { jsx: 'react' } },
  }).transformSync(text)
const evaluate = (text: string, scope: Record<string, unknown>, returned: string, tsx = false) =>
  new Function(...Object.keys(scope), compile(`${text}\nreturn ${returned}`, tsx))(...Object.values(scope))
const between = (text: string, start: string, end: string) => {
  const begin = text.indexOf(start), finish = text.indexOf(end, begin)
  assert(begin >= 0 && finish > begin, `source anchors missing: ${start}`)
  return text.slice(begin, finish).replace(/\bexport /g, '')
}

const effortSource = source('src/utils/effort.ts')
const persistence = evaluate(
  between(effortSource, 'export function resolvePickerEffortPersistence(', 'export function getEffortEnvOverride('),
  {}, 'resolvePickerEffortPersistence',
)
const convert = evaluate(
  between(effortSource, 'export function convertEffortValueToLevel(', 'export function getEffortLevelDescription('),
  {
    process: { env: { USER_TYPE: 'ant' } },
    isEffortLevel: (value: string) => ['none', 'low', 'medium', 'high', 'max'].includes(value),
  }, 'convertEffortValueToLevel',
)
assert.equal(convert(51), 'medium')
assert.equal(convert(101), 'max')
assert.equal(persistence('high', 'high', undefined, false), undefined)
assert.equal(persistence('high', 'high', 'low', false), 'high')

class Hooks {
  values: unknown[] = []
  cursor = 0
  cache = Array(82).fill(Symbol.for('react.memo_cache_sentinel'))
  reset() { this.cursor = 0 }
  state = (initial: unknown) => {
    const index = this.cursor++
    if (!(index in this.values)) this.values[index] = initial
    return [this.values[index], (value: unknown) => {
      this.values[index] = typeof value === 'function' ? value(this.values[index]) : value
    }]
  }
}
const React = {
  createElement: (type: unknown, props: any, ...children: unknown[]) =>
    ({ type, props: { ...props, children } }),
}
const findElement = (node: any, type: string): any => {
  if (!node || typeof node !== 'object') return undefined
  if (node.type === type) return node
  for (const child of node.props?.children?.flat(Infinity) ?? []) {
    const found = findElement(child, type)
    if (found) return found
  }
}
const pickerSource = source('src/components/ModelPicker.tsx')
  .replace(/^import .*\r?\n/gm, '').replace(/\bexport /g, '')
const output: unknown[] = []
function pickerFixture(options: any[], initial: string | null, appEffort?: string | number, userEffort?: string) {
  const hooks = new Hooks()
  let app = { effortValue: appEffort }
  let bindings: Record<string, () => void> = {}
  const writes: any[] = [], selected: any[] = []
  const ModelPicker = evaluate(pickerSource, {
    React, _c: () => hooks.cache, useState: hooks.state,
    useAppState: (selector: any) => selector(app),
    useSetAppState: () => (change: any) => { app = change(app) },
    useExitOnCtrlCDWithKeybindings: () => ({ pending: false }),
    useKeybindings: (handlers: any) => { bindings = handlers },
    getModelOptions: () => options,
    convertEffortValueToLevel: convert,
    getDefaultEffortForModel: (model: string) => model === 'medium' ? 'medium' : undefined,
    getDefaultMainLoopModel: () => 'default-model',
    parseUserSpecifiedModel: (model: string) => model,
    modelDisplayString: (model: string) => model,
    modelSupportsEffort: (model: string) => model !== 'unsupported',
    modelSupportsMaxEffort: (model: string) => model === 'max',
    modelSupportsNoThinking: (model: string) => model === 'none',
    resolvePickerEffortPersistence: persistence,
    getSettingsForSource: () => ({ effortLevel: userEffort }),
    updateSettingsForSource: (_kind: string, update: unknown) => writes.push(update),
    isFastModeEnabled: () => false,
    effortLevelToSymbol: () => '.',
    capitalize: (value: string | undefined) => value,
    logEvent: () => {},
    Box: 'Box', Text: 'Text', Select: 'Select', Pane: 'Pane',
    ConfigurableShortcutHint: 'ConfigurableShortcutHint',
    KeyboardShortcutHint: 'KeyboardShortcutHint', Byline: 'Byline',
  }, 'ModelPicker', true)
  const render = () => {
    hooks.reset()
    return findElement(ModelPicker({
      initial, isStandaloneCommand: true,
      onSelect: (...args: any[]) => selected.push(args), onCancel: () => {},
    }), 'Select').props
  }
  let props = render()
  // CustomSelect's real initializer does exact-key lookup and falls back to
  // its first row; its onFocus effect then updates the parent effort draft.
  const focused = props.options.find((row: any) => row.value === props.defaultFocusValue)
    ?? props.options[0]
  if (focused) { props.onFocus(focused.value); props = render() }
  return {
    focused: focused?.value,
    props: () => props,
    focus: (index: number) => { props.onFocus(props.options[index].value); props = render() },
    cycle: (direction: 'increase' | 'decrease') => {
      bindings[`modelPicker:${direction}Effort`]!(); props = render()
    },
    select: (index: number) => props.onChange(props.options[index].value),
    result: () => ({ writes, selected, app }),
  }
}

const same = pickerFixture([
  { value: 'first', label: 'first', providerId: 'a' },
  { value: 'same', label: 'same', providerId: 'a' },
  { value: 'same', label: 'same', providerId: 'b' },
], 'same')
assert.equal(same.focused, 'first\0a')
same.select(2)
assert.equal(same.result().selected[0][2].providerId, 'b')
output.push({ case: 'provider-keys-and-initial-fallback', focused: same.focused, ...same.result() })

const defaultPicker = pickerFixture([{ value: null, label: 'Default' }], null)
defaultPicker.select(0)
assert.equal(defaultPicker.result().selected[0][0], null)
output.push({ case: 'default-is-null', ...defaultPicker.result() })

const numericDraft = pickerFixture([{ value: 'medium', label: 'medium' }, { value: 'high', label: 'high' }], 'medium')
numericDraft.select(1)
assert.equal(numericDraft.result().writes[0].effortLevel, 'medium')
output.push({ case: 'numeric-does-not-focus-before-selection', ...numericDraft.result() })

for (const [app, user, expected] of [
  [undefined, undefined, undefined], ['high', undefined, undefined],
  ['high', 'low', 'high'], ['medium', undefined, 'medium'],
] as const) {
  const fixture = pickerFixture([{ value: 'high', label: 'high' }], 'high', app, user)
  fixture.select(0)
  assert.equal(fixture.result().writes[0].effortLevel, expected)
  output.push({ case: 'raw-user-effort', app, user, ...fixture.result() })
}
const none = pickerFixture([{ value: 'none', label: 'none' }], 'none')
none.cycle('increase')
none.select(0)
assert.equal(none.result().app.effortValue, 'none')
assert.equal(none.result().writes[0].effortLevel, undefined)
output.push({ case: 'none-is-session-only', ...none.result() })

const maxDraft = pickerFixture([{ value: 'max', label: 'max' }, { value: 'unsupported', label: 'unsupported' }], 'max')
maxDraft.cycle('increase')
maxDraft.focus(1)
maxDraft.select(1)
assert.equal(maxDraft.result().app.effortValue, 'max')
assert.equal(maxDraft.result().selected[0][1], undefined)
output.push({ case: 'toggled-max-draft-stays-but-unsupported-suffix-is-absent', ...maxDraft.result() })

const toggleDefault = pickerFixture([{ value: 'high', label: 'high' }], 'high')
toggleDefault.cycle('increase')
toggleDefault.cycle('decrease')
toggleDefault.select(0)
assert.equal(toggleDefault.result().writes[0].effortLevel, 'high')
assert.equal(toggleDefault.result().selected[0][1], 'high')
output.push({ case: 'toggled-default-is-explicit', ...toggleDefault.result() })

const navigationSource = source('src/components/CustomSelect/use-select-navigation.ts')
const OptionMap = evaluate(source('src/components/CustomSelect/option-map.ts')
  .replace(/^import .*\r?\n/gm, '').replace('export default class', 'class'),
{}, 'OptionMap')
const navigation = evaluate(
  between(navigationSource, 'const reducer =', 'export type UseSelectNavigationProps')
  + between(navigationSource, 'const createDefaultState =', 'export function useSelectNavigation'),
  { OptionMap }, '{reducer, createDefaultState}',
)
let nav = navigation.createDefaultState({
  visibleOptionCount: 10, options: Array.from({ length: 23 }, (_, i) => ({ value: `m${i}` })),
})
const steps = ['focus-previous-option', 'focus-next-option', ...Array(3).fill('focus-next-page'), ...Array(3).fill('focus-previous-page')]
const trace: any[] = []
for (const type of steps) {
  nav = navigation.reducer(nav, { type })
  trace.push([type, nav.focusedValue, nav.visibleFromIndex, nav.visibleToIndex])
}
assert.deepEqual(trace[0], ['focus-previous-option', 'm22', 13, 23])
assert.deepEqual(trace[4], ['focus-next-page', 'm22', 13, 23])
assert.deepEqual(trace.at(-1), ['focus-previous-page', 'm0', 0, 10])
output.push({ case: 'source-navigation', trace })

// Execute the actual slash wrapper callback and actual hotkey callback against
// fake stores. Only /model consumes providerId and persists its identity.
const wrapper = between(source('src/commands/model/model.tsx'), 'function ModelPickerWrapper(', 'function _temp4(')
let persisted: any[] = [], callbackApp: any = { mainLoopModel: 'first', mainLoopModelForSession: 'plan' }
const providerStorage = { currentProviderId: 'a', providers: [{ id: 'b', model: 'same' }] }
const wrapperHooks = new Hooks()
const ModelPickerWrapper = evaluate(wrapper, {
  React, _c: () => wrapperHooks.cache,
  useAppState: (selector: any) => selector(callbackApp),
  useSetAppState: () => (fn: any) => { callbackApp = fn(callbackApp) },
  _temp: (s: any) => s.mainLoopModel, _temp2: (s: any) => s.mainLoopModelForSession,
  _temp3: () => false,
  ModelPicker: 'ModelPicker',
  chalk: { bold: (s: any) => s },
  renderActiveModelLabel: (s: any) => s,
  logEvent: () => {}, getUserSpecifiedModelSetting: () => null,
  readCustomApiProvidersStorage: () => providerStorage,
  persistCustomApiProviders: (value: any) => { persisted.push(value); Object.assign(providerStorage, value) },
  process: { env: {} },
  isFastModeEnabled: () => false, isBilledAsExtraUsage: () => false,
  isOpus1mMergeEnabled: () => false,
}, 'ModelPickerWrapper', true)
findElement(ModelPickerWrapper({ onDone: () => {} }), 'ModelPicker').props.onSelect('same', undefined, { providerId: 'b' })
assert.equal(persisted[0].currentProviderId, 'b')
assert.equal(callbackApp.mainLoopModelForSession, null)

const promptSource = source('src/components/PromptInput/PromptInput.tsx')
const hotkeyStart = promptSource.indexOf('  const handleModelSelect = useCallback(')
const hotkeyEnd = promptSource.indexOf('  const handleModelCancel', hotkeyStart)
assert(hotkeyStart >= 0 && hotkeyEnd > hotkeyStart)
persisted = []
const hotkey = evaluate(promptSource.slice(hotkeyStart, hotkeyEnd), {
  React, Text: 'Text',
  useCallback: (fn: any) => fn,
  setAppState: (fn: any) => { callbackApp = fn(callbackApp) },
  setShowModelPicker: () => {}, addNotification: () => {}, isFastMode: false,
  isFastModeEnabled: () => false, isBilledAsExtraUsage: () => false,
  isOpus1mMergeEnabled: () => false, modelDisplayString: (s: any) => s,
  logEvent: () => {},
}, 'handleModelSelect', true)
hotkey('same', undefined, { providerId: 'a' })
assert.equal(providerStorage.currentProviderId, 'b')
assert.equal(persisted.length, 0)
output.push({ case: 'slash-persists-provider-hotkey-ignores-provider', currentProviderId: providerStorage.currentProviderId })

const stringSource = source('src/utils/stringUtils.ts')
const normalizeDigits = evaluate(
  between(stringSource, 'export function normalizeFullWidthDigits(', 'export function normalizeFullWidthSpace('),
  {}, 'normalizeFullWidthDigits',
)
let inputHandler: any, numericSelection: unknown, selectInputBindings: any
const numericOptions = Array.from({ length: 23 }, (_, index) => ({ value: `m${index}` }))
const useSelectInputSource = source('src/components/CustomSelect/use-select-input.ts')
const useSelectInput = evaluate(useSelectInputSource.slice(useSelectInputSource.indexOf('export const useSelectInput =')).replace('export const', 'const'), {
  useMemo: (fn: any) => fn(), useRegisterOverlay: () => {},
  useKeybindings: (handlers: any) => { selectInputBindings = handlers },
  useInput: (fn: any) => { inputHandler = fn },
  normalizeFullWidthDigits: normalizeDigits, normalizeFullWidthSpace: (s: string) => s,
}, 'useSelectInput')
useSelectInput({
  options: numericOptions,
  state: { options: numericOptions, focusedValue: 'm0', onChange: (s: string) => { numericSelection = s } },
})
inputHandler('\uFF11\uFF12', {}, {})
assert.equal(numericSelection, 'm11')
output.push({ case: 'actual-select-input-fullwidth-number', selected: numericSelection })

const providerInputs = [
  { id: 'a', name: ' A ', provider: 'anthropic', model: ' same ', savedModels: [' same ', ' extra ', ' extra ', ' '] },
  { id: 'b', name: ' B ', provider: 'openai', model: 'same', savedModels: [] },
]
const modelOptionsSource = source('src/utils/model/modelOptions.ts')
const getModelOptionsBase = evaluate(
  between(modelOptionsSource, 'function getModelOptionsBase(', '// @[MODEL LAUNCH]: Add the new model ID'),
  {
    readCurrentCustomApiProvider: () => providerInputs[0],
    readCustomApiProvidersStorage: () => ({ providers: providerInputs }),
    formatCustomApiProviderIndex: (index: number) => `#${String(index + 1).padStart(3, '0')}`,
    formatCustomApiProviderType: (provider: string) => provider,
  }, 'getModelOptionsBase',
)
const providerRows = getModelOptionsBase()
assert.deepEqual(providerRows.map((row: any) => [row.value, row.providerId]), [
  ['same', 'a'], ['extra', 'a'], ['extra', 'a'], ['same', 'b'],
])
output.push({ case: 'source-provider-order-with-unnormalized-injected-store', input: providerInputs, rows: providerRows })

const duplicateProviderInputs = [
  { id: 'f', name: 'first provider', provider: 'anthropic', model: 'first' },
  { id: 'd', name: 'duplicate first', provider: 'anthropic', model: 'dup', savedModels: ['dup', 'dup'] },
  { id: 'd', name: 'duplicate later', provider: 'anthropic', model: 'dup' },
  { id: 'l', name: 'last provider', provider: 'anthropic', model: 'last' },
]
const storageSource = source('src/utils/customApiStorage.ts').replace(/^import .*\r?\n/gm, '').replace(/\bexport /g, '')
const duplicateStorage = evaluate(storageSource, {
  randomUUID: () => 'fake-uuid',
  getSecureStorage: () => ({ read: () => ({}) }),
  getGlobalConfig: () => ({ customApiProviders: duplicateProviderInputs, currentCustomApiProviderId: 'f' }),
  saveGlobalConfig: () => { throw Error('oracle must not write config') },
  normalizeApiKeyForConfig: () => { throw Error('oracle must not read keys') },
}, '{readCustomApiProvidersStorage, readCurrentCustomApiProvider}')
const normalizedProviders = duplicateStorage.readCustomApiProvidersStorage()
assert.deepEqual(normalizedProviders.providers.map((provider: any) => provider.id), ['f', 'd', 'd', 'l'])
assert.deepEqual(normalizedProviders.providers[1].savedModels, ['dup'])
const reachableRows = evaluate(
  between(modelOptionsSource, 'function getModelOptionsBase(', '// @[MODEL LAUNCH]: Add the new model ID'),
  {
    ...duplicateStorage,
    formatCustomApiProviderIndex: (index: number) => `#${String(index + 1).padStart(3, '0')}`,
    formatCustomApiProviderType: (provider: string) => provider,
  }, 'getModelOptionsBase',
)()
assert.deepEqual(reachableRows.map((row: any) => [row.value, row.providerId]), [
  ['first', 'f'], ['dup', 'd'], ['dup', 'd'], ['last', 'l'],
])
output.push({ case: 'reachable-duplicate-provider-ids-after-actual-storage-normalization', input: duplicateProviderInputs, normalizedProviders, rows: reachableRows })

const visibleOptionsSource = between(navigationSource, '  const visibleOptions = useMemo(', '  // Validate that focusedValue')
const focusedIndexSource = between(navigationSource, '  const focusedIndex = useMemo(', '\n  return {')
const highlightSource = source('src/components/CustomSelect/select.tsx')
  .match(/const isFocused = !isDisabled && state\.focusedValue === option_1\.value;/)![0]
const makeOptionKey = evaluate(pickerSource, {}, 'makeOptionKey', true)
function duplicateNavigation(rows: any[], actions: any[], initialFocusValue?: string) {
  const options = rows.map((row: any) => ({ ...row, value: makeOptionKey(row) }))
  let state = navigation.createDefaultState({ options, visibleOptionCount: Math.min(10, options.length), initialFocusValue })
  const snapshot = () => {
    const visibleOptions = evaluate(visibleOptionsSource, { useMemo: (fn: any) => fn(), options, state }, 'visibleOptions')
    const focusedIndex = evaluate(focusedIndexSource, {
      useMemo: (fn: any) => fn(), options, validatedFocusedValue: state.focusedValue,
    }, 'focusedIndex')
    const highlights = visibleOptions.filter((option_1: any) => evaluate(highlightSource, {
      isDisabled: false, state, option_1,
    }, 'isFocused')).map((row: any) => row.index)
    return {
      key: state.focusedValue, displayIndex: focusedIndex - 1,
      mapIndex: state.optionMap.get(state.focusedValue)?.index,
      range: [state.visibleFromIndex, state.visibleToIndex],
      visible: visibleOptions.map((row: any) => row.index), highlights,
    }
  }
  const trace = [snapshot()]
  for (const action of actions) {
    state = navigation.reducer(state, typeof action === 'string' ? { type: action } : action)
    trace.push(snapshot())
  }
  return { options, trace }
}
const downTrace = duplicateNavigation(reachableRows, ['focus-next-option', 'focus-next-option', 'focus-next-option'])
assert.deepEqual(downTrace.trace.map(step => step.displayIndex), [0, 1, 3, 0])
assert.deepEqual(downTrace.trace[1]!.highlights, [1, 2])
const upTrace = duplicateNavigation(reachableRows, ['focus-previous-option', 'focus-previous-option', 'focus-previous-option', 'focus-previous-option'])
assert.deepEqual(upTrace.trace.map(step => step.displayIndex), [0, 3, 1, 1, 1])
assert.deepEqual(upTrace.trace[1]!.range, [0, 3])
assert.deepEqual(upTrace.trace[1]!.highlights, [])
const pageTrace = duplicateNavigation(reachableRows, ['focus-next-page', 'focus-next-page', 'focus-previous-page'])
assert.deepEqual(pageTrace.trace.map(step => step.displayIndex), [0, 1, 1, 0])
assert.deepEqual(pageTrace.trace.slice(1).map(step => step.range), [[0, 3], [0, 3], [0, 3]])
const keyTrace = duplicateNavigation(reachableRows, [
  { type: 'set-focus', value: 'dup\0d' }, { type: 'set-focus', value: 'last\0l' },
  { type: 'set-focus', value: 'dup\0d' }, { type: 'set-focus', value: 'missing' },
])
assert.deepEqual(keyTrace.trace.map(step => step.mapIndex), [0, 2, 3, 2, 2])
assert.deepEqual(keyTrace.trace[2]!.range, [0, 4])
const initialKeyTrace = duplicateNavigation(reachableRows, [], 'dup\0d')
assert.deepEqual(initialKeyTrace.trace[0]!.range, [0, 3])
const bareInitialTrace = duplicateNavigation(reachableRows.map((row: any) => ({ ...row, providerId: undefined })), [], 'dup')
assert.deepEqual(bareInitialTrace.trace[0]!.range, [0, 3])
output.push({ case: 'duplicate-key-linked-map-navigation', down: downTrace.trace, up: upTrace.trace, pages: pageTrace.trace, keyFocus: keyTrace.trace, exactInitial: initialKeyTrace.trace })

const duplicatePicker = pickerFixture(reachableRows, 'first')
const duplicateInputState = {
  options: duplicatePicker.props().options, focusedValue: 'first\0f',
  onChange: (key: string) => duplicatePicker.props().onChange(key),
}
useSelectInput({
  options: duplicatePicker.props().options,
  state: duplicateInputState,
})
inputHandler('3', {}, {})
assert.match(duplicatePicker.result().selected[0][2].description, /duplicate first/)
assert.equal(duplicatePicker.result().selected[0][2].providerId, 'd')
assert.equal(duplicateInputState.focusedValue, 'first\0f')
selectInputBindings['select:accept']()
assert.equal(duplicatePicker.result().selected[1][2].providerId, 'f')
duplicateInputState.focusedValue = 'dup\0d'
selectInputBindings['select:accept']()
assert.match(duplicatePicker.result().selected[2][2].description, /duplicate first/)
output.push({ case: 'duplicate-numeric-third-row-chooses-first-option-by-key', ...duplicatePicker.result() })

const longDuplicateRows = [
  reachableRows[0], ...Array(10).fill(reachableRows[1]), reachableRows[3],
]
const longTrace = duplicateNavigation(longDuplicateRows, ['focus-next-option', 'focus-next-option', 'focus-next-option'])
assert.deepEqual(longTrace.trace[2]!.range, [-7, 3])
assert.deepEqual(longTrace.trace[2]!.visible, [])
assert.deepEqual(longTrace.trace[3]!.visible, Array.from({ length: 10 }, (_, index) => index))
const allDuplicateTrace = duplicateNavigation(Array(13).fill(reachableRows[1]), ['focus-next-page', 'focus-previous-page'])
assert.deepEqual(allDuplicateTrace.trace[1]!.range, [0, 1])
assert.deepEqual(allDuplicateTrace.trace[2]!.range, [2, 1])
assert.deepEqual(allDuplicateTrace.trace[2]!.visible, [])
output.push({ case: 'duplicate-distinct-count-can-empty-viewport-and-wrap-restores', long: longTrace.trace, allSame: allDuplicateTrace.trace })
const longKeyTrace = duplicateNavigation(longDuplicateRows, [
  { type: 'set-focus', value: 'dup\0d' }, { type: 'set-focus', value: 'last\0l' },
  { type: 'set-focus', value: 'last\0l' },
])
assert.deepEqual(longKeyTrace.trace.slice(1).map(step => step.range), [[0, 3], [0, 3], [0, 3]])
output.push({ case: 'duplicate-programmatic-focus-uses-last-map-index-and-keeps-offscreen-focus', trace: longKeyTrace.trace, bareInitial: bareInitialTrace.trace })

for (const entry of output) console.log(JSON.stringify(entry))
console.log(JSON.stringify({ case: 'receipt', bun: Bun.version, sourceHashes }))
