use std::{
  collections::BTreeMap,
  env, fs,
  path::{Path, PathBuf},
};

/// Compact and compress the generated abbreviation maps for embedding in the data WASM module.
///
/// The JSON maps are parsed and re-serialized with sorted keys so equal data produces a stable
/// compact payload. Each output is a raw DEFLATE stream in `OUT_DIR`. Missing or malformed inputs
/// or failed writes stop the build with a message naming the affected file.
fn main() {
  let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("data crate has a workspace parent");
  let source = root.join("gen/unabbreviate");
  let strings_path = source.join("strings.json");
  let unabbreviate_path = source.join("unabbreviate.json");
  println!("cargo:rerun-if-changed={}", strings_path.display());
  println!("cargo:rerun-if-changed={}", unabbreviate_path.display());

  let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo provides OUT_DIR"));
  write_deflated(&output.join("strings.deflate"), &compact_json_map(&strings_path));
  write_deflated(&output.join("unabbreviate.deflate"), &compact_json_map(&unabbreviate_path));
}

/// Read a JSON string map, sort its keys, and serialize it without whitespace.
///
/// A missing file, invalid JSON, or values that are not strings stop the build.
fn compact_json_map(path: &Path) -> Vec<u8> {
  let source = fs::read_to_string(path).unwrap_or_else(|error| panic!("{} is required but missing or unreadable ({error}); run cargo xtask preversion", path.display()));
  let map: BTreeMap<String, String> = serde_json::from_str(&source).unwrap_or_else(|error| panic!("{} must contain a string map: {error}", path.display()));
  serde_json::to_vec(&map).expect("sorted string map serializes as JSON")
}

/// Write one raw DEFLATE stream at maximum compression.
///
/// A write failure stops the build with the destination path in the message.
fn write_deflated(path: &Path, bytes: &[u8]) {
  let compressed = miniz_oxide::deflate::compress_to_vec(bytes, 9);
  fs::write(path, compressed).unwrap_or_else(|error| panic!("failed to write {}: {error}", path.display()));
}
