//! Convert Unicode text and supported markup to LaTeX.
//!
//! The converter replaces mapped characters, keeps unmapped characters, and
//! records packages used by the selected mappings. It can also convert markup,
//! apply combining-mark recipes, and group creator names for BibTeX.
//!
//! [`Transform::new`] loads the selected BibTeX or BibLaTeX table, package
//! overrides, preferences, and custom entries. [`Transform::with_options`]
//! creates a [`Translation`] with independent settings and package results.
//!
//! [`Translation::tolatex`] returns NFC-normalized LaTeX. Plain text follows
//! [`Translation::text_to_latex`]; minimal and full markup use the shared HTML
//! renderer. A mapping can provide different output for text and math, or be
//! available in only one mode. If needed, conversion switches modes with `$`
//! delimiters; math markup prefers math output.
//!
//! Full conversion orders Unicode combining marks before lookup. Exact mapped
//! sequences take priority over combining recipes. Unknown characters pass
//! through. A known mark that cannot apply in the base character's mode is
//! emitted separately.
//!
//! Script mappings join only when adjacent characters use the same output mode
//! and script kind. A mode change, ordinary mapping, or end of a conversion
//! call closes the pending script. Separate markup text fragments do not join.
//! A control-word marker is kept until adjacent output is joined, then resolved
//! so later letters do not become part of the command name. Callers can ask to
//! preserve these internal markers.
//!
//! Text scripts use `\textsubscript` or `\textsuperscript`; math scripts use
//! `_` or `^`. Joined arguments share one group. An isolated math script keeps
//! its source braces, except that a single-character argument may be unbraced when
//! conversion leaves math mode. Creator mode may add an outer group so BibTeX
//! treats a composed character as one name character.

use crate::canonical_order::ordered_nfd;
use crate::combining_mode::Mode;
use crate::unicode_tables::{CharacterTableData, CombiningTables, Stopgap, UnicodeMapping, UnicodeTablesBlob};
use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::OnceLock};
use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_normalization::UnicodeNormalization;
use wasm_bindgen::prelude::*;

pub use crate::unicode_tables::TeX;

impl Mode {
  /// Return the other output mode when the current mapping is unavailable.
  fn other(self) -> Self {
    match self {
      Self::Text => Self::Math,
      Self::Math => Self::Text,
    }
  }
}

/// Input markup interpretation for Unicode-to-LaTeX conversion.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Markup {
  /// Treat the input as plain Unicode text.
  #[default]
  None,
  /// Parse the restricted pseudo-HTML subset.
  Minimal,
  /// Parse full HTML.
  Full,
}

impl Stopgap {
  /// Retain only modes whose selected base TeX is the recorded fallback.
  ///
  /// This guards against tables or minimal-mode selection choosing a different
  /// mapping for the same Unicode key; the other mode is checked independently.
  fn matching(&self, entry: &TeX) -> Self {
    Self {
      text: self.text.clone().filter(|stopgap| entry.text.as_deref() == Some(stopgap.tex.as_str())),
      math: self.math.clone().filter(|stopgap| entry.math.as_deref() == Some(stopgap.tex.as_str())),
    }
  }

  /// Return package candidates only if the emitted mode uses a stopgap.
  fn packages(&self, mode: Mode) -> Option<&[String]> {
    match mode {
      Mode::Text => self.text.as_ref(),
      Mode::Math => self.math.as_ref(),
    }
    .map(|stopgap| stopgap.packages.as_slice())
  }
}

/// Mappings shared by runtime conversion and wasm export.
///
/// Field order matches the serialized unified table so the export exposes the
/// same names as the generation schema.
#[derive(Serialize)]
pub(crate) struct UnicodeTables {
  unicode2latex: CharacterTableData,
  combining: CombiningTables,
  /// Generated base stopgaps, indexed by ordered-NFD Unicode key.
  stopgaps: IndexMap<String, Stopgap>,
  /// Normalized TeX-to-Unicode lookup map.
  pub(crate) latex2unicode: HashMap<String, UnicodeMapping>,
}

/// Unicode mappings decompressed and indexed once for the current process.
static UNICODE_TABLES: OnceLock<UnicodeTables> = OnceLock::new();

/// Decode one Postcard Unicode table payload and build its runtime lookup map.
///
/// Return an error for invalid/truncated input, trailing bytes, or duplicate
/// reverse-mapping keys so corrupt embedded data cannot silently overwrite a
/// mapping.
fn decode_unicode_tables(encoded: &[u8]) -> std::result::Result<UnicodeTables, &'static str> {
  let (blob, trailing) = postcard::take_from_bytes::<UnicodeTablesBlob>(encoded).map_err(|_| "invalid Postcard Unicode table")?;
  if !trailing.is_empty() {
    return Err("trailing bytes in Unicode table");
  }
  let UnicodeTablesBlob { unicode2latex, combining, stopgaps, latex2unicode } = blob;
  let mut mappings = HashMap::with_capacity(latex2unicode.len());
  for (key, value) in latex2unicode {
    if mappings.insert(key, value).is_some() {
      return Err("duplicate Unicode mapping key");
    }
  }
  Ok(UnicodeTables {
    unicode2latex,
    combining,
    stopgaps,
    latex2unicode: mappings,
  })
}

/// Load and cache the embedded Unicode tables.
///
/// The build must provide a valid compressed Postcard table. Invalid data
/// panics because the table is a required build artifact.
pub(crate) fn load_unicode_tables() -> &'static UnicodeTables {
  UNICODE_TABLES.get_or_init(|| {
    const COMPRESSED_TABLES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/unicode_tables.deflate"));
    let decompressed = miniz_oxide::inflate::decompress_to_vec(COMPRESSED_TABLES).expect("Unicode table decompression succeeds");
    decode_unicode_tables(&decompressed).expect("Unicode table deserialization succeeds")
  })
}

/// Expand non-ASCII compatibility characters to plain ASCII letters.
///
/// Only alphabetic expansions in the minimal table are used; other characters
/// remain unchanged. This runs before title casing.
pub(crate) fn expand_compatibility_ligatures(text: &str) -> String {
  let map = &load_unicode_tables().unicode2latex.base;
  let mut output = String::with_capacity(text.len());
  for character in text.chars() {
    // ASCII characters are already expanded and need no table lookup.
    if character.is_ascii() {
      output.push(character);
      continue;
    }
    let chr = character.to_string();
    let replacement = map.get(&chr).filter(|entry| entry.minimal).and_then(|entry| entry.text.as_deref()).filter(|value| value.len() > 1 && value.bytes().all(|byte| byte.is_ascii_alphabetic()));
    // The minimal table limits these plain alphabetic expansions to compatibility ligatures.
    if let Some(replacement) = replacement {
      output.push_str(replacement);
    } else {
      output.push(character);
    }
  }
  output
}

/// Character or normalized-sequence mappings.
pub type CharMap = IndexMap<String, TeX>;

/// Package precedence, mode preferences, ASCII overrides, and custom entries.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct MapOptions {
  #[serde(default)]
  pub packages: Vec<String>,
  pub math: Option<String>,
  pub text: Option<String>,
  pub ascii: Option<String>,
  pub charmap: Option<CharMap>,
}

/// Math grouping, separator preservation, and markup handling options.
#[derive(Clone, Debug, Default)]
pub struct TranslateOptions {
  pub bracemath: bool,
  pub preservecontrolsequencespacers: bool,
  pub markup: Markup,
}

/// Convert BibLaTeX brace control symbols to their BibTeX-safe text names.
///
/// The single generated Unicode-to-TeX table stores BibLaTeX brace output.
/// BibTeX conversion styles call this on selected entries so `{` and `}` emit
/// `\textbraceleft` and `\textbraceright` without embedding a second table.
fn apply_bibtex_braces(entry: &mut TeX) {
  match entry.text.as_deref() {
    // Replace the opening-brace control symbol with its BibTeX-safe name.
    Some("\\{") => entry.text = Some("\\textbraceleft".into()),
    // Replace the closing-brace control symbol with its BibTeX-safe name.
    Some("\\}") => entry.text = Some("\\textbraceright".into()),
    _ => {}
  }
}

impl TeX {
  /// Treat empty strings as missing, matching JavaScript truthiness checks.
  fn get(&self, mode: Mode) -> Option<&str> {
    match mode {
      Mode::Text => self.text.as_deref(),
      Mode::Math => self.math.as_deref(),
    }
    .filter(|text| !text.is_empty())
  }

  /// Return the separator requirement for the selected output mode.
  fn control_sequence_spacer(&self, mode: Mode) -> bool {
    match mode {
      Mode::Text => self.textcontrolsequencespacer,
      Mode::Math => self.mathcontrolsequencespacer,
    }
  }

  /// Create an entry with output in only the requested mode.
  ///
  /// Other mapping flags and package alternatives are reset to their defaults.
  fn in_mode(mode: Mode, text: String) -> Self {
    match mode {
      Mode::Text => Self { text: Some(text), ..Self::default() },
      Mode::Math => Self { math: Some(text), ..Self::default() },
    }
  }

  /// Create a text-primary entry, optionally allowing ASCII alphanumerics in math mode.
  ///
  /// The optional math form keeps an existing math run open, or starts one inside a math span.
  /// Disabling it or encountering non-ASCII text, punctuation, or whitespace forces text mode.
  fn text(text: String, math_alpha_num: bool) -> Self {
    // Restrict math passthrough to plain ASCII letters and digits rather than inferring formulas from prose.
    let math = if math_alpha_num && text.bytes().all(|b| b.is_ascii_alphanumeric()) { Some(text.clone()) } else { None };
    Self { text: Some(text.clone()), math, ..Self::default() }
  }
}

/// Return whether `text` is exactly a TeX control word made of ASCII letters.
fn is_control_word(text: &str) -> bool {
  text.strip_prefix('\\').is_some_and(|word| !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_alphabetic()))
}

/// Match a trailing backslash followed by ASCII letters, `0`, or `1` for separator placement.
///
/// The digits preserve the legacy spacing and creator-grouping rule; they are not
/// treated as letters when parsing TeX control words.
fn needs_control_sequence_separator(text: &str) -> bool {
  text.rsplit_once('\\').is_some_and(|(_, suffix)| !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphabetic() || matches!(byte, b'0' | b'1')))
}

/// Return whether the character is a line separator kept apart from combining marks.
fn is_line_terminator(character: char) -> bool {
  matches!(character, '\n' | '\u{2028}' | '\u{2029}')
}

/// Return whether an accent command has a braced argument or control-word argument.
fn grouped_accent(text: &str) -> bool {
  let Some(argument) = text.strip_prefix('\\').and_then(|text| text.strip_prefix(['`', '\'', '^', '~', '"', '=', '.'])) else {
    return false;
  };
  // Braced contents are opaque and may contain braces, but not line terminators.
  argument.strip_prefix('{').and_then(|body| body.strip_suffix('}')).is_some_and(|body| !body.chars().any(is_line_terminator)) || is_control_word(argument)
}

/// Return whether `text` needs an outer group to count as one BibTeX name character.
fn needs_creator_bracing(text: &str) -> bool {
  let bytes = text.as_bytes();
  // The accent alternatives have distinct case and argument rules; a suffix
  // control word is also sufficient regardless of the preceding text.
  bytes.windows(2).any(|pair| pair[0] != b'{' && pair[1] == b'{')
    || matches!(bytes, [b'\\', b'`' | b'\'' | b'~' | b'"' | b'=' | b'.', letter] if letter.is_ascii_alphabetic())
    || matches!(bytes, [b'\\', b'^', b'\\', b'i' | b'j'])
    || matches!(bytes, [b'\\', b'k' | b'r', b'{', letter, b'}'] if letter.is_ascii_alphabetic())
    || needs_control_sequence_separator(text)
}

/// Replace internal NUL markers after LaTeX fragments have been joined.
///
/// Removes carriage returns, replaces paragraph separators with line feeds, and removes markers.
/// Before whitespace, a marker becomes `{}` so TeX keeps the space. Before an ASCII letter or digit,
/// it becomes a space so that character cannot extend the preceding control
/// word. Other markers are removed because the next character already ends the
/// control word. A NUL marker is used instead of `{}` because an empty group
/// may be a real argument to a TeX command.
#[wasm_bindgen]
pub fn replace_control_sequence_spacers(latex: &str) -> String {
  let latex = crate::sanitize(latex);
  // Without markers there is nothing to replace, but the input still needs sanitizing.
  if !latex.contains('\0') {
    return latex;
  }
  let mut output = String::with_capacity(latex.len());
  let mut characters = latex.chars().peekable();
  while let Some(character) = characters.next() {
    if character != '\0' {
      output.push(character);
    } else if characters.peek().is_some_and(|next| next.is_whitespace()) {
      // Whitespace must survive TeX's control-word space consumption.
      output.push_str("{}");
    } else if characters.peek().is_some_and(|next| next.is_ascii_alphanumeric()) {
      // Digits also use the legacy separator even though they end control words.
      output.push(' ');
    }
  }
  output
}

/// One input chunk and the rule that matched it.
#[derive(Clone, Copy)]
enum Char<'a> {
  Tie(&'a str),
  Combined { matched: &'a str, base: &'a str, marks: &'a str },
  Single(&'a str),
}

impl<'a> Char<'a> {
  /// Return the complete input slice consumed by this chunk.
  fn matched(self) -> &'a str {
    match self {
      Self::Tie(text) | Self::Single(text) => text,
      Self::Combined { matched, .. } => matched,
    }
  }
}

/// Return whether a scalar belongs to any of the Unicode mark categories.
fn is_mark(character: char) -> bool {
  matches!(get_general_category(character), GeneralCategory::NonspacingMark | GeneralCategory::SpacingMark | GeneralCategory::EnclosingMark)
}

/// Split ordered-NFD text into ties, base-plus-mark groups, and single characters.
///
/// Each result borrows the matching slice from `text`.
fn chars(mut text: &str) -> impl Iterator<Item = Char<'_>> {
  std::iter::from_fn(move || {
    let first = text.chars().next()?;
    let base_end = first.len_utf8();
    // Line terminators and the special tie take precedence over base-plus-mark grouping.
    let chunk = if is_line_terminator(first) {
      Char::Single(&text[..base_end])
    } else if text.starts_with("i\u{fe20}a\u{fe21}") {
      Char::Tie(&text[.."i\u{fe20}a\u{fe21}".len()])
    } else if !is_mark(first) {
      let marks_end = text[base_end..].char_indices().find(|(_, character)| !is_mark(*character)).map_or(text.len(), |(offset, _)| base_end + offset);
      if marks_end > base_end {
        Char::Combined {
          matched: &text[..marks_end],
          base: &text[..base_end],
          marks: &text[base_end..marks_end],
        }
      } else {
        Char::Single(&text[..base_end])
      }
    } else {
      // A leading mark is a standalone scalar, not the base of another mark.
      Char::Single(&text[..base_end])
    };
    text = &text[chunk.matched().len()..];
    Some(chunk)
  })
}

/// Split input into the longest mapped keys or one unmapped Unicode scalar.
///
/// Minimal modes only translate flagged entries and explicit overrides. Returning
/// unmatched scalars separately ensures a marked character is still translated
/// when followed by an otherwise untouched combining mark.
fn minimal_chars<'a>(mut text: &'a str, map: &'a CharMap) -> impl Iterator<Item = Char<'a>> + 'a {
  let max_key_bytes = map.keys().map(String::len).max().unwrap_or(0);
  std::iter::from_fn(move || {
    let first = text.chars().next()?;
    // Test only UTF-8 boundaries within the longest mapping key, preferring
    // longer explicit sequence overrides over their constituent characters.
    let end = text
      .char_indices()
      .skip(1)
      .map(|(index, _)| index)
      .chain(std::iter::once(text.len()))
      .take_while(|end| *end <= max_key_bytes)
      .filter(|end| map.contains_key(&text[..*end]))
      .last()
      .unwrap_or(first.len_utf8());
    let (matched, rest) = text.split_at(end);
    text = rest;
    Some(Char::Single(matched))
  })
}

/// A subscript or superscript mapping.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Script {
  Subscript,
  Superscript,
}

impl Script {
  /// Return the math prefix; the caller adds argument braces when needed.
  fn math_prefix(self) -> char {
    match self {
      Self::Subscript => '_',
      Self::Superscript => '^',
    }
  }

  /// Return the text command and its opening argument brace.
  fn text_prefix(self) -> &'static str {
    match self {
      Self::Subscript => "\\textsubscript{",
      Self::Superscript => "\\textsuperscript{",
    }
  }
}

/// Script metadata classified once after mapping layers and overrides have been loaded.
struct ScriptMapping {
  kind: Script,
  argument: String,
  braced: bool,
  control_word: bool,
}

impl ScriptMapping {
  /// Recognize a complete math script mapping.
  ///
  /// The argument is one nonbrace character or a nonempty braced body. Braced bodies
  /// are opaque: nested control sequences are retained, but brace balance and TeX validity are
  /// not checked. A single unbraced scalar and a braced body may contain other
  /// line separators, but not a line feed. Nonmatching mappings remain ordinary math.
  fn math(math: &str) -> Option<Self> {
    let (kind, remainder) = if let Some(remainder) = math.strip_prefix('_') { (Script::Subscript, remainder) } else { (Script::Superscript, math.strip_prefix('^')?) };
    // The former dot alternative excludes line feed but accepts other line separators.
    let single = remainder.chars().next().is_some_and(|character| !matches!(character, '{' | '}' | '\n') && character.len_utf8() == remainder.len());
    let (argument, braced) = if single {
      (remainder, false)
    } else {
      let argument = remainder.strip_prefix('{')?.strip_suffix('}')?;
      if argument.is_empty() || argument.contains('\n') {
        return None;
      }
      (argument, true)
    };
    Some(Self {
      kind,
      argument: argument.into(),
      braced,
      control_word: needs_control_sequence_separator(argument),
    })
  }

  /// Recognize a complete text subscript or superscript mapping.
  ///
  /// The braced argument must be nonempty, contain no line feed, and is retained without parsing its TeX.
  /// Empty arguments, unbraced arguments and text outside the final brace are not
  /// classified as scripts; they remain ordinary text mappings. Inner braces
  /// are opaque, and requiring the outer braces follows the mapping convention.
  fn text(text: &str) -> Option<Self> {
    let (kind, remainder) = if let Some(remainder) = text.strip_prefix("\\textsubscript{") {
      (Script::Subscript, remainder)
    } else {
      (Script::Superscript, text.strip_prefix("\\textsuperscript{")?)
    };
    let argument = remainder.strip_suffix('}')?;
    if argument.is_empty() || argument.contains('\n') {
      return None;
    }
    Some(Self {
      kind,
      argument: argument.into(),
      braced: true,
      control_word: needs_control_sequence_separator(argument),
    })
  }
}

/// Same-mode, same-kind script arguments waiting to be written.
#[derive(Default)]
struct ScriptRun {
  state: Option<(Mode, Script)>,
  argument: String,
  braced: bool,
  control_word: bool,
}

impl ScriptRun {
  /// Add one script mapping to the pending run.
  ///
  /// Merge arguments inside one group, inserting `{}` where an ASCII letter would
  /// otherwise extend a preceding TeX control word. Flush an incompatible run
  /// before starting the next one so different script kinds cannot merge.
  /// Preserve requested control sequence spacers.
  fn append(&mut self, latex: &mut String, transform: &Transform, mode: Mode, script: &ScriptMapping, controlsequencespacer: bool) {
    if self.state != Some((mode, script.kind)) {
      self.flush(latex, transform, false);
      self.state = Some((mode, script.kind));
      self.braced = script.braced;
    } else {
      // Multiple arguments need one enclosing group even if their individual mappings were unbraced.
      self.braced = true;
    }
    if self.control_word && script.argument.starts_with(|character: char| character.is_ascii_alphabetic()) {
      self.argument.push_str("{}");
    }
    self.argument.push_str(&script.argument);
    if controlsequencespacer {
      self.argument.push('\0');
    }
    self.control_word = script.control_word && !controlsequencespacer;
  }

  /// Write the pending run to `latex` and clear it; do nothing if it is empty.
  ///
  /// Call this before switching modes, emitting ordinary text, starting a different
  /// script kind, or finishing conversion, so output remains ordered and a script
  /// stays within its original mode. `unbrace_single` is true only on a math-to-text
  /// switch; all other flushes preserve the mapping's original single-argument braces.
  /// Math keeps the original brace choice for a single mapping and braces merged
  /// arguments. When leaving math, `unbrace_single` permits removing braces around
  /// a single Unicode scalar value other than a line terminator. Text always emits a braced
  /// control sequence argument, with any additional creator-mode grouping applied outside it.
  fn flush(&mut self, latex: &mut String, transform: &Transform, unbrace_single: bool) {
    let Some((mode, kind)) = self.state.take() else { return };
    match mode {
      Mode::Math => {
        let braced = self.braced && !(unbrace_single && self.argument.chars().count() == 1 && !self.argument.chars().any(is_line_terminator));
        latex.push(kind.math_prefix());
        if braced {
          latex.push('{');
        }
        latex.push_str(&self.argument);
        if braced {
          latex.push('}');
        }
      }
      Mode::Text => {
        // Text scripts always retain their control sequence argument braces, including for one character.
        let mut control_sequence = String::from(kind.text_prefix());
        control_sequence.push_str(&self.argument);
        control_sequence.push('}');
        latex.push_str(&transform.braceorspace(mode, &control_sequence, false));
      }
    }
    self.argument.clear();
    self.control_word = false;
  }
}

/// Selects the Unicode mapping table and mode-specific conversion policies.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ConversionMode {
  /// Use the BibTeX mapping table.
  BibTeX,
  /// Use BibTeX mappings with creator-specific grouping.
  BibTeXCreator,
  /// Use the BibLaTeX mapping table.
  BibLaTeX,
  /// Use BibTeX mappings only for entries flagged minimal and explicit overrides.
  BibTeXMinimal,
  /// Use BibLaTeX mappings only for entries flagged minimal and explicit overrides.
  BibLaTeXMinimal,
}

impl ConversionMode {
  /// Return whether this mode uses only minimal entries and explicit overrides.
  pub(crate) fn is_minimal(self) -> bool {
    matches!(self, Self::BibTeXMinimal | Self::BibLaTeXMinimal)
  }

  /// Return whether this mode emits BibTeX-compatible TeX.
  fn is_bibtex(self) -> bool {
    matches!(self, Self::BibTeX | Self::BibTeXCreator | Self::BibTeXMinimal)
  }
}

/// A Unicode-to-TeX map built for one conversion policy.
///
/// # Script grouping
///
/// After all mapping layers and overrides are loaded, text and math TeX character equivalents
/// are classified separately. Only complete script mappings qualify:
///
/// - Math: `_` or `^` followed by one nonbrace character or a nonempty braced body.
/// - Text: `\textsubscript{...}` or `\textsuperscript{...}` with a nonempty body.
///
/// Bundled script mappings use braced arguments in both modes. This is a mapping
/// convention, not a TeX requirement: both text control sequences and math script prefixes
/// can take an unbraced argument when TeX permits it. The math classifier also
/// accepts single-character unbraced mappings, including custom overrides; the
/// text classifier relies on the braced mapping convention.
///
/// These are mapping-shape checks, not TeX parsing or validation. Bodies may contain
/// nested control sequences and groups. Emitted output is never reparsed to discover scripts.
///
/// During character conversion, adjacent classified mappings merge only when both
/// the active output mode and script kind match. For example, mapping fragments
/// `_a` and `_{b}` become `_{ab}`, while `\textsuperscript{a}` and
/// `\textsuperscript{b}` become `\textsuperscript{ab}`.
///
/// Subscripts never merge with superscripts, and text scripts never merge with math
/// scripts: `\textsubscript{a}` followed by math `_b` stays `\textsubscript{a}$_b$`
/// with default delimiters. Ordinary content, mode changes and the end of each
/// character-conversion call close the pending run. Runs do not cross markup nodes
/// converted in separate calls. When a mapping offers both text and math TeX, the
/// active mode selects which TeX and script classification to use.
///
/// Merged math arguments are braced. Isolated math mappings retain their original
/// braces, except that leaving math removes braces around a single Unicode scalar value
/// other than a line terminator. Text arguments always retain braces; creator mode
/// may add an outer group. In both modes, `{}` separates a trailing control word
/// from a following ASCII letter, preventing e.g. `\alpha` plus `b` becoming `\alphab`.
pub struct Transform {
  map: CharMap,
  /// Stopgap candidates for the base mappings that survived overrides.
  stopgaps: IndexMap<String, Stopgap>,
  /// Script metadata for math forms, keyed by Unicode input.
  ///
  /// A character's text and math forms can have different script kinds or
  /// arguments, or only one form may be a script. Keeping separate caches lets
  /// conversion use the classification for the mode actually being emitted.
  math_script: IndexMap<String, ScriptMapping>,
  /// Script metadata for text forms, keyed by Unicode input; see `math_script`.
  text_script: IndexMap<String, ScriptMapping>,
  mode: ConversionMode,
  /// Allow unmapped ASCII alphanumerics in math mode; disabled by default.
  math_alpha_num: bool,
}

/// A translation context with its own options and accumulated package hints.
#[derive(Clone)]
pub struct Translation<'a> {
  pub(crate) transform: &'a Transform,
  options: TranslateOptions,
  /// Enable ASCII math passthrough for a markup math span.
  pub(crate) math_alpha_num: bool,
  /// Deduplicated selected-mapping requirements and used-stopgap alternatives across calls.
  pub packages: IndexSet<String>,
}

impl Transform {
  /// Build the selected character map from generated tables and user options.
  ///
  /// Package layers are applied in order, followed by mode preferences, ASCII
  /// overrides, and custom entries. Return an error if a requested preferred
  /// character has no mapping.
  pub fn new(config: crate::TransformConfig) -> Result<Self, String> {
    let mode = config.mode;
    let options = config.mappings;
    let tables = load_unicode_tables();
    // One generated table serves all styles; BibTeX brace output is adapted below.
    let table = &tables.unicode2latex;
    let minimal_mode = mode.is_minimal();
    // Minimal mode allows only entries carrying the generated minimal flag.
    let allowed = |key: &str| !minimal_mode || table.base.get(key).is_some_and(|entry| entry.minimal);
    // Alternative packages are not required by the base mapping's TeX.
    let mut map: CharMap = table
      .base
      .iter()
      .filter(|(_, entry)| !minimal_mode || entry.minimal)
      .map(|(chr, tex)| {
        let mut tex = tex.clone();
        tex.alt = None;
        (chr.clone(), tex)
      })
      .collect();
    // Restrict the generated lookup to the chosen table and its actually selected mode values.
    let mut stopgaps: IndexMap<String, Stopgap> = tables.stopgaps.iter().filter_map(|(chr, stopgap)| map.get(chr).map(|entry| (chr.clone(), stopgap.matching(entry)))).collect();
    // Package overrides are layered in the requested order; later ones win.
    for package in options.packages {
      if let Some(overrides) = table.package.get(&package) {
        for (chr, tex) in overrides.iter().filter(|(chr, _)| allowed(chr)) {
          let mut tex = tex.clone();
          tex.alt = Some(vec![package.clone()]);
          map.insert(chr.clone(), tex);
          // A package layer replaces the entire base entry, so its stopgap no longer applies.
          stopgaps.shift_remove(chr);
        }
      }
    }
    for (preferred, forced) in [(Mode::Text, options.text), (Mode::Math, options.math)] {
      // Keep only the requested output mode for explicitly preferred characters.
      for character in forced.unwrap_or_default().chars() {
        let entry = map.get_mut(&character.to_string()).ok_or_else(|| format!("no mapping for preferred character: {character}"))?;
        let value = match preferred {
          Mode::Text => &entry.text,
          Mode::Math => &entry.math,
        };
        if let Some(value) = value {
          let mut preferred_entry = TeX::in_mode(preferred, value.clone());
          preferred_entry.alt = entry.alt.clone();
          *entry = preferred_entry;
        }
      }
    }
    // ASCII overrides restore default BibTeX mappings even when another style was selected.
    for character in options.ascii.unwrap_or_default().chars() {
      let chr = character.to_string();
      if let Some(entry) = table.base.get(&chr) {
        let mut tex = entry.clone();
        tex.alt = None;
        // ASCII overrides use the BibTeX default, including brace-safe output.
        apply_bibtex_braces(&mut tex);
        map.insert(chr, tex.clone());
        // Restoring a base mapping must also restore its matching stopgap metadata.
        if let Some(stopgap) = tables.stopgaps.get(&character.to_string()) {
          stopgaps.insert(character.to_string(), stopgap.matching(&tex));
        }
      }
    }
    if let Some(custom) = options.charmap {
      // Match canonical variants in minimal mode without altering passed-through input.
      // Custom entries replace base metadata even when their TeX happens to be identical.
      for (unicode, entry) in custom {
        let nfc: String = unicode.nfc().collect();
        stopgaps.shift_remove(&nfc);
        map.insert(nfc, entry.clone());
        let chr = if mode.is_minimal() { unicode.nfd().collect() } else { ordered_nfd(&unicode) };
        stopgaps.shift_remove(&chr);
        map.insert(chr, entry);
      }
    }
    let bibtex_mode = mode.is_bibtex();
    let mut math_scripts = IndexMap::new();
    let mut text_script = IndexMap::new();
    // Classify both sides of final mappings once, including package layers and custom overrides.
    for (unicode, entry) in &mut map {
      if bibtex_mode {
        // BibTeX modes use brace-safe control sequences instead of a duplicated table.
        apply_bibtex_braces(entry);
      }
      if let Some(script) = entry.math.as_deref().and_then(ScriptMapping::math) {
        math_scripts.insert(unicode.clone(), script);
      }
      if let Some(script) = entry.text.as_deref().and_then(ScriptMapping::text) {
        text_script.insert(unicode.clone(), script);
      }
      entry.textcontrolsequencespacer |= entry.combining || entry.text.as_deref().is_some_and(needs_control_sequence_separator);
      entry.mathcontrolsequencespacer |= entry.math.as_deref().is_some_and(needs_control_sequence_separator);
    }
    // Explicit creator mode must opt out even when no per-call creator flag is used.
    let math_alpha_num = config.math_alpha_num && mode != ConversionMode::BibTeXCreator;
    Ok(Self {
      map,
      stopgaps,
      math_script: math_scripts,
      text_script,
      mode,
      math_alpha_num,
    })
  }

  /// Create a translation context that borrows this map and owns its options.
  pub fn with_options(&self, options: TranslateOptions) -> Translation<'_> {
    Translation {
      transform: self,
      options,
      math_alpha_num: false,
      packages: IndexSet::new(),
    }
  }

  /// Return the conversion mode used to build this transform.
  pub(crate) fn conversion_mode(&self) -> ConversionMode {
    self.mode
  }

  /// Return whether markup conversion should use BibTeX formatting commands.
  pub(crate) fn bibtex_markup(&self) -> bool {
    !matches!(self.mode, ConversionMode::BibLaTeX | ConversionMode::BibLaTeXMinimal)
  }

  /// Return a simple script mapping for markup grouping, if one is available.
  ///
  /// ASCII, passthrough characters, control sequences, and package mappings
  /// use ordinary conversion instead.
  pub(crate) fn script_mapping(&self, character: char) -> Option<(&'static str, &str)> {
    let chr = ordered_nfd(&character.to_string());
    // ASCII is left to ordinary conversion; minimal-mode maps already exclude
    // unflagged characters unless explicitly overridden.
    if character.is_ascii() {
      return None;
    }
    let entry = self.map.get(&chr)?;
    if entry.alt.as_ref().is_some_and(|packages| !packages.is_empty()) {
      return None;
    }
    // A custom text mapping takes precedence over its math fallback.
    let script = if entry.get(Mode::Text).is_some() { self.text_script.get(&chr)? } else { self.math_script.get(&chr)? };
    if script.argument.chars().all(|character| character.is_alphanumeric() || matches!(character, '+' | '-' | '=' | '(' | ')')) {
      return Some((script.kind.text_prefix(), &script.argument));
    }
    None
  }

  /// Add required creator grouping or mark a control-word boundary for later.
  fn braceorspace(&self, mode: Mode, text: &str, controlsequencespacer: bool) -> String {
    // Preserve the argument group and add the outer group, for example \~{\^e} becomes {\~{\^e}}.
    if mode == Mode::Text && grouped_accent(text) {
      return format!("{{{text}}}");
    }
    // https://github.com/retorquere/zotero-better-bibtex/issues/1189
    // Needed so that composite characters are counted as single characters
    // for in-text citation generation. This messes with the {} cleanup
    // so the resulting TeX will be more verbose; doing this only for
    // bibtex because biblatex doesn't appear to need it.
    //
    // Only testing .text because that's the only place (so far)
    // that these have turned up.
    if mode == Mode::Text && self.mode == ConversionMode::BibTeXCreator {
      // These patterns identify TeX forms that bibtex creator must count as one unit.
      if needs_creator_bracing(text) {
        return format!("{{{text}}}");
      }
      // Empty accent arguments count as a single character when wrapped as a group.
      // These uppercase command mappings have an empty argument and no corresponding text entry.
      if let Some(control_sequence) = text.strip_prefix('\\').and_then(|text| text.strip_suffix("{}")) {
        if ["L", "O", "AE", "AA", "DH", "DJ", "OE", "SS", "TH", "NG"].iter().any(|name| control_sequence.eq_ignore_ascii_case(name)) {
          return format!("{{\\{control_sequence}}}");
        }
      }
      // Separate a one-character accent argument so bibtex creator counts it as one unit.
      // A one-letter command with a single alphanumeric braced argument is a compact accent form.
      if let [b'\\', control_sequence, b'{', argument, b'}'] = text.as_bytes() {
        if control_sequence.is_ascii_alphabetic() && argument.is_ascii_alphanumeric() {
          return format!("{{\\{} {}}}", char::from(*control_sequence), char::from(*argument));
        }
      }
      // Group remaining composite TeX expressions unless already enclosed in braces.
      // Backslashes, script markers, and outer braces identify values needing creator grouping.
      // Count Unicode scalar values so a single multibyte character is not mistaken for a composite.
      if text.chars().count() > 2 && text.contains(['\\', '_', '^']) && !text.starts_with('{') && !text.ends_with('}') {
        return format!("{{{text}}}");
      }
    }
    format!("{text}{}", if controlsequencespacer { "\0" } else { "" })
  }

  /// Apply a known ordered-NFD mark sequence to a base mapping.
  ///
  /// Return `None` if the mark is unknown or the base lacks the mark's mode.
  /// Keep the base metadata and place the accent command inside any script.
  fn apply(&self, base_entry: &TeX, marks: &str) -> Option<TeX> {
    // Unknown marks are handled as literal text by the caller.
    let recipe = load_unicode_tables().combining.recipes.get(marks)?;
    // A control sequence must not be applied to a base that lacks its declared mode.
    base_entry.get(recipe.mode)?;
    let mut entry = base_entry.clone();
    match recipe.mode {
      // Retain only the form compatible with the selected combining entry.
      Mode::Text => entry.math = None,
      Mode::Math => entry.text = None,
    }
    transform_combined(&mut entry, |character| {
      let control_sequence = &recipe.control_sequence;
      let uses_control_word = control_sequence.bytes().any(|byte| byte.is_ascii_alphabetic());
      let is_single = character.chars().count() == 1 || is_control_word(character);
      let is_whitespace = character.chars().any(char::is_whitespace);
      if uses_control_word && is_single && !is_whitespace {
        // A space terminates a control word before its single-token argument.
        format!("\\{control_sequence} {character}")
      } else if uses_control_word || !is_single || is_whitespace {
        // Braces keep a multi-token argument together after the command.
        format!("\\{control_sequence}{{{character}}}")
      } else {
        // A control symbol can take its single-token argument directly.
        format!("\\{control_sequence}{character}")
      }
    });
    Some(entry)
  }
}

/// Apply a change to each nonempty text and math form while keeping script wrappers.
///
/// The callback receives either the complete TeX form or, for a classified
/// script, just its argument. Rebuilding scripts with braces keeps a transformed
/// multi-token argument together and allows adjacent scripts to be concatenated.
fn transform_combined(entry: &mut TeX, transform: impl Fn(&str) -> String) {
  for (mode, value) in [(Mode::Text, &mut entry.text), (Mode::Math, &mut entry.math)] {
    let Some(value) = value.as_mut().filter(|value| !value.is_empty()) else {
      // Absent and empty mappings must not gain output by applying a mark.
      continue;
    };
    let script = match mode {
      Mode::Text => ScriptMapping::text(value),
      Mode::Math => ScriptMapping::math(value),
    };
    *value = match script {
      Some(script) => {
        // Transform only the argument, then restore the wrapper so adjacent scripts can merge.
        let argument = transform(&script.argument);
        match mode {
          // Restore the original script kind with the transformed argument.
          Mode::Text => format!("{}{argument}}}", script.kind.text_prefix()),
          Mode::Math => format!("{}{{{argument}}}", script.kind.math_prefix()),
        }
      }
      None => {
        // Ordinary mappings have no script wrapper to preserve.
        transform(value)
      }
    };
  }
}

impl Translation<'_> {
  /// Convert text or markup to NFC LaTeX and retain package hints across calls.
  ///
  /// Invalid markup panics because the shared renderer reports it as an error.
  pub fn tolatex(&mut self, text: &str) -> String {
    let latex = match self.options.markup {
      Markup::Full | Markup::Minimal => {
        // Markup conversion shares the HTML renderer while retaining this transform's maps and options.
        let output = crate::html_to_latex::translate_markup(text, self.transform, self.options.markup, self.options.bracemath, self.options.preservecontrolsequencespacers).expect("invalid HTML in Unicode-to-LaTeX conversion");
        self.packages.extend(output.packages);
        output.latex
      }
      Markup::None => {
        // Plain text must bypass HTML escaping to avoid translating entity spellings.
        self.text_to_latex(text)
      }
    };
    latex.nfc().collect()
  }

  /// Convert plain text, tracking mode changes, scripts, and used packages.
  ///
  /// Flush pending scripts before mode delimiters, ordinary mappings, and the final
  /// math delimiter so script arguments remain ordered and in their selected mode.
  /// Report alternatives only for the selected stopgap key and emitted output mode.
  fn text_to_latex(&mut self, text: &str) -> String {
    let math_alpha_num = self.transform.math_alpha_num || self.math_alpha_num;
    // Output starts in text mode; each mapping may require switching modes.
    let mut mode = Mode::Text;
    // Delimiters used when switching into each mode, optionally protected by braces.
    let bracemath = self.options.bracemath;
    let delimiter = |mode| match (mode, bracemath) {
      (Mode::Math, true) => "{$",
      (Mode::Math, false) => "$",
      (Mode::Text, true) => "$}",
      (Mode::Text, false) => "$",
    };
    let mut latex = String::new();
    let mut script = ScriptRun::default();
    // Minimal input must remain unchanged until final NFC, including equal-class marks.
    let normalized = if self.transform.mode.is_minimal() { std::borrow::Cow::Borrowed(text) } else { std::borrow::Cow::Owned(ordered_nfd(text)) };
    // Minimal modes match only their filtered table; other modes also synthesize
    // combining sequences using the full Unicode mapping and accent recipes.
    let units: Box<dyn Iterator<Item = Char<'_>> + '_> = if self.transform.mode.is_minimal() { Box::new(minimal_chars(&normalized, &self.transform.map)) } else { Box::new(chars(&normalized)) };
    for chr in units {
      let mut following = Vec::new();
      // Combining resolution may select a shorter mapped prefix or the base instead.
      let mut stopgap_key = chr.matched();
      let mapped = match chr {
        // The minimal table is already filtered; absent keys pass through below.
        Char::Single(single) => self.transform.map.get(single).cloned(),

        Char::Tie(tie) => {
          // The tie sequence has a readable fallback when no explicit tie mapping exists.
          Some(self.transform.map.get(tie).cloned().unwrap_or_else(|| TeX::in_mode(Mode::Text, "ia".into())))
        }

        Char::Combined { matched, base, marks } => {
          let mapped_base = self.transform.map.get(base);
          // Keep both forms so math-only accents can apply even when math_alpha_num is off.
          // If no mark resolves, the unmapped base follows the configured ASCII text policy below.
          let base_entry = mapped_base.cloned().unwrap_or_else(|| TeX {
            text: Some(base.into()),
            math: Some(base.into()),
            ..TeX::default()
          });
          // Try full and progressively shorter mark prefixes at UTF-8 boundaries.
          // `end` counts bytes, so it can also identify the remaining marks without
          // splitting a multi-byte Unicode scalar. At each length, an exact input
          // mapping wins over combining the base with the same prefix's control sequence.
          let (mut entry, consumed) = std::iter::once(marks.len())
            .chain(marks.char_indices().map(|(index, _)| index).rev())
            .find_map(|end| {
              if let Some(mapped) = self.transform.map.get(&matched[..base.len() + end]) {
                // A direct mapping retains its own text/math forms and metadata.
                stopgap_key = &matched[..base.len() + end];
                Some((mapped.clone(), end))
              } else if end == 0 {
                // The unmarked base always resolves, even if it has no explicit mapping.
                // `find_map` may invoke its closure repeatedly, so it cannot move
                // the captured base entry out; clone it for the owned result.
                stopgap_key = base;
                Some((base_entry.clone(), end))
              } else {
                // Apply a combining entry only if its mode is available in the base.
                // Otherwise try shorter prefixes; record consumed bytes on success.
                self.transform.apply(&base_entry, &marks[..end]).map(|mapped| {
                  stopgap_key = base;
                  (mapped, end)
                })
              }
            })
            .expect("the empty combining prefix resolves to the base");

          // An exact prefix mapping, a mapped base, or an applied combining
          // prefix already determines the available output modes.
          let mut has_mapping = mapped_base.is_some() || consumed > 0;
          // Compatible marks update the base, even after an incompatible mark.
          // Queue incompatible and unknown marks for separate output after the base.
          for mark in marks[consumed..].chars() {
            let mut buffer = [0; 4];
            let mark = mark.encode_utf8(&mut buffer);
            if let Some(mapped) = self.transform.apply(&entry, mark) {
              // Keep modifying the base so later compatible marks can still apply.
              entry = mapped;
              has_mapping = true;
            } else if let Some(recipe) = load_unicode_tables().combining.recipes.get(mark) {
              // A known mark in the wrong mode gets its own empty argument.
              following.push(TeX::in_mode(recipe.mode, format!("\\{}{{}}", recipe.control_sequence)));
            } else {
              // Give an unknown combining mark a space base so it does not attach to preceding output.
              following.push(TeX::in_mode(Mode::Text, format!(" {mark}")));
            }
          }
          // An unmapped base initially has both forms so math-only accents can
          // apply. If no mapping or accent resolved, restore the same ASCII
          // passthrough policy as TeX::text: keep math only for alphanumerics
          // when enabled. This combined-character path bypasses TeX::text.
          // Resolved mappings and accents retain their own available modes.
          if !has_mapping && (!math_alpha_num || entry.math.as_ref().is_some_and(|math| !math.bytes().all(|b| b.is_ascii_alphanumeric()))) {
            entry.math = None;
          }
          Some(entry)
        }
      };

      let was_mapped = mapped.is_some();
      // Preserve unsupported characters verbatim rather than dropping them.
      let mapped = mapped.unwrap_or_else(|| TeX::text(chr.matched().into(), math_alpha_num));
      for (part, mapped) in std::iter::once(mapped).chain(following).enumerate() {
        // Math spans prefer math forms; other text stays in the current mode when possible.
        if (self.math_alpha_num && mode == Mode::Text && mapped.get(Mode::Math).is_some()) || mapped.get(mode).is_none() {
          // Finish scripts in their original mode before inserting the delimiter.
          script.flush(&mut latex, self.transform, mode == Mode::Math);
          mode = mode.other();
          latex.push_str(delimiter(mode));
        }
        // A mapping may have no TeX in the final active mode; skip that unit.
        let Some(text) = mapped.get(mode) else {
          continue;
        };
        // Combined mappings can change the base's script argument, so classify the
        // resulting TeX rather than reusing the original base's cached argument.
        let combined_script = if part == 0 && matches!(chr, Char::Combined { .. }) && was_mapped {
          match mode {
            // Classify the transformed base in the mode actually being emitted.
            Mode::Math => ScriptMapping::math(text),
            Mode::Text => ScriptMapping::text(text),
          }
        } else {
          // Separate marks and passed-through sequences are not transformed scripts.
          None
        };
        let script_mapping = if part != 0 {
          // Standalone marks must not be merged as part of the base's script.
          None
        } else if matches!(chr, Char::Combined { .. }) {
          // Combined mappings need the freshly classified script argument.
          combined_script.as_ref()
        } else if was_mapped {
          // Single-character mappings can use their precomputed classification.
          match mode {
            Mode::Math => self.transform.math_script.get(chr.matched()),
            Mode::Text => self.transform.text_script.get(chr.matched()),
          }
        } else {
          // Passed-through text must not acquire a script mapping.
          None
        };
        if let Some(script_mapping) = script_mapping {
          script.append(&mut latex, self.transform, mode, script_mapping, mapped.control_sequence_spacer(mode));
        } else {
          // Ordinary math or text mappings end the active script without inspecting emitted TeX.
          script.flush(&mut latex, self.transform, false);
          latex.push_str(&self.transform.braceorspace(mode, text, mapped.control_sequence_spacer(mode)));
        }
        if let Some(packages) = mapped.alt {
          // Report packages required for the selected alternate mapping to the caller.
          self.packages.extend(packages);
        }
        if part == 0 && was_mapped {
          // Following marks are separate output; only the selected base or prefix can
          // contribute its stopgap candidates, in the mode actually emitted.
          if let Some(packages) = self.transform.stopgaps.get(stopgap_key).and_then(|stopgap| stopgap.packages(mode)) {
            self.packages.extend(packages.iter().cloned());
          }
        }
      }
    }
    // Emit any pending script before closing the final math run.
    script.flush(&mut latex, self.transform, false);
    if mode == Mode::Math {
      latex.push_str(delimiter(Mode::Text));
    }
    if !self.options.preservecontrolsequencespacers {
      latex = replace_control_sequence_spacers(&latex);
    }
    latex
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::TransformConfig;
  use std::hint::black_box;
  use std::time::Instant;

  /// Compare indexed-map and sorted-vector lookup using the loaded recipe table.
  #[test]
  #[ignore]
  fn benchmark_combining_recipe_lookups() {
    let map = &load_unicode_tables().combining.recipes;
    let mut sorted: Vec<_> = map.iter().collect();
    sorted.sort_unstable_by_key(|(key, _)| key.as_str());
    let queries: Vec<_> = map.keys().map(String::as_str).chain(["\u{0301}\u{0300}", "\u{0338}", "\u{10ffff}"]).collect();
    let iterations = 1_000_000;

    let start = Instant::now();
    for index in 0..iterations {
      black_box(map.get(black_box(queries[index % queries.len()])));
    }
    let map_elapsed = start.elapsed();

    let start = Instant::now();
    for index in 0..iterations {
      let query = black_box(queries[index % queries.len()]);
      black_box(sorted.binary_search_by(|(key, _)| key.as_str().cmp(query)).ok().map(|index| sorted[index].1));
    }
    let vec_elapsed = start.elapsed();
    eprintln!("{} recipes; map={map_elapsed:?}; sorted_vec={vec_elapsed:?}", map.len());
  }

  /// Preserve the distinct case rules of creator forms and the shared control-word suffix check.
  #[test]
  fn creator_group_patterns_preserve_case_and_separator_rules() {
    for (text, expected) in [
      ("x{", true),
      ("\u{00e9}{", true),
      ("{{", false),
      ("{", false),
      ("\\'e", true),
      ("\\'E", true),
      ("\\'\u{00e9}", false),
      ("\\^\\i", true),
      ("\\^\\j", true),
      ("\\^i", false),
      ("\\^I", false),
      ("\\^\\I", true),
      ("\\alpha", true),
      ("prefix\\Alpha", true),
      ("prefix\\Alpha01", true),
      ("prefix\\Alpha2", false),
      ("\\", false),
    ] {
      assert_eq!(needs_creator_bracing(text), expected, "{text:?}");
    }
  }

  /// Cover grouping, normalization, math transitions, minimal passthrough, and spacing.
  #[test]
  fn translation_regressions() {
    for (mode, input, expected) in [
      (ConversionMode::BibLaTeX, "\u{00a3}\u{00a3}p", "\\pounds\\pounds p"),
      (ConversionMode::BibTeX, "k\u{22c5}p", "k$\\cdot$p"),
      (ConversionMode::BibTeX, "\u{27e8}00", "$\\langle$00"),
      (ConversionMode::BibLaTeX, "K\u{0305}", "$\\overline K$"),
      (ConversionMode::BibTeXCreator, "Nguy\u{1ec5}n, Xu\u{00e2}n Th\u{1eaf}ng", "Nguy{\\~{\\^e}}n, Xu{\\^a}n Th{\\u{\\'a}}ng"),
      (ConversionMode::BibLaTeX, "hello\nworld", "hello\nworld"),
      (ConversionMode::BibLaTeXMinimal, "\u{00f1}", "\u{00f1}"),
      (ConversionMode::BibTeXMinimal, "+<=>`|", "+$<$=$>$`|"),
      (ConversionMode::BibLaTeXMinimal, "+<=>`|", "+$<$=$>$`|"),
      (ConversionMode::BibTeXMinimal, "\u{01f3} \u{03a9} {", "dz \u{03a9} \\textbraceleft"),
      (ConversionMode::BibLaTeXMinimal, "\u{01f3} \u{03a9} {", "dz \u{03a9} \\{"),
      (ConversionMode::BibLaTeX, "\u{1d43}\u{1d47}", "\\textsuperscript{ab}"),
      (ConversionMode::BibLaTeX, "\u{2093}\u{2091}", "\\textsubscript{xe}"),
      (ConversionMode::BibLaTeX, "O\u{2087}\u{208b}\u{2093}", "O$_{7-x}$"),
      (ConversionMode::BibTeX, "O\u{2077}\u{207b}\u{2071} test", "O$^{7-i}$ test"),
    ] {
      assert_eq!(Transform::new(TransformConfig { mode, ..TransformConfig::default() }).unwrap().with_options(TranslateOptions::default()).tolatex(input), expected);
    }
  }

  /// Map only flagged characters and explicit overrides, preserving other input until NFC.
  #[test]
  fn minimal_mappings_and_normalization() {
    let charmap: CharMap = [
      ("x\u{0301}".into(), TeX::in_mode(Mode::Text, "override".into())),
      ("x\u{0301}y".into(), TeX::in_mode(Mode::Text, "longer".into())),
      ("=\u{0338}".into(), TeX::in_mode(Mode::Math, "mapped".into())),
    ]
    .into_iter()
    .collect();
    for mode in [ConversionMode::BibTeXMinimal, ConversionMode::BibLaTeXMinimal] {
      let transform = Transform::new(TransformConfig {
        mode,
        mappings: MapOptions {
          charmap: Some(charmap.clone()),
          ..MapOptions::default()
        },
        ..TransformConfig::default()
      })
      .unwrap();
      let mut translated = transform.with_options(TranslateOptions::default());
      for (input, expected) in [
        ("\u{00e9}", "\u{00e9}"),
        ("e\u{0301}", "\u{00e9}"),
        ("\u{03a9}\u{0301}", "\u{038f}"),
        ("\u{6f22}\u{0301}", "\u{6f22}\u{0301}"),
        ("\u{01c5}\u{0301}", "\u{01c5}\u{0301}"),
        ("x\u{0301}", "override"),
        ("x\u{0301}y", "longer"),
        ("#\u{0301}", "\\#\u{0301}"),
        ("a\u{0301}\u{0300}", "\u{00e1}\u{0300}"),
        ("a\u{0300}\u{0301}", "\u{00e0}\u{0301}"),
        ("\u{226e}", "\u{226e}"),
      ] {
        assert_eq!(translated.tolatex(input), expected);
      }
      assert_eq!(translated.tolatex("=\u{0338}"), "$mapped$");
      if mode == ConversionMode::BibTeXMinimal {
        let mut markup = transform.with_options(TranslateOptions { markup: Markup::Full, ..TranslateOptions::default() });
        assert_eq!(markup.tolatex("<i>\u{00e9} & \u{03a9}</i>").nfc().collect::<String>(), "\\emph{\u{00e9} \\& \u{03a9}}");
      }
    }

    let transform = Transform::new(TransformConfig {
      mode: ConversionMode::BibTeX,
      mappings: MapOptions { charmap: Some(charmap), ..MapOptions::default() },
      ..TransformConfig::default()
    })
    .unwrap();
    assert_eq!(transform.with_options(TranslateOptions::default()).tolatex("x\u{0301}"), "override");
  }

  /// Honor explicit ASCII overrides after selecting each minimal mapping table.
  #[test]
  fn minimal_ascii_overrides() {
    for mode in [ConversionMode::BibTeXMinimal, ConversionMode::BibLaTeXMinimal] {
      let transform = Transform::new(TransformConfig {
        mode,
        mappings: MapOptions { ascii: Some("{".into()), ..MapOptions::default() },
        ..TransformConfig::default()
      })
      .unwrap();
      assert_eq!(transform.with_options(TranslateOptions::default()).tolatex("{"), "\\textbraceleft");
    }
  }

  /// Report the package of a selected mapping, not packages offering unused alternatives.
  #[test]
  fn packages_follow_selected_mappings() {
    let default = Transform::new(TransformConfig::default()).unwrap();
    let mut translated = default.with_options(TranslateOptions::default());
    assert_eq!(translated.tolatex("\u{2192}"), "$\\rightarrow$");
    assert!(translated.packages.is_empty());

    let selected = Transform::new(TransformConfig {
      mappings: MapOptions {
        packages: vec!["textcomp".into()],
        text: Some("\u{2192}".into()),
        ..MapOptions::default()
      },
      ..TransformConfig::default()
    })
    .unwrap();
    let mut translated = selected.with_options(TranslateOptions::default());
    assert_eq!(translated.tolatex("plain"), "plain");
    assert!(translated.packages.is_empty());
    assert_eq!(translated.tolatex("\u{2192}"), "\\textrightarrow");
    assert_eq!(translated.packages.iter().map(String::as_str).collect::<Vec<_>>(), ["textcomp"]);

    let custom = [("\u{2192}".into(), TeX::in_mode(Mode::Text, "arrow".into()))].into_iter().collect();
    let overridden = Transform::new(TransformConfig {
      mappings: MapOptions {
        packages: vec!["textcomp".into()],
        charmap: Some(custom),
        ..MapOptions::default()
      },
      ..TransformConfig::default()
    })
    .unwrap();
    let mut translated = overridden.with_options(TranslateOptions::default());
    assert_eq!(translated.tolatex("\u{2192}"), "arrow");
    assert!(translated.packages.is_empty());
  }

  /// Report candidates only for stopgaps retained after mapping selection.
  #[test]
  fn stopgap_packages_follow_selected_mappings() {
    let default = Transform::new(TransformConfig::default()).unwrap();
    let mut translated = default.with_options(TranslateOptions::default());
    assert_eq!(translated.tolatex("\u{0391}\u{2501}\u{0391}"), "$A$=$A$");
    assert_eq!(translated.packages.iter().map(String::as_str).collect::<Vec<_>>(), ["unicode-math", "pmboxdraw"]);

    let mut translated = default.with_options(TranslateOptions::default());
    translated.tolatex("\u{2501}\u{0301}");
    assert_eq!(translated.packages.iter().map(String::as_str).collect::<Vec<_>>(), ["pmboxdraw"]);

    let mut translated = default.with_options(TranslateOptions::default());
    translated.tolatex("\u{2112}");
    assert_eq!(translated.packages.iter().map(String::as_str).collect::<Vec<_>>(), ["mathrsfs", "unicode-math"]);

    let mut translated = default.with_options(TranslateOptions::default());
    translated.tolatex("\u{24b6}");
    assert!(translated.packages.is_empty());

    let selected = Transform::new(TransformConfig {
      mappings: MapOptions {
        packages: vec!["unicode-math".into()],
        ..MapOptions::default()
      },
      ..TransformConfig::default()
    })
    .unwrap();
    let mut translated = selected.with_options(TranslateOptions::default());
    assert_eq!(translated.tolatex("\u{0391}"), "$\\mupAlpha$");
    assert_eq!(translated.packages.iter().map(String::as_str).collect::<Vec<_>>(), ["unicode-math"]);

    let selected = Transform::new(TransformConfig {
      mappings: MapOptions {
        packages: vec!["mathrsfs".into()],
        ..MapOptions::default()
      },
      ..TransformConfig::default()
    })
    .unwrap();
    let mut translated = selected.with_options(TranslateOptions::default());
    translated.tolatex("\u{2112}");
    assert_eq!(translated.packages.iter().map(String::as_str).collect::<Vec<_>>(), ["mathrsfs"]);

    let custom = [("\u{0391}".into(), TeX::in_mode(Mode::Text, "custom".into()))].into_iter().collect();
    let overridden = Transform::new(TransformConfig {
      mappings: MapOptions { charmap: Some(custom), ..MapOptions::default() },
      ..TransformConfig::default()
    })
    .unwrap();
    let mut translated = overridden.with_options(TranslateOptions::default());
    assert_eq!(translated.tolatex("\u{0391}"), "custom");
    assert!(translated.packages.is_empty());

    let minimal = Transform::new(TransformConfig {
      mode: ConversionMode::BibLaTeXMinimal,
      ..TransformConfig::default()
    })
    .unwrap();
    let mut translated = minimal.with_options(TranslateOptions::default());
    assert_eq!(translated.tolatex("\u{0391}"), "\u{0391}");
    assert!(translated.packages.is_empty());
  }

  /// Exercise plain text and both markup paths through the public translator.
  #[test]
  fn translation_markup_modes() {
    let transform = Transform::new(TransformConfig {
      mode: ConversionMode::BibTeX,
      ..TransformConfig::default()
    })
    .unwrap();
    let mut plain = transform.with_options(TranslateOptions::default());
    assert_eq!(plain.tolatex("a & b"), "a \\& b");

    let mut minimal = transform.with_options(TranslateOptions { markup: Markup::Minimal, ..TranslateOptions::default() });
    assert_eq!(minimal.tolatex("<i>word</i>"), "\\emph{word}");

    let mut full = transform.with_options(TranslateOptions { markup: Markup::Full, ..TranslateOptions::default() });
    assert_eq!(full.tolatex("<strong>word</strong>"), "\\textbf{word}");
    assert_eq!(full.tolatex("<I>word</I>"), "\\emph{word}");
  }

  /// Resolve long mark runs after ordering their marks by CCC and code point.
  #[test]
  fn combining_marks_use_deterministic_order() {
    let marks = "\u{0301}\u{0327}\u{0323}\u{0300}\u{0315}\u{0308}";
    assert_eq!(ordered_nfd("x\u{0301}\u{0327}"), ordered_nfd("x\u{0327}\u{0301}"));
    assert_eq!(ordered_nfd("x\u{0301}\u{0300}"), ordered_nfd("x\u{0300}\u{0301}"));
    let charmap = [("x".into(), TeX::in_mode(Mode::Text, "B".into())), (format!("x{marks}"), TeX::in_mode(Mode::Text, "mapped".into()))].into_iter().collect();
    let transform = Transform::new(TransformConfig {
      mappings: MapOptions { charmap: Some(charmap), ..MapOptions::default() },
      ..TransformConfig::default()
    })
    .unwrap();
    let mut translated = transform.with_options(TranslateOptions::default());

    assert_eq!(translated.tolatex(&format!("x{marks}")), "mapped");
    assert_eq!(translated.tolatex("x\u{0327}\u{0301}\u{0323}\u{0300}\u{0315}\u{0308}"), "mapped");
    assert_eq!(translated.tolatex("x\u{0327}\u{0323}\u{0301}\u{0308}\u{0300}\u{0315}"), "mapped");
  }

  /// Prefer the longest resolvable prefix and keep an exact mapping's own mode.
  #[test]
  fn combining_prefix_precedence_and_mode() {
    let charmap = [
      ("x".into(), TeX::in_mode(Mode::Text, "B".into())),
      ("x\u{0301}".into(), TeX::in_mode(Mode::Math, "Y".into())),
      ("z".into(), TeX::in_mode(Mode::Text, "Z".into())),
      ("z\u{0301}\u{0304}".into(), TeX::in_mode(Mode::Math, "W".into())),
    ]
    .into_iter()
    .collect();
    let transform = Transform::new(TransformConfig {
      mappings: MapOptions { charmap: Some(charmap), ..MapOptions::default() },
      ..TransformConfig::default()
    })
    .unwrap();
    let mut translated = transform.with_options(TranslateOptions::default());

    assert_eq!(translated.tolatex("x\u{0301}"), "$Y$");
    assert_eq!(translated.tolatex("x\u{0301}\u{0315}"), "$Y$ \u{0315}");
    assert_eq!(translated.tolatex("x\u{0301}\u{0304}"), "\\textacutemacron B");
    assert_eq!(translated.tolatex("z\u{0301}\u{0304}"), "$W$");
  }

  /// Emit incompatible or unknown marks separately while applying later compatible marks.
  #[test]
  fn combining_unmapped_marks_and_base_modes() {
    let charmap = [("x".into(), TeX::in_mode(Mode::Text, "B".into())), ("y".into(), TeX::in_mode(Mode::Math, "C".into()))].into_iter().collect();
    let transform = Transform::new(TransformConfig {
      mappings: MapOptions { charmap: Some(charmap), ..MapOptions::default() },
      ..TransformConfig::default()
    })
    .unwrap();
    let mut translated = transform.with_options(TranslateOptions::default());

    assert_eq!(translated.tolatex("x\u{0315}"), "B \u{0315}");
    assert_eq!(translated.tolatex("x\u{0320}\u{0301}"), "\\'B \u{0320}");
    assert_eq!(translated.tolatex("y\u{0301}"), "$C${\\'{}}");
    assert_eq!(translated.tolatex("y\u{0315}"), "$C$ \u{0315}");
    assert_eq!(translated.tolatex("x\u{0305}"), "B$\\overline{}$");
    assert_eq!(translated.tolatex("x\u{0305}\u{0308}"), "\\\"B$\\overline{}$");
    assert_eq!(translated.tolatex("\u{e000}\u{0315}"), "\u{e000} \u{0315}");
    assert_eq!(translated.tolatex("\u{e000}\u{0305}"), "$\\overline \u{e000}$");
    assert_eq!(translated.tolatex("y\u{e000}\u{0305}"), "$C\\overline \u{e000}$");
    assert_eq!(translated.tolatex("\u{e000}\u{0320}\u{0305}"), "$\\overline \u{e000}$ \u{0320}");
    assert_eq!(translated.tolatex("\u{e000}\u{0301}\u{0305}"), "\\'\u{e000}$\\overline{}$");
    assert_eq!(translated.tolatex("\u{e000}\u{0305}\u{0308}"), "$\\overline \u{e000}${\\\"{}}");

    let mut braced = transform.with_options(TranslateOptions { bracemath: true, ..TranslateOptions::default() });
    assert_eq!(braced.tolatex("x\u{0305}"), "B{$\\overline{}$}");
    assert_eq!(braced.tolatex("y\u{0315}"), "{$C$} \u{0315}");
  }

  /// Apply marks inside text and math script arguments before concatenating runs.
  #[test]
  fn combining_marks_preserve_script_concatenation() {
    let charmap = [
      ("x".into(), TeX::in_mode(Mode::Math, "^a".into())),
      ("y".into(), TeX::in_mode(Mode::Math, "^b".into())),
      ("s".into(), TeX::in_mode(Mode::Text, "\\textsuperscript{a}".into())),
      ("t".into(), TeX::in_mode(Mode::Text, "\\textsuperscript{b}".into())),
    ]
    .into_iter()
    .collect();
    let transform = Transform::new(TransformConfig {
      mappings: MapOptions { charmap: Some(charmap), ..MapOptions::default() },
      ..TransformConfig::default()
    })
    .unwrap();
    let mut translated = transform.with_options(TranslateOptions::default());

    assert_eq!(translated.tolatex("x\u{0301}y"), "$^a${\\'{}}$^b$");
    assert_eq!(translated.tolatex("x\u{0305}y"), "$^{\\overline ab}$");
    assert_eq!(translated.tolatex("s\u{0301}t"), "\\textsuperscript{\\'ab}");
    assert_eq!(translated.tolatex("x\u{0315}y"), "$^a$ \u{0315}$^b$");
  }

  /// Check that generated map keys use deterministic mark order.
  #[test]
  fn generated_unicode_table_keys_are_ordered() {
    let tables = load_unicode_tables();
    for (chr, _) in &tables.unicode2latex.base {
      assert_eq!(ordered_nfd(chr), *chr, "misordered mapping key: {chr:?}");
    }
    for (_, map) in &tables.unicode2latex.package {
      for (chr, _) in map {
        assert_eq!(ordered_nfd(chr), *chr, "misordered package mapping key: {chr:?}");
      }
    }
    for chr in tables.combining.recipes.keys() {
      assert_eq!(ordered_nfd(chr), *chr, "misordered combining recipe key: {chr:?}");
    }
  }

  /// Ensure both public APIs use the same HTML renderer and preserve the caller's transform.
  #[test]
  fn shared_html_markup_renderer() {
    let source = "<A HREF='https://example.test/a'>link</A><TD>left</TD><TD>right</TD>";
    let transform = Transform::new(TransformConfig {
      mode: ConversionMode::BibTeX,
      ..TransformConfig::default()
    })
    .unwrap();
    let mut translated = transform.with_options(TranslateOptions { markup: Markup::Full, ..TranslateOptions::default() });
    let actual = translated.tolatex(source);

    let converter = crate::Transform::new(crate::TransformConfig {
      mode: ConversionMode::BibTeX,
      bibtex: true,
      ..crate::TransformConfig::default()
    })
    .unwrap();
    let expected = converter
      .tolatex(
        source,
        crate::html_to_latex::TransformOptions {
          html: true,
          title_case: false,
          ..crate::html_to_latex::TransformOptions::default()
        },
      )
      .unwrap()
      .latex;
    assert_eq!(actual, expected);
    assert_eq!(actual, "\\href{https://example.test/a}{link} left  right ");

    let charmap = [(
      "\u{03a9}".into(),
      TeX {
        math: Some("\\Omega".into()),
        alt: Some(vec!["custom-package".into()]),
        ..TeX::default()
      },
    )]
    .into_iter()
    .collect();
    let mapped = Transform::new(TransformConfig {
      mode: ConversionMode::BibTeX,
      mappings: MapOptions { charmap: Some(charmap), ..MapOptions::default() },
      ..TransformConfig::default()
    })
    .unwrap();
    let mut translated = mapped.with_options(TranslateOptions {
      markup: Markup::Full,
      bracemath: true,
      ..TranslateOptions::default()
    });
    assert_eq!(translated.tolatex("<b>\u{03a9}</b>"), "\\textbf{{$\\Omega$}}");
    assert_eq!(translated.packages.iter().map(String::as_str).collect::<Vec<_>>(), ["custom-package"]);
    let mut translated = mapped.with_options(TranslateOptions { markup: Markup::Full, ..TranslateOptions::default() });
    assert_eq!(translated.tolatex("<b>\u{03a9}</b>"), "\\textbf{$\\Omega$}");
  }

  /// Preserve line-break decisions across nested and empty HTML nodes.
  #[test]
  fn html_line_breaks_across_nodes() {
    let transform = Transform::new(TransformConfig {
      mode: ConversionMode::BibTeX,
      ..TransformConfig::default()
    })
    .unwrap();
    let mut full = transform.with_options(TranslateOptions { markup: Markup::Full, ..TranslateOptions::default() });

    assert_eq!(full.tolatex("<span><br>start</span>"), "\nstart");
    assert_eq!(full.tolatex("a<span><!-- comment --><span></span><br>b</span><br>c"), "a\\\\\nb\\\\\nc");
    assert_eq!(full.tolatex("a\n<span><br>b</span>"), "a\n\nb");
    assert_eq!(full.tolatex("a<i><br>b</i><br>c"), "a\\emph{\\\\\nb}\\\\\nc");
  }

  /// Preserve disallowed source tags while translating allowlisted tags and text normally.
  #[test]
  fn minimal_markup_preserves_disallowed_tags() {
    let transform = Transform::new(TransformConfig {
      mode: ConversionMode::BibTeX,
      ..TransformConfig::default()
    })
    .unwrap();
    let mut minimal = transform.with_options(TranslateOptions { markup: Markup::Minimal, ..TranslateOptions::default() });
    let mut plain = transform.with_options(TranslateOptions::default());

    let source = "<widget title=\"a > b\"><I>word</I></widget>";
    let opening = plain.tolatex("<widget title=\"a > b\">");
    let closing = plain.tolatex("</widget>");
    assert_eq!(minimal.tolatex(source), format!("{opening}\\emph{{word}}{closing}"));
    assert_eq!(minimal.tolatex("<I>word</I>"), "\\emph{word}");
    assert_eq!(minimal.tolatex("a & b"), plain.tolatex("a & b"));

    assert_eq!(minimal.tolatex("<em>word</em>"), "\\emph{word}");
  }

  /// Ignore declarations in full markup and preserve non-allowlisted wrappers in minimal markup.
  #[test]
  fn html_parser_recovery_and_literal_wrappers() {
    let transform = Transform::new(TransformConfig {
      mode: ConversionMode::BibTeX,
      ..TransformConfig::default()
    })
    .unwrap();
    let mut full = transform.with_options(TranslateOptions { markup: Markup::Full, ..TranslateOptions::default() });
    assert_eq!(full.tolatex("<!doctype><b>word</b>"), "\\textbf{word}");
    let mut minimal = transform.with_options(TranslateOptions { markup: Markup::Minimal, ..TranslateOptions::default() });
    let mut plain = transform.with_options(TranslateOptions::default());
    let opening = plain.tolatex("<widget title=\"a > b\">");
    let closing = plain.tolatex("</widget>");
    assert_eq!(minimal.tolatex("<widget title=\"a > b\"><b>x</b></widget>"), format!("{opening}\\textbf{{x}}{closing}"));
  }

  /// Ensure the converter and unified table agree on a real configured mapping.
  #[test]
  fn generated_table_matches_converter() {
    let expected = load_unicode_tables().unicode2latex.base.get("\u{00a3}").and_then(|tex| tex.text.as_deref()).unwrap();
    assert_eq!(expected, "\\pounds");
    let actual = Transform::new(TransformConfig::default()).unwrap().with_options(TranslateOptions::default()).tolatex("\u{00a3}");
    assert_eq!(actual, expected);
  }

  /// Check that the unified payload rejects truncated, trailing, and duplicate data.
  #[test]
  fn unified_table_validates_serialized_entries() {
    use crate::unicode_tables::MappingModes;
    let entries = vec![(
      "key".to_owned(),
      UnicodeMapping {
        modes: MappingModes::Shared(String::new()),
        combining: None,
      },
    )];
    let blob = UnicodeTablesBlob { latex2unicode: entries, ..UnicodeTablesBlob::default() };
    let encoded = postcard::to_allocvec(&blob).unwrap();
    let decoded = decode_unicode_tables(&encoded).unwrap();
    let entry = decoded.latex2unicode.get("key").unwrap();
    assert_eq!(entry.text(), Some(""));
    assert_eq!(entry.math(), Some(""));
    assert!(decoded.latex2unicode.get("other").is_none());
    assert!(decode_unicode_tables(&encoded[..encoded.len() - 1]).is_err());
    let mut trailing = encoded;
    trailing.push(0);
    assert!(decode_unicode_tables(&trailing).is_err());
    let duplicates = UnicodeTablesBlob {
      latex2unicode: vec![("key".to_owned(), UnicodeMapping::default()), ("key".to_owned(), UnicodeMapping::default())],
      ..UnicodeTablesBlob::default()
    };
    assert!(decode_unicode_tables(&postcard::to_allocvec(&duplicates).unwrap()).is_err());
  }

  /// Expand compatibility ligatures for every mode while preserving the reverse IJ control sequence.
  #[test]
  fn ligatures_are_unidirectional() {
    for mode in [ConversionMode::BibLaTeXMinimal, ConversionMode::BibTeX, ConversionMode::BibLaTeX] {
      let transform = Transform::new(TransformConfig { mode, ..TransformConfig::default() }).unwrap();
      assert_eq!(
        transform.with_options(TranslateOptions::default()).tolatex("\u{01f3} \u{fb00} \u{fb01} \u{fb02} \u{fb03} \u{fb04} \u{fb06} \u{0133} \u{01c9} \u{01cc}"),
        "dz ff fi fl ffi ffl st ij lj nj"
      );
    }
    let reverse = load_unicode_tables().latex2unicode.get("\\ij").unwrap();
    assert_eq!(reverse.text(), Some("\u{0133}"));
  }

  /// Keep settings and package hints independent across contexts borrowing the same transform.
  #[test]
  fn independent_translation_contexts() {
    let charmap = [
      (
        "x".into(),
        TeX {
          math: Some("X".into()),
          alt: Some(vec!["package-a".into()]),
          ..TeX::default()
        },
      ),
      (
        "y".into(),
        TeX {
          text: Some("\\foo".into()),
          alt: Some(vec!["package-b".into()]),
          ..TeX::default()
        },
      ),
      (
        "z".into(),
        TeX {
          text: Some("Z".into()),
          alt: Some(vec!["package-c".into()]),
          ..TeX::default()
        },
      ),
    ]
    .into_iter()
    .collect();
    let template = Transform::new(TransformConfig {
      mappings: MapOptions { charmap: Some(charmap), ..MapOptions::default() },
      ..TransformConfig::default()
    })
    .unwrap();
    let mut converter = template.with_options(TranslateOptions {
      bracemath: true,
      preservecontrolsequencespacers: true,
      ..TranslateOptions::default()
    });

    assert!(converter.packages.is_empty());
    converter.packages.insert("initial".to_string());
    assert_eq!(converter.tolatex("x"), "{$X$}");
    let mut copy = converter.clone();
    assert_eq!(converter.tolatex("y"), "\\foo\0");
    assert_eq!(copy.tolatex("x"), "{$X$}");
    assert_eq!(copy.tolatex("z"), "Z");
    assert_eq!(converter.packages.iter().map(String::as_str).collect::<Vec<_>>(), ["initial", "package-a", "package-b"]);
    assert_eq!(copy.packages.iter().map(String::as_str).collect::<Vec<_>>(), ["initial", "package-a", "package-c"]);

    let mut reset = template.with_options(TranslateOptions::default());
    assert!(reset.packages.is_empty());
    assert_eq!(reset.tolatex("x"), "$X$");
    assert_eq!(reset.tolatex("y"), "\\foo");
    assert_eq!(reset.packages.iter().map(String::as_str).collect::<Vec<_>>(), ["package-a", "package-b"]);
  }

  /// Recognize Unicode whitespace and preserve ordered replacement behavior for adjacent markers.
  #[test]
  fn control_sequence_spacers() {
    assert_eq!(replace_control_sequence_spacers("\\S\0 next\0, x\0y\0"), "\\S{} next, x y");
    assert_eq!(replace_control_sequence_spacers("\0\u{feff}\0\u{0085}\0\0x"), "\u{feff}{}\u{0085} x");
    assert_eq!(replace_control_sequence_spacers("\0\0 "), "{} ");
    assert_eq!(replace_control_sequence_spacers("\\leqslant\0<"), "\\leqslant<");
    assert_eq!(replace_control_sequence_spacers("\\leqslant\0+"), "\\leqslant+");
    assert_eq!(replace_control_sequence_spacers("\\leqslant\01"), "\\leqslant 1");
    assert_eq!(replace_control_sequence_spacers("\\leqslant\0x"), "\\leqslant x");
    assert_eq!(replace_control_sequence_spacers("a\r\nb\rc"), "a\nbc");
    assert_eq!(replace_control_sequence_spacers("caf\u{00e9}\r\u{2029}next"), "caf\u{00e9}\n\nnext");
    assert_eq!(replace_control_sequence_spacers("\\cmd\0\r\u{2029}next"), "\\cmd{}\n\nnext");
    assert_eq!(replace_control_sequence_spacers("\0\0a\0\u{2003}\0\u{00e9}\0"), " a{}\u{2003}\u{00e9}");
  }

  /// Select automatic and explicit spacer flags by mode, including inside script runs.
  #[test]
  fn mode_specific_control_sequence_spacers() {
    let charmap = [
      (
        "x".into(),
        TeX {
          text: Some("X".into()),
          math: Some("\\alpha".into()),
          ..TeX::default()
        },
      ),
      (
        "y".into(),
        TeX {
          text: Some("\\beta".into()),
          math: Some("Y".into()),
          ..TeX::default()
        },
      ),
      (
        "z".into(),
        TeX {
          text: Some("Z".into()),
          math: Some("Z".into()),
          textcontrolsequencespacer: true,
          ..TeX::default()
        },
      ),
      (
        "w".into(),
        TeX {
          text: Some("W".into()),
          math: Some("W".into()),
          mathcontrolsequencespacer: true,
          ..TeX::default()
        },
      ),
      (
        "s".into(),
        TeX {
          text: Some("\\textsuperscript{a}".into()),
          math: Some("\\alpha".into()),
          ..TeX::default()
        },
      ),
      (
        "t".into(),
        TeX {
          text: Some("\\beta".into()),
          math: Some("^a".into()),
          ..TeX::default()
        },
      ),
    ]
    .into_iter()
    .collect();
    let transform = Transform::new(TransformConfig {
      mode: ConversionMode::BibTeX,
      mappings: MapOptions { charmap: Some(charmap), ..MapOptions::default() },
      math_alpha_num: true,
      ..TransformConfig::default()
    })
    .unwrap();
    for (input, expected) in [
      ("xa", "Xa"),
      ("ya", "\\beta a"),
      ("\u{27e8}xa", "$\\langle\\alpha a$"),
      ("\u{27e8}ya", "$\\langle Ya$"),
      ("za", "Z a"),
      ("\u{27e8}za", "$\\langle Za$"),
      ("wa", "Wa"),
      ("\u{27e8}wa", "$\\langle W a$"),
      ("ss", "\\textsuperscript{aa}"),
      ("\u{27e8}tt", "$\\langle^{aa}$"),
    ] {
      assert_eq!(transform.with_options(TranslateOptions::default()).tolatex(input), expected, "{input}");
    }
  }

  /// Merge classified braced and unbraced mappings, leaving other math expressions opaque.
  #[test]
  fn classified_script_mappings() {
    for (first, second, expected) in [
      ("^a", "^{b}", "^{ab}"),
      ("_a", "_{b}", "_{ab}"),
      ("^{a}", "^b", "^{ab}"),
      ("_{7-}", "_x", "_{7-x}"),
      ("^{ab}", "^c", "^{abc}"),
      ("^{\u{00e9}}", "^\u{03b2}", "^{\u{00e9}\u{03b2}}"),
      ("^{\\alpha}", "^b", "^{\\alpha{}b}"),
      ("^{\\alpha}", "^{\\beta}", "^{\\alpha\\beta}"),
      ("^{a}", "_{b}", "^{a}_{b}"),
      ("^a", "_b", "^a_b"),
      ("^{\\frac{a}{b}}", "^c", "^{\\frac{a}{b}c}"),
      ("_{\\frac{a}{b}}", "_c", "_{\\frac{a}{b}c}"),
      ("_}", "_b", "_}_b"),
      ("^}", "^b", "^}^b"),
      ("^{}", "^b", "^{}^b"),
      ("^{a}tail", "^b", "^{a}tail^b"),
      ("^ab", "^c", "^ab^c"),
      ("^a\n", "^b", "^a\n^b"),
    ] {
      let charmap = [("x".into(), TeX::in_mode(Mode::Math, first.into())), ("y".into(), TeX::in_mode(Mode::Math, second.into()))].into_iter().collect();
      let transform = Transform::new(TransformConfig {
        mappings: MapOptions { charmap: Some(charmap), ..MapOptions::default() },
        ..TransformConfig::default()
      })
      .unwrap();
      assert_eq!(transform.with_options(TranslateOptions::default()).tolatex("xy"), format!("${expected}$"));
    }
  }

  /// Merge same-kind text scripts, retaining braces, nested control sequences and creator grouping.
  #[test]
  fn classified_text_script_mappings() {
    for (first, second, expected) in [
      ("\\textsubscript{a}", "\\textsubscript{b}", "\\textsubscript{ab}"),
      ("\\textsuperscript{a}", "\\textsuperscript{b}", "\\textsuperscript{ab}"),
      ("\\textsuperscript{\\textbf{a}}", "\\textsuperscript{b}", "\\textsuperscript{\\textbf{a}b}"),
      ("\\textsuperscript{\\LaTeX}", "\\textsuperscript{b}", "\\textsuperscript{\\LaTeX{}b}"),
      ("\\textsubscript{a}", "\\textsuperscript{b}", "\\textsubscript{a}\\textsuperscript{b}"),
      ("\\textsuperscript{a}tail", "\\textsuperscript{b}", "\\textsuperscript{a}tail\\textsuperscript{b}"),
    ] {
      let charmap = [("x".into(), TeX::in_mode(Mode::Text, first.into())), ("y".into(), TeX::in_mode(Mode::Text, second.into()))].into_iter().collect();
      let transform = Transform::new(TransformConfig {
        mappings: MapOptions { charmap: Some(charmap), ..MapOptions::default() },
        ..TransformConfig::default()
      })
      .unwrap();
      assert_eq!(transform.with_options(TranslateOptions::default()).tolatex("xy"), expected);
    }
    let charmap = [("x".into(), TeX::in_mode(Mode::Text, "\\textsubscript{a}".into()))].into_iter().collect();
    let transform = Transform::new(TransformConfig {
      mode: ConversionMode::BibTeXCreator,
      mappings: MapOptions { charmap: Some(charmap), ..MapOptions::default() },
      ..TransformConfig::default()
    })
    .unwrap();
    assert_eq!(transform.with_options(TranslateOptions::default()).tolatex("xx"), "{\\textsubscript{aa}}");
  }

  /// Keep text and math script runs separate, selecting metadata from the actual output mode.
  #[test]
  fn text_and_math_script_boundaries() {
    let charmap = [
      ("x".into(), TeX::in_mode(Mode::Text, "\\textsubscript{a}".into())),
      ("y".into(), TeX::in_mode(Mode::Math, "_b".into())),
      ("s".into(), TeX::in_mode(Mode::Text, "\\textsuperscript{a}".into())),
      ("p".into(), TeX::in_mode(Mode::Math, "^b".into())),
      ("t".into(), TeX::in_mode(Mode::Text, "t".into())),
      (
        "z".into(),
        TeX {
          text: Some("\\textsubscript{c}".into()),
          math: Some("_c".into()),
          ..TeX::default()
        },
      ),
    ]
    .into_iter()
    .collect();
    let transform = Transform::new(TransformConfig {
      mappings: MapOptions { charmap: Some(charmap), ..MapOptions::default() },
      ..TransformConfig::default()
    })
    .unwrap();
    let mut converter = transform.with_options(TranslateOptions::default());
    for (input, expected) in [
      ("xyx", "\\textsubscript{a}$_b$\\textsubscript{a}"),
      ("yxy", "$_b$\\textsubscript{a}$_b$"),
      ("sps", "\\textsuperscript{a}$^b$\\textsuperscript{a}"),
      ("psp", "$^b$\\textsuperscript{a}$^b$"),
      ("xtx", "\\textsubscript{a}t\\textsubscript{a}"),
      ("yz", "$_{bc}$"),
      ("zy", "\\textsubscript{c}$_b$"),
      ("x", "\\textsubscript{a}"),
    ] {
      assert_eq!(converter.tolatex(input), expected);
    }
  }

  /// Preserve control sequence boundaries when consecutive mapped characters contribute script arguments.
  #[test]
  fn mapped_script_control_sequences() {
    let charmap = [
      ("x".into(), TeX { math: Some("^{\\alpha}".into()), ..TeX::default() }),
      ("y".into(), TeX { math: Some("^{b}".into()), ..TeX::default() }),
      ("z".into(), TeX { math: Some("^{\\beta}".into()), ..TeX::default() }),
      ("v".into(), TeX { math: Some("\\verb|}|".into()), ..TeX::default() }),
    ]
    .into_iter()
    .collect();
    let transform = Transform::new(TransformConfig {
      mappings: MapOptions { charmap: Some(charmap), ..MapOptions::default() },
      ..TransformConfig::default()
    })
    .unwrap();
    assert_eq!(transform.with_options(TranslateOptions::default()).tolatex("xyz"), "$^{\\alpha{}b\\beta}$");
    assert_eq!(transform.with_options(TranslateOptions::default()).tolatex("vxy"), "$\\verb|}|^{\\alpha{}b}$");
  }

  /// Recognize grouped accents while rejecting line breaks and trailing text.
  #[test]
  fn grouped_accent_patterns() {
    for text in ["\\~{e}", "\\'{}", "\\~\\foo", "\\~{a{b}}", "\\~{a\rb}"] {
      assert!(grouped_accent(text), "{text:?}");
    }
    for text in ["\\x{e}", "\\~\\", "\\~\\foo1", "\\~{e}tail", "\\~{e}\n", "\\~{e\nf}", "\\~{e\u{2028}f}", "\\~{e\u{2029}f}"] {
      assert!(!grouped_accent(text), "{text:?}");
    }
  }

  /// Preserve the distinct single-scalar and opaque braced script boundaries.
  #[test]
  fn script_parsing_line_and_brace_boundaries() {
    for input in ["^\u{2028}", "^{\u{2028}}", "^{a}b}", "^{\r}"] {
      assert!(ScriptMapping::math(input).is_some(), "{input:?}");
    }
    for input in ["^", "^\n", "^{}", "^{\n}", "^{a\nb}", "^{a}tail", "^ab", "_{"] {
      assert!(ScriptMapping::math(input).is_none(), "{input:?}");
    }
    for input in ["\\textsubscript{\u{2028}}", "\\textsuperscript{a}b}", "\\textsubscript{\r}"] {
      assert!(ScriptMapping::text(input).is_some(), "{input:?}");
    }
    for input in ["\\textsubscript{}", "\\textsuperscript{\n}", "\\textsubscript{a\nb}", "\\textsuperscript{a}tail"] {
      assert!(ScriptMapping::text(input).is_none(), "{input:?}");
    }
  }

  /// Restrict complete control words and legacy suffixes to their respective ASCII alphabets.
  #[test]
  fn control_word_boundaries() {
    for text in ["\\a", "\\Alpha"] {
      assert!(is_control_word(text), "{text:?}");
    }
    for text in ["", "\\", "\\a1", "\\\u{00e9}", "x\\a", "\\a\n"] {
      assert!(!is_control_word(text), "{text:?}");
    }
    for text in ["\\0", "x\\A01", "\\bad2\\z"] {
      assert!(needs_control_sequence_separator(text), "{text:?}");
    }
    for text in ["\\", "\\2", "\\a2", "\\\u{00e9}", "\\a\n"] {
      assert!(!needs_control_sequence_separator(text), "{text:?}");
    }
  }

  /// End script runs on kind changes, ordinary math, text transitions and conversion-call boundaries.
  #[test]
  fn script_run_boundaries() {
    let charmap = [
      ("x".into(), TeX::in_mode(Mode::Math, "^a".into())),
      ("y".into(), TeX::in_mode(Mode::Math, "_{b}".into())),
      ("z".into(), TeX::in_mode(Mode::Math, "+".into())),
      ("t".into(), TeX::in_mode(Mode::Text, "t".into())),
    ]
    .into_iter()
    .collect();
    let transform = Transform::new(TransformConfig {
      mappings: MapOptions { charmap: Some(charmap), ..MapOptions::default() },
      ..TransformConfig::default()
    })
    .unwrap();
    let mut converter = transform.with_options(TranslateOptions::default());
    for (input, expected) in [("xx", "$^{aa}$"), ("xyx", "$^a_{b}^a$"), ("xzx", "$^a+^a$"), ("xtx", "$^a$t$^a$"), ("x", "$^a$")] {
      assert_eq!(converter.tolatex(input), expected);
    }
  }

  /// Preserve single-token unbracing on exit to text without reparsing emitted output.
  #[test]
  fn single_script_on_math_exit() {
    for (argument, expected) in [("a", "^a"), ("\u{00e9}", "^\u{00e9}"), ("\u{1d49c}", "^\u{1d49c}"), ("ab", "^{ab}"), ("\\alpha", "^{\\alpha}"), ("\n", "^{\n}")] {
      let charmap = [("x".into(), TeX::in_mode(Mode::Math, format!("^{{{argument}}}")))].into_iter().collect();
      let transform = Transform::new(TransformConfig {
        mappings: MapOptions { charmap: Some(charmap), ..MapOptions::default() },
        ..TransformConfig::default()
      })
      .unwrap();
      for bracemath in [false, true] {
        let actual = transform.with_options(TranslateOptions { bracemath, ..TranslateOptions::default() }).tolatex("x ");
        assert_eq!(actual, if bracemath { format!("{{${expected}$}} ") } else { format!("${expected}$ ") });
      }
    }
  }

  /// Preserve special and combining chars as well as standalone line terminators.
  #[test]
  fn chars() {
    let tie = "i\u{fe20}a\u{fe21}";
    let combined = "e\u{0301}";
    let input = format!("{tie}\u{0301}{combined}\n\u{1d49c}\u{0308}\u{2028}\u{2029}\0");
    let units: Vec<_> = super::chars(&input).collect();

    assert_eq!(units.iter().map(|unit| unit.matched()).collect::<Vec<_>>(), [tie, "\u{0301}", combined, "\n", "\u{1d49c}\u{0308}", "\u{2028}", "\u{2029}", "\0"]);
    assert!(matches!(units[0], Char::Tie(_)));
    assert!(matches!(units[2], Char::Combined { base: "e", marks: "\u{0301}", .. }));
    assert!(matches!(units[3], Char::Single("\n")));
    assert!(matches!(units[4], Char::Combined { base: "\u{1d49c}", marks: "\u{0308}", .. }));
    assert_eq!(super::chars("").count(), 0);
    // Include spacing and enclosing marks, as well as a leading run of marks.
    let input = "\u{0301}\u{20dd}x\u{093e}\u{20dd}\n\u{0301}y";
    let units: Vec<_> = super::chars(input).collect();
    assert_eq!(units.iter().map(|unit| unit.matched()).collect::<Vec<_>>(), ["\u{0301}", "\u{20dd}", "x\u{093e}\u{20dd}", "\n", "\u{0301}", "y"]);
    assert!(matches!(units[2], Char::Combined { base: "x", marks: "\u{093e}\u{20dd}", .. }));
  }
}
