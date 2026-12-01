// TUI-parity lane (r99) — the STRONG comparator.
//
// Renders the real legacy `<Markdown>` component (src/components/Markdown.tsx)
// through the repo's own in-process Ink pipeline (react-reconciler + pure-TS
// yoga + Output -> Screen), serialises the Screen cells back to ANSI rows, and
// writes them to tests/golden/tty_markdown_composed_oracle.json.
//
// This is what `tty.rs:7747-7790` actually puts on screen for an assistant
// message: the transcript body is `<Markdown>{text}</Markdown>` composed at the
// viewport width, whereas `applyMarkdown` (src/utils/markdown.ts) is only the
// per-token flattener. The Rust `tty::markdown::styled_rows_at_width` port
// renders the same body, so comparing composed rows compares the whole path.
//
// Modeled on .tmp-vim-probe/markdown-table-oracle2.ts (same pipeline).
//
// Run (repo root):
//   NODE_ENV=test .loop/tools/bun-v1.3.5/bun-windows-x64/bun.exe tests/tty_ink_render_probe.ts

import chalk from 'chalk';
import React from 'react';
import noop from 'lodash-es/noop.js';
import { LegacyRoot } from 'react-reconciler/constants.js';
import { createNode } from '../src/ink/dom.js';
import { FocusManager } from '../src/ink/focus.js';
import Output from '../src/ink/output.js';
import reconciler from '../src/ink/reconciler.js';
import renderNodeToOutput, {
  resetLayoutShifted,
} from '../src/ink/render-node-to-output.js';
import {
  CharPool,
  createScreen,
  HyperlinkPool,
  StylePool,
} from '../src/ink/screen.js';
import { TerminalSizeContext } from '../src/ink/components/TerminalSizeContext.js';
import { ThemeProvider } from '../src/components/design-system/ThemeProvider.js';
import { Markdown } from '../src/components/Markdown.js';
import { AppStateProvider, getDefaultAppState } from '../src/state/AppState.js';
import corpus from './fixtures/tty_markdown_corpus.json';

chalk.level = 1;

const internals =
  (React as any).__CLIENT_INTERNALS_DO_NOT_USE_OR_WARN_USERS_THEY_CANNOT_UPGRADE;
internals.H = { useMemoCache: (size: number) => new Array(size) };

let root: any;
let container: any;
const stylePool = new StylePool();
const charPool = new CharPool();
const hyperlinkPool = new HyperlinkPool();
let output: Output | undefined;

function renderToAnsiRows(el: any, width: number): string[] {
  if (!root) {
    root = createNode('ink-root');
    root.focusManager = new FocusManager(() => false);
    // @ts-expect-error react-reconciler 0.33 arg count
    container = reconciler.createContainer(
      root,
      LegacyRoot,
      null,
      false,
      null,
      'tty-parity-r99',
      noop,
      noop,
      noop,
      noop,
    );
  }
  // @ts-expect-error updateContainerSync not in @types
  reconciler.updateContainerSync(el, container, null, noop);
  // @ts-expect-error flushSyncWork not in @types
  reconciler.flushSyncWork();
  root.yogaNode?.setWidth(width);
  root.yogaNode?.calculateLayout(width);
  const computed = Math.ceil(root.yogaNode?.getComputedHeight() ?? 0);
  const h = Math.max(1, computed);
  const screen = createScreen(width, h, stylePool, charPool, hyperlinkPool);
  if (!output) {
    output = new Output({ width, height: h, stylePool, screen });
  } else {
    output.reset(width, h, screen);
  }
  resetLayoutShifted();
  renderNodeToOutput(root, output, { prevScreen: undefined });
  const rendered = output.get();
  const rows = screenToAnsi(rendered);
  // @ts-expect-error updateContainerSync not in @types
  reconciler.updateContainerSync(null, container, null, noop);
  // @ts-expect-error flushSyncWork not in @types
  reconciler.flushSyncWork();
  return rows.map(row => row.replace(/\s+$/, ''));
}

function screenToAnsi(screen: any): string[] {
  const rows: string[] = [];
  const NONE_STYLE = 0;
  for (let y = 0; y < screen.height; y++) {
    let line = '';
    let prev = NONE_STYLE;
    for (let x = 0; x < screen.width; x++) {
      const ci = (y * screen.width + x) << 1;
      const charId = screen.cells[ci]!;
      const word1 = screen.cells[ci + 1]!;
      const widthKind = word1 & 3;
      if (widthKind === 2 || widthKind === 3) continue;
      const ch = charPool.get(charId) ?? ' ';
      const styleId = word1 >>> 17;
      line += stylePool.transition(prev, styleId) + ch;
      prev = styleId;
    }
    line += stylePool.transition(prev, NONE_STYLE);
    rows.push(line);
  }
  return rows;
}

async function renderMarkdown(md: string, width: number): Promise<string[]> {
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

// Every corpus item at width 80 (the port's `styled_rows` width). The table
// corpus items are emitted at 80 too; the grid geometry at other widths is
// already pinned by the existing markdown_table_oracle2 comparison.
const out: Record<string, string[] | Record<string, unknown>> = {};
for (const [name, md] of Object.entries(corpus as Record<string, string>)) {
  try {
    out[name] = await renderMarkdown(md, 80);
  } catch (e) {
    out[name] = { error: String(e) };
  }
}

const json = JSON.stringify(out, null, 2).replace(
  /[^\x20-\x7e\n]/g,
  c => '\\u' + c.charCodeAt(0).toString(16).padStart(4, '0'),
);
await Bun.write(
  new URL('./golden/tty_markdown_composed_oracle.json', import.meta.url),
  json,
);
console.log('WROTE tty_markdown_composed_oracle.json bytes=' + json.length);
