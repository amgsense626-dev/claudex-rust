// Generates tests/golden/js_json_stringify_oracle.jsonl.
// Every byte in `compact` / `pretty2` is V8's own JSON.stringify output; the
// Rust test compares `json::stringify_js` against these rows, never against a
// hand-copied literal.
const sources = [
  '{"a":1,"b":2.0,"c":-0,"d":1e21,"e":1e-7,"f":1e-6,"g":1e20,"h":0.1,"i":1.5}',
  '{"z":1,"a":2,"m":3}',
  '{"b":1,"2":2,"a":3,"2":4}',
  '{"2":"b","1":"a","x":"c","01":"d","4294967294":"e","4294967295":"f"}',
  '{"text":"quote \\" backslash \\\\ newline \\n tab \\t nul \\u0000","unicode":"é中😀","separators":"\\u2028\\u2029","bom":"\\ufeff"}',
  '{"nested":{"b":1,"a":2},"arr":[{"y":2,"x":1},true,null]}',
  '{}',
  '[]',
  '[0,1,-0,6.0,1e21,1e-7,1e-6,9007199254740993,18446744073709551615]',
  '{"emptyObject":{},"emptyArray":[],"null":null}',
];

for (const source of sources) {
  const value = JSON.parse(source);
  const row = {
    source,
    compact: JSON.stringify(value),
    pretty2: JSON.stringify(value, null, 2),
  };
  console.log(JSON.stringify(row));
}
