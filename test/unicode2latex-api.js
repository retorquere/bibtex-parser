import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { before, test } from 'node:test'

import init, { Transform, replace_control_sequence_spacers, unicodeTables } from '@retorquere/bibtex-parser'

before(async () => {
  const wasm = readFileSync(new URL(import.meta.resolve('@retorquere/bibtex-parser/bibtex_parser_bg.wasm')))
  await init({ module_or_path: wasm })
})

test('runtime mapping tables are available', () => {
  const tables = unicodeTables()
  assert.strictEqual(tables, unicodeTables())
  assert.ok(Object.keys(tables.unicode2latex.base).length > 0)
  assert.ok(tables.unicode2latex.base['£'])
  assert.ok(tables.combining.control_words.includes('acute'))
  assert.deepEqual(tables.combining.recipes['\u0301'], { mode: 'text', control_sequence: "'" })
  assert.deepEqual(tables.combining.recipes['\u0305'], { mode: 'math', control_sequence: 'overline' })
  assert.ok(Object.keys(tables.stopgaps).length > 0)
  assert.ok(Object.keys(tables.latex2unicode).length > 0)
})

test('all translation modes use Transform', () => {
  const plain = { markup: 'none', bracemath: false }
  assert.equal(new Transform({ mode: 'biblatex-minimal' }).tolatex('ñ', plain).latex, 'ñ')
  assert.equal(new Transform({ mode: 'bibtex-minimal' }).tolatex('{', plain).latex, '\\textbraceleft')
  assert.equal(new Transform({ mode: 'biblatex-minimal' }).tolatex('{', plain).latex, '\\{')
  assert.equal(new Transform({ mode: 'biblatex' }).tolatex('2 > 1', plain).latex, '2 $>$ 1')
  assert.equal(new Transform({ mode: 'bibtex' }).tolatex('Pető', plain).latex, 'Pet\\H o')
  assert.equal(new Transform({ mode: 'bibtex-creator' }).tolatex('Pérez}', plain).latex, "P{\\'e}rez{\\textbraceright}")
  assert.throws(() => new Transform({ mode: 'minimal' }), /unknown transform mode/)
  assert.throws(() => new Transform({ mode: 'unknown' }))
})

test('custom maps, math bracing, and package hints are preserved', () => {
  const custom = new Transform({ mode: 'biblatex-minimal', mappings: { charmap: { '☃': { text: 'SNOW' } } } })
  assert.equal(custom.tolatex('☃').latex, 'SNOW')

  const packages = new Set(['already-present'])
  const converter = new Transform({ mode: 'biblatex' })
  assert.equal(converter.tolatex('→', { markup: 'none', bracemath: true, packages }).latex, '{$\\rightarrow$}')
  assert.deepEqual([...packages], ['already-present'])
})

test('package hints accumulate in the supplied set across calls', () => {
  const options = { charmap: {
    x: { text: 'A', alt: ['package-a'] },
    y: { text: 'B', alt: ['package-b'] },
  } }
  const converter = new Transform({ mode: 'biblatex-minimal', mappings: options })
  const packages = new Set(['existing'])
  assert.equal(converter.tolatex('xx', { packages, applyTitleCase: false }).latex, 'AA')
  assert.equal(converter.tolatex('y', { packages, applyTitleCase: false }).latex, 'B')
  assert.deepEqual([...packages], ['existing', 'package-a', 'package-b'])
  const separate = new Set()
  assert.equal(converter.tolatex('y', { packages: separate, applyTitleCase: false }).latex, 'B')
  assert.deepEqual([...separate], ['package-b'])
})

test('stopgap alternatives are deduplicated and returned in every markup mode', () => {
  const converter = new Transform({ mode: 'biblatex' })
  const packages = new Set(['existing'])
  for (const markup of ['none', 'minimal', 'full']) {
    const result = converter.tolatex('Α━Α', { markup, packages, applyTitleCase: false })
    assert.deepEqual(result.packages, ['unicode-math', 'pmboxdraw'])
  }
  assert.deepEqual([...packages], ['existing', 'unicode-math', 'pmboxdraw'])
})

test('control sequence spacer helper follows ordered TeX-safe replacements', () => {
  assert.equal(replace_control_sequence_spacers('\\S\0 next\0, x\0y\0'), '\\S{} next, x y')
  assert.equal(replace_control_sequence_spacers('\0\0 '), '{} ')
})

test('custom control sequence spacers can be retained across the WASM boundary', () => {
  const converter = new Transform({ mode: 'biblatex-minimal', mathAlphaNum: true, mappings: {
    charmap: {
      '☃': { text: '\\snow{}', math: '\\snow{}', textcontrolsequencespacer: true, mathcontrolsequencespacer: true },
      '☀': { math: '+' },
    },
  } })
  assert.equal(converter.tolatex('☃a', { markup: 'none' }).latex, '\\snow{} a')
  const pending = converter.tolatex('☃a', { markup: 'none', preservecontrolsequencespacers: true }).latex
  assert.equal(pending, '\\snow{}\0a')
  assert.equal(replace_control_sequence_spacers(pending), '\\snow{} a')
  assert.equal(converter.tolatex('☀☃a', { markup: 'none', bracemath: false }).latex, '$+\\snow{} a$')
})

test('math bracing and package accumulation work in every markup mode', () => {
  const converter = new Transform({ mode: 'biblatex-minimal', mappings: {
    charmap: { '☃': { math: '\\snow', alt: ['snow-package'] } },
  } })
  const packages = new Set(['existing'])
  for (const markup of ['none', 'minimal', 'full']) {
    assert.equal(converter.tolatex('☃', { markup, bracemath: true, packages }).latex, '{$\\snow$}')
    assert.equal(converter.tolatex('☃', { markup, bracemath: false, packages }).latex, '$\\snow$')
  }
  assert.deepEqual([...packages], ['existing', 'snow-package'])
  assert.throws(() => converter.tolatex('☃', { markup: 'unknown' }), /unknown markup mode/)
})

test('math extension is opt-in and never applies to creators', () => {
  for (const mode of ['biblatex', 'bibtex-creator']) {
    for (const mathAlphaNum of [undefined, false, true]) {
      const converter = new Transform({ mode, mathAlphaNum })
      for (const markup of ['none', 'minimal', 'full']) {
        for (const creator of [false, true]) {
          const result = converter.tolatex('⟨001\u0305⟩', { markup, creator, bracemath: false, applyTitleCase: false })
          assert.equal(result.latex, mathAlphaNum && !creator && mode !== 'bibtex-creator' ? '$\\langle 00\\overline 1\\rangle$' : '$\\langle$00$\\overline 1\\rangle$')
        }
      }
    }
  }
})

test('output is NFC in every conversion and markup mode', () => {
  for (const mode of ['bibtex-minimal', 'biblatex-minimal', 'bibtex', 'biblatex', 'bibtex-creator']) {
    const converter = new Transform({ mode, mappings: { charmap: { '☃': { text: 'u\u0308' } } } })
    for (const markup of ['none', 'minimal', 'full']) {
      assert.equal(converter.tolatex('☃', { markup }).latex, 'ü')
    }
  }
})
