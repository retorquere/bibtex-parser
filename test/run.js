#!/usr/bin/env node

import minimist from 'minimist'
import { globSync } from 'glob'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { before, test } from 'node:test'
import * as yaml from 'js-yaml'

const here = path.dirname(fileURLToPath(import.meta.url))
const root = path.resolve(here, '..')
const saved = path.resolve(here, 'run.yaml')
import init, { english, parse as parseSync, parseAsync, tokenize, toSentenceCase, toTitleCase } from '@retorquere/bibtex-parser'

function load(filename) {
  const data = fs.readFileSync(filename, 'utf-8')
  switch (path.extname(filename)) {
    case '.yml':
    case '.yaml':
      return yaml.load(data)
    case '.json':
      return JSON.parse(data)
    default:
      throw new Error(`Unsupported data file ${JSON.stringify(filename)}`)
  }
}

const config = {
  sentenceCase: 'on+guess',
  caseProtection: 'as-needed',
  preserveQuoted: true,
  big: true,
  ...(fs.existsSync(saved) ? load(saved) : {}),
}

function verify(value, options) {
  if (options.includes(value)) return value
  throw new Error(`${value} must be one of ${options}`)
}

const args = minimist(process.argv.slice(2))
for (const [key, value] of Object.entries(args)) {
  switch (key) {
    case '_':
      config.only = config.only || []
      config.only = [...config.only, ...value]
      break

    case 's':
    case 'sc':
    case 'sentencecase':
      config.sentenceCase = verify(value, ['off', 'on+guess', 'on'])
      break

    case 'c':
    case 'cp':
    case 'caseprotection':
      config.caseProtection = verify(value, ['as-needed', 'off', 'strict'])
      break

    case 'P':
    case 'pq':
    case 'preservequoted':
      config.preserveQuoted = true
      break

    case 'p':
    case 'no-pq':
    case 'no-preservequoted':
      config.preserveQuoted = false
      break

    case 'b':
    case 'no-big':
      config.big = false
      break

    case 'B':
    case 'big':
      config.big = true
      break

    case 'save':
    case 'snap':
    case 'force':
      break

    default:
      throw new Error(`Unexpected option ${key}`)
  }
}
if (config.only && !config.only.length) delete config.only
if (args.save) fs.writeFileSync(saved, yaml.dump(config))
console.log('running rust wasm', config)

config.tests = load(path.resolve(here, 'config.yaml'))
const unabbreviations = load(path.resolve(here, '..', 'unabbrev.json'))
const strings = fs.readFileSync(path.resolve(here, '..', 'strings.bib'), 'utf-8')
if (process.env.CI === 'true') config.tests.toobig = []

const testcases = globSync(path.resolve(here, '**', '*.{json,bib,bibtex,biblatex}'), {
  nocase: true,
  matchBase: true,
  nonull: false,
  nodir: true,
}).sort()

function normalize(value) {
  const normalized = JSON.parse(JSON.stringify(value))
  for (const entry of normalized?.entries ?? []) {
    if (Array.isArray(entry.fields?.keywords)) entry.fields.keywords.sort()
  }
  return normalized
}

function stringify(value) {
  return yaml.dump(normalize(value), { sortKeys: true })
}

const missing = Symbol('missing')

function firstDifference(actual, expected, currentPath = '$') {
  if (Object.is(actual, expected)) return undefined

  if (Array.isArray(actual) || Array.isArray(expected)) {
    if (!Array.isArray(actual) || !Array.isArray(expected)) return { path: currentPath, actual, expected }
    if (actual.length !== expected.length) {
      return { path: `${currentPath}.length`, actual: actual.length, expected: expected.length }
    }
    for (let index = 0; index < actual.length; index++) {
      const difference = firstDifference(actual[index], expected[index], `${currentPath}[${index}]`)
      if (difference) return difference
    }
    return undefined
  }

  if (actual !== null && expected !== null && typeof actual === 'object' && typeof expected === 'object') {
    const keys = new Set([...Object.keys(expected), ...Object.keys(actual)])
    for (const key of keys) {
      const hasActual = Object.hasOwn(actual, key)
      const hasExpected = Object.hasOwn(expected, key)
      const property = /^[A-Za-z_$][\w$]*$/.test(key) ? `.${key}` : `[${JSON.stringify(key)}]`
      const path = `${currentPath}${property}`
      if (!hasActual || !hasExpected) {
        return {
          path,
          actual: hasActual ? actual[key] : missing,
          expected: hasExpected ? expected[key] : missing,
        }
      }
      const difference = firstDifference(actual[key], expected[key], path)
      if (difference) return difference
    }
    return undefined
  }

  return { path: currentPath, actual, expected }
}

function preview(value) {
  if (value === missing) return '<missing>'
  const text = JSON.stringify(value)
  if (text === undefined) return String(value)
  return text.length > 240 ? `${text.slice(0, 237)}...` : text
}

function assertSnapshot(actual, expected, snapshot) {
  const difference = firstDifference(actual, expected)
  if (!difference) return
  throw new Error([
    `Snapshot mismatch in ${path.relative(root, snapshot)} at ${difference.path}`,
    `  expected: ${preview(difference.expected)}`,
    `  actual:   ${preview(difference.actual)}`,
  ].join('\n'))
}

function matchSnapshot(actual, snapshot) {
  if (!fs.existsSync(snapshot) || (args.snap && args.force)) {
    if (args.snap) {
      fs.mkdirSync(path.dirname(snapshot), { recursive: true })
      fs.writeFileSync(snapshot, stringify(actual))
      console.log(`Created snapshot: ${snapshot}`)
      return
    }
    throw new Error(`Missing snapshot: ${path.relative(root, snapshot)}`)
  }
  else {
    const expected = normalize(load(snapshot))
    assertSnapshot(normalize(actual), expected, snapshot)
  }
}

test('snapshot mismatch reports the first field path and values', () => {
  assert.throws(
    () =>
      assertSnapshot(
        { entries: [{ fields: { title: 'Actual title' } }] },
        { entries: [{ fields: { title: 'Expected title' } }] },
        path.join(here, 'example.yaml'),
      ),
    /example\.yaml at \$\.entries\[0\]\.fields\.title\n  expected: "Expected title"\n  actual:   "Actual title"/,
  )
})

test('title case preserves small words, acronyms, and markup', () => {
  assert.equal(toTitleCase('the lord of the rings'), 'The Lord of the Rings')
  assert.equal(toTitleCase('The lord of the rings'), 'The Lord of the Rings')
  assert.equal(toTitleCase('a TALE OF TWO CITIES'), 'A Tale of Two Cities')
  assert.equal(toTitleCase('a study of DNA in cells'), 'A Study of DNA in Cells')
  assert.equal(toTitleCase('The <i>lord</i> of <nc>nASA</nc>'), 'The <i>Lord</i> of <nc>nASA</nc>')
  assert.equal(toTitleCase('The start. the second part.'), 'The Start. The Second Part.')
})

let tested = 0
function skip(input) {
  if (config.n && tested > config.n) return `skipping tests after ${config.n}`
  if (config.only && !config.only.find(only => only.toLowerCase().includes(path.basename(input).toLowerCase()))) {
    return `only testing ${config.only}`
  }
  if (!config.big && config.tests.toobig.includes(path.basename(input))) return 'too big'
  return false
}

function parse(bibfile, name, snapshot, options) {
  tested += 1
  test(name, { skip: skip(bibfile) }, async () => {
    const source = fs.readFileSync(bibfile, 'utf-8')
    let result = ''
    try {
      if (options.exception) {
        await assert.rejects(parseAsync(source, {
          ...options,
          unsupported: 'throw',
        }), /unhandled control sequence \\/)
        return
      }
      else {
        result = await parseAsync(source, options)
      }
    }
    catch (error) {
      result = `${error.message ?? error}\n${error.stack ?? ''}`
    }
    matchSnapshot(result, snapshot)
  })
}

function sentenceCase(input, name, snapshot) {
  const source = fs.readFileSync(input, 'utf-8')
  const data = JSON.parse(source)
  if (!data.items) return
  test(name, () => {
    const result = data.items.map(item => toSentenceCase(item.title))
    matchSnapshot(result, snapshot)
  })
}

before(async () => {
  const wasm = fs.readFileSync(path.join(root, 'dist/bibtex_parser_bg.wasm'))
  await init({ module_or_path: wasm })
})

test('Rust tokenizer exports the requested token fields', () => {
  const tokens = tokenize('é cat.')
  assert.deepEqual(tokens[0], {
    type: 'word',
    kind: 'plain',
    text: 'é',
    shape: 'x',
    segmentStart: { type: 'title' },
  })
  assert.deepEqual(Object.keys(tokens[0]).sort(), ['kind', 'segmentStart', 'shape', 'text', 'type'])
  assert.deepEqual(tokenize('#e_f')[0], {
    type: 'hashtag',
    text: '#e',
    shape: '#x',
  })
  for (const [source, kind] of [
    ['ordinary', 'plain'],
    ['in', 'preposition'],
    ['U.S.A.', 'acronym'],
    ["don't", 'contraction'],
    ['21st', 'ordinal'],
  ]) {
    assert.equal(tokenize(source)[0].kind, kind, source)
  }
  assert.equal(tokenize('configuration-as-code')[2].kind, 'preposition')
  assert.equal(Object.hasOwn(tokens[1], 'kind'), false)
  const words = tokenize('a title: in practice. next part').filter(token => token.type === 'word')
  assert.deepEqual(words.map(({ segmentStart }) => segmentStart), [{ type: 'title' }, undefined, { type: 'punctuation', punctuation: ':' }, undefined, { type: 'punctuation', punctuation: '.' }, undefined])
  assert.equal(tokenize('one, in practice').find(token => token.text === 'in').segmentStart, undefined)
  for (const abbreviation of ['i.e.', 'e.g.']) {
    for (const separator of [' ', ', ']) {
      const tokens = tokenize(`examples ${abbreviation}${separator}in practice`)
      assert.equal(tokens.find(token => token.text === 'in').segmentStart, undefined)
    }
  }
})

test('removed colon-only sentence-casing options are rejected', () => {
  assert.throws(() => toSentenceCase('A title: A review', { subSentenceCapitalization: false }), /subSentenceCapitalization/)
  assert.throws(() => parseSync('@article{x,title={A title}}', { sentenceCase: { subSentence: false } }), /subSentence/)
})

for (const [name, parse] of [['parse', parseSync], ['parseAsync', parseAsync]]) {
  const source = String.raw`@article{unknown, note = {before \unknownmacro after}}`

  test(`unsupported ignore (${name})`, async () => {
    const result = await parse(source, { unsupported: 'ignore' })
    assert.equal(result.entries[0].fields.note, 'before after')
    assert.deepEqual(result.errors, [{
      error: String.raw`unhandled control sequence \unknownmacro`,
      input: String.raw`\unknownmacro`,
    }])
  })

  test(`unsupported tex (${name})`, async () => {
    const result = await parse(source, { unsupported: 'tex' })
    assert.equal(result.entries[0].fields.note, 'before <script>\\unknownmacro</script>after')
    assert.equal(result.errors[0].error, String.raw`unhandled control sequence \unknownmacro`)
    const defaultResult = await parse(source)
    assert.equal(defaultResult.entries[0].fields.note, String.raw`before \unknownmacroafter`)
    assert.deepEqual(defaultResult.errors, result.errors)
  })

  test(`unsupported text (${name})`, async () => {
    const result = await parse(source, { unsupported: 'text' })
    assert.equal(result.entries[0].fields.note, 'before unknownmacroafter')
    assert.equal(result.errors[0].error, String.raw`unhandled control sequence \unknownmacro`)
  })

  test(`legacy \\a aliases require direct adjacency (${name})`, async () => {
    for (const [source, expected] of [
      [String.raw`@book{x,title={\a={a}}}`, 'a\u0304'],
      [String.raw`@book{x,title={\a'{e}}}`, 'e\u0301'],
      [String.raw`@book{x,title={\a` + '`' + String.raw`{e}}}`, 'e\u0300'],
      [String.raw`@book{x,title={\'{\a}}}`, '\u0301'],
      [String.raw`@book{x,title={\a}}`, ''],
    ]) {
      const result = await parse(source, { english: [] })
      assert.equal(result.entries[0].fields.title, expected, source)
      assert.deepEqual(result.errors, [], source)
    }
  })

  for (const input of [source, String.raw`@preamble{\unknownmacro}`, String.raw`@string{unknown = {\unknownmacro}}`]) {
    test(`unsupported throw ${input} (${name})`, async () => {
      await assert.rejects(async () => parse(input, { unsupported: 'throw' }), /unhandled control sequence \\unknownmacro/)
    })
  }

  test(`unsupported rejects removed handler (${name})`, async () => {
    await assert.rejects(async () => parse(source, { unsupported: 'keep' }), TypeError)
  })
}

for (const bibfile of testcases) {
  const basename = path.basename(bibfile)
  const section = path.basename(path.dirname(bibfile))

  if (bibfile.endsWith('.json')) {
    sentenceCase(
      bibfile,
      `${section}=${basename}`,
      path.resolve(here, 'snapshots', section, basename + '.yaml'),
    )
    continue
  }

  const unabbreviate = config.tests.unabbreviate.includes(basename)
  const loadstrings = config.tests.strings.includes(basename)
  const settings = [
    `sentencecase=${config.sentenceCase}`,
    `caseprotection=${config.caseProtection}`,
    config.preserveQuoted ? 'preservequoted' : '',
  ]
    .filter(Boolean)
    .join('^')

  parse(
    bibfile,
    `${section}=${basename}`,
    path.resolve(here, 'snapshots', settings, section, basename + '.yaml'),
    {
      english: config.sentenceCase.startsWith('on') ? english : [],
      languageAsLangid: config.tests.language.includes(basename),
      sentenceCase: {
        preserveQuoted: config.preserveQuoted,
        guess: config.sentenceCase.endsWith('guess'),
      },
      caseProtection: config.caseProtection,
      unabbreviations: unabbreviate && unabbreviations,
      strings: loadstrings ? strings : undefined,
      exception: config.tests.exception.includes(basename),
      raw: config.tests.raw.includes(basename),
      verbatimFields: config.tests.mendeley.includes(basename)
        ? ['doi', 'eprint', 'files', 'pdf', 'groups', 'ids', 'url', 'verba', 'verbb', 'verbc']
        : undefined,
    },
  )
}
