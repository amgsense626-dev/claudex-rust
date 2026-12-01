import chalk from 'chalk';
import { marked } from 'marked';
import { configureMarked, applyMarkdown } from '../src/utils/markdown.ts';
chalk.level = 1;
configureMarked();
for (const [n, md] of Object.entries({
  standalone: '```\n  a\n    b\n```',
  after_para: 'x `y`\n```\n  a\n    b\n```',
  plain4: '```\n    four\n```',
  plain4_after: 'p\n```\n    four\n```',
})) {
  const toks = marked.lexer(md) as any[];
  console.log(n, '| apply=', JSON.stringify(applyMarkdown(md, 'dark-ansi')), '| code.text=', JSON.stringify(toks.find(t => t.type === 'code')?.text));
}
