// TUI-parity lane (r99) — markdown corpus oracle.
//
// Drives the REAL legacy `applyMarkdown` (src/utils/markdown.ts) under bun and
// emits, per corpus item, the exact ANSI bytes it produces. Used to compare
// against the Rust `tty::markdown` port. Output is JSON with every non-ASCII
// byte escaped, so no codepage corruption is possible.
//
// The corpus is tests/fixtures/tty_markdown_corpus.json — read by BOTH this
// probe and the Rust regression test (tests/tty_lane_r99.rs), so the two sides
// cannot drift.
//
// Run (repo root):
//   NODE_ENV=test .loop/tools/bun-v1.3.5/bun-windows-x64/bun.exe tests/tty_markdown_corpus_probe.ts

import chalk from 'chalk';
import { applyMarkdown } from '../src/utils/markdown.ts';
import corpus from './fixtures/tty_markdown_corpus.json';

// chalk.level is forced to 1 because bun's non-TTY stdout would otherwise make
// chalk a no-op and print zero escapes (same convention as
// .tmp-vim-probe/markdown-ansi-oracle.ts).
chalk.level = 1;

const out: Record<string, string> = {};
for (const [name, md] of Object.entries(corpus as Record<string, string>)) {
  out[name] = applyMarkdown(md, 'dark-ansi');
}

const json = JSON.stringify(out, null, 2).replace(
  /[^\x20-\x7e\n]/g,
  c => '\\u' + c.charCodeAt(0).toString(16).padStart(4, '0'),
);
await Bun.write(new URL('./golden/tty_markdown_corpus_oracle.json', import.meta.url), json);
console.log('WROTE tty_markdown_corpus_oracle.json bytes=' + json.length);
