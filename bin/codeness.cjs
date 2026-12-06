#!/usr/bin/env node
'use strict';

const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');

const SIGNAL_EXIT_CODES = {
  SIGHUP: 129,
  SIGINT: 130,
  SIGKILL: 137,
  SIGTERM: 143,
};
const FORWARDED_SIGNALS = ['SIGINT', 'SIGTERM', 'SIGHUP'];

function binaryCandidates(packageRoot, env = process.env) {
  const explicit =
    env.CODENESS_BINARY ||
    env.CODENESS_NATIVE_BINARY ||
    env.CLAUDEX_BINARY ||
    env.CLAUDEX_NATIVE_BINARY;
  if (explicit) {
    return [path.resolve(explicit)];
  }
  // Ordered by freshness. A source checkout has `target/release`; a package
  // that shipped the image beside the launcher has `bin/codeness.exe`; a
  // developer-only checkout may have only the debug build. Never search PATH:
  // a same-named `codeness`/`codeness.cmd` earlier on PATH is a hijack vector.
  return [
    path.join(packageRoot, 'target', 'release', 'codeness.exe'),
    path.join(packageRoot, 'bin', 'codeness.exe'),
    path.join(packageRoot, 'target', 'debug', 'codeness.exe'),
  ];
}

function resolveBinary(root, platform = process.platform, env = process.env) {
  if (platform !== 'win32') {
    throw new Error('codeness is Windows-only');
  }

  const packageRoot = path.resolve(root || path.resolve(__dirname, '..'));
  const candidates = binaryCandidates(packageRoot, env);
  for (const candidate of candidates) {
    let runnable = false;
    try {
      runnable = fs.statSync(candidate).isFile();
    } catch {
      runnable = false;
    }
    if (runnable) {
      return candidate;
    }
  }
  throw new Error(
    `native Windows release binary is missing; checked: ${candidates.join(', ')}`,
  );
}

function removeSignalHandlers(parent, handlers) {
  parent.removeListener('SIGINT', handlers.SIGINT);
  parent.removeListener('SIGTERM', handlers.SIGTERM);
  parent.removeListener('SIGHUP', handlers.SIGHUP);
}

function exitCodeFor(code, signal) {
  if (typeof code === 'number') {
    return code;
  }
  return SIGNAL_EXIT_CODES[signal] ?? 1;
}

function reportStartFailure(parent, binary, error) {
  const code = error && error.code ? `${error.code}: ` : '';
  const message = error && error.message ? error.message : String(error);
  parent.stderr.write(
    `codeness: could not start native binary: ${code}${message} (${binary}). ` +
      'Run "cargo build --release --bin codeness" from the package root, then retry.\n',
  );
  parent.exitCode = 1;
}

function launch(root, args, parent = process, spawnFn = spawn) {
  let binary;
  try {
    binary = resolveBinary(root, parent.platform, parent.env || process.env);
  } catch (error) {
    parent.stderr.write(
      `codeness: ${error.message}. ` +
        'Run "cargo build --release --bin codeness" from the package root, then retry.\n',
    );
    parent.exitCode = 1;
    return;
  }

  const childArgs = args === undefined ? process.argv.slice(2) : args;
  let child;
  try {
    child = spawnFn(binary, childArgs, { stdio: 'inherit', shell: false });
  } catch (error) {
    reportStartFailure(parent, binary, error);
    return;
  }

  const handlers = Object.fromEntries(
    FORWARDED_SIGNALS.map((signal) => [
      signal,
      () => {
        try {
          child.kill(signal);
        } catch {
          // The child may have exited between the signal and this callback.
        }
      },
    ]),
  );
  for (const [signal, handler] of Object.entries(handlers)) {
    parent.on(signal, handler);
  }
  child.once('exit', (code, signal) => {
    removeSignalHandlers(parent, handlers);
    parent.exitCode = exitCodeFor(code, signal);
  });
  child.once('error', (error) => {
    removeSignalHandlers(parent, handlers);
    reportStartFailure(parent, binary, error);
  });
  return child;
}

if (require.main === module) {
  launch(path.resolve(__dirname, '..'), undefined, process);
}

module.exports = { launch, resolveBinary, binaryCandidates };
