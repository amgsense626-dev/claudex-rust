// Oracle for the Ink-compatible renderer port (rust/tty/ink/).
//
// Runs the REAL legacy pipeline -- Output -> Screen -> LogUpdate -> optimize ->
// writeDiffToTerminal -- over scripted frame sequences and records the exact
// bytes. The Rust side replays the same frame specs and must reproduce them
// byte for byte. No React tree is involved: the frames are built directly so a
// failure names the renderer step, not React reconciliation.
//
// Frames are expressed as styled runs (the same shape the Rust side writes into
// a Screen), and the probe encodes each run to ANSI before handing it to the
// real Output.write, so the tokenizer path is exercised too.
//
// Usage (repo root): bun tests/golden/ink_renderer_oracle_probe.ts \
//   > tests/golden/ink_renderer_oracle.jsonl
import { Writable } from 'stream'

import { emptyFrame, type Frame } from '../../src/ink/frame.js'
import { LogUpdate } from '../../src/ink/log-update.js'
import { optimize } from '../../src/ink/optimizer.js'
import {
  CharPool,
  createScreen,
  HyperlinkPool,
  StylePool,
} from '../../src/ink/screen.js'
import { writeDiffToTerminal } from '../../src/ink/terminal.js'
import Output from '../../src/ink/output.js'

type Code = { code: string; endCode: string; type: 'ansi' }

const sgr = (code: string, endCode: string): Code => ({
  type: 'ansi',
  code: `\x1b[${code}m`,
  endCode: `\x1b[${endCode}m`,
})

const styles: Record<string, Code[]> = {
  plain: [],
  red: [sgr('31', '39')],
  green: [sgr('32', '39')],
  brightRed: [sgr('91', '39')],
  bgBlue: [sgr('44', '49')],
  bold: [sgr('1', '22')],
  dim: [sgr('2', '22')],
  underline: [sgr('4', '24')],
  truecolor: [sgr('38;2;1;2;3', '39')],
  redBold: [sgr('31', '39'), sgr('1', '22')],
  bgRed: [sgr('44', '49'), sgr('31', '39')],
}

type Run = { text: string; style: string; hyperlink?: string }

type Op =
  | { op: 'write'; x: number; y: number; runs: Run[] }
  | { op: 'clear'; x: number; y: number; w: number; h: number }
  | { op: 'clip'; x1: number; y1: number; x2: number; y2: number }
  | { op: 'unclip' }

type Scenario = {
  name: string
  width: number
  height: number
  viewportHeight: number
  frames: {
    cursor: { x: number; y: number }
    ops: Op[]
  }[]
}

// Encode a styled run the way render-node-to-output does: start codes, OSC 8
// wrapper when linked, text, link close, then end codes in reverse order.
function encodeRun(run: Run): string {
  const codes = styles[run.style] ?? []
  const start = codes.map(c => c.code).join('')
  const end = codes
    .slice()
    .reverse()
    .map(c => c.endCode)
    .join('')
  const linkStart = run.hyperlink ? `\x1b]8;;${run.hyperlink}\x07` : ''
  const linkEnd = run.hyperlink ? '\x1b]8;;\x07' : ''
  return start + linkStart + run.text + linkEnd + end
}

const scenarios: Scenario[] = [
  {
    name: 'first_frame_then_steady',
    width: 24,
    height: 4,
    viewportHeight: 10,
    frames: [
      {
        cursor: { x: 0, y: 4 },
        ops: [
          {
            op: 'write',
            x: 0,
            y: 0,
            runs: [{ text: 'hello world', style: 'plain' }],
          },
        ],
      },
      {
        cursor: { x: 0, y: 4 },
        ops: [
          {
            op: 'write',
            x: 0,
            y: 0,
            runs: [{ text: 'hello world', style: 'plain' }],
          },
        ],
      },
    ],
  },
  {
    name: 'single_cell_change',
    width: 20,
    height: 3,
    viewportHeight: 10,
    frames: [
      {
        cursor: { x: 0, y: 3 },
        ops: [
          { op: 'write', x: 0, y: 0, runs: [{ text: 'abcd', style: 'plain' }] },
          { op: 'write', x: 0, y: 1, runs: [{ text: 'efgh', style: 'plain' }] },
        ],
      },
      {
        cursor: { x: 0, y: 3 },
        ops: [
          { op: 'write', x: 0, y: 0, runs: [{ text: 'abXd', style: 'plain' }] },
          { op: 'write', x: 0, y: 1, runs: [{ text: 'efgh', style: 'plain' }] },
        ],
      },
    ],
  },
  {
    name: 'style_transitions_across_cells',
    width: 30,
    height: 2,
    viewportHeight: 10,
    frames: [
      {
        cursor: { x: 0, y: 2 },
        ops: [
          {
            op: 'write',
            x: 0,
            y: 0,
            runs: [
              { text: 'red', style: 'red' },
              { text: 'bold', style: 'bold' },
              { text: 'both', style: 'redBold' },
              { text: 'plain', style: 'plain' },
            ],
          },
        ],
      },
    ],
  },
  {
    name: 'growth_and_shrink',
    width: 16,
    height: 2,
    viewportHeight: 10,
    frames: [
      {
        cursor: { x: 0, y: 2 },
        ops: [{ op: 'write', x: 0, y: 0, runs: [{ text: 'a', style: 'plain' }] }],
      },
      {
        cursor: { x: 0, y: 4 },
        ops: [
          { op: 'write', x: 0, y: 0, runs: [{ text: 'a', style: 'plain' }] },
          { op: 'write', x: 0, y: 2, runs: [{ text: 'b', style: 'plain' }] },
          { op: 'write', x: 0, y: 3, runs: [{ text: 'c', style: 'plain' }] },
        ],
      },
      {
        cursor: { x: 0, y: 1 },
        ops: [{ op: 'write', x: 0, y: 0, runs: [{ text: 'a', style: 'plain' }] }],
      },
    ],
  },
  {
    name: 'cursor_move_same_line',
    width: 20,
    height: 2,
    viewportHeight: 10,
    frames: [
      {
        cursor: { x: 10, y: 0 },
        ops: [{ op: 'write', x: 2, y: 0, runs: [{ text: 'xx', style: 'plain' }] }],
      },
      {
        cursor: { x: 4, y: 0 },
        ops: [{ op: 'write', x: 2, y: 0, runs: [{ text: 'yy', style: 'plain' }] }],
      },
    ],
  },
  {
    name: 'wide_chars_and_spacers',
    width: 12,
    height: 2,
    viewportHeight: 10,
    frames: [
      {
        cursor: { x: 0, y: 2 },
        ops: [
          { op: 'write', x: 0, y: 0, runs: [{ text: 'a\u4f60b', style: 'plain' }] },
          {
            op: 'write',
            x: 0,
            y: 1,
            runs: [{ text: '\ud83d\udcbb\ud83d\udcbb', style: 'plain' }],
          },
        ],
      },
      {
        cursor: { x: 0, y: 2 },
        ops: [
          { op: 'write', x: 0, y: 0, runs: [{ text: 'a\u4f60b', style: 'plain' }] },
          { op: 'write', x: 0, y: 1, runs: [{ text: '\ud83d\udcbb ', style: 'plain' }] },
        ],
      },
    ],
  },
  {
    name: 'clear_region',
    width: 16,
    height: 3,
    viewportHeight: 10,
    frames: [
      {
        cursor: { x: 0, y: 3 },
        ops: [
          {
            op: 'write',
            x: 0,
            y: 0,
            runs: [{ text: 'keep this', style: 'plain' }],
          },
          {
            op: 'write',
            x: 0,
            y: 1,
            runs: [{ text: 'remove me', style: 'plain' }],
          },
        ],
      },
      {
        cursor: { x: 0, y: 3 },
        ops: [
          {
            op: 'write',
            x: 0,
            y: 0,
            runs: [{ text: 'keep this', style: 'plain' }],
          },
          { op: 'clear', x: 0, y: 1, w: 16, h: 1 },
        ],
      },
    ],
  },
  {
    name: 'clip_region',
    width: 20,
    height: 2,
    viewportHeight: 10,
    frames: [
      {
        cursor: { x: 0, y: 2 },
        ops: [
          { op: 'clip', x1: 2, y1: 0, x2: 8, y2: 1 },
          {
            op: 'write',
            x: 0,
            y: 0,
            runs: [{ text: '123456789012345', style: 'plain' }],
          },
          { op: 'unclip' },
          { op: 'write', x: 0, y: 1, runs: [{ text: 'outside', style: 'plain' }] },
        ],
      },
    ],
  },
  {
    name: 'hyperlinks',
    width: 24,
    height: 1,
    viewportHeight: 10,
    frames: [
      {
        cursor: { x: 0, y: 1 },
        ops: [
          {
            op: 'write',
            x: 0,
            y: 0,
            runs: [
              { text: 'link', style: 'plain', hyperlink: 'https://example.com' },
              { text: ' tail', style: 'plain' },
            ],
          },
        ],
      },
    ],
  },
  {
    name: 'trailing_spaces_trimmed',
    width: 20,
    height: 2,
    viewportHeight: 10,
    frames: [
      {
        cursor: { x: 0, y: 2 },
        ops: [
          { op: 'write', x: 0, y: 0, runs: [{ text: 'abc      ', style: 'plain' }] },
          { op: 'write', x: 0, y: 1, runs: [{ text: '   ', style: 'plain' }] },
        ],
      },
    ],
  },
  {
    name: 'end_of_line_reset',
    width: 12,
    height: 2,
    viewportHeight: 10,
    frames: [
      {
        cursor: { x: 0, y: 2 },
        ops: [
          { op: 'write', x: 0, y: 0, runs: [{ text: 'bg', style: 'bgBlue' }] },
          { op: 'write', x: 0, y: 1, runs: [{ text: 'fg', style: 'red' }] },
        ],
      },
    ],
  },
]

class Capture extends Writable {
  chunks: string[] = []
  _write(chunk: Buffer | string, _enc: string, cb: () => void): void {
    this.chunks.push(chunk.toString())
    cb()
  }
  take(): string {
    const out = this.chunks.join('')
    this.chunks = []
    return out
  }
}

const capture = new Capture()

function runScenario(scenario: Scenario): string[] {
  const stylePool = new StylePool()
  const charPool = new CharPool()
  const hyperlinkPool = new HyperlinkPool()
  const log = new LogUpdate({ isTTY: true, stylePool })
  let prev: Frame = emptyFrame(
    10,
    scenario.width,
    stylePool,
    charPool,
    hyperlinkPool,
  )
  const frameBytes: string[] = []
  for (const spec of scenario.frames) {
    const screen = createScreen(
      scenario.width,
      scenario.height,
      stylePool,
      charPool,
      hyperlinkPool,
    )
    const output = new Output({
      width: scenario.width,
      height: scenario.height,
      stylePool,
      screen,
    })
    for (const op of spec.ops) {
      switch (op.op) {
        case 'write':
          output.write(
            op.x,
            op.y,
            op.runs.map(encodeRun).join(''),
          )
          break
        case 'clear':
          output.clear({ x: op.x, y: op.y, width: op.w, height: op.h })
          break
        case 'clip':
          output.clip({ x1: op.x1, y1: op.y1, x2: op.x2, y2: op.y2 })
          break
        case 'unclip':
          output.unclip()
          break
      }
    }
    const next: Frame = {
      screen: output.get(),
      viewport: { width: scenario.width, height: scenario.viewportHeight },
      cursor: { x: spec.cursor.x, y: spec.cursor.y, visible: true },
    }
    const diff = optimize(log.render(prev, next, false, true))
    writeDiffToTerminal({ stdout: capture, stderr: capture }, diff, false)
    frameBytes.push(capture.take())
    prev = next
  }
  return frameBytes
}

const outputRows = scenarios.map(scenario => {
  const bytes = runScenario(scenario)
  return {
    name: scenario.name,
    width: scenario.width,
    height: scenario.height,
    viewportHeight: scenario.viewportHeight,
    frames: scenario.frames.map((frame, index) => ({
      cursor: frame.cursor,
      ops: frame.ops,
      bytes: bytes[index]!,
    })),
  }
})

for (const row of outputRows) {
  process.stdout.write(JSON.stringify(row) + '\n')
}
