use crate::canonical_order::ordered_nfd;
use crate::combining_mode::Mode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, error::Error, fs, path::Path};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// A serializable Unicode-to-TeX value.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeX {
  pub text: Option<String>,
  pub math: Option<String>,
  pub textcontrolsequencespacer: bool,
  pub mathcontrolsequencespacer: bool,
  pub stopgap: bool,
  pub combining: bool,
  pub alt: Option<Vec<String>>,
}

/// A serializable character map with deterministic key order.
pub type CharacterMap = BTreeMap<String, TeX>;

/// Package names mapped to their character overrides.
pub type PackageMaps = BTreeMap<String, CharacterMap>;

/// All compressed Unicode-to-LaTeX mapping tables.
#[derive(Serialize, Deserialize)]
pub struct UnicodeTables {
  pub minimal: (CharacterMap, PackageMaps),
  pub bibtex: (CharacterMap, PackageMaps),
  pub biblatex: (CharacterMap, PackageMaps),
  /// Mark sequences mapped to their mode and control sequence.
  pub combining: BTreeMap<String, (Mode, String)>,
}

/// Serialize Unicode-to-LaTeX mappings into compressed binary format.
/// Uses Postcard for compact binary serialization, compressed with DEFLATE.
pub fn generate(tables: &[(&str, Value)], output: &Path) -> Result<()> {
  let mut unicode_tables = UnicodeTables {
    minimal: Default::default(),
    bibtex: Default::default(),
    biblatex: Default::default(),
    combining: BTreeMap::new(),
  };

  for (name, table) in tables {
    match *name {
      "minimal" | "bibtex" | "biblatex" => {
        let base = extract_character_map(&table["base"])?;
        let packages = extract_package_maps(&table["package"])?;
        let target = match *name {
          "minimal" => &mut unicode_tables.minimal,
          "bibtex" => &mut unicode_tables.bibtex,
          "biblatex" => &mut unicode_tables.biblatex,
          _ => unreachable!(),
        };
        *target = (base, packages);
      }
      "combining" => {
        let mut entries = BTreeMap::new();
        for (unicode, recipe) in table["tolatex"].as_object().unwrap() {
          let mode = match recipe["mode"].as_str() {
            Some("text") => Mode::Text,
            Some("math") => Mode::Math,
            _ => return Err(format!("invalid combining mode: {:?}", recipe["mode"]).into()),
          };
          let entry = (mode, recipe["control_sequence"].as_str().unwrap().to_string());
          let chr = ordered_nfd(unicode);
          if let Some(previous) = entries.insert(chr.clone(), entry.clone()) {
            // Equivalent ordered keys must agree rather than depend on source iteration order.
            if previous != entry {
              return Err(format!("conflicting combining recipes after deterministic ordering for {chr:?}").into());
            }
          }
        }
        unicode_tables.combining = entries;
      }
      _ => {}
    }
  }

  // Serialize to Postcard binary and compress with DEFLATE for best balance.
  let encoded = postcard::to_allocvec(&unicode_tables)?;
  let compressed = miniz_oxide::deflate::compress_to_vec(&encoded, 9);
  let output_path = output.join("unicode_to_latex_tables.deflate");
  fs::write(output_path, compressed)?;

  Ok(())
}

/// Extract character mappings from a JSON object.
fn extract_character_map(map: &Value) -> Result<CharacterMap> {
  let mut entries = BTreeMap::new();
  for (unicode, entry) in map.as_object().unwrap() {
    let tex = TeX {
      text: entry["text"].as_str().map(String::from),
      math: entry["math"].as_str().map(String::from),
      textcontrolsequencespacer: entry["textcontrolsequencespacer"].as_bool().unwrap_or(false),
      mathcontrolsequencespacer: entry["mathcontrolsequencespacer"].as_bool().unwrap_or(false),
      stopgap: entry["stopgap"].as_bool().unwrap_or(false),
      combining: entry["combining"].as_bool().unwrap_or(false),
      alt: entry["alt"].as_array().and_then(|arr| {
        let packages = arr.iter().filter_map(|value| value.as_str().map(String::from)).collect::<Vec<_>>();
        (!packages.is_empty()).then_some(packages)
      }),
    };
    let chr = ordered_nfd(unicode);
    if let Some(previous) = entries.insert(chr.clone(), tex.clone()) {
      // Equivalent ordered keys must agree rather than silently overwrite one another.
      if previous != tex {
        return Err(format!("conflicting Unicode mappings after deterministic ordering for {chr:?}").into());
      }
    }
  }
  Ok(entries)
}

/// Extract package-specific character maps.
fn extract_package_maps(packages: &Value) -> Result<PackageMaps> {
  let mut maps = BTreeMap::new();
  for (package, map) in packages.as_object().unwrap() {
    maps.insert(package.clone(), extract_character_map(map)?);
  }
  Ok(maps)
}
