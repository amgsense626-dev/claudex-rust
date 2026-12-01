// Golden probe for `auth status --text`.
//
// Legacy (`src/cli/handlers/auth.ts:262-292`) does not format the property
// table itself: it concatenates `buildAccountProperties()` and
// `buildAPIProviderProperties()` (`src/utils/status.tsx:200-353`) and prints
// each row as `${label}: ${value}` (a label-less row prints just its value),
// skipping values that are null or the literal string "none". It then appends
// a Not-logged-in line when no credential exists.
//
// This probe drives that real handler and those real builders. Only the
// account/token accessors are scripted, because they read the keychain, the
// global config and the settings chain; the provider, region, proxy and mTLS
// helpers are the genuine modules reading `process.env` and the certificate
// files named there. `getMTLSConfig` is memoized, so its cache is cleared
// between cases instead of substituting a reimplementation.
//
// The scripted account values are the inputs `getAccountInformation()`
// (`src/utils/auth.ts:1867-1910`) would return for each scenario. Note that
// this fork renamed legacy's `DOGE_API_KEY` to `ANTHROPIC_API_KEY`; the
// API-key row is scripted with `ANTHROPIC_API_KEY` so the Rust port's source
// name is the measured value, while the env-gated `hasApiKeyEnvVar` fallback
// still uses the variable legacy reads.
//
// Run from the repo root:
//   bun tests/golden/auth_status_text_oracle_probe.ts \
//     > tests/golden/auth_status_text_oracle.jsonl

import { mock } from 'bun:test'
import { mkdirSync, rmSync, writeFileSync } from 'node:fs'

type AccountInfo = {
  subscription?: string
  tokenSource?: string
  apiKeySource?: string
  organization?: string
  email?: string
}

type Case = {
  name: string
  env: Record<string, string>
  accountInfo?: AccountInfo
  authToken?: { source: string; hasToken: boolean }
  apiKey?: { key: string | null; source: string }
  oauthAccount?: Record<string, string>
  subscriptionType?: string | null
}

// The mTLS rows print the path the environment names, so the paths are
// repo-relative and live under the gitignored `target/` directory: the golden
// lines are then identical on every machine, and both the probe and the Rust
// replay can create the files at the same path.
const scratch = 'target/auth-status-text-oracle'
const certPath = `${scratch}/client-cert.pem`
const keyPath = `${scratch}/client-key.pem`
mkdirSync(scratch, { recursive: true })
writeFileSync(certPath, '-----BEGIN CERTIFICATE-----\nprobe\n-----END CERTIFICATE-----\n')
writeFileSync(keyPath, '-----BEGIN PRIVATE KEY-----\nprobe\n-----END PRIVATE KEY-----\n')

// Every variable the property builders or the handler read. Cleared before
// each case so the host shell cannot add or remove a row.
const SCRUBBED_ENV = [
  'CLAUDE_CODE_USE_BEDROCK',
  'CLAUDE_CODE_USE_VERTEX',
  'CLAUDE_CODE_USE_FOUNDRY',
  'ANTHROPIC_BASE_URL',
  'BEDROCK_BASE_URL',
  'VERTEX_BASE_URL',
  'ANTHROPIC_VERTEX_PROJECT_ID',
  'ANTHROPIC_FOUNDRY_BASE_URL',
  'ANTHROPIC_FOUNDRY_RESOURCE',
  'AWS_REGION',
  'AWS_DEFAULT_REGION',
  'CLOUD_ML_REGION',
  'CLAUDE_CODE_SKIP_BEDROCK_AUTH',
  'CLAUDE_CODE_SKIP_VERTEX_AUTH',
  'CLAUDE_CODE_SKIP_FOUNDRY_AUTH',
  'https_proxy',
  'HTTPS_PROXY',
  'http_proxy',
  'HTTP_PROXY',
  'NODE_EXTRA_CA_CERTS',
  'CLAUDE_CODE_CLIENT_CERT',
  'CLAUDE_CODE_CLIENT_KEY',
  'CLAUDE_CODE_CLIENT_KEY_PASSPHRASE',
  'DOGE_API_KEY',
  'IS_DEMO',
  'CI',
  'NODE_ENV',
]

const cases: Case[] = [
  {
    name: 'first-party-oauth',
    env: {},
    accountInfo: {
      subscription: 'Claude Max',
      organization: 'Acme Org',
      email: 'person@example.com',
    },
    authToken: { source: 'claude.ai', hasToken: true },
    apiKey: { key: null, source: 'none' },
    oauthAccount: {
      emailAddress: 'person@example.com',
      organizationName: 'Acme Org',
    },
    subscriptionType: 'max',
  },
  {
    name: 'first-party-oauth-demo-mode',
    env: { IS_DEMO: '1' },
    accountInfo: {
      subscription: 'Claude Max',
      organization: 'Acme Org',
      email: 'person@example.com',
    },
    authToken: { source: 'claude.ai', hasToken: true },
    apiKey: { key: null, source: 'none' },
    oauthAccount: {
      emailAddress: 'person@example.com',
      organizationName: 'Acme Org',
    },
    subscriptionType: 'max',
  },
  {
    name: 'first-party-api-key',
    env: { DOGE_API_KEY: 'sk-ant-probe' },
    accountInfo: { tokenSource: 'none', apiKeySource: 'ANTHROPIC_API_KEY' },
    authToken: { source: 'none', hasToken: false },
    apiKey: { key: 'sk-ant-probe', source: 'DOGE_API_KEY' },
    subscriptionType: null,
  },
  {
    name: 'bedrock-default-region',
    env: { CLAUDE_CODE_USE_BEDROCK: '1' },
    authToken: { source: 'none', hasToken: false },
    apiKey: { key: null, source: 'none' },
    subscriptionType: null,
  },
  {
    name: 'bedrock-full',
    env: {
      CLAUDE_CODE_USE_BEDROCK: '1',
      BEDROCK_BASE_URL: 'https://bedrock.example.test',
      AWS_REGION: 'us-west-2',
      AWS_DEFAULT_REGION: 'eu-west-1',
      CLAUDE_CODE_SKIP_BEDROCK_AUTH: 'true',
    },
    authToken: { source: 'none', hasToken: false },
    apiKey: { key: null, source: 'none' },
    subscriptionType: null,
  },
  {
    name: 'vertex-default-region',
    env: { CLAUDE_CODE_USE_VERTEX: '1' },
    authToken: { source: 'none', hasToken: false },
    apiKey: { key: null, source: 'none' },
    subscriptionType: null,
  },
  {
    name: 'vertex-full',
    env: {
      CLAUDE_CODE_USE_VERTEX: '1',
      VERTEX_BASE_URL: 'https://vertex.example.test',
      ANTHROPIC_VERTEX_PROJECT_ID: 'project-123',
      CLOUD_ML_REGION: 'us-central1',
      CLAUDE_CODE_SKIP_VERTEX_AUTH: 'yes',
    },
    authToken: { source: 'none', hasToken: false },
    apiKey: { key: null, source: 'none' },
    subscriptionType: null,
  },
  {
    name: 'foundry-full',
    env: {
      CLAUDE_CODE_USE_FOUNDRY: '1',
      ANTHROPIC_FOUNDRY_BASE_URL: 'https://foundry.example.test',
      ANTHROPIC_FOUNDRY_RESOURCE: 'resource-abc',
      CLAUDE_CODE_SKIP_FOUNDRY_AUTH: 'on',
    },
    authToken: { source: 'none', hasToken: false },
    apiKey: { key: null, source: 'none' },
    subscriptionType: null,
  },
  {
    name: 'proxy-and-mtls',
    env: {
      ANTHROPIC_BASE_URL: 'https://api.example.test',
      // Lowercase `https_proxy` cannot be measured next to `HTTPS_PROXY` on
      // Windows: the process environment is case-insensitive, so the two
      // spellings collapse onto one entry. The precedence order itself is
      // pinned in Rust's unit test from the legacy expression instead.
      HTTPS_PROXY: 'http://proxy.example.test:8080',
      NODE_EXTRA_CA_CERTS: `${scratch}/extra-ca.pem`,
      CLAUDE_CODE_CLIENT_CERT: certPath,
      CLAUDE_CODE_CLIENT_KEY: keyPath,
    },
    accountInfo: { tokenSource: 'CLAUDE_CODE_OAUTH_TOKEN' },
    authToken: { source: 'CLAUDE_CODE_OAUTH_TOKEN', hasToken: true },
    apiKey: { key: null, source: 'none' },
    subscriptionType: null,
  },
  {
    // Proxy rows are diagnostics, not credentials: legacy sets
    // `hasAuthProperty` from the row but computes `loggedIn` separately, so
    // the Not-logged-in line still follows them.
    name: 'proxy-without-credentials',
    env: { HTTPS_PROXY: 'http://proxy.example.test:8080' },
    accountInfo: { tokenSource: 'none' },
    authToken: { source: 'none', hasToken: false },
    apiKey: { key: null, source: 'none' },
    subscriptionType: null,
  },
  {
    name: 'unauthenticated',
    env: {},
    accountInfo: { tokenSource: 'none' },
    authToken: { source: 'none', hasToken: false },
    apiKey: { key: null, source: 'none' },
    subscriptionType: null,
  },
]

const state = {
  accountInfo: undefined as AccountInfo | undefined,
  authToken: { source: 'none', hasToken: false },
  apiKey: { key: null as string | null, source: 'none' },
  oauthAccount: undefined as Record<string, string> | undefined,
  subscriptionType: null as string | null,
}

// Import the genuine modules first so the mocks can spread their untouched
// exports; the handler is imported only after the mocks are registered.
const actualAuth = (await import('../../src/utils/auth.ts')) as Record<string, unknown>
const actualMtls = (await import('../../src/utils/mtls.ts')) as Record<string, unknown>

mock.module('../../src/utils/auth.ts', () => ({
  ...actualAuth,
  getAccountInformation: () => state.accountInfo,
  getAuthTokenSource: () => state.authToken,
  getAnthropicApiKeyWithSource: () => state.apiKey,
  getOauthAccountInfo: () => state.oauthAccount,
  getSubscriptionType: () => state.subscriptionType,
}))

mock.module('../../src/utils/mtls.ts', () => ({
  ...actualMtls,
  // The real memoized loader, used as-is; its cache is cleared per case.
  getMTLSConfig: actualMtls.getMTLSConfig,
}))

const { authStatus } = await import('../../src/cli/handlers/auth.ts?auth-status-text-oracle')

function scrubEnv() {
  for (const name of SCRUBBED_ENV) delete process.env[name]
}

class ExitCalled extends Error {
  constructor(readonly code: number) {
    super(`process.exit(${code})`)
  }
}

const results: Array<{ case: string; expected_lines: string[] }> = []

for (const testCase of cases) {
  scrubEnv()
  for (const [name, value] of Object.entries(testCase.env)) process.env[name] = value

  state.accountInfo = testCase.accountInfo
  state.authToken = testCase.authToken ?? { source: 'none', hasToken: false }
  state.apiKey = testCase.apiKey ?? { key: null, source: 'none' }
  state.oauthAccount = testCase.oauthAccount
  state.subscriptionType = testCase.subscriptionType ?? null

  ;(actualMtls.getMTLSConfig as { cache?: { clear?: () => void } }).cache?.clear?.()

  const chunks: string[] = []
  const originalWrite = process.stdout.write.bind(process.stdout)
  const originalExit = process.exit
  process.stdout.write = ((chunk: unknown) => {
    chunks.push(String(chunk))
    return true
  }) as typeof process.stdout.write
  process.exit = ((code?: number) => {
    throw new ExitCalled(code ?? 0)
  }) as typeof process.exit

  try {
    await authStatus({ text: true })
  } catch (error) {
    if (!(error instanceof ExitCalled)) throw error
  } finally {
    process.stdout.write = originalWrite
    process.exit = originalExit
  }

  const lines = chunks.join('').replace(/\n$/, '').split('\n').filter(Boolean)
  results.push({ case: testCase.name, expected_lines: lines })
}

scrubEnv()
rmSync(scratch, { recursive: true, force: true })
for (const row of results) console.log(JSON.stringify(row))
