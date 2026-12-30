use serde::{Deserialize, Serialize};
use std::{
  collections::BTreeMap,
  env, fs,
  path::{Path, PathBuf},
};

#[path = "shared/canonical_order.rs"]
mod canonical_order;
#[path = "shared/combining_mode.rs"]
mod combining_mode;
#[path = "build/crossref.rs"]
mod crossref_generator;
#[path = "shared/tex_mapping_key.rs"]
mod tex_mapping_key;
#[path = "build/unicode_mapping_generator.rs"]
mod unicode_mapping_generator;
#[path = "shared/unicode_tables.rs"]
mod unicode_tables;

/// Regenerate build-time data and write the files that the crate embeds.
///
/// Cargo supplies the manifest and output directories. Missing required inputs,
/// invalid source data, or failed writes stop the build with an error.
fn main() {
  let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo provides CARGO_MANIFEST_DIR"));

  // Track build script modules to ensure rebuild when they change
  println!("cargo:rerun-if-changed={}/build/crossref.rs", manifest.display());
  println!("cargo:rerun-if-changed={}/build/unicode_mapping_generator.rs", manifest.display());
  println!("cargo:rerun-if-changed={}/shared/canonical_order.rs", manifest.display());

  // Track shared schema to ensure rebuild when the serialization format changes
  println!("cargo:rerun-if-changed={}/shared/unicode_tables.rs", manifest.display());
  println!("cargo:rerun-if-changed={}/shared/tex_mapping_key.rs", manifest.display());
  println!("cargo:rerun-if-changed={}/shared/combining_mode.rs", manifest.display());

  crossref_generator::generate(&manifest).expect("cross-reference data generation succeeds");
  generate_parser_data(&manifest);
  let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo provides OUT_DIR"));
  let unicode_blob = unicode_mapping_generator::load(&manifest, &output).expect("Unicode mappings generate from the shared configuration");

  // Generate the site page only in a Git checkout, not when building a
  // published crate archive where the source tree should stay read-only.
  if manifest.join(".git").exists() {
    unicode_mapping_generator::write_markdown(&manifest.join("Unicode.md"), &unicode_blob).expect("Unicode mapping page is writable");
  }
}

#[derive(Deserialize, Serialize)]
struct CrossReferenceDataSource {
  allowed: BTreeMap<String, Vec<String>>,
  #[serde(rename = "noCrossRef")]
  no_cross_ref: Vec<String>,
}

type CrossReferenceMapSource = BTreeMap<String, BTreeMap<String, BTreeMap<String, String>>>;

#[derive(Serialize)]
struct ParserDataSource {
  cross_reference_data: CrossReferenceDataSource,
  cross_reference_map: CrossReferenceMapSource,
  default_english: Vec<String>,
}

/// Read generated cross-reference and English data, then write one compressed artifact.
///
/// The JSON files must exist and match their expected shapes. Read, decode,
/// encode, and write failures stop the build with a message naming the failure.
fn generate_parser_data(manifest: &Path) {
  let gen_dir = manifest.join("gen/crossref");
  let fields_path = gen_dir.join("fields.json");
  let crossref_path = gen_dir.join("crossref.json");
  let english_path = manifest.join("data/english.json");
  // Watch the entire data folder for any source file changes
  println!("cargo:rerun-if-changed={}/data", manifest.display());
  let parser_data = ParserDataSource {
    cross_reference_data: serde_json::from_slice(&fs::read(&fields_path).unwrap_or_else(|e| panic!("fields.json is required but missing or unreadable ({}). Run: cargo xtask build", e))).expect("fields.json has valid cross-reference data"),
    cross_reference_map: serde_json::from_slice(&fs::read(&crossref_path).unwrap_or_else(|e| panic!("crossref.json is required but missing or unreadable ({}). Run: cargo xtask build", e))).expect("crossref.json has valid type mappings"),
    default_english: serde_json::from_slice(&fs::read(english_path).expect("english.json is readable")).expect("english.json is a string array"),
  };
  let encoded = postcard::to_allocvec(&parser_data).expect("parser data serializes as Postcard");
  let compressed = miniz_oxide::deflate::compress_to_vec(&encoded, 9);
  let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo provides OUT_DIR")).join("parser_data.deflate");
  fs::write(output, compressed).expect("generated parser data is writable");
}
