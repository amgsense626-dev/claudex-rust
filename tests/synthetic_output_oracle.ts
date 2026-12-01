// Run: bun tests/synthetic_output_oracle.ts
// Executes the actual restored tool; no provider or GUI calls.
import { createSyntheticOutputTool } from '../src/tools/SyntheticOutputTool/SyntheticOutputTool.js'

const cases = [
  { name: 'dependency', schema: { type: 'object', dependencies: { a: ['b'] } }, input: { a: 1 } },
  { name: 'multiple-triggers', schema: { type: 'object', dependencies: { a: ['b', 'c'], z: ['b'] } }, input: { a: 1, z: 1 } },
  { name: 'no-trigger', schema: { type: 'object', dependencies: { a: ['b'] } }, input: { b: 1 } },
  { name: 'schema-dependency', schema: { type: 'object', dependencies: { a: { required: ['b'] } } }, input: { a: 1 } },
  { name: 'required-before-type', schema: { type: 'object', required: ['a', 'b'], properties: { a: { type: 'string' } } }, input: { a: 1 } },
  { name: 'array-order', schema: { type: 'array', items: { type: 'object', required: ['c'], properties: { c: { type: 'string' } } } }, input: [{ c: 1 }, {}] },
  { name: 'missing-reference', schema: { properties: { a: { $ref: '#/$defs/nope' } }, $defs: {} }, input: {} },
  { name: 'remote-reference', schema: { properties: { a: { $ref: 'https://example.com/s' } } }, input: {} },
]
for (const { name, schema, input } of cases) {
  const created = createSyntheticOutputTool(schema)
  if ('error' in created) {
    console.log(JSON.stringify({ name, creationError: created.error }))
    continue
  }
  try {
    const result = await created.tool.call(input, {} as never)
    console.log(JSON.stringify({ name, result }))
  } catch (error) {
    console.log(JSON.stringify({ name, error: error instanceof Error ? error.message : String(error) }))
  }
}
