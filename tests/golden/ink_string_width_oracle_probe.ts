// Oracle for Ink's text measurement: `src/ink/stringWidth.ts` under bun uses
// `Bun.stringWidth(str, { ambiguousIsNarrow: true })`, which is what Yoga
// measured text against. The Rust port measures with `cursor::display_width`
// (unicode-width 0.2 through ratatui); this file pins that they agree on the
// grapheme classes the TUI actually paints.
//
// Usage (repo root): bun tests/golden/ink_string_width_oracle_probe.ts \
//   > tests/golden/ink_string_width_oracle.jsonl
import { stringWidth } from '../../src/ink/stringWidth.js'

const corpus = [
  '',
  ' ',
  '\t',
  'abc',
  'hello world',
  '日',
  '日本語',
  '⚠',
  '⚠️',
  'é',
  'e\u0301',
  '👨‍👩‍👧‍👦',
  '🇺🇸',
  '🇦',
  '💻',
  '❤️',
  '→',
  '─',
  '│',
  '█',
  '╭',
  '╯',
  '…',
  '┄',
  '①',
  'ｱ',
  '한',
  'क',
  'क्ष',
  'ก',
  'e\u200d',
  'a\u0301b',
  '\u00a0',
  'Ａ',
  '🌀',
  '🀄',
  '⭐',
  '☺',
  '☺️',
  '1️⃣',
  '👩🏽‍💻',
  '🏳️‍🌈',
  'x\u200dy',
  'नमस्ते',
  '🎌',
  '\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}',
  'a\tb',
  '\u001b[31mred\u001b[39m',
  '\u2028',
  '\u2029',
  '👋🏽',
  '☀',
  '☀️',
]

for (const text of corpus) {
  process.stdout.write(
    JSON.stringify({ text, width: stringWidth(text) }) + '\n',
  )
}
