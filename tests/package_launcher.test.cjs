'use strict'
const test = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const { EventEmitter } = require('node:events')
const { spawn } = require('node:child_process')
const { resolveBinary, launch } = require('../bin/codeness.cjs')

function fixture(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'codeness-launcher-'))
  t.after(() => fs.rmSync(root, { recursive: true })) // exact mkdtemp-owned directory
  fs.mkdirSync(path.join(root, 'target/release'), { recursive: true })
  const write = name => fs.writeFileSync(path.join(root, 'target/release', name), '')
  return { root, write }
}
function host(platform = 'win32') {
  const p = new EventEmitter()
  Object.assign(p, { platform, pid: 123, stderr: { write: text => { p.error = (p.error || '') + text } } })
  return p
}
function child() {
  const p = new EventEmitter()
  Object.assign(p, { exitCode: null, signalCode: null, kill: signal => { p.signal = signal } })
  return p
}

test('native platform preference is Windows-only, not cwd-relative', t => {
  const f = fixture(t)
  f.write('codeness'); f.write('codeness.exe')
  assert.equal(resolveBinary(f.root, 'win32'), path.join(f.root, 'target/release/codeness.exe'))
  assert.throws(() => resolveBinary(f.root, 'linux'), /Windows-only/)
  assert.throws(() => resolveBinary(f.root, 'darwin'), /Windows-only/)
})
test('an explicit native artifact keeps build outputs outside the checkout', t => {
  const f = fixture(t), p = host(), c = child()
  const external = path.join(f.root, 'external', 'codeness.exe')
  fs.mkdirSync(path.dirname(external), { recursive: true })
  fs.writeFileSync(external, '')
  assert.equal(resolveBinary(f.root, 'win32', { CODENESS_BINARY: external }), external)
  launch(f.root, ['--version'], Object.assign(p, { env: { CODENESS_BINARY: external } }), (file, args) => {
    assert.equal(file, external)
    assert.deepEqual(args, ['--version'])
    return c
  })
  c.emit('exit', 0, null)
  assert.equal(p.exitCode, 0)
})
test('legacy CLAUDEX binary variables remain accepted during migration', t => {
  const f = fixture(t)
  const external = path.join(f.root, 'external', 'codeness.exe')
  fs.mkdirSync(path.dirname(external), { recursive: true })
  fs.writeFileSync(external, '')
  assert.equal(resolveBinary(f.root, 'win32', { CLAUDEX_BINARY: external }), external)
  assert.equal(
    resolveBinary(f.root, 'win32', { CLAUDEX_NATIVE_BINARY: external }),
    external,
  )
})
test('missing artifact reports a build instruction and nonzero status', t => {
  const f = fixture(t), p = host()
  launch(f.root, [], p, () => { throw Error('should not spawn') })
  assert.equal(p.exitCode, 1)
  assert.match(p.error, /cargo build --release --bin codeness/)
  assert.ok(p.error.includes(path.join(f.root, 'target', 'release', 'codeness.exe')))
  assert.ok(p.error.includes(path.join(f.root, 'target', 'debug', 'codeness.exe')))
})
test('prefers the release artifact over package-bin and debug fallbacks', t => {
  const f = fixture(t)
  f.write('codeness.exe')
  fs.mkdirSync(path.join(f.root, 'bin'), { recursive: true })
  fs.writeFileSync(path.join(f.root, 'bin', 'codeness.exe'), '')
  fs.mkdirSync(path.join(f.root, 'target', 'debug'), { recursive: true })
  fs.writeFileSync(path.join(f.root, 'target', 'debug', 'codeness.exe'), '')
  assert.equal(resolveBinary(f.root, 'win32'), path.join(f.root, 'target/release/codeness.exe'))
})
test('falls back to a package bin/codeness.exe beside the launcher', t => {
  const f = fixture(t)
  fs.mkdirSync(path.join(f.root, 'bin'), { recursive: true })
  const packaged = path.join(f.root, 'bin', 'codeness.exe')
  fs.writeFileSync(packaged, '')
  assert.equal(resolveBinary(f.root, 'win32'), packaged)
})
test('falls back to the debug build when no release artifact exists', t => {
  const f = fixture(t)
  fs.mkdirSync(path.join(f.root, 'target', 'debug'), { recursive: true })
  const debug = path.join(f.root, 'target', 'debug', 'codeness.exe')
  fs.writeFileSync(debug, '')
  assert.equal(resolveBinary(f.root, 'win32'), debug)
})
test('a missing artifact error names every candidate', t => {
  const f = fixture(t)
  assert.throws(
    () => resolveBinary(f.root, 'win32'),
    error =>
      /native Windows release binary is missing/.test(error.message) &&
      error.message.includes(path.join(f.root, 'target', 'release', 'codeness.exe')) &&
      error.message.includes(path.join(f.root, 'bin', 'codeness.exe')) &&
      error.message.includes(path.join(f.root, 'target', 'debug', 'codeness.exe')),
  )
})
test('forwards exact arguments, inherited streams, signals and exit code', t => {
  const f = fixture(t), p = host(), c = child()
  f.write('codeness.exe')
  const args = ['-p', 'a b', '"quoted"', '&not-a-shell']
  launch(f.root, args, p, (file, actualArgs, options) => {
    assert.equal(file, path.join(f.root, 'target/release/codeness.exe'))
    assert.deepEqual(actualArgs, args)
    assert.deepEqual(options, { stdio: 'inherit', shell: false })
    return c
  })
  p.emit('SIGTERM'); assert.equal(c.signal, 'SIGTERM')
  c.emit('exit', 17, null)
  assert.equal(p.exitCode, 17)
  assert.equal(p.listenerCount('SIGTERM'), 0)
})
test('without an explicit argument list the published bin forwards process.argv.slice(2)', t => {
  const f = fixture(t), p = host(), c = child()
  f.write('codeness.exe')
  const saved = process.argv
  t.after(() => { process.argv = saved })
  process.argv = ['node', '/package/bin/codeness.cjs', '--version', '-p', 'a b']
  launch(f.root, undefined, p, (file, actualArgs) => {
    assert.equal(file, path.join(f.root, 'target/release/codeness.exe'))
    assert.deepEqual(actualArgs, ['--version', '-p', 'a b'])
    return c
  })
  c.emit('exit', 0, null)
  assert.equal(p.exitCode, 0)
})
test('spawn errors surface and remove signal handlers', t => {
  const f = fixture(t), p = host(), c = child()
  f.write('codeness.exe')
  launch(f.root, [], p, () => c)
  c.emit('error', Error('bad executable'))
  assert.equal(p.exitCode, 1)
  assert.match(p.error, /bad executable/)
  assert.equal(p.listenerCount('SIGINT'), 0)
})

// The child's `exit(code, signal)` shape for a signal-terminated process is
// `(null, '<SIGNAL>')` on BOTH hosts; on this Windows host a child killed with
// `kill('SIGINT')` reports `code === null, signal === 'SIGINT'`
// (`.loop/r101-packaging/probe-signal.cjs`). The launcher must turn that into
// the `128 + signum` convention legacy and the Rust binary use, never a bare 1.
for (const [signal, expected] of [['SIGINT', 130], ['SIGTERM', 143], ['SIGHUP', 129]]) {
  test(`signal-terminated child maps ${signal} to ${expected}`, t => {
    const f = fixture(t), p = host(), c = child()
    f.write('codeness.exe')
    launch(f.root, [], p, () => c)
    c.emit('exit', null, signal)
    assert.equal(p.exitCode, expected)
  })
}

// A REAL kill, not a synthetic event: spawn a live child through the launcher's
// own injected spawn, signal the OS to terminate it, and assert the exit code
// the launcher records. This is the end-to-end pin the synthetic case stands in
// for on hosts where climbing the process tree to the launcher is not portable.
test('a real child killed by signal forwards 128 + signum', async t => {
  const f = fixture(t), p = host()
  f.write('codeness.exe')
  const c = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { stdio: 'ignore' })
  t.after(() => { try { c.kill('SIGKILL') } catch { /* already gone */ } })
  const spawned = new Promise(resolve => c.once('spawn', resolve))
  const exited = new Promise(resolve => c.once('exit', (code, signal) => resolve({ code, signal })))
  launch(f.root, [], p, () => c)
  await spawned
  c.kill('SIGINT')
  const { code, signal } = await exited
  assert.equal(code, null, 'a signal-terminated child reports code === null')
  assert.equal(signal, 'SIGINT')
  assert.equal(p.exitCode, 130, 'Ctrl-C must forward 128 + SIGINT(2), not 1')
})

// The normal-exit counterpart: a real child that calls `process.exit(7)` must
// arrive as 7, with every signal handler removed so a later Ctrl-C in the
// parent never targets a process that is already gone.
test('a real child normal exit code is forwarded verbatim', async t => {
  const f = fixture(t), p = host()
  f.write('codeness.exe')
  const c = spawn(process.execPath, ['-e', 'process.exit(7)'], { stdio: 'ignore' })
  const exited = new Promise(resolve => c.once('exit', (code, signal) => resolve({ code, signal })))
  launch(f.root, [], p, () => c)
  const { code } = await exited
  assert.equal(code, 7)
  assert.equal(p.exitCode, 7)
  for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
    assert.equal(p.listenerCount(signal), 0, `${signal} handler leaked`)
  }
})

// Windows install roots routinely contain spaces and non-ASCII
// (`C:\Program Files\聊天 工具\codeness`), and a same-named `codeness`,
// `codeness.cmd` or `codeness.bat` earlier on PATH is a real hijack vector.
// Resolution must stay an absolute, explicitly `.exe`-suffixed path inside the
// package root: no PATH or PATHEXT lookup, no `shell: true` re-quoting of
// arguments that already contain spaces.
test('spaces, non-ASCII and PATH/PATHEXT shadows never change the launched binary', t => {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), 'codeness-launcher-'))
  t.after(() => fs.rmSync(base, { recursive: true }))
  const root = path.join(base, 'Program Files', '聊天 工具', 'codeness')
  const release = path.join(root, 'target', 'release')
  fs.mkdirSync(release, { recursive: true })
  const exe = path.join(release, 'codeness.exe')
  fs.writeFileSync(exe, '')
  for (const shadow of ['codeness', 'codeness.cmd', 'codeness.bat', 'codeness.COM']) {
    fs.writeFileSync(path.join(release, shadow), '')
  }
  const decoyDir = path.join(base, 'decoy path')
  fs.mkdirSync(decoyDir)
  fs.writeFileSync(path.join(decoyDir, 'codeness.exe'), '')

  const savedPath = process.env.PATH, savedPathext = process.env.PATHEXT
  t.after(() => {
    if (savedPath === undefined) delete process.env.PATH; else process.env.PATH = savedPath
    if (savedPathext === undefined) delete process.env.PATHEXT; else process.env.PATHEXT = savedPathext
  })
  process.env.PATH = decoyDir
  delete process.env.PATHEXT

  const p = host(), c = child(), args = ['--dir', 'C:\\用户 空间\\项目', '-p', 'a b']
  let seen
  launch(root, args, p, (file, actualArgs, options) => {
    seen = { file, actualArgs, options }
    return c
  })
  assert.ok(seen, 'spawn was not reached')
  assert.equal(seen.file, exe)
  assert.equal(path.isAbsolute(seen.file), true)
  assert.equal(path.extname(seen.file), '.exe')
  assert.notEqual(seen.file, process.execPath)
  assert.deepEqual(seen.actualArgs, args)
  assert.deepEqual(seen.options, { stdio: 'inherit', shell: false })
  assert.equal(resolveBinary(root + path.sep, 'win32'), exe, 'a trailing separator must normalize')
  c.emit('exit', 0, null)
  assert.equal(p.exitCode, 0)
  assert.equal(p.error, undefined)
})

// End-to-end counterpart: Windows checkouts honour `core.autocrlf=true`, so the
// published entry point can arrive with a CRLF shebang
// (`#!/usr/bin/env node\r`). Node strips that whole first line, but only a real
// boot proves the packaged bin still resolves its own package root through
// `__dirname` and hands Unicode arguments to the native binary byte-for-byte.
// The native binary is a hard link to `node.exe`, so the forwarded argv is
// echoed back by a real Windows process rather than a mock.
test('the shipped bin boots from a spaced non-ASCII root, CRLF shebang included', async t => {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), 'codeness-launcher-'))
  t.after(() => fs.rmSync(base, { recursive: true }))
  const root = path.join(base, 'Program Files', '中文 目录', 'codeness')
  const bin = path.join(root, 'bin', 'codeness.cjs')
  fs.mkdirSync(path.dirname(bin), { recursive: true })
  fs.mkdirSync(path.join(root, 'target', 'release'), { recursive: true })
  fs.writeFileSync(bin, fs.readFileSync(path.join(__dirname, '..', 'bin', 'codeness.cjs'), 'utf8').replace(/\r?\n/g, '\r\n'))
  assert.ok(fs.readFileSync(bin, 'utf8').startsWith('#!/usr/bin/env node\r\n'), 'fixture must exercise a CRLF shebang')

  const exe = path.join(root, 'target', 'release', 'codeness.exe')
  // Only ever unlinked, never written through: the link shares `node.exe`'s
  // inode and writing to it would corrupt the host runtime.
  try { fs.linkSync(process.execPath, exe) } catch { fs.copyFileSync(process.execPath, exe) }

  const run = (argv, options = {}) => new Promise(resolve => {
    const c = spawn(process.execPath, argv, { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true, ...options })
    let out = '', err = ''
    c.stdout.setEncoding('utf8').on('data', d => { out += d })
    c.stderr.setEncoding('utf8').on('data', d => { err += d })
    c.once('close', (code, signal) => resolve({ code, signal, out, err }))
  })

  const script = 'process.stdout.write(JSON.stringify(process.argv.slice(1)))'
  const args = ['C:\\用户 空间\\项目', 'a b', '--flag=值']
  const ok = await run([bin, '-e', script, ...args])
  assert.equal(ok.err, '')
  assert.equal(ok.code, 0)
  assert.deepEqual(JSON.parse(ok.out), args)

  fs.unlinkSync(exe)
  const missing = await run([bin, '--version'])
  assert.equal(missing.code, 1, 'a missing native binary must never exit 0')
  assert.match(missing.err, /native Windows release binary is missing/)
  assert.match(missing.err, /cargo build --release --bin codeness/)
})

// `npm pack` tars the worktree file, not the LF blob git stores, so a checkout
// under `core.autocrlf=true` published `#!/usr/bin/env node\r` (68 CRs in
// `bin/codeness.cjs`) and every installed package inherited it. Pin the bytes on
// disk and the attribute that keeps them that way, rather than trusting a
// later `git checkout` to re-smudge them correctly.
test('the shipped launcher is LF-only and pinned by .gitattributes', () => {
  const repo = path.join(__dirname, '..')
  const bytes = fs.readFileSync(path.join(repo, 'bin', 'codeness.cjs'))
  const cr = [...bytes].filter(byte => byte === 0x0d).length
  assert.equal(cr, 0, 'bin/codeness.cjs must contain no CR byte; npm pack ships the worktree file')
  assert.equal(bytes.subarray(0, 20).toString('latin1'), '#!/usr/bin/env node\n', 'the packed shebang must end with a bare LF')
  const attrs = fs.readFileSync(path.join(repo, '.gitattributes'), 'utf8')
  assert.match(attrs, /^\*\.cjs text eol=lf$/m, '*.cjs must be normalized to LF, not left to core.autocrlf')
  assert.match(attrs, /^bin\/\*\.cjs text eol=lf$/m, 'the shipped launcher needs an explicit bin/ rule')
})

// Node 24 raises a SYNCHRONOUS `EFTYPE` when the artifact exists but is not a
// runnable image (an empty or truncated `codeness.exe` from a broken download);
// the async `error` event never fires, so the old single catch printed a bare
// `codeness: spawn EFTYPE`. Users must get the same copy and exit code as every
// other start failure, with the code and artifact path still visible.
test('a synchronous spawn failure speaks the could-not-start copy, exit 1', t => {
  const f = fixture(t), p = host()
  f.write('codeness.exe')
  const failure = Object.assign(new Error('spawn EFTYPE'), { code: 'EFTYPE', errno: -4028, syscall: 'spawn' })
  assert.equal(launch(f.root, ['--version'], p, () => { throw failure }), undefined, 'no child handle may leak')
  assert.equal(p.exitCode, 1)
  assert.match(p.error, /could not start native binary/)
  assert.match(p.error, /EFTYPE/, 'the real code must not be swallowed')
  assert.ok(p.error.includes(path.join(f.root, 'target/release/codeness.exe')), 'the failing artifact must be named')
  assert.doesNotMatch(p.error, /^codeness: spawn EFTYPE\n$/, 'a raw Node message is not a user-facing error')
  for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
    assert.equal(p.listenerCount(signal), 0, `${signal} handler registered for a child that never started`)
  }
})

// The same fault through the real `spawn`: no mock, no injected thrower. This is
// the case the previous round hit — Node 24 EFTYPEs before any `error` listener
// can attach — and it must never surface as an uncaught exception trace.
test('an empty real codeness.exe reports the fatal start message', t => {
  if (process.platform !== 'win32') return t.skip('EFTYPE is a Windows CreateProcess failure')
  const f = fixture(t), p = host()
  f.write('codeness.exe') // zero-byte image
  launch(f.root, ['--version'], p)
  assert.equal(p.exitCode, 1)
  assert.match(p.error, /could not start native binary: .*EFTYPE/)
  assert.ok(p.error.includes(path.join(f.root, 'target/release/codeness.exe')), 'the failing artifact must be named')
})

