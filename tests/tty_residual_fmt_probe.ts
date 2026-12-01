// r101 lane TTYRESIDUAL — legacy's pre-Ink `formatToken` output for the four
// divergence cases, plus a family of nested-list shapes to derive the exact
// indent arithmetic `list_item`/`list` use. `applyMarkdown` is the per-token
// flattener; the composed golden (`tty_ink_render_probe.ts`) adds Ink/yoga
// LAYOUT on top. If formatToken already matches the golden, the divergence is a
// PORT fix, not a renderer limit.
//   NODE_PATH=../node_modules ... bun.exe tests/tty_residual_fmt_probe.ts
import chalk from 'chalk';
import { applyMarkdown } from '../src/utils/markdown.ts';

chalk.level = 1;

const cases: Record<string, string> = {
  task_list: '- [ ] todo\n- [x] done',
  blockquote: '> quoted line\nsecond line of the quote',
  code_fenced_plain: '```\n**not bold in code**\n\tindented\n```\nafter **x**',
  deep_nested: '- a\n  - b\n    - c\n      - d',
  // indent families
  nest_2: '- a\n  - b',
  nest_3_uniform: '- a\n  - b\n    - c',
  nest_4_uniform: '- a\n  - b\n    - c\n      - d',
  nest_2_4space: '- a\n    - b',
  nest_2_3space: '- a\n   - b',
  nest_2_1space: '- a\n - b',
  ordered_nest: '1. a\n   1. b\n      1. c\n         1. d',
  mixed_kind: '- a\n  1. b\n     - c',
  checkbox_nested: '- [ ] a\n  - [x] b',
};

for (const [name, md] of Object.entries(cases)) {
  const out = applyMarkdown(md, 'dark-ansi' as any);
  const rows = out.split('\n').map(r => {
    const stripped = r.replace(/\x1b\[[0-9;]*m/g, '');
    const lead = stripped.match(/^ */)![0].length;
    return { lead, text: stripped };
  });
  console.log('=== ' + name + ' ===');
  console.log(JSON.stringify(rows));
}
