// Oracle for Ink's word-wrapping primitive. `src/ink/wrapAnsi.ts` picks
// `Bun.wrapAnsi` when it exists (it does in Bun 1.4.0) and falls back to the
// npm `wrap-ansi` package otherwise, so this probe imports that module rather
// than either implementation directly: the rows pin the bytes the legacy TUI
// actually produces under Bun.
//
// Every row is one `wrapAnsi(text, columns, {trim, hard: true})` call — the
// exact option set `src/ink/wrap-text.ts` uses for `textWrap: 'wrap'`
// (trim=false) and `'wrap-trim'` (trim=true). `width` is Ink's own
// `stringWidth(text)`, recorded for context; `wrapped` is the real output.
//
// Usage (repo root):
//   bun tests/golden/ink_wrap_oracle_probe.ts > tests/golden/ink_wrap_oracle.jsonl
import { wrapAnsi } from '../../src/ink/wrapAnsi.js'
import { stringWidth } from '../../src/ink/stringWidth.js'

type Row = {
  name: string
  text: string
  columns: number
  trim: boolean
  width: number
  wrapped: string
}

const rows: Row[] = []
const seen = new Map<string, number>()

const add = (name: string, text: string, columns: number, trim: boolean): void => {
  const base = name.replace(/[^a-z0-9]+/gi, '-').toLowerCase()
  const count = (seen.get(base) ?? 0) + 1
  seen.set(base, count)
  const unique = count === 1 ? base : `${base}-${count}`
  rows.push({
    name: unique,
    text,
    columns,
    trim,
    width: stringWidth(text),
    wrapped: wrapAnsi(text, columns, { trim, hard: true }),
  })
}

const COLUMNS = [1, 2, 10, 20]

// Plain prose: multiple words, exact fits, over-long words.
for (const columns of COLUMNS) {
  for (const trim of [false, true]) {
    add('words', 'hello world foo', columns, trim)
    add('word-exact-fit', 'abc def', columns, trim)
    add('long-word', 'abcdefghij', columns, trim)
    add('longer-than-columns', 'supercalifragilistic', columns, trim)
  }
}

// Leading, trailing, repeated and wide gaps.
for (const trim of [false, true]) {
  for (const columns of [2, 5, 10, 20]) {
    add('leading-spaces', '   ab cd', columns, trim)
    add('trailing-spaces', 'ab cd   ', columns, trim)
    add('repeated-spaces', 'ab  cd   ef', columns, trim)
    add('spaces-only', '   ', columns, trim)
  }
}

// Embedded line breaks: LF, CRLF, bare CR, empty lines.
for (const trim of [false, true]) {
  add('embedded-newline', 'ab cd\nef gh', 5, trim)
  add('empty-line', 'ab\n\ncd', 5, trim)
  add('crlf', 'ab\r\ncd', 5, trim)
  add('bare-cr', 'ab\rcd', 5, trim)
  add('whitespace-lines', '  ab  \n  cd  ', 5, trim)
}

// ANSI SGR around and inside words.
for (const trim of [false, true]) {
  add('ansi-word', '\u001b[31mhello\u001b[39m world', 6, trim)
  add('ansi-hard-break', '\u001b[1;31mabcdef\u001b[0m xy', 4, trim)
  add('ansi-space-break', '\u001b[31mabc def\u001b[0m', 4, trim)
  add('ansi-close-before-break', '\u001b[1mab\u001b[39m cdef', 3, trim)
  add('ansi-multi-param', '\u001b[1mab\u001b[1;31m cdef', 3, trim)
  add('ansi-unknown-code', '\u001b[1mab\u001b[999m cdef', 3, trim)
  add('ansi-256-colour', '\u001b[38;5;196mabc\u001b[39m d', 3, trim)
  add('ansi-empty-only', '\u001b[31m\u001b[0m abc', 3, trim)
  add('ansi-tabs', '\u001b[0m\t\ta b', 20, trim)
}

add('ansi-nested-last-wins', '\u001b[1m\u001b[31mabcdef\u001b[39m', 3, false)
add('ansi-reset-mid-line', '\u001b[31ma\u001b[0m\x1b[32mbcdef', 3, false)
add('ansi-leading-tab', '\t\u001b[0m\ta', 20, true)
add('ansi-reopen-single', '\u001b[31mabc\ndefghij', 3, false)

// CJK and emoji: wide clusters, grapheme-fusing marks.
for (const trim of [false, true]) {
  add('cjk', '日本語です', 4, trim)
  add('cjk-mixed', '日a日', 2, trim)
  add('cjk-long-window', '日本語です これ', 6, trim)
  add('emoji', 'a👍b', 2, trim)
  add('emoji-zwj', 'a👨‍👩‍👧‍👦b', 3, trim)
  add('emoji-vs16', '❤️👍', 3, trim)
  add('emoji-keycap', '1️⃣x', 1, trim)
  add('combining', 'e\u0301e\u0301', 1, trim)
  add('combining-word', 'cafe\u0301 au lait', 6, trim)
}

// Tabs: Bun keeps them verbatim and measures them as zero columns.
for (const trim of [false, true]) {
  add('tab', 'a\tb', 4, trim)
  add('tab-run', 'a\tb\tc', 4, trim)
  add('tab-only', '\t', 8, trim)
  add('tab-leading', '\tab', 2, trim)
  add('tab-mixed-spaces', 'a \t b', 2, trim)
}

// Column zero: wrapAnsi returns the input untouched.
add('columns-zero', 'hello world', 0, false)
add('columns-zero-trim', '  hello  ', 0, true)

// Mixed ANSI + wide characters, where the scalar hard wrapper and the
// cluster width measurement disagree.
for (const trim of [false, true]) {
  add('ansi-wide-mixed', '\u001b[1m👍👍\u001b[31m日\u001b[22mae\u0301ca', 1, trim)
  add('ansi-wide-tail', '\u001b[32m\u001b[22m\t\t👍\u001b[32m日', 1, trim)
}

for (const row of rows) process.stdout.write(`${JSON.stringify(row)}\n`)
