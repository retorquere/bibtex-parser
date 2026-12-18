# BibTeX Parser for JavaScript

BibTeX parser for JavaScript and TypeScript with LaTeX control sequence support. The Rust parser compiled to WebAssembly for use in Zotero Better BibTeX. Originally developed for Zotero Better BibTeX in JavaScript, now implemented in Rust.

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

Set `options.raw` to skip TeX conversion and sentence casing:

```js
const options = new Options()
options.raw = true
const library = parse(source, options)
```

### Unicode-to-LaTeX Conversion

`Transform` converts Unicode text to LaTeX. Choose a mode when constructing it, then use
the same `tolatex` method to convert text in any mode:

```js
import init, { Transform, biblatex } from '@retorquere/bibtex-parser'

await init()

const transform = new Transform('biblatex')
const latex = transform.tolatex('Overall Normalization of the Astrophysical → Reactions')
console.log(latex)  // Output with LaTeX control sequences

// Access mapping data directly
console.log(biblatex.base['→'])  // Output: \rightarrow
```

`Transform` accepts these `TranslationMode` values:

- `'bibtex-minimal'` – Preserve Unicode letters, marks, numbers, punctuation and the
  ASCII symbols `+`, `<`, `=`, `>`, backtick and `|`; use BibTeX mappings for other characters.
- `'biblatex-minimal'` – Preserve the same Unicode classes; use BibLaTeX mappings for other characters.
- `'minimal'` – Apply the original minimal mapping set, leaving unmapped characters as Unicode.
- `'biblatex'` – Use BibLaTeX mappings.
- `'bibtex'` – Use classic BibTeX mappings.
- `'bibtex-creator'` – Use BibTeX mappings with additional grouping for creator names.

The mode is selected in the constructor, not on each `tolatex` call. `MapOptions` can
provide package preferences and custom text, math, ASCII, or character mappings.
Explicit `ascii` and `charmap` overrides can also map characters normally preserved
by the new minimal modes. Unmapped characters pass through. The new minimal modes
preserve the original normalization of passed-through text.
Because punctuation passes through, these modes do not escape TeX-special punctuation
such as `&`, `%`, `_`, and braces unless explicitly overridden.
`TranslateOptions` supports bracing math output with `bracemath` and collecting required
package names into a supplied `Set` with `packages`. Package alternatives on base mappings
are not reported unless their package mapping is selected. Custom mapping `alt` entries
declare required packages.

Custom mapping entries can set `controlsequencespacer: true` to append an internal
NUL separator after their output. Set `preservecontrolsequencespacers: true` in
`Transform.tolatex` options to retain these markers until fragments have been joined,
then resolve them with the exported `replace_control_sequence_spacers` helper.
`HTMLConverter.tolatex` uses `controlsequencespacers: true` for the same purpose.

The `biblatex`, `bibtex`, and `minimal` exports expose their mapping tables, each with
`base` mappings and package-specific overrides. `latex2unicode` exposes reverse mappings.
The exported combining table lists letter-only names in `combining.control_words`.
Its `combining.tolatex` recipes contain `mode` and `control_sequence`; the latter is
the control word or control symbol name without its leading backslash.

For formatted title text, `HTMLConverter` handles HTML or pseudo-HTML, title casing,
case protection, quote preferences, and package hints:

```js
import { HTMLConverter } from '@retorquere/bibtex-parser'

const converter = new HTMLConverter({ mode: 'bibtex', braceProtection: true })
const result = converter.tolatex('a <i>formatted</i> title', { applyCaseProtection: true })
console.log(result.latex, result.packages)
```

Set `html: true` to accept full HTML; by default only the restricted pseudo-HTML
subset is interpreted. Malformed HTML5 nesting recovery is not supported.

Title casing preserves Greek letters, which may represent case-sensitive symbols.

Text inside `<sub>` and `<sup>` is never title-cased. In BibTeX and BibLaTeX
modes, consecutive Unicode subscript or superscript characters are grouped into
one argument; for example, `O₇₋ₓ` becomes `O{\textsubscript{7-x}}` with case
protection enabled.

For `HTMLConverter` in minimal mode, set `bibtex: true` to use BibTeX markup control
sequences while retaining minimal Unicode mappings. The default is `bibtex: false`
(BibLaTeX markup). The new minimal modes default to the markup style named by the mode.

```js
const converter = new HTMLConverter({ mode: 'minimal', bibtex: true })
```

## API Reference

The package exports the following functions and types:

- `parse(source: string, options: Options): ParsedLibrary` – Parse BibTeX with field interpretation
- `parse_verbatim(source: string, options: Options): ParsedLibrary` – Parse BibTeX without field processing
- `Transform` – Unicode-to-LaTeX converter class
  - `new Transform(mode: TranslationMode, options?: MapOptions): Transform`
  - `tolatex(text: string, options?: TranslateOptions): string` – Convert to LaTeX
- `TranslationMode` – `'minimal'`, `'bibtex-minimal'`, `'biblatex-minimal'`, `'biblatex'`, `'bibtex'`, or `'bibtex-creator'`
- `Options` – Parser configuration class
- `MapOptions` – Converter mapping options
- `TranslateOptions` – Converter translation options
- `ParsedLibrary` – Parsed result containing entries and errors
- `biblatex`, `bibtex`, `minimal` – Pre-computed Unicode-to-LaTeX mapping tables
- `combining`, `latex2unicode` – Combining-mark recipes and LaTeX-to-Unicode mappings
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
- **Rust version**: [crates.io/crates/bbt-bibtex-parser](https://crates.io/crates/bbt-bibtex-parser)
- **Used in**: [Zotero Better BibTeX](https://retorquere.github.io/zotero-better-bibtex/)

## License

MIT
