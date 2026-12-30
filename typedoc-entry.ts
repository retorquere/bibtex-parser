// TypeDoc copies relative Markdown links as raw media files unless the target is
// registered as a document. The `@module` file comment is required for TypeDoc to
// read `@document` tags from this entry point; each tag renders one of the guides
// as an HTML page and makes the README's relative links resolve to it.
/**
 * @module
 * @document JavaScript.md
 * @document Rust.md
 * @document Unicode.md
 */
export * from './dist/index.js'
