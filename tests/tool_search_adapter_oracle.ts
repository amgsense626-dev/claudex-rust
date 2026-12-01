// Actual retained adapters, with fake data only. No network calls.
import * as chat from '../src/services/api/openaiCompat.js'
import * as responses from '../src/services/api/openaiResponsesCompat.js'
import { convertAnthropicRequestToGemini } from '../src/services/api/geminiCompat.js'
const request = {
  model: 'fixture', max_tokens: 100, stream: false,
  messages: [
    { role: 'user', content: 'search' },
    { role: 'assistant', content: [{ type: 'tool_use', id: 's1', name: 'ToolSearch', input: { query: 'echo' } }] },
    { role: 'user', content: [{ type: 'tool_result', tool_use_id: 's1', content: [{ type: 'tool_reference', tool_name: 'mcp__one__echo' }] }] },
  ],
  tools: [{ name: 'mcp__one__echo', description: 'echo', input_schema: { type: 'object' }, defer_loading: true }],
}
console.log(JSON.stringify({ gemini: convertAnthropicRequestToGemini(request as never), chat: chat.convertAnthropicRequestToOpenAI(request as never), responses: responses.convertAnthropicRequestToOpenAIResponses(request as never) }))
