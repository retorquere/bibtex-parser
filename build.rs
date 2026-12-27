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
#[path = "shared/unicode_mapping.rs"]
mod unicode_tables;
#[path = "build/unicode_to_latex.rs"]
mod unicode_to_latex_generator;
use unicode_tables::UnicodeMapping;

/// Regenerate build-time data and write the files that the crate embeds.
///
/// Cargo supplies the manifest and output directories. Missing required inputs,
/// invalid source data, or failed writes stop the build with an error.
fn main() {
  let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo provides CARGO_MANIFEST_DIR"));

  // Track build script modules to ensure rebuild when they change
  println!("cargo:rerun-if-changed={}/build/crossref.rs", manifest.display());
  println!("cargo:rerun-if-changed={}/build/unicode_mapping_generator.rs", manifest.display());
  println!("cargo:rerun-if-changed={}/build/unicode_to_latex.rs", manifest.display());
  println!("cargo:rerun-if-changed={}/shared/canonical_order.rs", manifest.display());

  // Track shared schema to ensure rebuild when the serialization format changes
  println!("cargo:rerun-if-changed={}/shared/unicode_mapping.rs", manifest.display());
  println!("cargo:rerun-if-changed={}/shared/tex_mapping_key.rs", manifest.display());
  println!("cargo:rerun-if-changed={}/shared/combining_mode.rs", manifest.display());

  crossref_generator::generate(&manifest).expect("cross-reference data generation succeeds");
  generate_parser_data(&manifest);
  let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo provides OUT_DIR"));
  let gen_dir = manifest.join("gen/unicode2latex");
  let tables = unicode_mapping_generator::load(&manifest, &output).expect("Unicode mappings generate from the shared configuration");

  // Write Unicode mappings to gen/ for xtask/npm (only in git repos, not during cargo publish)
  if manifest.join(".git").exists() {
    unicode_mapping_generator::write_tables(&gen_dir, &tables).expect("Unicode mappings write to gen/");
  }
  // Always write to OUT_DIR for Rust build
  unicode_mapping_generator::write_tables(&output, &tables).expect("Unicode mappings write to OUT_DIR");

  unicode_to_latex_generator::generate(&tables, &output).expect("Unicode-to-LaTeX tables generate from the shared mappings");
  generate_unicode_mappings(&tables);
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

/// A source mapping shared by both modes or supplied separately for each mode.
#[derive(Deserialize)]
#[serde(untagged)]
enum SourceMapping {
  Shared(String),
  Modes { text: Option<String>, math: Option<String> },
}

/// The combining table's TeX-control-sequence to Unicode-mark map.
#[derive(Deserialize)]
struct Combining {
  tounicode: BTreeMap<String, String>,
}

/// Normalize source keys and write the compressed runtime lookup table.
///
/// The source JSON tables are not changed. Equivalent keys must have identical
/// mode values or the build fails. Missing modes remain distinct from empty
/// strings, and final entries are sorted for stable output.
fn generate_unicode_mappings(tables: &[(&str, serde_json::Value)]) {
  let table = |name| tables.iter().find(|(key, _)| *key == name).expect("required Unicode table is generated").1.clone();
  let latex: BTreeMap<String, SourceMapping> = serde_json::from_value(table("latex2unicode")).expect("latex2unicode contains shared or mode-specific mappings");
  let combining: Combining = serde_json::from_value(table("combining")).expect("combining contains a tounicode string map");
  let mut mappings = BTreeMap::new();
  for (key, value) in latex {
    let (text, math) = match value {
      // Scalar entries apply in both modes, including the empty string.
      SourceMapping::Shared(value) => (Some(value.clone()), Some(value)),
      SourceMapping::Modes { text, math } => (text, math),
    };
    let normalized = tex_mapping_key::normalize_tex_mapping_key(&key).into_owned();
    if let Some(existing) = mappings.get(&normalized) {
      let existing: &UnicodeMapping = existing;
      assert!(existing.text == text && existing.math == math, "conflicting Unicode mappings for normalized key {normalized:?}: {key:?}");
    } else {
      mappings.insert(normalized, UnicodeMapping { text, math, combining: None });
    }
  }
  for (name, mark) in combining.tounicode {
    let key = format!("\\{name}");
    // Accents supplement existing mode mappings; accent-only control sequences get absent mode values.
    mappings.entry(key).or_insert(UnicodeMapping { text: None, math: None, combining: None }).combining = Some(mark);
  }
  let entries: Vec<_> = mappings.into_iter().collect();
  assert!(!entries.is_empty(), "Unicode mapping table must not be empty");
  let encoded = postcard::to_allocvec(&entries).expect("Unicode mappings serialize as Postcard");
  let packed = miniz_oxide::deflate::compress_to_vec(&encoded, 9);
  let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo provides OUT_DIR")).join("unicode_tables.deflate");
  fs::write(output, packed).expect("generated Unicode map is writable");
}
