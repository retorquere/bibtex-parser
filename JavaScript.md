# BibTeX Parser for JavaScript

BibTeX parser for JavaScript and TypeScript with LaTeX control sequence support. The Rust parser compiled to WebAssembly for use in Zotero Better BibTeX. Originally developed for Zotero Better BibTeX in JavaScript, now implemented in Rust.

## Breaking changes

Compared with v16.0.1, the current JavaScript API includes breaking changes:

- `Transform` now takes a configuration object (`new Transform({ mode: 'biblatex' })`), and `tolatex()` returns a `{ latex, packages }` result instead of a string. The former `HTMLConverter` and its options and result types have been replaced by `Transform` and `TransformConfig`/`TransformOptions`/`TransformResult`.
- The `TranslationMode` value `'minimal'` has been replaced by `'bibtex-minimal'` and `'biblatex-minimal'`. The former `TranslateOptions` type is no longer exported.
- `Token.segmentStart` is now an optional segment descriptor rather than a boolean. `TokenType` also includes `'hashtag'`, and word tokens may include a `kind`.
- Custom `TeXChar` mappings use `textcontrolsequencespacer` and `mathcontrolsequencespacer` instead of `controlsequencespacer`.

## Installation

```bash
npm install @retorquere/bibtex-parser
```

## Usage

### Parsing BibTeX

```js
import init, { parse, Options } from '@retorquere/bibtex-parser'

await init()

const source = `
  @article{example,
    title = {A Long Title},
    year = {2024}
  }
`

const library = parse(source, new Options())

for (const entry of library.entries) {
  console.log(`${entry.key} (${entry.entry})`)
  console.log(entry.fields)
}

for (const error of library.errors) {
  console.error(error.error)
}
```

The `parse` function returns typed field values in a `ParsedLibrary`. Use `parse_verbatim` when you need raw field text without TeX rendering or field interpretation:

```js
const library = parse_verbatim(source, new Options())
```

### Options

The `Options` object controls parser behavior:

Terminal punctuation followed by whitespace starts a new title segment. The former `subSentence` and
`subSentenceCapitalization` options are no longer supported.

```js
const options = new Options()
// Apply cross-references and resolve strings
// Parse standard field types (author, date, etc.)
// Sentence-case English titles
// (these are all enabled by default)
```

### Unicode-to-LaTeX Conversion

`Transform` converts Unicode text or HTML to LaTeX:

```js
import init, { Transform, unicodeTables } from '@retorquere/bibtex-parser'

await init()

const converter = new Transform({ mode: 'biblatex' })
const result = converter.tolatex('Overall Normalization of the Astrophysical → Reactions')
console.log(result.latex, result.packages)

// Access mapping data directly
console.log(unicodeTables().unicode2latex.base['→'])  // Output: \rightarrow
```

`Transform` accepts these `TranslationMode` values:

- `'bibtex-minimal'` – Map entries marked minimal using BibTeX mappings.
- `'biblatex-minimal'` – Map entries marked minimal using BibLaTeX mappings.
- `'biblatex'` – Use BibLaTeX mappings.
- `'bibtex'` – Use classic BibTeX mappings.
- `'bibtex-creator'` – Use BibTeX mappings with additional grouping for creator names.

The mode is selected in the constructor, not on each `tolatex` call. `MapOptions` can
provide package preferences and custom text, math, ASCII, or character mappings.
Explicit `ascii` and `charmap` overrides can also map other characters. All other
characters pass through, and the final output is normalized to Unicode NFC.
`TransformOptions` supports bracing math output with `bracemath` and collecting package
names into a supplied `Set` with `packages`. The returned package list includes required
packages and, when stopgaps are used, package alternatives that could replace them. Those
alternatives are suggestions, not requirements for the emitted LaTeX; other unused
alternatives are not reported. Custom mapping `alt` entries declare required packages.
Bracing defaults to true; set `bracemath: false` to disable it.

Set `mathAlphaNum: true` in the transformer configuration to let unmapped ASCII
letters and digits remain in an active math run. The default is `false`, so these
characters return to text mode. This option never applies to creator conversion,
including `bibtex-creator` mode. Explicit math mappings are unaffected.

If a combining mark cannot be applied, the converted prefix is retained and that
mark and all following marks remain literal in the prefix's output mode.

Custom mapping entries can set `textcontrolsequencespacer: true` or
`mathcontrolsequencespacer: true` to append an internal NUL separator after output
in the corresponding mode. Set `preservecontrolsequencespacers: true` in
`Transform.tolatex` options to retain these markers until fragments have been joined,
then resolve them with the exported `replace_control_sequence_spacers` helper.
It separates output from following ASCII letters, preserves whitespace, and
does not add a space before other characters.
`controlsequencespacers: true` has the same effect.

`unicodeTables()` decodes and caches all generated mapping data from the embedded
compressed payload. Call `init()` or `initSync()` first. The returned object contains:

- `unicode2latex`: the shared Unicode-to-TeX table (`base` mappings, each with a
  `minimal` flag, and package-specific overrides). BibTeX brace output is adapted
  during `Transform` conversion; no separate BibTeX table is embedded.
- `combining`: combining-mark recipes plus `control_words` and `regex` helpers;
  `recipes` entries contain `mode` and `control_sequence` without a leading backslash.
- `stopgaps`: fallback mappings and alternative package hints.
- `latex2unicode`: reverse mappings keyed by normalized TeX spelling; each value has
  `modes` (`Shared`, `Split`, or `None`) and an optional `combining` mark.

Mapping tables now follow the unified runtime schema instead of the former static
JSON export files (`biblatex`, `bibtex`, `minimal`, `combining`, `latex2unicode`).

For formatted title text, the converter handles HTML or pseudo-HTML, title casing,
case protection, quote preferences, and package hints:

```js
const titleConverter = new Transform({ mode: 'bibtex', braceProtection: true })
const title = titleConverter.tolatex('a <i>formatted</i> title', { applyCaseProtection: true })
console.log(title.latex, title.packages)
```

Title casing is enabled by default, even when case protection is off. Set
`applyTitleCase: false` to preserve input capitalization; `applyCaseProtection`
controls inferred protection and formatting-command protection. Explicit `<nc>`
and `nocase` markup remains active either way.

Set `markup: 'none'` for plain text, `markup: 'minimal'` for restricted pseudo-HTML
(the default), or `markup: 'full'` for full HTML. `html: true` also selects full HTML
unless `markup` is specified. Malformed HTML5 nesting recovery is not supported.

Title casing preserves Greek letters, which may represent case-sensitive symbols.

Text inside `<sub>` and `<sup>` is never title-cased. In BibTeX and BibLaTeX
modes, consecutive Unicode subscript or superscript characters are grouped into
one argument; for example, `O₇₋ₓ` becomes `O{\textsubscript{7-x}}` with case
protection enabled.

For `Transform` in a minimal mode, set `bibtex` to choose BibTeX or BibLaTeX
markup control sequences independently of the Unicode mappings. The default
markup style is the one named by the mode.

```js
const converter = new Transform({ mode: 'biblatex-minimal', bibtex: true })
```

## API Reference

The package exports the following functions and types:

- `parse(source: string, options: Options): ParsedLibrary` – Parse BibTeX with field interpretation
- `parse_verbatim(source: string, options: Options): ParsedLibrary` – Parse BibTeX without field processing
- `Transform` – Unicode and HTML-to-LaTeX converter
  - `new Transform(preferences?: TransformConfig)`
  - `tolatex(text: string, options?: TransformOptions): TransformResult`
- `TranslationMode` – `'bibtex-minimal'`, `'biblatex-minimal'`, `'biblatex'`, `'bibtex'`, or `'bibtex-creator'`
- `Options` – Parser configuration class
- `MapOptions` – Converter mapping options
- `TransformOptions` – Per-conversion options
- `ParsedLibrary` – Parsed result containing entries and errors
- `unicodeTables()` – Decode and cache the generated Unicode mapping tables at runtime
- `replace_control_sequence_spacers` – Resolve retained separators between LaTeX fragments

## Features

- **Accurate**: Handles real-world BibTeX files with proper escaping and field resolution
- **LaTeX support**: Comprehensive LaTeX control sequence handling and Unicode conversion
- **Bidirectional**: Convert between Unicode and LaTeX control sequences
- **Field types**: Interprets standard field types (author, date, pages, etc.)
- **Cross-references**: Resolves strings and cross-references
- **Zero runtime dependencies**: Pure WebAssembly, no external libraries required

## Related

- **Source code and issue tracking**: [github.com/retorquere/bibtex-parser](https://github.com/retorquere/bibtex-parser)
- **JavaScript API documentation**: [retorque.re/bibtex-parser/](https://retorque.re/bibtex-parser/)
- **Unicode mapping tables**: [retorque.re/bibtex-parser/documents/Unicode.html](https://retorque.re/bibtex-parser/documents/Unicode.html)
- **Rust version**: [crates.io/crates/bbt-bibtex-parser](https://crates.io/crates/bbt-bibtex-parser)
- **Used in**: [Zotero Better BibTeX](https://retorquere.github.io/zotero-better-bibtex/)

## License

MIT
