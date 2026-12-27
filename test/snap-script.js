import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { test } from 'node:test'

const script = fileURLToPath(new URL('../snap.sh', import.meta.url))

for (const failure of ['none', 'worker', 'build']) {
  test(`snapshot orchestration: ${failure}`, () => {
    const root = mkdtempSync(path.join(tmpdir(), 'bibtex-snap-'))
    try {
      mkdirSync(path.join(root, 'bin'))
      mkdirSync(path.join(root, 'test'))
      const log = path.join(root, 'log')
      const executable = (filename, contents) => writeFileSync(path.join(root, filename), `#!/bin/bash\nset -e\n${contents}\n`, { mode: 0o755 })
      executable('bin/npm', 'echo build >> "$LOG"\nif [[ "$FAIL" == build ]]; then exit 1; fi\ntouch "$BUILT"')
      executable('bin/node', 'test -f "$BUILT"\necho unicode >> "$LOG"')
      executable('test/run.js', 'test -f "$BUILT"\necho parser >> "$LOG"\nif [[ "$FAIL" == worker && "$2" == on && "$4" == off && "$5" == -p ]]; then exit 1; fi')

      const env = { ...process.env, PATH: `${path.join(root, 'bin')}:${process.env.PATH}`, LOG: log, BUILT: path.join(root, 'built'), FAIL: failure }
      const result = spawnSync('bash', [script], { cwd: root, env, encoding: 'utf8' })
      assert.equal(result.status, failure === 'none' ? 0 : 1, result.stderr)
      const events = readFileSync(log, 'utf8').trim().split('\n')
      assert.equal(events[0], 'build')
      assert.equal(events.filter(event => event === 'build').length, 1)
      assert.equal(events.filter(event => event === 'parser').length, failure === 'build' ? 0 : 18)
      if (failure !== 'build') assert.equal(events.at(-1), 'unicode')
    } finally {
      rmSync(root, { recursive: true, force: true })
    }
  })
}
