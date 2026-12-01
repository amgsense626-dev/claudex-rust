import chalk from 'chalk';
import { applyMarkdown } from '../src/utils/markdown.ts';
chalk.level = 1;
const strip = (r: string) => r.replace(/\x1b\[[0-9;]*m/g, '');
for (const [name, md] of Object.entries({
  multi_d1: '- a\n  - b\n  - c',
  multi_d2: '- a\n  - b\n    - c\n    - d',
  mixed: '- a\n  - b\n    - c\n    - d\n  - e',
  four_deep: '- a\n  - b\n    - c\n      - d\n        - e',
  ordered_multi: '1. a\n   1. b\n   1. c',
})) {
  const rows = applyMarkdown(md, 'dark-ansi' as any).split('\n').map(r => {
    const s = strip(r);
    return [s.match(/^ */)![0].length, s.trim()];
  });
  console.log(name + ': ' + JSON.stringify(rows));
}
