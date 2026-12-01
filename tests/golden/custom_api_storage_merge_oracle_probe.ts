// Differential probe for the READ merge's duplicate-id behaviour.
//
// The captured read corpus (tests/golden/custom_api_storage_oracle.jsonl, 64
// rows) contains no row where two SECURE providers share an id, which is
// exactly the case `bun`'s `new Map(secureProviders.map(...))`
// (src/utils/customApiStorage.ts:189) has to disambiguate. This probe drives the
// real legacy module over that hole plus the neighbouring precedence edges, so
// the port's answer is measured rather than argued.
//
// Run from the repo root:
//   bun tests/golden/custom_api_storage_merge_oracle_probe.ts \
//     > tests/golden/custom_api_storage_merge_oracle.jsonl

const cases: Array<{ name: string; secure: unknown; global: unknown }> = [
  {
    name: 'duplicate-secure-id-last-wins',
    secure: {
      customApiEndpoint: {
        providers: [
          { id: 'a', apiKey: 'sk-test-first', baseURL: 'https://first.invalid' },
          { id: 'a', apiKey: 'sk-test-last', baseURL: 'https://last.invalid' },
        ],
      },
    },
    global: { customApiProviders: [{ id: 'a', name: 'Cfg', apiKey: 'sk-test-public' }] },
  },
  {
    name: 'duplicate-secure-id-without-config-entry',
    // No config entry for 'a': the append loop must also collapse to ONE entry,
    // since `mergedProviders.some(...)` only checks what is already merged - so
    // this row is where the duplicate would survive twice if the port got the
    // append loop wrong.
    secure: {
      customApiEndpoint: {
        providers: [
          { id: 'a', apiKey: 'sk-test-first' },
          { id: 'a', apiKey: 'sk-test-last' },
        ],
      },
    },
    global: {},
  },
  {
    name: 'secure-empty-string-beats-config-key',
    secure: { customApiEndpoint: { providers: [{ id: 'a', apiKey: '' }] } },
    global: { customApiProviders: [{ id: 'a', apiKey: 'sk-test-public' }] },
  },
  {
    name: 'config-name-beats-secure-name',
    secure: {
      customApiEndpoint: { providers: [{ id: 'a', name: 'Secure', apiKey: 'sk-test-sec' }] },
    },
    global: { customApiProviders: [{ id: 'a', name: 'Config' }] },
  },
  {
    name: 'blank-config-name-falls-back-then-secure-name',
    // `name: provider.name ?? secure.name` - finalizeProviders ALREADY replaced
    // a blank config name with "Provider 1", so the secure name can never win on
    // this path. Measured, because the reading is counter-intuitive.
    secure: { customApiEndpoint: { providers: [{ id: 'a', name: 'Secure' }] } },
    global: { customApiProviders: [{ id: 'a', name: '   ' }] },
  },
  {
    name: 'global-current-id-wins-over-secure',
    secure: {
      customApiEndpoint: { currentProviderId: 'b', providers: [{ id: 'a' }, { id: 'b' }] },
    },
    global: { currentCustomApiProviderId: 'a', customApiProviders: [{ id: 'a' }] },
  },
]

const results: Array<unknown> = []

for (const testCase of cases) {
  const secureData = testCase.secure as Record<string, unknown>
  const { mock } = await import('bun:test')
  mock.module('../../src/utils/config.ts', () => ({
    getGlobalConfig: () => testCase.global,
    saveGlobalConfig: () => {},
  }))
  mock.module('../../src/utils/secureStorage/index.ts', () => ({
    getSecureStorage: () => ({
      name: 'probe',
      read: () => secureData,
      update: () => ({ success: true }),
      delete: () => true,
    }),
  }))
  mock.module('crypto', () => ({ randomUUID: () => 'uuid-fixed' }))

  const mod = await import(`../../src/utils/customApiStorage.ts?merge=${testCase.name}`)
  const got = mod.readCustomApiProvidersStorage()
  results.push({
    name: testCase.name,
    secureData: testCase.secure,
    globalConfig: testCase.global,
    got,
  })
  mock.restore()
}

for (const row of results) console.log(JSON.stringify(row))
