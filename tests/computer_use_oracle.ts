// Pure/recorded oracle: runs source-extracted legacy functions, never desktop APIs.
// bun tests/computer_use_oracle.ts
import { readFileSync } from 'node:fs'
import { targetImageSize, API_RESIZE_PARAMS } from '../packages/@ant/computer-use-mcp/src/imageResize.js'

const executor = readFileSync(new URL('../src/utils/computerUse/executor.ts', import.meta.url), 'utf8')
const animation = executor.slice(executor.indexOf('async function animatedMove('), executor.indexOf('// ── Factory'))
const compile = (source: string) => new Bun.Transpiler({ loader: 'ts' }).transformSync(source)
const animateFactory = new Function('sleep', 'MOVE_SETTLE_MS', 'moveAndSettle', compile(animation + '\nreturn animatedMove'))
const frames: unknown[] = [], sleeps: number[] = []
const animate = animateFactory(async (ms: number) => { sleeps.push(ms) }, 50, () => { throw Error('unexpected fallback') })
await animate({ mouseLocation: async () => ({ x: 0, y: 0 }), moveMouse: async (...args: unknown[]) => { frames.push(args) } }, 4000, 0, true)
console.log(JSON.stringify({ case: 'animation', count: frames.length, first: frames[0], middle: frames[14], last: frames.at(-1), sleeps: sleeps.length }))
console.log(JSON.stringify({ case: 'retina', target: targetImageSize(2880, 1800, API_RESIZE_PARAMS) }))

const drainSource = readFileSync(new URL('../src/utils/computerUse/drainRunLoop.ts', import.meta.url), 'utf8').replace(/^import .*\n/gm, '').replace(/export /g, '')
let tick: (() => void) | undefined
const events: string[] = []
const drainFactory = new Function('process', 'setInterval', 'clearInterval', 'setTimeout', 'clearTimeout', 'requireComputerUseSwift', 'logForDebugging', 'withResolvers', compile(drainSource + '\nreturn drainRunLoop'))
const run = drainFactory({ platform: 'darwin' }, (fn: Function, _ms: number, host: unknown) => { events.push('retain'); tick = () => fn(host); return 1 }, () => { events.push('release'); tick = undefined }, () => 2, () => {}, () => ({ _drainMainRunLoop() { events.push('tick') } }), () => {}, () => Promise.withResolvers())
await run(async () => { events.push('work'); return 1 })
console.log(JSON.stringify({ case: 'immediate-native-call', events: [...events] }))
events.length = 0
await run(async () => { events.push('work'); tick!(); return 1 })
console.log(JSON.stringify({ case: 'pending-native-call', events: [...events] }))

const lockSource = readFileSync(new URL('../src/utils/computerUse/computerUseLock.ts', import.meta.url), 'utf8').replace(/^import .*\n/gm, '').replace(/export /g, '')
const lockFactory = new Function('mkdir', 'readFile', 'unlink', 'writeFile', 'join', 'getSessionId', 'registerCleanup', 'logForDebugging', 'getClaudeConfigHomeDir', 'jsonParse', 'jsonStringify', 'getErrnoCode', 'process', compile(lockSource + '\nreturn tryAcquireComputerUseLock'))
for (const winner of [JSON.stringify({ sessionId: 's2', pid: 22 }), 'half-written by the winner']) {
  let stored: string | undefined = 'stale'
  let attempts = 0
  const acquire = lockFactory(async () => {}, async () => stored, async () => { stored = undefined }, async (_path: string, body: string) => {
    if (++attempts === 2) stored = winner
    if (stored !== undefined) throw Object.assign(new Error('exists'), { code: 'EEXIST' })
    stored = body
  }, (...parts: string[]) => parts.join('/'), () => 's1', () => () => {}, () => {}, () => '/fixture', JSON.parse, JSON.stringify, (error: any) => error.code, { pid: 11, kill() { throw Error('dead') } })
  console.log(JSON.stringify({ case: 'recovery-race', winner, result: await acquire(), attempts }))
}
