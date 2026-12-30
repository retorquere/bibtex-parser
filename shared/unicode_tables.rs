//! Shared schema for the generated Unicode mapping tables.
//!
//! The build generator serializes these types with Postcard, and the runtime
//! decodes the same payload. Keeping one definition avoids positional-field drift
//! between the build and runtime crates.

use super::combining_mode::Mode;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

/// Text and math replacements for one normalized TeX mapping.
///
/// Shared mappings store one string instead of duplicating the same value in
/// both mode fields. Split mappings keep each mode independent; absent modes are
/// `None`. `None` represents a combining-only entry with no mode replacement.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MappingModes {
  /// The mapping applies identically in text and math modes.
  Shared(String),
  /// Mode-specific mappings; `None` means that mode has no mapping.
  Split {
    /// Text-mode replacement, when defined.
    text: Option<String>,
    /// Math-mode replacement, when defined.
    math: Option<String>,
  },
  /// No mode mapping; used by combining-only control sequences.
  #[default]
  None,
}

impl MappingModes {
  /// Return the text-mode replacement, if any.
  pub fn text(&self) -> Option<&str> {
    match self {
      Self::Shared(value) => Some(value.as_str()),
      Self::Split { text, .. } => text.as_deref(),
      Self::None => None,
    }
  }

  /// Return the math-mode replacement, if any.
  pub fn math(&self) -> Option<&str> {
    match self {
      Self::Shared(value) => Some(value.as_str()),
      Self::Split { math, .. } => math.as_deref(),
      Self::None => None,
    }
  }
}

/// One normalized TeX mapping and its optional combining mark.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnicodeMapping {
  /// Mode replacements for this TeX spelling.
  pub modes: MappingModes,
  /// Unicode mark represented by a combining control sequence, when defined.
  pub combining: Option<String>,
}

impl UnicodeMapping {
  /// Return the text-mode replacement, if any.
  pub fn text(&self) -> Option<&str> {
    self.modes.text()
  }

  /// Return the math-mode replacement, if any.
  pub fn math(&self) -> Option<&str> {
    self.modes.math()
  }
}

/// A character's text/math TeX outputs and conversion metadata.
///
/// Field order is part of the Postcard wire format and must not change without
/// regenerating the embedded table.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeX {
  /// TeX output in text mode.
  pub text: Option<String>,
  /// TeX output in math mode.
  pub math: Option<String>,
  /// Append a separator marker after text-mode output when needed.
  #[serde(default)]
  pub textcontrolsequencespacer: bool,
  /// Append a separator marker after math-mode output when needed.
  #[serde(default)]
  pub mathcontrolsequencespacer: bool,
  /// Whether this entry is an intentionally less precise fallback.
  #[serde(default)]
  pub stopgap: bool,
  /// Whether this text mapping participates in combining-mark recipes.
  #[serde(default)]
  pub combining: bool,
  /// Whether this mapping is included in minimal conversion modes.
  #[serde(default)]
  pub minimal: bool,
  /// Alternate packages that could provide a better mapping.
  #[serde(default)]
  pub alt: Option<Vec<String>>,
}

/// A base fallback and packages that can provide a better mapping.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopgapMapping {
  /// Base TeX used to check whether this fallback remains selected.
  pub tex: String,
  /// Packages offering alternatives; these are not needed for the fallback TeX.
  pub packages: Vec<String>,
}

/// Fallback metadata for the text and math forms of a Unicode key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stopgap {
  /// Text-mode fallback, when one is defined.
  pub text: Option<StopgapMapping>,
  /// Math-mode fallback, when one is defined.
  pub math: Option<StopgapMapping>,
}

/// Output mode and control sequence for one combining-mark recipe.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CombiningRecipe {
  /// Mode in which the recipe applies.
  pub mode: Mode,
  /// Control sequence applied to the base character, without a leading backslash.
  pub control_sequence: String,
}

/// Combining-mark recipes and derived helper data.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CombiningTables {
  /// Ordered-NFD mark sequences mapped to their recipe.
  pub recipes: IndexMap<String, CombiningRecipe>,
  /// Letter-only TeX names used in combining-mark recipes.
  pub control_words: Vec<String>,
  /// Regular expression source used to recognize combining sequences.
  pub regex: String,
}

/// Base mappings and package-specific overrides for Unicode-to-TeX conversion.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CharacterTableData {
  /// Package-free mappings.
  pub base: IndexMap<String, TeX>,
  /// Overrides keyed by package name.
  pub package: IndexMap<String, IndexMap<String, TeX>>,
}

/// Complete Unicode table payload embedded in the parser.
///
/// The generator writes this structure as one compressed Postcard blob. The
/// reverse table is stored as key-value pairs so the runtime can reject
/// duplicate keys while building its lookup map.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UnicodeTablesBlob {
  /// Unicode-to-TeX mappings shared by all conversion styles.
  pub unicode2latex: CharacterTableData,
  /// Combining-mark recipes and helpers.
  pub combining: CombiningTables,
  /// Base stopgaps and alternative packages, keyed by normalized Unicode.
  pub stopgaps: IndexMap<String, Stopgap>,
  /// Normalized TeX-to-Unicode mappings, in deterministic key order.
  pub latex2unicode: Vec<(String, UnicodeMapping)>,
}
