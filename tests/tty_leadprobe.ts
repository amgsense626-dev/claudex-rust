// r100 lane TTYWRAP — decide, from legacy's OWN composed screen, whether a
// markdown line's LEADING whitespace survives when that line is not the block's
// first. This is the oracle behind `wrap_styled`'s "a row's leading indent is
// content, not a separator" rule and the `code_fenced_after_text` repair.
//
// Same pipeline as tests/tty_ink_render_probe.ts: the REAL <Markdown>
// component (src/components/Markdown.tsx) through the repo's in-process Ink
// pipeline (react-reconciler + pure-TS yoga + Output -> Screen), cells
// serialised back to ANSI rows. Writes tests/golden/tty_lead_whitespace_oracle.json.
//
// Run (repo root):
//   NODE_ENV=test .loop/tools/bun-v1.3.5/bun-windows-x64/bun.exe tests/tty_leadprobe.ts

import chalk from 'chalk';
import React from 'react';
import noop from 'lodash-es/noop.js';
import { LegacyRoot } from 'react-reconciler/constants.js';
import { createNode } from '../src/ink/dom.js';
import { FocusManager } from '../src/ink/focus.js';
import Output from '../src/ink/output.js';
import reconciler from '../src/ink/reconciler.js';
import renderNodeToOutput, { resetLayoutShifted } from '../src/ink/render-node-to-output.js';
import { CharPool, createScreen, HyperlinkPool, StylePool } from '../src/ink/screen.js';
import { TerminalSizeContext } from '../src/ink/components/TerminalSizeContext.js';
import { ThemeProvider } from '../src/components/design-system/ThemeProvider.js';
import { Markdown } from '../src/components/Markdown.js';
import { AppStateProvider, getDefaultAppState } from '../src/state/AppState.js';

chalk.level = 1;
const internals = (React as any).__CLIENT_INTERNALS_DO_NOT_USE_OR_WARN_USERS_THEY_CANNOT_UPGRADE;
internals.H = { useMemoCache: (size: number) => new Array(size) };
let root: any, container: any;
const stylePool = new StylePool(), charPool = new CharPool(), hyperlinkPool = new HyperlinkPool();
let output: Output | undefined;
function renderToAnsiRows(el: any, width: number): string[] {
  if (!root) {
    root = createNode('ink-root');
    root.focusManager = new FocusManager(() => false);
    container = reconciler.createContainer(root, LegacyRoot, null, false, null, 'lead-r100', noop, noop, noop, noop);
  }
  reconciler.updateContainerSync(el, container, null, noop);
  reconciler.flushSyncWork();
  root.yogaNode?.setWidth(width);
  root.yogaNode?.calculateLayout(width);
  const h = Math.max(1, Math.ceil(root.yogaNode?.getComputedHeight() ?? 0));
  const screen = createScreen(width, h, stylePool, charPool, hyperlinkPool);
  if (!output) output = new Output({ width, height: h, stylePool, screen }); else output.reset(width, h, screen);
  resetLayoutShifted();
  renderNodeToOutput(root, output, { prevScreen: undefined });
  const rows = screenToAnsi(output.get());
  reconciler.updateContainerSync(null, container, null, noop);
  reconciler.flushSyncWork();
  return rows.map(r => r.replace(/\s+$/, ''));
}
function screenToAnsi(screen: any): string[] {
  const rows: string[] = [];
  for (let y = 0; y < screen.height; y++) {
    let line = '', prev = 0;
    for (let x = 0; x < screen.width; x++) {
      const ci = (y * screen.width + x) << 1;
      const charId = screen.cells[ci]!, word1 = screen.cells[ci + 1]!, wk = word1 & 3;
      if (wk === 2 || wk === 3) continue;
      line += stylePool.transition(prev, word1 >>> 17) + (charPool.get(charId) ?? ' ');
      prev = word1 >>> 17;
    }
    line += stylePool.transition(prev, 0);
    rows.push(line);
  }
  return rows;
}
async function render(md: string, width = 80): Promise<string[]> {
  const el = React.createElement(
    ThemeProvider,
    { initialState: 'dark-ansi' as any },
    React.createElement(
      AppStateProvider,
      { initialState: getDefaultAppState() },
      React.createElement(
        TerminalSizeContext.Provider,
        { value: { columns: width, rows: 24 } },
        React.createElement(Markdown as any, null, md),
      ),
    ),
  );
  return renderToAnsiRows(el, width);
}

const long = 'aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj kkkk llll mmmm nnnn oooo pppp qqqq rrrr';
const cases: Record<string, string> = {
  // A fence after a paragraph: the residual r99 recorded; the interior code
  // lines (`  a`, `    b`) keep their indents.
  code_fenced_after_text: 'x `y`\n```\n  a\n    b\n```',
  // A prose paragraph's continuation line keeps its 2-space indent (this is
  // the case that proves the rule is about \n-lines, not code).
  prose_continuation_indent: 'line one\n  line two',
  // A paragraph's FIRST line is still trimmed at its edge (the component's own
  // single-line `.trim()`): the indent does NOT survive here.
  leading_indent_only: '  first line here',
  // An indented line whose content WRAPS: the indent opens the row, the tail
  // wraps to column 0 (wrapAnsi `trim: false`).
  long_indent_after_text: 'intro\n  ' + long,
  fence_long_indented: 'x\n```\n    ' + long + '\n```',
};

const out: Record<string, string[]> = {};
for (const [name, md] of Object.entries(cases)) {
  out[name] = await render(md, 80);
}
const BS = String.fromCharCode(92);
const json = JSON.stringify(out, null, 2).replace(
  /[^\x20-\x7e\n]/g,
  c => BS + 'u' + c.charCodeAt(0).toString(16).padStart(4, '0'),
);
await Bun.write(new URL('./golden/tty_lead_whitespace_oracle.json', import.meta.url), json);
console.log('WROTE tty_lead_whitespace_oracle.json bytes=' + json.length);
