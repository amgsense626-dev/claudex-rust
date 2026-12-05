// Differential probe for `utils/deepLink`'s parser/builder.
//
// Drives the real legacy module (`src/utils/deepLink/parseDeepLink.ts`) over
// accepted and rejected inputs, plus `buildDeepLink` over the same parameter
// space. Each line is one JSON object; `rust/deep_link.rs` replays every row.
//
// Run from the repo root:
//   bun tests/golden/deep_link_oracle_probe.ts > tests/golden/deep_link_oracle.jsonl

import {
  buildDeepLink,
  parseDeepLink,
} from '../../src/utils/deepLink/parseDeepLink.ts'

const parseCases: Array<{ name: string; uri: string }> = [
  // Canonical forms and scheme/colon normalization.
  { name: 'open-no-params', uri: 'claude-cli://open' },
  { name: 'open-single-colon-query', uri: 'claude-cli:open?q=hi' },
  { name: 'open-single-colon-no-action', uri: 'claude-cli:' },
  { name: 'open-double-colon', uri: 'claude-cli:claude-cli:open' },
  { name: 'wrong-scheme-http', uri: 'http://open' },
  { name: 'wrong-scheme-codeness', uri: 'codeness-cli://open' },
  { name: 'wrong-scheme-case', uri: 'CLAUDE-CLI://open' },
  { name: 'missing-colon', uri: 'claude-cli' },
  { name: 'empty-uri', uri: '' },
  { name: 'leading-space-before-scheme', uri: ' claude-cli://open' },
  { name: 'trailing-space-after-host', uri: 'claude-cli://open ' },

  // URL host/authority/path behaviour.
  { name: 'unknown-action', uri: 'claude-cli://nope' },
  { name: 'uppercase-host', uri: 'claude-cli://OPEN' },
  { name: 'empty-host', uri: 'claude-cli://' },
  { name: 'percent-encoded-host', uri: 'claude-cli://op%65n' },
  { name: 'host-with-port', uri: 'claude-cli://open:80?q=x' },
  { name: 'host-with-empty-port', uri: 'claude-cli://open:?q=x' },
  { name: 'host-with-invalid-port', uri: 'claude-cli://open:abc' },
  { name: 'host-with-out-of-range-port', uri: 'claude-cli://open:70000' },
  { name: 'host-with-userinfo', uri: 'claude-cli://user@open?q=x' },
  { name: 'path-is-ignored', uri: 'claude-cli://open/deep/path?q=x' },
  { name: 'fragment-before-query', uri: 'claude-cli://open#frag?q=x' },
  { name: 'fragment-after-query', uri: 'claude-cli://open?q=1#frag' },
  { name: 'raw-newline-in-host', uri: 'claude-cli://op\nen?q=x' },
  { name: 'raw-tab-in-query', uri: 'claude-cli://open?q=a\tb' },
  { name: 'raw-space-in-query', uri: 'claude-cli://open?q=a b' },
  { name: 'trailing-c0-trimmed', uri: 'claude-cli://open?q=x\u0001' },

  // Query decoding: URLSearchParams semantics.
  { name: 'query-plus-is-space', uri: 'claude-cli://open?q=hello+world' },
  { name: 'query-encoded-ampersand', uri: 'claude-cli://open?q=a%26b' },
  { name: 'query-encoded-equals', uri: 'claude-cli://open?q=a%3Db' },
  { name: 'query-encoded-key', uri: 'claude-cli://open?%71=keyed' },
  { name: 'query-duplicate-first-wins', uri: 'claude-cli://open?q=1&q=2' },
  { name: 'query-without-value', uri: 'claude-cli://open?q' },
  { name: 'query-empty-value', uri: 'claude-cli://open?q=' },
  { name: 'query-space-only', uri: 'claude-cli://open?q=%20' },
  { name: 'query-plus-only', uri: 'claude-cli://open?q=+' },
  { name: 'query-lone-percent', uri: 'claude-cli://open?q=%' },
  { name: 'query-invalid-escape', uri: 'claude-cli://open?q=%zz' },
  { name: 'query-utf8', uri: 'claude-cli://open?q=%E4%BD%A0%E5%A5%BD' },
  { name: 'query-emoji', uri: 'claude-cli://open?q=%F0%9F%98%80' },
  { name: 'query-invalid-utf8', uri: 'claude-cli://open?q=%FF' },
  { name: 'query-incomplete-utf8', uri: 'claude-cli://open?q=%E2%82' },
  { name: 'query-literal-percent-and-plus', uri: 'claude-cli://open?q=100%25+done' },
  { name: 'query-semicolon-is-literal', uri: 'claude-cli://open?q=a;b' },
  { name: 'query-nbsp-edges', uri: 'claude-cli://open?q=%C2%A0hi%C2%A0' },
  { name: 'query-bom-edges', uri: 'claude-cli://open?q=%EF%BB%BFhi%EF%BB%BF' },
  { name: 'query-zero-width', uri: 'claude-cli://open?q=%E2%80%8Bhi' },
  { name: 'query-bidi-control', uri: 'claude-cli://open?q=a%E2%80%AEb' },
  { name: 'query-private-use', uri: 'claude-cli://open?q=a%E0%80%80b' },
  { name: 'query-unassigned', uri: 'claude-cli://open?q=a%CD%B8b' },
  { name: 'query-nfkc-fullwidth', uri: 'claude-cli://open?q=%EF%BC%A1%EF%BC%A2' },
  { name: 'query-nfkc-ligature', uri: 'claude-cli://open?q=%EF%AC%81le' },
  { name: 'query-nfkc-circled-digit', uri: 'claude-cli://open?q=%E2%91%A0' },
  { name: 'query-nfkc-combining', uri: 'claude-cli://open?q=e%CC%81' },
  { name: 'query-only-hidden-becomes-empty', uri: 'claude-cli://open?q=%E2%80%8B' },
  { name: 'query-nul', uri: 'claude-cli://open?q=a%00b' },
  { name: 'query-newline', uri: 'claude-cli://open?q=a%0Ab' },
  { name: 'query-tab', uri: 'claude-cli://open?q=a%09b' },
  { name: 'query-del', uri: 'claude-cli://open?q=a%7Fb' },
  { name: 'query-unit-separator', uri: 'claude-cli://open?q=a%1Fb' },
  {
    name: 'query-at-limit-5000',
    uri: `claude-cli://open?q=${'a'.repeat(5000)}`,
  },
  {
    name: 'query-over-limit-5001',
    uri: `claude-cli://open?q=${'a'.repeat(5001)}`,
  },
  {
    name: 'query-utf16-limit-emoji-2500',
    uri: `claude-cli://open?q=${'%F0%9F%98%80'.repeat(2500)}`,
  },
  {
    name: 'query-utf16-over-limit-emoji-2501',
    uri: `claude-cli://open?q=${'%F0%9F%98%80'.repeat(2501)}`,
  },

  // cwd validation.
  { name: 'cwd-empty', uri: 'claude-cli://open?cwd=' },
  { name: 'cwd-root', uri: 'claude-cli://open?cwd=%2F' },
  { name: 'cwd-posix', uri: 'claude-cli://open?cwd=%2Ftmp%2Fx' },
  { name: 'cwd-double-slash', uri: 'claude-cli://open?cwd=%2F%2Fserver%2Fshare' },
  { name: 'cwd-windows-backslash', uri: 'claude-cli://open?cwd=C:%5Cfoo' },
  { name: 'cwd-windows-frontslash', uri: 'claude-cli://open?cwd=C:/foo' },
  { name: 'cwd-lowercase-drive', uri: 'claude-cli://open?cwd=c:/foo' },
  { name: 'cwd-drive-relative', uri: 'claude-cli://open?cwd=C:foo' },
  { name: 'cwd-unc-backslash', uri: 'claude-cli://open?cwd=%5C%5Cserver%5Cshare' },
  { name: 'cwd-relative', uri: 'claude-cli://open?cwd=relative' },
  { name: 'cwd-digit-drive', uri: 'claude-cli://open?cwd=1:/foo' },
  { name: 'cwd-unicode', uri: 'claude-cli://open?cwd=%2F%E4%BD%A0%E5%A5%BD' },
  { name: 'cwd-nul', uri: 'claude-cli://open?cwd=%2Ftmp%2Fx%00' },
  { name: 'cwd-newline', uri: 'claude-cli://open?cwd=%2Ftmp%2Fx%0A' },
  { name: 'cwd-del', uri: 'claude-cli://open?cwd=%2Ftmp%2Fx%7F' },
  {
    name: 'cwd-at-limit-4096',
    uri: `claude-cli://open?cwd=${encodeURIComponent('/' + 'a'.repeat(4095))}`,
  },
  {
    name: 'cwd-over-limit-4097',
    uri: `claude-cli://open?cwd=${encodeURIComponent('/' + 'a'.repeat(4096))}`,
  },

  // repo slug validation.
  { name: 'repo-empty', uri: 'claude-cli://open?repo=' },
  { name: 'repo-basic', uri: 'claude-cli://open?repo=owner/repo' },
  { name: 'repo-encoded-slash', uri: 'claude-cli://open?repo=owner%2Frepo' },
  { name: 'repo-dot-segments', uri: 'claude-cli://open?repo=../x' },
  { name: 'repo-allowed-punctuation', uri: 'claude-cli://open?repo=o.w-n_e/r.p-o_1' },
  { name: 'repo-two-slashes', uri: 'claude-cli://open?repo=a/b/c' },
  { name: 'repo-missing-name', uri: 'claude-cli://open?repo=owner%2F' },
  { name: 'repo-missing-owner', uri: 'claude-cli://open?repo=%2Frepo' },
  { name: 'repo-space', uri: 'claude-cli://open?repo=own%20er%2Frepo' },
  { name: 'repo-backslash', uri: 'claude-cli://open?repo=owner%5Crepo' },
  { name: 'repo-non-ascii', uri: 'claude-cli://open?repo=r%C3%A9po%2Fx' },
  { name: 'repo-newline', uri: 'claude-cli://open?repo=owner%2Frepo%0A' },
  { name: 'repo-nul', uri: 'claude-cli://open?repo=owner%2Frepo%00' },

  // Full action, and a duplicate-parameter mix.
  {
    name: 'all-params',
    uri: 'claude-cli://open?q=fix+tests&cwd=%2Ftmp%2Fx&repo=owner%2Frepo',
  },
  {
    name: 'all-params-other-order',
    uri: 'claude-cli://open?repo=owner%2Frepo&cwd=%2Ftmp%2Fx&q=fix+tests',
  },
]

const buildCases: Array<{
  name: string
  action: { query?: string; cwd?: string; repo?: string }
}> = [
  { name: 'build-empty', action: {} },
  { name: 'build-empty-values-are-falsy', action: { query: '', cwd: '', repo: '' } },
  { name: 'build-query', action: { query: 'hello world' } },
  { name: 'build-query-space-only', action: { query: ' ' } },
  { name: 'build-query-reserved', action: { query: 'a&b=c+d%25#[]' } },
  { name: 'build-query-encode-set', action: { query: "!*()~' /?:@&=+$,#[]%" } },
  { name: 'build-query-newlines', action: { query: 'a\tb\nc\rd\u007f' } },
  { name: 'build-query-unicode', action: { query: '你好 😀 é' } },
  {
    name: 'build-all-params-order',
    action: { query: 'hello world & more', cwd: 'C:\\foo bar', repo: 'o/r' },
  },
  { name: 'build-cwd-posix', action: { cwd: '/tmp/x' } },
  { name: 'build-repo', action: { repo: 'owner/repo' } },
  { name: 'build-query-replacement-char', action: { query: '\uFFFD' } },
]

for (const testCase of parseCases) {
  try {
    const action = parseDeepLink(testCase.uri)
    console.log(
      JSON.stringify({
        kind: 'parse',
        name: testCase.name,
        uri: testCase.uri,
        ok: true,
        action,
      }),
    )
  } catch (error) {
    console.log(
      JSON.stringify({
        kind: 'parse',
        name: testCase.name,
        uri: testCase.uri,
        ok: false,
        error: error instanceof Error ? error.message : String(error),
      }),
    )
  }
}

for (const testCase of buildCases) {
  console.log(
    JSON.stringify({
      kind: 'build',
      name: testCase.name,
      action: testCase.action,
      built: buildDeepLink(testCase.action),
    }),
  )
}
