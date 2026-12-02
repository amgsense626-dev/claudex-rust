// Oracle for the stream-json / NDJSON single-writer order.
//
// The real legacy writer (`src/cli/ndjsonSafeStringify.ts`, used by
// `structuredIO.ts:466`) serialises one logical event per line. This probe
// feeds a scripted sequence -- the order a deterministic single writer would
// observe -- and records the exact bytes. The Rust test replays the same values
// through `write_ndjson` and must reproduce the stream byte for byte.
//
// It pins what CAN be pinned: frame boundaries, JS number spelling, key order,
// U+2028/U+2029 escaping, and call order. It does not claim that Node's event
// loop and tokio interleave independent producers identically; that residual is
// documented in docs/rust-rewrite/GATE_R154.md.
//
// Usage (repo root): bun tests/golden/ndjson_order_oracle_probe.ts \
//   > tests/golden/ndjson_order_oracle.jsonl
import { ndjsonSafeStringify } from '../../src/cli/ndjsonSafeStringify.js'

type Row = {
  name: string
  events: unknown[]
}

const rows: Row[] = [
  {
    name: 'init_assistant_tool_result',
    events: [
      {
        type: 'system',
        subtype: 'init',
        session_id: 'session-1',
        tools: ['Read', 'Bash'],
        model: 'claude-test',
        cwd: 'C:\\work',
      },
      {
        type: 'assistant',
        message: {
          role: 'assistant',
          content: [
            { type: 'text', text: 'line\u2028separator\u2029paragraph' },
            {
              type: 'tool_use',
              id: 'toolu_1',
              name: 'Bash',
              input: { command: 'printf ok', timeout: 2.0 },
            },
          ],
        },
      },
      {
        type: 'user',
        message: {
          role: 'user',
          content: [
            {
              type: 'tool_result',
              tool_use_id: 'toolu_1',
              content: [{ type: 'text', text: 'ok' }],
            },
          ],
        },
      },
    ],
  },
  {
    name: 'control_and_result_numbers',
    events: [
      {
        type: 'control_request',
        request_id: 'req-1',
        request: { subtype: 'can_use_tool', tool_name: 'Read', input: {} },
      },
      {
        type: 'control_response',
        response: {
          subtype: 'success',
          request_id: 'req-1',
          response: { behavior: 'allow' },
        },
      },
      {
        type: 'result',
        subtype: 'success',
        is_error: false,
        duration_ms: 1500,
        duration_api_ms: 1200.5,
        num_turns: 1,
        total_cost_usd: 0.1,
        usage: { input_tokens: 10, output_tokens: 5 },
        result: 'done',
      },
    ],
  },
  {
    name: 'js_number_and_key_order',
    events: [
      {
        z: -0,
        a: 1e21,
        m: 1e-7,
        n: 1e-6,
        big: 9007199254740993,
        u64max: 18446744073709551615,
        nested: { b: 2.0, a: 1 },
      },
      { text: 'emoji 😀 and a tab\tquote"slash\\' },
      { '2': 'integer-like', '1': 'first', normal: true },
    ],
  },
]

for (const row of rows) {
  const bytes = row.events
    .map(event => ndjsonSafeStringify(event) + '\n')
    .join('')
  process.stdout.write(
    JSON.stringify({ name: row.name, events: row.events, bytes }) + '\n',
  )
}
