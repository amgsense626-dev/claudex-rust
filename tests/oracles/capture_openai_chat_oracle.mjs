// Captures the legacy OpenAI chat-completions tool-call stream shape.
//
// `src/services/api/openaiCompat.ts`'s `createAnthropicStreamFromOpenAI` is the
// behavioural spec for the Chat compat wire. This script feeds it a synthetic
// Chat SSE body (text, then a tool call split across two frames, then
// `finish_reason:"tool_calls"`, then `[DONE]`) and writes the remapped
// Anthropic-shaped event array the Rust port must reproduce.
//
// Run from this directory with the repo's bun:
//   bun capture_openai_chat_oracle.mjs > openai_chat_tool_call_legacy_oracle.json
//
// The repo-relative import below assumes `.tmp-openai-probe`-style nesting was
// NOT used; it resolves `src/` up from the worktree at
// E:/agent/doge-lanes/r101/mcpchildren. Adjust the relative prefix if the
// worktree moves.
import { createAnthropicStreamFromOpenAI } from '../../../../../doge-code-main/src/services/api/openaiCompat.ts';

const frames = [
  'data: {"id":"chatcmpl-1","choices":[{"delta":{"role":"assistant","content":"reading "}}]}',
  'data: {"id":"chatcmpl-1","choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"Read","arguments":"{\\"file"}}]}}]}',
  'data: {"id":"chatcmpl-1","choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"_path\\":\\"sample.txt\\"}"}}]}}]}',
  'data: {"id":"chatcmpl-1","choices":[{"delta":{},"finish_reason":"tool_calls"}]}',
  'data: [DONE]',
].join('\n\n') + '\n\n';

const bytes = new TextEncoder().encode(frames);
const reader = {
  _done: false,
  async read() {
    if (this._done) return { done: true, value: undefined };
    this._done = true;
    return { done: false, value: bytes };
  },
};

const events = [];
for await (const event of createAnthropicStreamFromOpenAI({ reader, model: 'openai-compat-test' })) {
  events.push(event);
}
process.stdout.write(JSON.stringify(events, null, 2) + '\n');
