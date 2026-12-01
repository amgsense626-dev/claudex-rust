import chalk from 'chalk';
import { applyMarkdown } from '../src/utils/markdown.ts';
chalk.level = 1;
console.log('module:', import.meta.resolve('../src/utils/markdown.ts'));
for (const md of ['1) paren', '1. paren', '1. first\n2. second']) {
  console.log(JSON.stringify(md), '=>', JSON.stringify(applyMarkdown(md, 'dark-ansi')));
}
