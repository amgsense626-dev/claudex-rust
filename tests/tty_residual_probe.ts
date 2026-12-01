// r101 lane TTYRESIDUAL — inspect legacy's `marked` token tree for the four
// remaining composed-corpus divergences. `configureMarked` from
// `src/utils/markdown.ts` applies exactly one change (the `del` tokenizer is
// disabled); replicate it here to avoid pulling the React component graph.
//   NODE_ENV=test .loop/tools/bun-v1.3.5/bun-windows-x64/bun.exe tests/tty_residual_probe.ts
import { marked, type Token } from 'marked';

marked.use({ tokenizer: { del() { return undefined; } } });

const cases: Record<string, string> = {
  task_list: '- [ ] todo\n- [x] done',
  blockquote: '> quoted line\nsecond line of the quote',
  code_fenced_plain: '```\n**not bold in code**\n\tindented\n```\nafter **x**',
  deep_nested: '- a\n  - b\n    - c\n      - d',
};

function summarize(t: any): any {
  const out: any = { type: t.type };
  for (const k of ['raw', 'text', 'tokenText', 'checked', 'lang', 'start', 'depth', 'ordered']) {
    if (t[k] !== undefined) out[k] = t[k];
  }
  const kids = t.tokens ?? t.items;
  if (Array.isArray(kids) && kids.length) out.tokens = kids.map(summarize);
  return out;
}

for (const [name, md] of Object.entries(cases)) {
  console.log('=== ' + name + ' ===');
  console.log(JSON.stringify(marked.lexer(md).map(summarize), null, 1));
}
