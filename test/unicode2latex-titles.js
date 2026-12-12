import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { before, test } from 'node:test'
import { globSync } from 'glob'
import * as yaml from 'js-yaml'

const moduleURL = process.env.BIBTEX_PARSER_MODULE
  ? pathToFileURL(path.resolve(process.env.BIBTEX_PARSER_MODULE)).href
  : import.meta.resolve('@retorquere/bibtex-parser')
const { default: init, HTMLConverter } = await import(moduleURL)

before(async () => {
  await init({ module_or_path: readFileSync(new URL('bibtex_parser_bg.wasm', moduleURL)) })
})

test('HTML converter exposes formatting, options, and package hints', () => {
  const converter = new HTMLConverter({ mode: 'bibtex', quotes: '“”' })
  assert.deepEqual(converter.tolatex('<i>word</i>'), { latex: '\\emph{word}', raw: false, packages: [] })
  assert.equal(converter.tolatex('<strong>word</strong>', { html: true }).latex, '\\textbf{word}')
  assert.equal(converter.tolatex('“ word ”').latex, '\\enquote{word}')
  assert.equal(converter.tolatex('Pérez', { creator: true }).latex, "P{\\'e}rez")
  assert.equal(converter.tolatex('the lord of the rings', { applyCaseProtection: true }).latex, 'the Lord of the Rings')
  assert.equal(converter.tolatex('the lord of the rings', { applyCaseProtection: true, applyTitleCase: false }).latex, 'the lord of the rings')
  assert.ok(converter.tolatex('£a', { commandspacers: true }).latex.includes('\0'))
  assert.deepEqual(converter.tolatex('→').packages, ['textcomp'])
  assert.deepEqual(converter.tolatex('plain').packages, [])
  const custom = new HTMLConverter({ mode: 'minimal', mappings: { charmap: { '☃': { text: 'SNOW', alt: ['custom'] } } } })
  assert.deepEqual(custom.tolatex('☃'), { latex: 'SNOW', raw: false, packages: ['custom'] })
  assert.throws(() => new HTMLConverter({ mode: 'unknown' }), /unknown HTML converter mode/)
})

// Initialization copies parser titles into independent fixtures without overwriting existing files.
const expectedRoot = fileURLToPath(new URL('./unicode2latex-expected/', import.meta.url))
const fixtures = globSync('**/*.{bib,bibtex,biblatex}.yaml', { cwd: expectedRoot, nodir: true }).sort()
const modes = ['minimal', 'bibtex', 'biblatex']
const converters = new Map()
let cases = 0

for (const fixture of fixtures) {
  const expectedPath = path.join(expectedRoot, fixture)
  const expected = yaml.load(readFileSync(expectedPath, 'utf8'))
  assert.ok(Array.isArray(expected), `Expected an array in ${expectedPath}`)

  for (const [index, entry] of expected.entries()) {
    assert.ok(entry && typeof entry === 'object', `Expected an object in ${expectedPath} at entry ${index}`)
    if (entry.title === null) {
      for (const mode of modes) {
        assert.equal(entry[mode], null, `Entry without a title must have a null ${mode} match in ${expectedPath}`)
      }
      continue
    }
    assert.equal(typeof entry.title, 'string', `Expected a title string in ${expectedPath} at entry ${index}`)
    for (const mode of modes) {
      if (entry[mode] === null) {
        test(`${fixture}: ${index} (${mode})`, { skip: `no initial LaTeX match in ${expectedPath}` }, () => {})
        continue
      }
      assert.equal(typeof entry[mode], 'string', `Expected a ${mode} string in ${expectedPath} at entry ${index}`)
      cases++
      test(`${fixture}: ${index} (${mode})`, () => {
        if (!converters.has(mode)) converters.set(mode, new HTMLConverter({ mode, braceProtection: true }))
        const converter = converters.get(mode)
        const actual = converter.tolatex(entry.title, { applyCaseProtection: true }).latex
        assert.equal(actual, entry[mode], expectedPath)
      })
    }
  }
}

test('fixtures provide title conversion cases', () => {
  assert.ok(cases > 0, 'no Unicode titles with LaTeX matches found')
})
