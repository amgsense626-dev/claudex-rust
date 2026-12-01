// Differential probe for legacy `persistCustomApiProviders`
// (src/utils/customApiStorage.ts:294-324).
//
// Unlike the READ side there is no captured oracle corpus for the WRITE side, so
// this probe runs the REAL legacy module under bun with only the three external
// edges mocked (global config, secure storage, crypto.randomUUID), captures what
// legacy actually writes, and prints it as JSON. The Rust port's
// `persist_custom_api_providers` must produce the same two documents.
//
// Run from the repo root (paths below are relative to this file's new home in
// `tests/golden/`, two levels under the root):
//   bun tests/golden/custom_api_storage_persist_oracle_probe.ts \
//     > tests/golden/custom_api_storage_persist_oracle.jsonl
//
// No network, no user files: the mocked `saveGlobalConfig` records the patch and
// `storage.update` records the secure document.

const cases: Array<{ name: string; current: unknown; next: unknown; global: unknown }> = [
  {
    name: 'public-strips-key-secure-keeps-it',
    current: null,
    next: {
      currentProviderId: 'p1',
      providers: [
        {
          id: 'p1',
          name: 'A',
          provider: 'openai',
          openaiCompatMode: 'responses',
          baseURL: 'https://a.invalid',
          apiKey: 'sk-test-not-a-real-key',
          model: 'm1',
          savedModels: ['m1', 'm1', ' m2 '],
          mystery: { kept: true },
        },
        { id: 'p2', provider: 'gemini', apiKey: '' },
      ],
    },
    global: {},
  },
  {
    name: 'fingerprint-fold',
    current: null,
    next: {
      currentProviderId: 'b',
      providers: [
        { id: 'a', apiKey: 'sk-test-other-key-aaaaaaaaaaaaaaaaaaaa' },
        { id: 'b', apiKey: 'sk-test-not-a-real-key-0123456789' },
      ],
    },
    global: {
      customApiKeyResponses: {
        approved: ['keep-approved', 'dupe'],
        rejected: ['keep-rejected', 'y-0123456789'.slice(-20)],
      },
      otherTopLevel: { untouched: true },
    },
  },
  {
    name: 'no-key-leaves-responses-alone',
    current: null,
    next: { currentProviderId: 'a', providers: [{ id: 'a', apiKey: '' }] },
    global: { customApiKeyResponses: { approved: ['prior'], rejected: ['other'] } },
  },
  {
    name: 'finalize-once-both-stores',
    current: null,
    next: {
      currentProviderId: 'absent',
      providers: [
        { id: 'x', name: '  ', savedModels: [' m ', 'm', '', ' n '] },
        { id: 'y', name: 'Named' },
      ],
    },
    global: {},
  },
]

type Captured = { publicPatch: unknown; secure: unknown }

const results: Array<{ name: string; next: unknown; global: unknown; got: unknown; full: unknown }> = []

for (const testCase of cases) {
  let captured: Captured | null = null

  // `mock.module` in bun is process-wide, so the module graph is re-imported
  // with a cache-busting query per case and the mocks are re-registered just
  // before. That is the only way to get per-case captures out of a module that
  // closes over its imports at load time.
  const storage = {
    name: 'probe',
    read: () => (testCase.current as Record<string, unknown> | null) ?? null,
    update: (data: Record<string, unknown>) => {
      if (captured) captured.secure = data.customApiEndpoint
      return { success: true }
    },
    delete: () => true,
  }

  const configModule = {
    getGlobalConfig: () => testCase.global,
    saveGlobalConfig: (updater: (current: unknown) => unknown) => {
      if (captured) captured.publicPatch = updater(testCase.global)
    },
  }

  let counter = 0
  const cryptoModule = {
    randomUUID: () => `uuid-${++counter}`,
  }

  const { mock } = await import('bun:test')
  mock.module('../../src/utils/config.ts', () => configModule)
  mock.module('../../src/utils/secureStorage/index.ts', () => ({
    getSecureStorage: () => storage,
  }))
  mock.module('crypto', () => cryptoModule)

  captured = { publicPatch: null, secure: null }
  const mod = await import(`../../src/utils/customApiStorage.ts?case=${testCase.name}`)
  mod.persistCustomApiProviders(testCase.next as never)

  // The public patch legacy wrote is the WHOLE config object its updater
  // returned; the port returns only the keys it sets, so the probe also reports
  // which keys differ from the input document.
  const patch: Record<string, unknown> = {}
  const wrote = captured.publicPatch as Record<string, unknown>
  for (const key of ['customApiProviders', 'currentCustomApiProviderId', 'customApiKeyResponses']) {
    if (key in wrote) patch[key] = wrote[key]
  }
  results.push({
    name: testCase.name,
    // The inputs are echoed so the Rust replay is self-contained.
    next: testCase.next,
    global: testCase.global,
    got: { publicPatch: patch, secure: captured.secure },
    // The FULL object legacy's updater returned, always `{...current, ...}`.
    // The Rust port returns only the patch, so the contract is
    // `{...current, ...patch} == full`.
    full: wrote,
  })

  mock.restore()
}

for (const row of results) console.log(JSON.stringify(row))
