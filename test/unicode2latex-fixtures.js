import assert from 'node:assert/strict'
import { readFileSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import { isDeepStrictEqual } from 'node:util'
import { fileURLToPath } from 'node:url'
import { after, before, test } from 'node:test'
import { globSync } from 'glob'
import minimist from 'minimist'
import * as yaml from 'js-yaml'

import init, { Transform } from '@retorquere/bibtex-parser'

before(async () => {
  const wasm = readFileSync(new URL(import.meta.resolve('@retorquere/bibtex-parser/bibtex_parser_bg.wasm')))
  await init({ module_or_path: wasm })
})

test('transform exposes formatting, options, and package hints', () => {
  const converter = new Transform({ mode: 'bibtex', quotes: '“”' })
  const noTitleCase = { applyTitleCase: false }
  assert.deepEqual(converter.tolatex('<i>word</i>', noTitleCase), { latex: '\\emph{word}', packages: [] })
  assert.equal(converter.tolatex('<strong>word</strong>', { ...noTitleCase, html: true }).latex, '\\textbf{word}')
  assert.equal(converter.tolatex('“ word ”', noTitleCase).latex, '\\enquote{word}')
  assert.equal(converter.tolatex('Pérez', { creator: true }).latex, "P{\\'e}rez")
  assert.equal(converter.tolatex('the lord of the rings', { applyCaseProtection: true }).latex, 'The Lord of the Rings')
  assert.equal(converter.tolatex('the lord of the rings', { applyCaseProtection: true, applyTitleCase: true }).latex, 'The Lord of the Rings')
  assert.equal(converter.tolatex('the lord of the rings', { applyCaseProtection: true, applyTitleCase: false }).latex, 'the lord of the rings')
  assert.ok(converter.tolatex('£a', { controlsequencespacers: true }).latex.includes('\0'))
  assert.deepEqual(converter.tolatex('→').packages, [])
  assert.deepEqual(converter.tolatex('plain').packages, [])
  const custom = new Transform({ mode: 'biblatex-minimal', mappings: { charmap: { '☃': { text: 'SNOW', alt: ['custom'] } } } })
  assert.deepEqual(custom.tolatex('☃'), { latex: 'SNOW', packages: ['custom'] })
  assert.throws(() => new Transform({ mode: 'unknown' }), /unknown transform mode/)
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
  const expected = Object.fromEntries(modes.map(mode => [mode, actual[mode] ?? expectedForMode(entry, mode)]))
  let changed = false
  for (const mode of modes) {
    if ((Object.hasOwn(entry, mode) || expectedForMode(entry, mode) !== expected[mode]) && entry[mode] !== expected[mode]) {
      entry[mode] = expected[mode]
      changed = true
    }
  }
  if (Object.hasOwn(entry, 'biblatex') && entry.biblatex === expectedForMode(entry, 'bibtex')) {
    delete entry.biblatex
    changed = true
  }
  if (Object.hasOwn(entry, 'bibtex') && entry.bibtex === entry.minimal) {
    delete entry.bibtex
    changed = true
  }
  return changed
}

function caseProtectionFor(entry) {
  return entry.caseprotection ?? true
}

function titleCaseFor(entry) {
  return entry.titlecase ?? true
}

function creatorToLatex(authors, converter) {
  const tolatex = text => converter.tolatex(text, { creator: true }).latex
  return authors.map(author => {
    if (author.name !== undefined) return `{${tolatex(author.name)}}`
    const family = [author.prefix, author.lastName].filter(Boolean).map(tolatex).join(' ')
    return [family, author.suffix && tolatex(author.suffix), author.firstName && tolatex(author.firstName)]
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
  assert.equal(updateModeExpectations(entry, { minimal: 'new', biblatex: 'new' }), true)
  assert.deepEqual(entry, { minimal: 'new', bibtex: 'old', biblatex: 'new' })
})

test('updating mode expectations removes redundant overrides in fallback order', () => {
  const allEqual = { minimal: 'same', bibtex: 'same', biblatex: 'same' }
  assert.equal(updateModeExpectations(allEqual, {}), true)
  assert.deepEqual(allEqual, { minimal: 'same' })
  assert.equal(updateModeExpectations(allEqual, {}), false)

  const biblatexMatchesBibtex = { minimal: 'base', bibtex: 'other', biblatex: 'other' }
  assert.equal(updateModeExpectations(biblatexMatchesBibtex, {}), true)
  assert.deepEqual(biblatexMatchesBibtex, { minimal: 'base', bibtex: 'other' })

  const bibtexMatchesMinimal = { minimal: 'base', bibtex: 'base', biblatex: 'other' }
  assert.equal(updateModeExpectations(bibtexMatchesMinimal, {}), true)
  assert.deepEqual(bibtexMatchesMinimal, { minimal: 'base', biblatex: 'other' })

  const biblatexMatchesMinimal = { minimal: 'base', bibtex: 'other', biblatex: 'base' }
  assert.equal(updateModeExpectations(biblatexMatchesMinimal, {}), false)
  assert.deepEqual(biblatexMatchesMinimal, { minimal: 'base', bibtex: 'other', biblatex: 'base' })

  const updated = { minimal: 'base', bibtex: 'old', biblatex: 'old' }
  assert.equal(updateModeExpectations(updated, { bibtex: 'base', biblatex: 'base' }), true)
  assert.deepEqual(updated, { minimal: 'base' })
})

test('minimal Unicode mapping supports both markup styles', () => {
  const source = '<i>café</i> “quote”'
  const bibtex = new Transform({ mode: 'biblatex-minimal', bibtex: true, quotes: '“”' })
  const biblatex = new Transform({ mode: 'biblatex-minimal', bibtex: false, quotes: '“”' })
  const defaultMarkup = new Transform({ mode: 'biblatex-minimal', quotes: '“”' })
  const noTitleCase = { applyTitleCase: false }
  assert.equal(bibtex.tolatex(source, noTitleCase).latex, '\\emph{café} \\enquote{quote}')
  assert.equal(biblatex.tolatex(source, noTitleCase).latex, '\\mkbibemph{café} \\mkbibquote{quote}')
  assert.equal(defaultMarkup.tolatex(source, noTitleCase).latex, biblatex.tolatex(source, noTitleCase).latex)
})

test('disabling title casing preserves case protection', () => {
  const converter = new Transform({ mode: 'bibtex', braceProtection: true })
  const title = '<span class="nocase">iPhone</span> app'
  assert.equal(converter.tolatex(title, { applyCaseProtection: true, applyTitleCase: true }).latex, '{{iPhone}} App')
  assert.equal(converter.tolatex(title, { applyCaseProtection: true, applyTitleCase: false }).latex, '{{iPhone}} app')
})

test('fixture case protection defaults on and can be disabled', () => {
  const converter = new Transform({ mode: 'bibtex', braceProtection: true })
  const title = 'iPhone'
  assert.equal(converter.tolatex(title, { applyCaseProtection: caseProtectionFor({}), applyTitleCase: false }).latex, '{{iPhone}}')
  assert.equal(converter.tolatex(title, { applyCaseProtection: caseProtectionFor({ caseprotection: false }), applyTitleCase: false }).latex, 'iPhone')
})

test('creator conversion formats parsed names in BibTeX order', () => {
  const converter = new Transform({ mode: 'bibtex' })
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
      for (const [entry, actual] of actualModes) {
        if (updateModeExpectations(entry, actual)) changed = true
      }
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
        creatorConverter ??= new Transform({ mode: 'bibtex' })
        const actual = creatorToLatex(entry.author, creatorConverter)
        if (args.snap && args.force) {
          if (entry.authors !== actual) {
            entry.authors = actual
            changed = true
          }
        }
        else {
          assert.equal(actual.normalize('NFC'), entry.authors.normalize('NFC'), expectedPath)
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
    }
    const inputKey = JSON.stringify([input.title, input.titlecase, input.caseprotection])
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
    for (const mode of modes) {
      const match = expectedForMode(entry, mode)
      assert.equal(typeof match, 'string', `Expected a ${mode} string in ${expectedPath} at entry ${index}`)
      cases++
      test(`${fixture}: ${index} (${mode})`, () => {
        // Existing fixture labels use "minimal" for the BibTeX minimal conversion mode.
        const conversionMode = mode === 'minimal' ? 'bibtex-minimal' : mode
        if (!converters.has(mode)) converters.set(mode, new Transform({ mode: conversionMode, braceProtection: true }))
        const converter = converters.get(mode)
        const actual = converter.tolatex(entry.title, { applyCaseProtection: caseProtectionFor(entry), applyTitleCase: titleCaseFor(entry) }).latex
        if (args.snap && args.force) {
          if (!actualModes.has(entry)) actualModes.set(entry, {})
          actualModes.get(entry)[mode] = actual
          if (actual !== match) changed = true
        }
        else {
          assert.equal(actual.normalize('NFC'), match.normalize('NFC'), expectedPath)
        }
      })
    }
  }
}

test('fixtures provide title conversion cases', () => {
  assert.ok(cases > 0, 'no Unicode titles with LaTeX matches found')
})
