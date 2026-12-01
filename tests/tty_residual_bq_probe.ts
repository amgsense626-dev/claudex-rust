// r101 lane TTYRESIDUAL — legacy `formatToken` raw bytes for blockquote and
// the quote-then-table shapes, and marked's token nesting for them.
//   NODE_PATH=../node_modules ... bun.exe tests/tty_residual_bq_probe.ts
import chalk from 'chalk';
import { marked } from 'marked';
import { applyMarkdown } from '../src/utils/markdown.ts';

chalk.level = 1;
marked.use({ tokenizer: { del() { return undefined; } } });

const cases: Record<string, string> = {
  blockquote: '> quoted line\nsecond line of the quote',
  quote_blank_cont: '> quoted line\n\nsecond line',
  quote_then_table: '> q\n| a |\n|---|\n| 1 |',
  quote_italic: '> quoted line',
};

const esc = (s: string) =>
  s.replace(/[^\x20-\x7e]/g, c => '\\u' + c.charCodeAt(0).toString(16).padStart(4, '0'));

for (const [name, md] of Object.entries(cases)) {
  const out = applyMarkdown(md, 'dark-ansi' as any);
  console.log('=== ' + name + ' fmt ===');
  console.log(esc(JSON.stringify(out.split('\n'))));
  console.log('--- lexer ---');
  const tree = marked.lexer(md).map((t: any) => ({
    type: t.type,
    kids: (t.tokens ?? t.items)?.map((k: any) => k.type),
  }));
  console.log(JSON.stringify(tree));
}
