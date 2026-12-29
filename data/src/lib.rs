//! Minimal WebAssembly module that delivers the generated abbreviation maps.

#[cfg(target_arch = "wasm32")]
mod wasm {
  use wasm_bindgen::prelude::*;

  const STRINGS_DEFLATED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/strings.deflate"));
  const UNABBREVIATE_DEFLATED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/unabbreviate.deflate"));

  /// Decompress one raw DEFLATE payload and decode it as UTF-8.
  ///
  /// Return a JavaScript error naming the payload when decompression or decoding fails.
  fn decompress(compressed: &[u8], name: &str) -> Result<String, JsValue> {
    let bytes = miniz_oxide::inflate::decompress_to_vec(compressed).map_err(|error| JsValue::from_str(&format!("{name} data is not valid DEFLATE: {error}")))?;
    String::from_utf8(bytes).map_err(|error| JsValue::from_str(&format!("{name} data is not valid UTF-8: {error}")))
  }

  /// Return the built-in BibTeX `@string` definitions as compact JSON text.
  #[wasm_bindgen(js_name = stringsJson)]
  pub fn strings_json() -> Result<String, JsValue> {
    decompress(STRINGS_DEFLATED, "strings")
  }

  /// Return the journal abbreviation-to-title map as compact JSON text.
  #[wasm_bindgen(js_name = unabbreviationsJson)]
  pub fn unabbreviations_json() -> Result<String, JsValue> {
    decompress(UNABBREVIATE_DEFLATED, "unabbreviations")
  }
}
