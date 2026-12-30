# BibTeX Parser

A BibTeX parser with LaTeX control sequence support. Originally written in JavaScript for Zotero Better BibTeX, now ported to Rust. The Rust version is compiled to WebAssembly for use in Zotero Better BibTeX, while also being available as a standalone Rust crate.

The source code and issue tracker are on [GitHub](https://github.com/retorquere/bibtex-parser).

## Dual-Target Library

This repository contains the parser available in two forms:

- **JavaScript/TypeScript**: Available on [npm as `@retorquere/bibtex-parser`](https://www.npmjs.com/package/@retorquere/bibtex-parser). The Rust parser compiled to WebAssembly for use in [Zotero Better BibTeX](https://retorquere.github.io/zotero-better-bibtex/).
- **Rust**: Available on [crates.io as `bbt-bibtex-parser`](https://crates.io/crates/bbt-bibtex-parser) for use in Rust projects.

## Breaking changes

The current JavaScript API has breaking changes compared with v16.0.1. See the [JavaScript guide's Breaking changes section](./JavaScript.md#breaking-changes) for migration details.

## Quick Start

Choose the guide that matches your use case:

- **[JavaScript.md](./JavaScript.md)** – Installation and usage for JavaScript/TypeScript projects
- **[Rust.md](./Rust.md)** – Installation and usage for Rust projects
- **[Unicode.md](./Unicode.md)** – Generated Unicode-to-LaTeX mapping tables per LaTeX package

## API reference

The generated API pages are separate per language:

- **[JavaScript / TypeScript API](https://retorque.re/bibtex-parser/)** – TypeDoc reference for `@retorquere/bibtex-parser`
- **[Rust API](https://retorque.re/bibtex-parser/rust/)** – rustdoc reference for crate `bbt-bibtex-parser`
- **[Unicode mapping tables](https://retorque.re/bibtex-parser/documents/Unicode.html)** – Generated Unicode-to-LaTeX mappings per LaTeX package

## Updating Unicode-to-LaTeX fixtures

Run `npm run test:unicode2latex -- --snap --force` to regenerate existing fixture expectations. Redundant `biblatex` and `bibtex` overrides are removed when they match their respective fallback values.
Review the resulting changes before committing them.

`npm test` builds once before running the native and JavaScript tests. `./snap.sh` likewise builds once before updating all snapshots. Abbreviation data is regenerated during `npm version`'s preversion step and committed with the version change.

## About This Project

Originally written in JavaScript as part of Zotero Better BibTeX, the parser has been ported to Rust. The Rust version is now the canonical implementation and is compiled to WebAssembly to serve as the parser for Zotero Better BibTeX, while also being available as a standalone Rust crate for other projects.

## License

MIT
