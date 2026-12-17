// Developer checks. No tool installs, cargo clean or installed bridge profiles.
// The optional UI test receives only the binary Cargo built in this checkout.
'use strict';
const { spawnSync } = require('node:child_process');
const path = require('node:path');
const { parseArgs } = require('node:util');

const root = path.dirname(__dirname);
const { values } = parseArgs({
  options: {
    help: { type: 'boolean', short: 'h' },
    offline: { type: 'boolean' },
    browser: { type: 'boolean' },
    python: { type: 'boolean' },
  },
});

if (values.help) {
  console.log(`Usage: node tests/check.cjs [--offline] [--browser] [--python]

Runs rustfmt, Clippy and Rust tests (both profiles), a default native build,
the binary's self-test, and executable documentation examples. Requires
Node 20+, stable Rust with rustfmt and Clippy, and Git. Run from source.

--offline   Cargo uses its local cache only (prepare with cargo fetch --locked).
--browser   Run Playwright tests, including a disposable loopback dashboard.
            Install Playwright + Chromium first, or set CHROMIUM_EXECUTABLE.
--python    Run the tutorial tests and edit/undo exercise in a temporary project.
            Requires Python 3.10+; optionally set PYTHON to its executable.`);
  process.exit(0);
}

function run(cmd, args, { capture = false, env = process.env } = {}) {
  console.log('\n> ' + [cmd, ...args].join(' '));
  const result = spawnSync(cmd, args, {
    cwd: root, env, windowsHide: true, encoding: 'utf8',
    stdio: ['ignore', capture ? 'pipe' : 'inherit', 'inherit'],
    maxBuffer: 16 * 1024 * 1024,
  });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error(cmd + ' failed (' + (result.signal || result.status) + ')');
  }
  return result.stdout;
}

function check() {
  // Git integration tests create their own disposable repository. Don't run
  // from a hook that redirects Git commands to an existing checkout or index.
  for (const key of ['GIT_DIR', 'GIT_COMMON_DIR', 'GIT_WORK_TREE', 'GIT_INDEX_FILE', 'GIT_OBJECT_DIRECTORY']) {
    if (process.env[key] !== undefined) {
      throw new Error(key + ' is set; run from a normal terminal outside a Git hook.');
    }
  }
  const cargoFlags = ['--locked', ...(values.offline ? ['--offline'] : [])];
  run('cargo', ['fmt', '--all', '--', '--check']);
  for (const profile of ['--all-features', '--no-default-features']) {
    run('cargo', ['clippy', ...cargoFlags, '--all-targets', profile, '--', '-D', 'warnings']);
    run('cargo', ['test', ...cargoFlags, profile]);
  }

  // Cargo reports the actual output even with a custom target dir or host suffix.
  const name = 'OpenNotionBridge-Rust';
  const events = run('cargo', ['build', ...cargoFlags, '--no-default-features',
    '--bin', name, '--message-format=json-render-diagnostics'], { capture: true });
  const bin = events.trim().split(/\r?\n/).map(line => JSON.parse(line))
    .find(e => e.reason === 'compiler-artifact' && e.target.name === name && e.executable)?.executable;
  if (!bin) throw new Error('Cargo did not report the compiled bridge binary');
  run(bin, ['--self-test']);
  run(process.execPath, ['docs/check-examples.cjs', bin]);

  if (values.python) {
    const py = process.env.PYTHON || (process.platform === 'win32' ? 'python' : 'python3');
    run(py, ['-I', '-B', '-m', 'unittest', 'discover', '-s', 'docs/demo', '-v']);
    run(py, ['-I', '-B', 'docs/check-edit.py', bin]);
  } else console.log('Skipped Python tutorial (--python).');

  if (values.browser) {
    run(process.execPath, ['--test', 'tests/dashboard_review.cjs',
      'tests/dashboard_workspace.cjs', 'tests/dashboard_native.cjs', 'tests/dashboard_sessions.cjs'], {
      env: { ...process.env, DASHBOARD_FILE: path.join(root, 'native', 'dashboard.html'), BRIDGE_TEST_BIN: bin },
    });
  } else console.log('Skipped dashboard browser tests (--browser).');
  console.log('All requested checks passed.');
}

try {
  check();
} catch (error) {
  console.error('Check failed:', error.message);
  process.exitCode = 1;
}
