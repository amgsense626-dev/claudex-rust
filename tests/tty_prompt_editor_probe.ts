// TUI-parity lane (r99) — prompt-editor paste oracle.
//
// Drives the REAL legacy paste helpers under bun — `expandPastedTextRefs`,
// `getPastedTextRefNumLines`, `formatPastedTextRef` (src/history.ts) — the ones
// legacy's prompt editor (`src/utils/promptEditor.ts:107-140`, submit path
// `handlePromptSubmit.ts:216`) calls, and emits the exact strings they produce.
// The Rust port is `tty::prompt_editor::{expand_pasted_text, pasted_line_count,
// pasted_reference}`.
//
// Run (repo root):
//   NODE_ENV=test .loop/tools/bun-v1.3.5/bun-windows-x64/bun.exe tests/tty_prompt_editor_probe.ts

import {
  expandPastedTextRefs,
  getPastedTextRefNumLines,
  formatPastedTextRef,
} from '../src/history.ts';
import corpus from './fixtures/tty_paste_corpus.json';

type Case = { input: string; pasted: Record<string, { content: string }> };

const out: Record<string, unknown> = {};
for (const [name, c] of Object.entries(corpus as Record<string, Case>)) {
  const pastedContents: Record<number, { type: 'text'; content: string }> = {};
  for (const [id, v] of Object.entries(c.pasted)) {
    pastedContents[parseInt(id)] = { type: 'text', content: v.content };
  }
  out[name] = {
    expanded: expandPastedTextRefs(c.input, pastedContents),
    refs: Object.fromEntries(
      Object.entries(c.pasted).map(([id, v]) => {
        const lines = getPastedTextRefNumLines(v.content);
        return [id, { lines, ref: formatPastedTextRef(parseInt(id), lines) }];
      }),
    ),
  };
}

const json = JSON.stringify(out, null, 2).replace(
  /[^\x20-\x7e\n]/g,
  c => '\\u' + c.charCodeAt(0).toString(16).padStart(4, '0'),
);
await Bun.write(
  new URL('./golden/tty_paste_oracle.json', import.meta.url),
  json,
);
console.log('WROTE tty_paste_oracle.json bytes=' + json.length);
