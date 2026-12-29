/** @module @retorquere/bibtex-parser/data */
import init, { initSync, stringsJson, unabbreviationsJson } from './bibtex_data.js'

/** Inputs for asynchronous WASM initialization: a URL-like resource to fetch, bytes, or a compiled module. */
export type { InitInput } from './bibtex_data.js'
/** Inputs for synchronous WASM initialization: bytes or a compiled module; synchronous initialization cannot fetch a URL. */
export type { SyncInitInput } from './bibtex_data.js'
/** @ignore */
export type { InitOutput } from './bibtex_data.js'
/**
 * Loads and initializes the abbreviation data WebAssembly module asynchronously.
 *
 * With no argument, the browser build fetches the module's WASM file relative to this file. Pass a URL-like resource to choose another location, or pass bytes when the caller loads the binary itself. Initialize once before calling the data functions.
 */
export { init }
/**
 * Initializes the abbreviation data WebAssembly module from bytes or a compiled module without fetching it.
 * Call this before any data function; prefer {@link init} when the binary should be loaded asynchronously.
 */
export { initSync }
export default init

/** Built-in BibTeX `@string` definitions as a name-to-value map. */
export function strings(): Record<string, string> {
  return JSON.parse(stringsJson())
}

/** Journal abbreviation-to-title mappings keyed by uppercase abbreviation. */
export function unabbreviations(): Record<string, string> {
  return JSON.parse(unabbreviationsJson())
}
