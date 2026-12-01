// TUI-parity lane (r99) — tip content oracle.
//
// Drives the REAL legacy tip registry (`getRelevantTips`,
// src/services/tips/tipRegistry.ts:668) under bun and emits, per relevant tip,
// its resolved `content()` text and `cooldownSessions`. The Rust port is
// `rust/tips.rs` (`EXTERNAL_TIPS` / `tip_content`). Rules on relevance only
// (which tips the environment makes eligible); content and cooldown are what is
// compared.
//
// Run (repo root):
//   NODE_ENV=test .loop/tools/bun-v1.3.5/bun-windows-x64/bun.exe tests/tty_tips_probe.ts

import { getRelevantTips } from '../src/services/tips/tipRegistry.ts';

const tips = await getRelevantTips({});
const out: Record<string, { content: string | null; cooldownSessions: number }> = {};
for (const tip of tips) {
  let content: string | null = null;
  try {
    content = await tip.content();
  } catch (e) {
    content = null;
  }
  out[tip.id] = { content, cooldownSessions: tip.cooldownSessions };
}

const json = JSON.stringify(out, null, 2).replace(
  /[^\x20-\x7e\n]/g,
  c => '\\u' + c.charCodeAt(0).toString(16).padStart(4, '0'),
);
await Bun.write(new URL('./golden/tty_tips_oracle.json', import.meta.url), json);
console.log('WROTE tty_tips_oracle.json tips=' + Object.keys(out).length);
