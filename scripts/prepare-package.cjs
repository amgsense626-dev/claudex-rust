#!/usr/bin/env node
'use strict';

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { execFileSync, spawnSync } = require('node:child_process');

const ROOT = path.resolve(__dirname, '..');
const LAUNCHER = path.join(ROOT, 'bin', 'codeness.cjs');
const PACKAGED_BINARY = path.join(ROOT, 'target', 'release', 'codeness.exe');
const PACKAGE_LAUNCHER = './bin/codeness.cjs';
const PACKAGE_BINARY = 'target/release/codeness.exe';
const PACKAGE_FILES = new Set([
  'bin/codeness.cjs',
  PACKAGE_BINARY,
  'README.md',
  'LICENSE',
]);

function fail(message) {
  throw new Error(message);
}

function readJson(file) {
  try {
    return JSON.parse(fs.readFileSync(file, 'utf8'));
  } catch (error) {
    fail(`could not read ${file}: ${error.message}`);
  }
}

function cargoMetadata() {
  let output;
  try {
    output = execFileSync(
      'cargo',
      ['metadata', '--format-version', '1', '--no-deps', '--locked'],
      { cwd: ROOT, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] },
    );
  } catch (error) {
    fail(`cargo metadata failed: ${error.message}`);
  }
  try {
    return JSON.parse(output);
  } catch (error) {
    fail(`cargo metadata returned invalid JSON: ${error.message}`);
  }
}

function cargoPackage(metadata) {
  const manifest = path.resolve(ROOT, 'Cargo.toml');
  const pkg = metadata.packages.find(
    candidate => candidate.name === 'codeness' && path.resolve(candidate.manifest_path) === manifest,
  );
  if (!pkg) {
    fail(`cargo metadata did not report the codeness package at ${manifest}`);
  }
  return pkg;
}

function normalizeManifestPath(value) {
  return value.replaceAll('\\', '/');
}

function validateManifest(metadata) {
  const manifest = readJson(path.join(ROOT, 'package.json'));
  const cargo = cargoPackage(metadata);
  if (manifest.version !== cargo.version) {
    fail(`package.json version ${manifest.version} does not match Cargo.toml version ${cargo.version}`);
  }
  if (!Array.isArray(manifest.os) || manifest.os.length !== 1 || manifest.os[0] !== 'win32') {
    fail('package.json must declare exactly os: ["win32"]');
  }
  const nodeRange = manifest.engines && manifest.engines.node;
  const nodeMajor = typeof nodeRange === 'string' && /^>=\s*([0-9]+)/.exec(nodeRange);
  if (!nodeMajor || Number(nodeMajor[1]) < 24) {
    fail('package.json must require Node 24 or newer');
  }
  if (!manifest.bin || manifest.bin.codeness !== PACKAGE_LAUNCHER) {
    fail(`package.json bin.codeness must point at ${PACKAGE_LAUNCHER}`);
  }
  if (!Array.isArray(manifest.files)) {
    fail('package.json files must be an explicit array');
  }
  const files = manifest.files.map(normalizeManifestPath);
  const launcherFile = PACKAGE_LAUNCHER.replace(/^\.\//, '');
  if (!files.includes(launcherFile) || !files.includes(PACKAGE_BINARY)) {
    fail(`package.json files must include ${PACKAGE_LAUNCHER} and ${PACKAGE_BINARY}`);
  }
  for (const file of files) {
    if (!PACKAGE_FILES.has(file)) {
      fail(`unexpected package payload entry: ${file}`);
    }
    if (file === 'target/' || (file.startsWith('target/') && file !== PACKAGE_BINARY)) {
      fail(`broad Cargo target output is excluded from the npm package: ${file}`);
    }
  }

  const launcherBytes = fs.readFileSync(LAUNCHER);
  if (launcherBytes.includes(0x0d)) {
    fail('bin/codeness.cjs contains CR bytes; npm pack must ship LF-only source');
  }
  if (!launcherBytes.subarray(0, 20).equals(Buffer.from('#!/usr/bin/env node\n', 'latin1'))) {
    fail('bin/codeness.cjs must start with a bare-LF node shebang');
  }
  const attributes = fs
    .readFileSync(path.join(ROOT, '.gitattributes'), 'utf8')
    .split(/\r?\n/)
    .map(line => line.trim());
  for (const rule of ['*.cjs text eol=lf', 'bin/*.cjs text eol=lf']) {
    if (!attributes.includes(rule)) {
      fail(`.gitattributes must pin launcher line endings with: ${rule}`);
    }
  }
  return { manifest, cargo };
}

function buildRelease() {
  const result = spawnSync(
    'cargo',
    ['build', '--locked', '--release', '--bin', 'codeness'],
    { cwd: ROOT, stdio: 'inherit', shell: false },
  );
  if (result.error) {
    fail(`could not start cargo build: ${result.error.message}`);
  }
  if (result.status !== 0) {
    fail(`cargo build failed with exit code ${result.status}`);
  }
}

function builtBinary(metadata) {
  const source = path.join(metadata.target_directory, 'release', 'codeness.exe');
  let stat;
  try {
    stat = fs.statSync(source);
  } catch {
    fail(`cargo did not produce ${source}`);
  }
  if (!stat.isFile() || stat.size === 0) {
    fail(`cargo produced an empty or non-file artifact: ${source}`);
  }
  return source;
}

function samePath(left, right) {
  const normalize = value =>
    process.platform === 'win32' ? path.resolve(value).toLowerCase() : path.resolve(value);
  return normalize(left) === normalize(right);
}

function copyIntoPackage(source) {
  if (samePath(source, PACKAGED_BINARY)) {
    return;
  }
  fs.mkdirSync(path.dirname(PACKAGED_BINARY), { recursive: true });
  fs.copyFileSync(source, PACKAGED_BINARY);
}

function ensureNode24() {
  const major = Number(process.versions.node.split('.')[0]);
  if (major < 24) {
    fail(`Node 24 or newer is required; this process is ${process.versions.node}`);
  }
}

function runChecked(command, args, options) {
  const result = spawnSync(command, args, {
    encoding: 'utf8',
    windowsHide: true,
    shell: false,
    ...options,
  });
  if (result.error) {
    fail(`could not start ${command}: ${result.error.message}`);
  }
  return result;
}

function verifyLauncher(binary) {
  if (process.platform !== 'win32') {
    fail('the packaged launcher is Windows-only');
  }
  ensureNode24();
  const stage = fs.mkdtempSync(path.join(os.tmpdir(), 'codeness-package-'));
  try {
    const stagedLauncher = path.join(stage, 'bin', 'codeness.cjs');
    const stagedBinary = path.join(stage, 'target', 'release', 'codeness.exe');
    fs.mkdirSync(path.dirname(stagedLauncher), { recursive: true });
    fs.mkdirSync(path.dirname(stagedBinary), { recursive: true });
    fs.copyFileSync(LAUNCHER, stagedLauncher);
    fs.copyFileSync(binary, stagedBinary);

    const env = {
      ...process.env,
      CODENESS_CONFIG_DIR: path.join(stage, 'config'),
    };
    delete env.CODENESS_BINARY;
    delete env.CODENESS_NATIVE_BINARY;

    for (const args of [['--version'], ['--help'], ['--definitely-invalid-option']]) {
      const direct = runChecked(stagedBinary, args, { cwd: stage, env });
      const launched = runChecked(process.execPath, [stagedLauncher, ...args], {
        cwd: stage,
        env,
      });
      for (const field of ['status', 'stdout', 'stderr']) {
        if (direct[field] !== launched[field]) {
          fail(`packaged launcher changed ${field} for ${args.join(' ')}`);
        }
      }
    }
  } finally {
    fs.rmSync(stage, { recursive: true, force: true });
  }
}

function parseArgs(argv) {
  let verifyOnly = false;
  let binary = null;
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === '--verify-only') {
      verifyOnly = true;
    } else if (arg === '--binary') {
      index += 1;
      if (!argv[index]) {
        fail('--binary requires a path');
      }
      binary = path.resolve(argv[index]);
    } else if (arg === '--help' || arg === '-h') {
      process.stdout.write(
        'Usage: node scripts/prepare-package.cjs [--verify-only] [--binary PATH]\n',
      );
      process.exit(0);
    } else {
      fail(`unknown argument: ${arg}`);
    }
  }
  return { verifyOnly, binary };
}

function main() {
  const options = parseArgs(process.argv.slice(2));
  if (process.platform !== 'win32') {
    fail('codeness packages are Windows-only');
  }
  if (!options.verifyOnly) {
    buildRelease();
  }
  const metadata = cargoMetadata();
  const { manifest, cargo } = validateManifest(metadata);
  if (!options.verifyOnly) {
    copyIntoPackage(builtBinary(metadata));
  }
  const binary = options.binary || PACKAGED_BINARY;
  let stat;
  try {
    stat = fs.statSync(binary);
  } catch {
    fail(`packaged binary is missing: ${binary}`);
  }
  if (!stat.isFile() || stat.size === 0) {
    fail(`packaged binary is empty or not a file: ${binary}`);
  }
  verifyLauncher(binary);
  process.stdout.write(
    `Verified ${manifest.name}@${manifest.version} package for ${cargo.name} ` +
      `(${path.basename(binary)}, Node ${process.versions.node}).\n`,
  );
}

try {
  main();
} catch (error) {
  process.stderr.write(`prepare-package: ${error.message}\n`);
  process.exitCode = 1;
}
