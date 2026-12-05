const fs = require('node:fs')

const input = JSON.parse(fs.readFileSync(0, 'utf8'))
fs.appendFileSync(
  process.env.CODENESS_INSTRUCTIONS_FIXTURE_LOG,
  JSON.stringify(input) + '\n',
)
if (process.env.CODENESS_INSTRUCTIONS_FIXTURE_BLOCK === 'true') {
  process.stdout.write(JSON.stringify({
    continue: false,
    stopReason: 'An instruction audit hook cannot stop the model',
  }))
}
