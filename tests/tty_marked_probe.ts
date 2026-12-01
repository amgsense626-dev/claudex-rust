// TUI-parity lane (r99) — marked tokenizer probe.
//
// Prints `marked.lexer` tokens (and `applyMarkdown`) for the corpus items that
// diverged, so the Rust port fix targets marked's real tokenization rather than
// a guess. Run (repo root):
//   NODE_ENV=test .loop/tools/bun-v1.3.5/bun-windows-x64/bun.exe tests/tty_marked_probe.ts

import chalk from 'chalk';
import { marked } from 'marked';
import { configureMarked, applyMarkdown } from '../src/utils/markdown.ts';

chalk.level = 1;
configureMarked();

const cases: Record<string, string> = {
  ordered_paren: '1) paren',
  ordered_dot: '1. first\n2. second',
  task_list: '- [ ] todo\n- [x] done',
  deep_nested: '- a\n  - b\n    - c\n      - d',
  blockquote: '> quoted line\nsecond line of the quote',
  code_fenced_after_text: 'x `y`\n```\n  a\n    b\n```',
  code_fenced_plain: '```\n**not bold in code**\n\tindented\n```\nafter **x**',
  code_fenced_js: '```js\nconst x = 1;\n```',
};

function shape(tokens: any[]): any[] {
  return tokens.map(t => {
    const s: any = { type: t.type };
    if (t.raw !== undefined) s.raw = t.raw;
    if (t.text !== undefined) s.text = t.text;
    if (t.ordered !== undefined) s.ordered = t.ordered;
    if (t.start !== undefined) s.start = t.start;
    if (t.depth !== undefined) s.depth = t.depth;
    if (t.items) s.items = shape(t.items);
    if (t.tokens) s.tokens = shape(t.tokens);
    if (t.rows) s.rows = t.rows.map((r: any[]) => r.map((c: any) => c.text));
    if (t.header) s.header = t.header.map((h: any) => h.text);
    return s;
  });
}

const out: Record<string, unknown> = {};
for (const [name, md] of Object.entries(cases)) {
  out[name] = {
    lexer: shape(marked.lexer(md) as any[]),
    apply: applyMarkdown(md, 'dark-ansi'),
  };
}
const json = JSON.stringify(out, null, 2).replace(
  /[^\x20-\x7e\n]/g,
  c => '\\u' + c.charCodeAt(0).toString(16).padStart(4, '0'),
);
await Bun.write(new URL('./golden/tty_marked_probe.json', import.meta.url), json);
console.log('WROTE tty_marked_probe.json bytes=' + json.length);
