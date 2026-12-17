import assert from 'node:assert/strict'
import { readFileSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import { isDeepStrictEqual } from 'node:util'
import { fileURLToPath } from 'node:url'
import { after, before, test } from 'node:test'
import { globSync } from 'glob'
import minimist from 'minimist'
import * as yaml from 'js-yaml'

import init, { HTMLConverter, Transform } from '@retorquere/bibtex-parser'

before(async () => {
  const wasm = readFileSync(new URL(import.meta.resolve('@retorquere/bibtex-parser/bibtex_parser_bg.wasm')))
  await init({ module_or_path: wasm })
})

test('HTML converter exposes formatting, options, and package hints', () => {
  const converter = new HTMLConverter({ mode: 'bibtex', quotes: '“”' })
  assert.deepEqual(converter.tolatex('<i>word</i>'), { latex: '\\emph{word}', raw: false, packages: [] })
  assert.equal(converter.tolatex('<strong>word</strong>', { html: true }).latex, '\\textbf{word}')
  assert.equal(converter.tolatex('“ word ”').latex, '\\enquote{word}')
  assert.equal(converter.tolatex('Pérez', { creator: true }).latex, "P{\\'e}rez")
  assert.equal(converter.tolatex('the lord of the rings', { applyCaseProtection: true }).latex, 'The Lord of the Rings')
  assert.equal(converter.tolatex('the lord of the rings', { applyCaseProtection: true, applyTitleCase: true }).latex, 'The Lord of the Rings')
  assert.equal(converter.tolatex('the lord of the rings', { applyCaseProtection: true, applyTitleCase: false }).latex, 'the lord of the rings')
  assert.ok(converter.tolatex('£a', { controlsequencespacers: true }).latex.includes('\0'))
  assert.deepEqual(converter.tolatex('→').packages, ['textcomp'])
  assert.deepEqual(converter.tolatex('plain').packages, [])
  const custom = new HTMLConverter({ mode: 'minimal', mappings: { charmap: { '☃': { text: 'SNOW', alt: ['custom'] } } } })
  assert.deepEqual(custom.tolatex('☃'), { latex: 'SNOW', raw: false, packages: ['custom'] })
  assert.throws(() => new HTMLConverter({ mode: 'unknown' }), /unknown HTML converter mode/)
})

// Initialization copies parser data into independent fixtures without overwriting existing files.
const expectedRoot = fileURLToPath(new URL('./unicode2latex-expected/', import.meta.url))
const fixtures = globSync('**/*.{bib,bibtex,biblatex}.yaml', { cwd: expectedRoot, nodir: true }).sort()
const modes = ['minimal', 'bibtex', 'biblatex']
const args = minimist(process.argv.slice(2))
const converters = new Map()
const seenInputs = new Map()
let creatorConverter
let cases = 0

function expectedForMode(entry, mode) {
  return entry[mode] ?? (mode === 'biblatex' ? entry.bibtex : undefined) ?? entry.minimal
}

function updateModeExpectations(entry, actual) {
  if (entry.transform) {
    Object.assign(entry, actual)
    return
  }
  const expected = Object.fromEntries(modes.map(mode => [mode, actual[mode] ?? expectedForMode(entry, mode)]))
  for (const mode of modes) {
    if (Object.hasOwn(entry, mode) || expectedForMode(entry, mode) !== expected[mode]) entry[mode] = expected[mode]
  }
}

function caseProtectionFor(entry) {
  return entry.caseprotection ?? true
}

function titleCaseFor(entry) {
  return entry.titlecase ?? true
}

function creatorToLatex(authors, converter) {
  return authors.map(author => {
    if (author.name !== undefined) return `{${converter.tolatex(author.name)}}`
    const family = [author.prefix, author.lastName].filter(Boolean).map(part => converter.tolatex(part)).join(' ')
    return [family, author.suffix && converter.tolatex(author.suffix), author.firstName && converter.tolatex(author.firstName)]
      .filter(Boolean).join(', ')
  }).join(' and ')
}

test('mode expectations fall back from biblatex to bibtex to minimal', () => {
  const entry = { minimal: 'base', bibtex: 'override', biblatex: 'biblatex override' }
  assert.equal(expectedForMode(entry, 'minimal'), 'base')
  assert.equal(expectedForMode(entry, 'bibtex'), 'override')
  assert.equal(expectedForMode(entry, 'biblatex'), 'biblatex override')
  assert.equal(expectedForMode({ minimal: 'base', bibtex: 'override' }, 'biblatex'), 'override')
  assert.equal(expectedForMode({ minimal: 'base', biblatex: 'override' }, 'bibtex'), 'base')
  assert.equal(expectedForMode({ minimal: 'base' }, 'bibtex'), 'base')
  assert.equal(expectedForMode({ minimal: 'base' }, 'biblatex'), 'base')
})

test('updating mode expectations preserves fallback and unselected modes', () => {
  const entry = { minimal: 'old' }
  updateModeExpectations(entry, { minimal: 'new', biblatex: 'new' })
  assert.deepEqual(entry, { minimal: 'new', bibtex: 'old', biblatex: 'new' })
})

test('minimal Unicode mapping supports both markup styles', () => {
  const source = '<i>café</i> “quote”'
  const bibtex = new HTMLConverter({ mode: 'minimal', bibtex: true, quotes: '“”' })
  const biblatex = new HTMLConverter({ mode: 'minimal', bibtex: false, quotes: '“”' })
  const defaultMarkup = new HTMLConverter({ mode: 'minimal', quotes: '“”' })
  assert.equal(bibtex.tolatex(source).latex, '\\emph{café} \\enquote{quote}')
  assert.equal(biblatex.tolatex(source).latex, '\\mkbibemph{café} \\mkbibquote{quote}')
  assert.equal(defaultMarkup.tolatex(source).latex, biblatex.tolatex(source).latex)
})

test('disabling title casing preserves case protection', () => {
  const converter = new HTMLConverter({ mode: 'bibtex', braceProtection: true })
  const title = '<span class="nocase">iPhone</span> app'
  assert.equal(converter.tolatex(title, { applyCaseProtection: true, applyTitleCase: true }).latex, '{{iPhone}} App')
  assert.equal(converter.tolatex(title, { applyCaseProtection: true, applyTitleCase: false }).latex, '{{iPhone}} app')
})

test('fixture case protection defaults on and can be disabled', () => {
  const converter = new HTMLConverter({ mode: 'bibtex', braceProtection: true })
  const title = 'iPhone'
  assert.equal(converter.tolatex(title, { applyCaseProtection: caseProtectionFor({}) }).latex, '{{iPhone}}')
  assert.equal(converter.tolatex(title, { applyCaseProtection: caseProtectionFor({ caseprotection: false }) }).latex, 'iPhone')
})

test('creator conversion formats parsed names in BibTeX order', () => {
  const converter = new Transform('bibtex-creator')
  assert.equal(creatorToLatex([
    { firstName: 'Mario', lastName: 'Bunge' },
    { firstName: 'José', prefix: 'de', lastName: 'Silva', suffix: 'Jr.' },
    { name: 'Research Institute' },
  ], converter), "Bunge, Mario and de Silva, Jr., Jos{\\'e} and {Research Institute}")
})

for (const fixture of fixtures) {
  const expectedPath = path.join(expectedRoot, fixture)
  const expected = yaml.load(readFileSync(expectedPath, 'utf8'))
  assert.ok(Array.isArray(expected), `Expected an array in ${expectedPath}`)
  const actualModes = new Map()
  let changed = false

  if (args.snap && args.force) {
    after(() => {
      for (const [entry, actual] of actualModes) updateModeExpectations(entry, actual)
      if (changed) {
        writeFileSync(expectedPath, yaml.dump(expected, { lineWidth: -1 }))
        console.log(`Created snapshot: ${expectedPath}`)
      }
    })
  }

  for (const [index, entry] of expected.entries()) {
    assert.ok(entry && typeof entry === 'object', `Expected an object in ${expectedPath} at entry ${index}`)
    assert.ok(!Object.hasOwn(entry, 'titlecase') || typeof entry.titlecase === 'boolean', `Expected a titlecase boolean in ${expectedPath} at entry ${index}`)
    assert.ok(!Object.hasOwn(entry, 'caseprotection') || typeof entry.caseprotection === 'boolean', `Expected a caseprotection boolean in ${expectedPath} at entry ${index}`)
    if (Object.hasOwn(entry, 'author')) {
      assert.ok(Array.isArray(entry.author), `Expected an author array in ${expectedPath} at entry ${index}`)
      assert.equal(typeof entry.authors, 'string', `Expected an authors string in ${expectedPath} at entry ${index}`)
      for (const author of entry.author) {
        assert.ok(author && typeof author === 'object' && !Array.isArray(author), `Expected an author object in ${expectedPath} at entry ${index}`)
        assert.ok(typeof author.name === 'string' || typeof author.lastName === 'string', `Expected an author name in ${expectedPath} at entry ${index}`)
        for (const part of ['name', 'prefix', 'lastName', 'suffix', 'firstName']) {
          assert.ok(author[part] === undefined || typeof author[part] === 'string', `Expected ${part} to be a string in ${expectedPath} at entry ${index}`)
        }
      }
      test(`${fixture}: ${index} (bibtex-creator)`, () => {
        creatorConverter ??= new Transform('bibtex-creator')
        const actual = creatorToLatex(entry.author, creatorConverter)
        if (args.snap && args.force) {
          if (entry.authors !== actual) {
            entry.authors = actual
            changed = true
          }
        }
        else {
          assert.equal(actual, entry.authors, expectedPath)
        }
      })
    }
    else {
      assert.ok(!Object.hasOwn(entry, 'authors'), `Authors without author in ${expectedPath} at entry ${index}`)
    }
    if (entry.title === undefined) {
      assert.ok(Object.hasOwn(entry, 'author'), `Expected a title or author in ${expectedPath} at entry ${index}`)
      continue
    }
    assert.ok(Object.hasOwn(entry, 'minimal'), `Missing minimal match in ${expectedPath} at entry ${index}`)
    assert.equal(typeof entry.title, 'string', `Expected a title string in ${expectedPath} at entry ${index}`)
    // --
    const input = {
      title: entry.title,
      author: entry.author ?? null,
      titlecase: titleCaseFor(entry),
      caseprotection: caseProtectionFor(entry),
      transform: !!entry.transform,
      mappings: entry.mappings ?? null,
    }
    const inputKey = JSON.stringify([input.title, input.titlecase, input.caseprotection, input.transform, input.mappings])
    const priorInputs = seenInputs.get(inputKey) ?? []
    const firstOccurrence = priorInputs.find(prior => isDeepStrictEqual(prior.author, input.author))
    if (firstOccurrence) {
      test(`${fixture}: ${index} (duplicate input; first seen at ${firstOccurrence.fixture}: ${firstOccurrence.index})`, () => {
        assert.fail(`Duplicate fixture input: ${JSON.stringify(input)}`)
      })
    }
    else {
      priorInputs.push({ author: input.author, fixture, index })
      seenInputs.set(inputKey, priorInputs)
    }
    // --
    const entryModes = entry.transform ? modes.filter(mode => Object.hasOwn(entry, mode)) : modes
    for (const mode of entryModes) {
      const match = entry.transform ? entry[mode] : expectedForMode(entry, mode)
      assert.equal(typeof match, 'string', `Expected a ${mode} string in ${expectedPath} at entry ${index}`)
      cases++
      test(`${fixture}: ${index} (${mode})`, () => {
        const conversionMode = mode === 'minimal' ? 'bibtex-minimal' : mode
        let actual
        if (entry.transform) {
          const converter = new Transform(conversionMode, entry.mappings)
          const packages = new Set()
          actual = converter.tolatex(entry.title, { packages })
          if (entry.packages?.[mode]) assert.deepEqual([...packages], entry.packages[mode])
        }
        else {
          if (!converters.has(mode)) converters.set(mode, new HTMLConverter({ mode: conversionMode, braceProtection: true }))
          const converter = converters.get(mode)
          actual = converter.tolatex(entry.title, { applyCaseProtection: caseProtectionFor(entry), applyTitleCase: titleCaseFor(entry) }).latex
        }
        if (args.snap && args.force) {
          if (!actualModes.has(entry)) actualModes.set(entry, {})
          actualModes.get(entry)[mode] = actual
          if (actual !== match) changed = true
        }
        else {
          assert.equal(actual, match, expectedPath)
        }
      })
    }
  }
}

test('fixtures provide title conversion cases', () => {
  assert.ok(cases > 0, 'no Unicode titles with LaTeX matches found')
})
