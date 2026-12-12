import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { globSync } from 'glob'
import * as yaml from 'js-yaml'

const snapshotRoot = fileURLToPath(new URL('./snapshots/sentencecase=on+guess^caseprotection=as-needed^preservequoted/', import.meta.url))
const expectedRoot = fileURLToPath(new URL('./unicode2latex-expected/', import.meta.url))

for (const snapshot of globSync('**/*.{bib,bibtex,biblatex}.yaml', { cwd: snapshotRoot, nodir: true }).sort()) {
  const library = yaml.load(readFileSync(path.join(snapshotRoot, snapshot), 'utf8'))
  if (!Array.isArray(library?.entries)) continue
  const expected = library.entries.map(entry => {
    const title = typeof entry.fields?.title === 'string' ? entry.fields.title : null
    const latex = title !== null && typeof entry.verbatim?.title === 'string' ? entry.verbatim.title : null
    return { title, minimal: latex, bibtex: latex, biblatex: latex }
  })
  if (!expected.length) continue

  const output = path.join(expectedRoot, snapshot)
  if (existsSync(output)) continue
  mkdirSync(path.dirname(output), { recursive: true })
  writeFileSync(output, yaml.dump(expected, { lineWidth: -1 }), { flag: 'wx' })
}
