import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { globSync } from 'glob'
import * as yaml from 'js-yaml'

const snapshotRoot = fileURLToPath(new URL('./snapshots/sentencecase=on+guess^caseprotection=as-needed^preservequoted/', import.meta.url))
const expectedRoot = fileURLToPath(new URL('./unicode2latex-expected/', import.meta.url))
const config = yaml.load(readFileSync(new URL('./config.yaml', import.meta.url), 'utf8'))
const english = new Set(JSON.parse(readFileSync(new URL('../data/english.json', import.meta.url), 'utf8')).map(language => language.toLowerCase()))
if (!Array.isArray(config.raw) || !Array.isArray(config.language)) throw new Error('test/config.yaml must list raw and language fixtures')

for (const snapshot of globSync('**/*.{bib,bibtex,biblatex}.yaml', { cwd: snapshotRoot, nodir: true }).sort()) {
  const basename = path.basename(snapshot, '.yaml')
  if (config.raw.includes(basename)) continue
  const library = yaml.load(readFileSync(path.join(snapshotRoot, snapshot), 'utf8'))
  if (!Array.isArray(library?.entries)) continue
  const expected = library.entries
    .map(entry => {
      const title = typeof entry.fields?.title === 'string' ? entry.fields.title : null
      const latex = title !== null && typeof entry.verbatim?.title === 'string' ? entry.verbatim.title : null
      let langid = entry.verbatim?.langid || entry.verbatim?.hyphenation || ''
      if (!langid && config.language.includes(basename)) langid = entry.verbatim?.language || ''
      const titlecase = entry.mode?.title === 'title' && english.has(langid.toLowerCase())
      const expected = { title, titlecase, minimal: latex }
      if (entry.fields?.author !== undefined) {
        if (!Array.isArray(entry.fields.author) || typeof entry.verbatim?.author !== 'string') {
          throw new Error(`Invalid author in ${snapshot}`)
        }
        if (/[{}\\]/.test(entry.verbatim.author)) {
          expected.author = entry.fields.author
          expected.authors = entry.verbatim.author
        }
      }
      return expected
    })
    .filter(entry => entry.minimal?.includes('\\'))
  if (!expected.length) continue

  const output = path.join(expectedRoot, snapshot)
  if (existsSync(output)) continue
  mkdirSync(path.dirname(output), { recursive: true })
  writeFileSync(output, yaml.dump(expected, { lineWidth: -1 }), { flag: 'wx' })
}
