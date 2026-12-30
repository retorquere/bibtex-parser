# BibTeX Parser for Rust

A library for parsing BibTeX entries with LaTeX control sequence support. This is a Rust port of the Zotero Better BibTeX JavaScript parser and is the parser used in Zotero Better BibTeX via WebAssembly. Also available as a standalone Rust crate.

## Installation

Add to your `Cargo.toml`:

```toml
[dependencies]
bbt-bibtex-parser = "14.0.5"
```

Requires Rust 1.99 or newer.

### HTML fragment parser

`bibtex_parser::html5parser` provides a standalone tokenizer, fragment parser, AST walker,
and serializer, ported from `html5parser`. Text nodes and tokens include UTF-8 byte offsets
(`byte_start`, `byte_end`) and Unicode scalar offsets (`char_start`, `char_end`). The parser
preserves the original library's lightweight recovery behavior; it is not a browser HTML tree
builder. Each tag's `open` and optional `close` contain half-open ranges including the tag
delimiters; an incomplete closing tag has no `close`. Serialization does not escape or sanitize values.
Incomplete opening tags are serialized verbatim from their original source. Tokenization does not
validate markup or return errors: it produces a token vector even for malformed or incomplete
input. Parsing interprets that vector and can return an error for an unexpected token.

```rust
use bibtex_parser::html5parser::{parse, stringify};

let nodes = parse("<b>hello</b>")?;
assert_eq!(stringify(&nodes), "<b>hello</b>");
# Ok::<(), bibtex_parser::html5parser::ParseError>(())
```

For `<nc>....</nc>`, the opening tag's byte range is `0..4`, which selects `<nc>` from the source,
and the closing tag's byte range is `8..13`, which selects `</nc>`. These are half-open ranges:
the start is included, and the end points just after the final `>`.

Set `ParseOptions { minimal_html: true, ..Default::default() }` with `parse_with_options`
to recognize only `pre`, `emphasis`, `span`, `nc`, `sc`, `i`, `b`, `sup`, `sub`,
`script`, and the internal `x-case-protected`, `x-case-pending`, and `x-smallcaps` tags.
Other markup and character references remain verbatim text. The same option is available
through `tokenize_with_options`. In the converter, `x-case-protected` and `x-case-pending` act
like `nc`, and `x-smallcaps` acts like `sc`. `script` encloses raw LaTeX; scripts are never
executed.

Title and sentence casing also use minimal HTML: unrecognized tags, including their attributes,
are treated as text rather than markup.

## Usage

### Basic Parsing

```rust
use bibtex_parser::{parse, Options};

fn main() {
    let source = "@article{example, title={A Long Title}, year={2024}}";
    let library = parse(source, Options::default());

    for entry in library.entries {
        println!("{} ({})", entry.key, entry.entry);
        println!("{:#?}", entry.fields);
    }

    for error in library.errors {
        eprintln!("{}", error.error);
    }
}
```

### Field Types

The `parse` function returns typed field values in a `ParsedLibrary`. Supported field types include:

- **Authors**: Parsed into structured author names
- **Dates**: ISO 8601 formatted
- **Pages**: Range handling (e.g., "10--20")
- **Custom fields**: Preserved with original text

Fields in verbatim mode retain literal content and whitespace without TeX interpretation.
Configured outer-brace removal still applies.

Use `parse_verbatim` when you need scanner-level field text without TeX rendering or field interpretation:

```rust
use bibtex_parser::{parse_verbatim, Options};

let library = parse_verbatim(source, Options::default());
```

### Options

Both `parse` and `parse_verbatim` accept `Options` to control behavior:

Terminal punctuation followed by whitespace starts a new title segment; the former `sub_sentence`
option is no longer supported.

```rust
use bibtex_parser::Options;

let options = Options {
    // Apply cross-references and resolve strings (enabled by default)
    // Parse standard field types (enabled by default)
    // Sentence-case English titles (enabled by default)
    ..Default::default()
};
```

### Unicode-to-LaTeX Conversion

The parser exposes the same Unicode-to-LaTeX converter:

```rust
use bibtex_parser::{Transform, TransformOptions, TransformConfig};

fn main() -> Result<(), String> {
    let converter = Transform::new(TransformConfig::default())?;
    let result = converter.tolatex("Overall Normalization → Reactions", TransformOptions::default())?;
    println!("{}", result.latex);
    // result.packages contains required packages and alternatives for used stopgaps.
    Ok(())
}
```

To accumulate packages across calls, pass the previous result's `packages` in
`TransformOptions::packages`. When a stopgap mapping is used, `packages` also
includes available package alternatives that could replace it; these are
suggestions, not requirements for the emitted LaTeX. Other unused package
alternatives are not reported. Custom mapping `alt` entries declare required
packages.

In BibTeX and BibLaTeX modes, the converter tries progressively shorter ordered
mark prefixes. For each prefix it prefers a mapping of the base and marks, then
tries a combining entry compatible with the mapped base. Remaining compatible marks
apply to the base; incompatible marks are emitted separately in their own mode with
an empty argument, and unknown marks as literal text after a space. Later compatible
marks still apply to the base.
An unmapped base follows the first resolved combining entry's mode; if no mark
resolves, the base and marks are treated as text.

`ConversionMode::BibTeXMinimal` and `ConversionMode::BibLaTeXMinimal` map only
characters marked minimal in the SSV and explicit ASCII or character-map overrides.
Other characters pass through.
The final output is always normalized to Unicode NFC.

For HTML or restricted pseudo-HTML input, `Transform` provides formatting,
case protection, title casing, configured quotation delimiters, and per-call
package suggestions:

```rust
use bibtex_parser::{Transform, TransformOptions, TransformConfig};

let converter = Transform::new(TransformConfig::default())?;
let result = converter.tolatex("<i>word</i>", TransformOptions::default())?;
assert_eq!(result.latex, r"\mkbibemph{word}");
# Ok::<(), String>(())
```

Set `markup` to `Some(Markup::None)`, `Some(Markup::Minimal)`, or `Some(Markup::Full)`
for plain text, restricted pseudo-HTML, or full HTML. The default uses restricted
pseudo-HTML; `html: true` selects full HTML when `markup` is unspecified.
`bracemath` controls math bracing for all input modes. The bespoke HTML parser is used; browser HTML5
misnested-tag recovery is not provided. Preferences select BibTeX, BibLaTeX, or minimal
Unicode mappings, character overrides, quote pairs, and inferred brace
protection. Per-call options select creator handling, case protection, title
casing, and whether to retain control sequence-spacing markers for later joining.
Title casing defaults to enabled, even when case protection is off; set
`TransformOptions::title_case` to `false` to preserve input capitalization.
Case protection controls inferred protection and formatting-command protection;
explicit `<nc>` and `nocase` markup remains active either way.
Title casing preserves Greek letters, which may represent case-sensitive symbols.

`TransformConfig::math_alpha_num` defaults to `false`: unmapped ASCII letters
and digits return to text mode. Enable it to let them remain in an active math
run. The option is ignored for creator conversion, but `<span class="math">`
enables it for all descendants in both field and creator conversion. Inside
such spans, mappings with both text and math forms prefer math, and ASCII letters
and digits can start a math run.

`TeX::textcontrolsequencespacer` and `TeX::mathcontrolsequencespacer` mark output
that may need a separator after concatenation in the corresponding mode.
`TransformOptions::control_sequence_spacers` retains the internal NUL markers;
resolve them after joining fragments with `replace_control_sequence_spacers`.
The resolver separates output from following ASCII letters, preserves
following whitespace with an empty group, and removes markers before all
other characters.

## Building from Source

If you're working with the repository, build the parser:

```sh
cargo build --release
```

### WebAssembly

The crate provides WebAssembly bindings for parsing, tokenization, and Unicode-to-LaTeX conversion. Build them from the repository root:

```sh
npm run build
```

This requires:
- Node.js and npm dependencies (from repository)
- `wasm32-unknown-unknown` Rust target
- `wasm-pack`

The private `xtask` owns the build pipeline and is not published with the parser.

## Testing

Run tests from the repository root:

```sh
cargo test
```

Native tests use fixtures in the repository checkout. These fixtures are not needed to build or use the standalone library.

For the full build and Rust and JavaScript tests, including Unicode-to-LaTeX fixtures:

```sh
cargo xtask test
```

For Rust-only tests:

```sh
cargo xtask test-rust
```

## Implementation Details

### Unicode Mapping Data

The parser and its Unicode-to-LaTeX module use `data/unicode2latex.ssv` as their shared source. The build-time generator in `build/unicode_mapping_generator.rs` produces the mappings. Cargo compiles the parser's Unicode-to-LaTeX data into the crate at build time. The generated package mapping tables are published in the [Unicode mapping page](./Unicode.md).

The generator serializes character, package, combining-recipe, stopgap, and reverse-map data in one deterministic payload. Unicode-to-TeX data is stored in a single table shared by all conversion styles; minimal membership is a flag on each entry, and BibTeX brace output is adapted by the runtime. Combining-mark and reverse-map keys are normalized, and conflicting normalized mappings fail the build.

The parser's `build.rs` normalizes shared text/math mappings and merges combining accents, then uses `postcard::to_allocvec` and `miniz_oxide::deflate::compress_to_vec` (level 9) to write `OUT_DIR/unicode_tables.deflate`. No JSON mapping artifacts are generated. Cargo reruns the build script when the configuration, generator, or shared schema changes. Building the parser requires a C compiler for the bundled SQLite used by the generator.

The embedded payload is a raw DEFLATE stream (no zlib or gzip wrapper) containing a Postcard-encoded `UnicodeTablesBlob`. Both build and runtime use the same schema from `shared/unicode_tables.rs`. Postcard encodes struct fields in declaration order, without field names. Its [wire format](https://postcard.jamesmunns.com/wire-format.html) is documented and stable since Postcard 1.0.

```rust
// Build time: serialize the shared schema, then compress.
let encoded = postcard::to_allocvec(&blob)?;
let compressed = miniz_oxide::deflate::compress_to_vec(&encoded, 9);

// Runtime: decompress, then deserialize the same schema.
let encoded = miniz_oxide::inflate::decompress_to_vec(&compressed)?;
let (blob, remaining) = postcard::take_from_bytes::<UnicodeTablesBlob>(&encoded)?;
assert!(remaining.is_empty());
```

Reverse mappings use a `MappingModes` enum: `Shared` stores one string for both modes, `Split` keeps text and math independent, and `None` denotes a combining-only entry. Combining accents supplement rather than overwrite mode values. Keys are unique and normalized before serialization. The runtime rejects trailing bytes and duplicate reverse keys; a `OnceLock` caches the decoded tables for subsequent lookups and JavaScript export.

## Features

- **Accurate**: Handles real-world BibTeX files with proper escaping and field resolution
- **LaTeX support**: Comprehensive LaTeX control sequence handling
- **Field types**: Interprets standard field types (author, date, pages, etc.)
- **Cross-references**: Resolves strings and cross-references
- **Unicode**: Bidirectional conversion between Unicode and LaTeX control sequences
- **No runtime dependencies**: Pure Rust, builds to a single binary or library

## Related

- **Source code and issue tracking**: [github.com/retorquere/bibtex-parser](https://github.com/retorquere/bibtex-parser)
- **Rust API documentation**: [retorque.re/bibtex-parser/rust/](https://retorque.re/bibtex-parser/rust/)
- **Unicode mapping tables**: [retorque.re/bibtex-parser/documents/Unicode.html](https://retorque.re/bibtex-parser/documents/Unicode.html)
- **JavaScript version**: [@retorquere/bibtex-parser on npm](https://www.npmjs.com/package/@retorquere/bibtex-parser)
- **Built for**: [Zotero Better BibTeX](https://retorquere.github.io/zotero-better-bibtex/)

## License

MIT
