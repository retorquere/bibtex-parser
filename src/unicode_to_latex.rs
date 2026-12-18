//! Unicode-to-LaTeX conversion using mappings compiled from the shared configuration.

use crate::canonical_order::ordered_nfd;
use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde::Deserialize;
#[cfg(target_arch = "wasm32")]
use serde::Serialize;
use std::borrow::Cow;
use std::sync::OnceLock;
use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};
use wasm_bindgen::prelude::*;

/// The two TeX output modes; conversion starts in text mode.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
  Text,
  Math,
}
impl Mode {
  /// Return the opposite mode for when the current mode has no TeX equivalent is unavailable.
  fn other(self) -> Self {
    match self {
      Self::Text => Self::Math,
      Self::Math => Self::Text,
    }
  }
}

/// Conversion mode
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Markup {
  #[default]
  None,
  Minimal,
  Full,
}

/// Unicode-to-TeX map sorted by Unicode input for binary search.
type UnicodeToTeXMap = Vec<(String, TeX)>;

/// Named package overrides, each containing a Unicode-to-TeX map.
type PackageOverrides = Vec<(String, UnicodeToTeXMap)>;

/// Default Unicode-to-TeX map and package-specific overrides for one conversion mode.
struct CharacterTable {
  default_map: UnicodeToTeXMap,
  package_overrides: PackageOverrides,
}

/// Mappings for each conversion mode and shared combining-mark recipes.
struct UnicodeTables {
  minimal: CharacterTable,
  bibtex: CharacterTable,
  biblatex: CharacterTable,
  combining_marks: Vec<(String, String, String)>,
}

/// Compact serialized representation emitted by the table generator.
#[derive(Deserialize)]
struct SerializedUnicodeTables {
  minimal: (UnicodeToTeXMap, PackageOverrides),
  bibtex: (UnicodeToTeXMap, PackageOverrides),
  biblatex: (UnicodeToTeXMap, PackageOverrides),
  combining_marks: Vec<(String, String, String)>,
}

/// Unicode mappings decompressed and indexed once for the current process.
static UNICODE_TABLES: OnceLock<UnicodeTables> = OnceLock::new();

/// Decompress and deserialize the Unicode tables from the binary blob.
fn load_unicode_tables() -> &'static UnicodeTables {
  UNICODE_TABLES.get_or_init(|| {
    const COMPRESSED_TABLES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/unicode_to_latex_tables.deflate"));
    let decompressed = miniz_oxide::inflate::decompress_to_vec(COMPRESSED_TABLES).expect("Unicode table decompression succeeds");
    let tables: SerializedUnicodeTables = postcard::from_bytes(&decompressed).expect("Unicode table deserialization succeeds");

    let minimal = CharacterTable {
      default_map: tables.minimal.0,
      package_overrides: tables.minimal.1,
    };

    let bibtex = CharacterTable {
      default_map: tables.bibtex.0,
      package_overrides: tables.bibtex.1,
    };

    let biblatex = CharacterTable {
      default_map: tables.biblatex.0,
      package_overrides: tables.biblatex.1,
    };

    UnicodeTables { minimal, bibtex, biblatex, combining_marks: tables.combining_marks }
  })
}

/// Expand plain ASCII compatibility mappings from the minimal table before title casing.
pub(crate) fn expand_compatibility_ligatures(text: &str) -> String {
  let map = &load_unicode_tables().minimal.default_map;
  let mut output = String::with_capacity(text.len());
  for character in text.chars() {
    // ASCII characters are already expanded and need no table lookup.
    if character.is_ascii() {
      output.push(character);
      continue;
    }
    let chr = character.to_string();
    let replacement = map.binary_search_by_key(&chr.as_str(), |(chr, _)| chr.as_str()).ok()
      .and_then(|index| map[index].1.text.as_deref())
      .filter(|value| value.len() > 1 && value.bytes().all(|byte| byte.is_ascii_alphabetic()));
    // The minimal table limits these plain alphabetic expansions to compatibility ligatures.
    if let Some(replacement) = replacement { output.push_str(replacement); } else { output.push(character); }
  }
  output
}

/// A character's text/math TeX outputs and conversion metadata.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct TeX {
  pub text: Option<String>,
  pub math: Option<String>,
  #[serde(default)]
  pub controlsequencespacer: bool,
  #[serde(default)]
  pub stopgap: bool,
  #[serde(default)]
  pub combining: bool,
  pub alt: Option<Vec<String>>,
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

/// Math grouping, internal separator preservation, and markup mode.
#[derive(Clone, Debug, Default)]
pub struct TranslateOptions {
  pub bracemath: bool,
  pub preservecontrolsequencespacers: bool,
  pub markup: Markup,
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

  /// Create a mode-only entry, deliberately discarding other metadata.
  fn in_mode(mode: Mode, text: String) -> Self {
    match mode {
      Mode::Text => Self { text: Some(text), ..Self::default() },
      Mode::Math => Self { math: Some(text), ..Self::default() },
    }
  }
}

/// Recognize a complete ASCII TeX control word, excluding its argument or suffix.
fn is_control_word(text: &str) -> bool {
  static CONTROL_WORD: OnceLock<Regex> = OnceLock::new();
  CONTROL_WORD.get_or_init(|| Regex::new(r"\A\\[A-Za-z]+\z").expect("control word pattern is valid")).is_match(text)
}

/// Match a trailing backslash followed by ASCII letters, `0`, or `1` for separator placement.
///
/// The digits preserve the legacy spacing and creator-grouping rule; they are not
/// treated as letters when parsing TeX control words.
fn needs_control_sequence_separator(text: &str) -> bool {
  static CONTROL_SEQUENCE_SUFFIX: OnceLock<Regex> = OnceLock::new();
  CONTROL_SEQUENCE_SUFFIX.get_or_init(|| Regex::new(r"\\[0-1A-Za-z]+\z").expect("control sequence suffix pattern is valid")).is_match(text)
}

/// Identify line terminators that must remain separate from adjacent combining marks.
fn is_line_terminator(character: char) -> bool {
  matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Preserve an accent's argument group or control word inside an additional group.
fn grouped_accent(text: &str) -> bool {
  // Original regex: /^\\[`\'^~"=.](?:\{.*\}|\\[a-z]+)$/i
  static GROUPED_ACCENT: OnceLock<Regex> = OnceLock::new();
  GROUPED_ACCENT.get_or_init(|| Regex::new(r#"^\\[`'^~"=.](?:\{[^\r\n\u{2028}\u{2029}]*\}|\\[A-Za-z]+)\z"#).expect("grouped accent pattern is valid")).is_match(text)
}

/// Identify the creator forms that must count as one BibTeX character.
fn creator_group(text: &str) -> bool {
  // Original regexes, in order:
  // /[^{]\{/
  // /^\\[`\'~"=.][a-z]$/i
  // /^\\[\^]\\[ij]$/
  // /^\\[kr]\{[a-zA-Z]\}$/
  // /\\[0-1a-z]+$/i
  let bytes = text.as_bytes();
  bytes.windows(2).any(|pair| pair[0] != b'{' && pair[1] == b'{')
    || matches!(bytes, [b'\\', accent, letter] if b"`'~\"=.".contains(accent) && letter.is_ascii_alphabetic())
    || matches!(bytes, [b'\\', b'^', b'\\', b'i' | b'j'])
    || matches!(bytes, [b'\\', b'k' | b'r', b'{', letter, b'}'] if letter.is_ascii_alphabetic())
    || needs_control_sequence_separator(text)
}

/// Resolve internal NUL control sequence-boundary markers after LaTeX fragments are joined.
///
/// A control word can absorb following text as part of its name. Whitespace
/// needs an empty group, some characters need a separating space, and delimiters
/// need no separator. An empty group cannot itself be the marker because it may
/// be a genuine argument to a multi-argument control sequence.
#[wasm_bindgen]
pub fn replace_control_sequence_spacers(latex: &str) -> String {
  static BEFORE_WHITESPACE: OnceLock<Regex> = OnceLock::new();
  static BEFORE_TEXT: OnceLock<Regex> = OnceLock::new();
  static REMAINING: OnceLock<Regex> = OnceLock::new();
  // Keep the passes ordered: grouping whitespace first makes the legacy whitespace-separator
  // replacement unreachable, and adjacent markers must see the braces inserted by this pass.
  let grouped = BEFORE_WHITESPACE.get_or_init(|| Regex::new(r"\x00(\s)").expect("whitespace spacer pattern is valid")).replace_all(latex, "{}$1");
  let separated = BEFORE_TEXT.get_or_init(|| Regex::new(r"\x00([^;.,!?${}_^\\/])").expect("text spacer pattern is valid")).replace_all(&grouped, " $1");
  REMAINING.get_or_init(|| Regex::new(r"\x00").expect("spacer pattern is valid")).replace_all(&separated, "").into_owned()
}

/// One input chunk translated as a whole, classified by the rule that matched it.
#[derive(Clone, Copy)]
enum Char<'a> {
  Tie(&'a str),
  Combined { matched: &'a str, base_char: &'a str, marks: &'a str },
  Single(&'a str),
}

impl<'a> Char<'a> {
  /// Return the complete source slice consumed by this char.
  fn matched(self) -> &'a str {
    match self {
      Self::Tie(text) | Self::Single(text) => text,
      Self::Combined { matched, .. } => matched,
    }
  }
}

/// Scan every NFD input character into combined chars without allocating captures.
struct Chars<'a>(&'a str);

impl<'a> Iterator for Chars<'a> {
  type Item = Char<'a>;

  /// Prefer the special tie, then a base character plus marks; keep line terminators separate.
  fn next(&mut self) -> Option<Self::Item> {
    // Unlike the original regex, preserve line terminators as standalone chars:
    // /(?<match>(?<tie>i\uFE20a\uFE21)|(?<combined>(?<base>[^\p{M}]?)(?<cccs>\p{M}+))|(?<single>.))/gu
    const TIE: &str = "i\u{fe20}a\u{fe21}";
    let remaining = self.0;
    let first = remaining.chars().next()?;
    let unit = if remaining.starts_with(TIE) {
      Char::Tie(&remaining[..TIE.len()])
    }
    else if is_line_terminator(first) {
      // Marks must not attach across a line boundary or use the terminator as a base character.
      Char::Single(&remaining[..first.len_utf8()])
    }
    else {
      let base_end = if is_combining_mark(first) { 0 } else { first.len_utf8() };
      let mut marks_end = base_end;
      for (index, character) in remaining[base_end..].char_indices() {
        if !is_combining_mark(character) {
          break;
        }
        marks_end = base_end + index + character.len_utf8();
      }
      if marks_end > base_end {
        Char::Combined {
          matched: &remaining[..marks_end],
          base_char: &remaining[..base_end],
          marks: &remaining[base_end..marks_end],
        }
      }
      else {
        Char::Single(&remaining[..first.len_utf8()])
      }
    };
    self.0 = &remaining[unit.matched().len()..];
    Some(unit)
  }
}

/// The script kind of a classified text or math mapping.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Script {
  Subscript,
  Superscript,
}

impl Script {
  /// Return `_` or `^`; the caller emits any argument braces separately.
  fn math_prefix(self) -> char {
    match self {
      Self::Subscript => '_',
      Self::Superscript => '^',
    }
  }

  /// Return `\textsubscript{` or `\textsuperscript{`, including the mapping's opening brace.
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
  /// Recognize a complete math mapping matching `^([_^])(?:([^{}])|\{(.+)\})$`.
  ///
  /// The argument is one nonbrace character or a nonempty braced body. Braced bodies
  /// are opaque: nested control sequences are retained, but brace balance and TeX validity are
  /// not checked. Nonmatching mappings remain ordinary math, not conversion errors.
  fn math(math: &str) -> Option<Self> {
    static SCRIPT: OnceLock<Regex> = OnceLock::new();
    let pattern = SCRIPT.get_or_init(|| Regex::new(r"^([_^])(?:([^{}])|\{(.+)\})$").expect("math script pattern is valid"));
    let captures = pattern.captures(math)?;
    let kind = if &captures[1] == "_" { Script::Subscript } else { Script::Superscript };
    let argument = captures.get(2).or_else(|| captures.get(3)).expect("math script pattern captures its argument").as_str();
    Some(Self {
      kind,
      argument: argument.into(),
      braced: captures.get(3).is_some(),
      control_word: needs_control_sequence_separator(argument),
    })
  }

  /// Recognize a complete text mapping matching `^\\text(sub|super)script\{(.+)\}$`.
  ///
  /// The braced argument must be nonempty and is retained without parsing its TeX.
  /// Empty arguments, unbraced arguments and control sequences with trailing content are not
  /// classified as scripts; they remain ordinary text mappings. Requiring braces
  /// here follows the mapping convention, not a TeX requirement for these control sequences.
  fn text(text: &str) -> Option<Self> {
    static SCRIPT: OnceLock<Regex> = OnceLock::new();
    let pattern = SCRIPT.get_or_init(|| Regex::new(r"^\\text(sub|super)script\{(.+)\}$").expect("text script pattern is valid"));
    let captures = pattern.captures(text)?;
    let kind = if &captures[1] == "sub" { Script::Subscript } else { Script::Superscript };
    let argument = &captures[2];
    Some(Self {
      kind,
      argument: argument.into(),
      braced: true,
      control_word: needs_control_sequence_separator(argument),
    })
  }
}

/// Same-mode, same-kind script arguments pending emission during one character-conversion call.
#[derive(Default)]
struct ScriptRun {
  state: Option<(Mode, Script)>,
  argument: String,
  braced: bool,
  control_word: bool,
}

impl ScriptRun {
  /// Append a mapping, closing the preceding run when its output mode or script kind differs.
  ///
  /// Merge arguments inside one group, inserting `{}` where an ASCII letter would
  /// otherwise extend a preceding TeX control word. Preserve requested control sequence spacers.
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

  /// Emit and clear the run, preserving creator grouping and math-only single-token unbracing.
  ///
  /// Math keeps the original brace choice for a single mapping and braces merged
  /// arguments. When leaving math, `unbrace_single` permits removing braces around
  /// one UTF-16 code unit other than a line terminator. Text always emits a braced
  /// control sequence argument, with any additional creator-mode grouping applied outside it.
  fn flush(&mut self, latex: &mut String, transform: &Transform, unbrace_single: bool) {
    let Some((mode, kind)) = self.state.take() else { return };
    match mode {
      Mode::Math => {
        let braced = self.braced && !(unbrace_single && self.argument.encode_utf16().count() == 1 && !self.argument.chars().any(is_line_terminator));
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
  /// Use the legacy minimal mapping table.
  Minimal,
  /// Preserve letters, marks, numbers, punctuation, and selected ASCII symbols;
  /// map other characters as BibTeX.
  BibTeXMinimal,
  /// Preserve letters, marks, numbers, punctuation, and selected ASCII symbols;
  /// map other characters as BibLaTeX.
  BibLaTeXMinimal,
}

impl ConversionMode {
  /// Whether this mode preserves the specified Unicode categories.
  pub(crate) fn is_category_minimal(self) -> bool {
    matches!(self, Self::BibTeXMinimal | Self::BibLaTeXMinimal)
  }
}

/// Identify characters whose Unicode categories are passed through by minimal modes.
fn minimal_passthrough(character: char) -> bool {
  use GeneralCategory::*;
  matches!(
    get_general_category(character),
    UppercaseLetter | LowercaseLetter | TitlecaseLetter | ModifierLetter | OtherLetter
      | NonspacingMark | SpacingMark | EnclosingMark
      | DecimalNumber | LetterNumber | OtherNumber
      | ConnectorPunctuation | DashPunctuation | OpenPunctuation | ClosePunctuation
      | InitialPunctuation | FinalPunctuation | OtherPunctuation
  )
}

/// A Unicode-to-TeX map with its selected conversion policy.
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
/// braces, except that leaving math removes braces around a single UTF-16 code unit
/// other than a line terminator. Text arguments always retain braces; creator mode
/// may add an outer group. In both modes, `{}` separates a trailing control word
/// from a following ASCII letter, preventing e.g. `\alpha` plus `b` becoming `\alphab`.
pub struct Transform {
  map: CharMap,
  overrides: IndexSet<String>,
  minimal: IndexSet<String>,
  math_script: IndexMap<String, ScriptMapping>,
  text_script: IndexMap<String, ScriptMapping>,
  mode: ConversionMode,
}

/// A translation context borrowing a map, with fixed settings and accumulated package hints.
#[derive(Clone)]
pub struct Translation<'a> {
  pub(crate) transform: &'a Transform,
  options: TranslateOptions,
  /// Package hints accumulated across calls to `tolatex`.
  pub packages: IndexSet<String>,
}

impl Transform {
  /// Load package layers before preferences, ASCII overrides, and custom entries.
  pub fn new(mode: ConversionMode, options: MapOptions) -> Result<Self, String> {
    let tables = load_unicode_tables();
    // Creator mode uses the bibtex table, then applies creator-specific grouping below.
    let selected_table = match mode {
      ConversionMode::BibTeX | ConversionMode::BibTeXCreator | ConversionMode::BibTeXMinimal => &tables.bibtex,
      ConversionMode::BibLaTeX | ConversionMode::BibLaTeXMinimal => &tables.biblatex,
      ConversionMode::Minimal => &tables.minimal,
    };
    // Exempt explicit minimal mappings from category-based passthrough in the minimal modes.
    let minimal = if mode.is_category_minimal() {
      tables.minimal.default_map.iter().map(|(chr, _)| chr.clone()).collect()
    } else {
      IndexSet::new()
    };
    // Alternative packages are not required by the base mapping's TeX.
    let mut map: CharMap = selected_table
      .default_map
      .iter()
      .map(|(chr, tex)| {
        let mut tex = tex.clone();
        tex.alt = None;
        (chr.clone(), tex)
      })
      .collect();
    // Package overrides are layered in the requested order; later ones win.
    for package in options.packages {
      if let Ok(index) = selected_table.package_overrides.binary_search_by_key(&package.as_str(), |(name, _)| name.as_str()) {
        map.extend(selected_table.package_overrides[index].1.iter().map(|(chr, tex)| {
          let mut tex = tex.clone();
          tex.alt = Some(vec![package.clone()]);
          (chr.clone(), tex)
        }));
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
    // ASCII overrides restore default BibTeX mappings even when another table was selected.
    let mut overrides = IndexSet::new();
    for character in options.ascii.unwrap_or_default().chars() {
      let chr = character.to_string();
      if let Ok(index) = tables.bibtex.default_map.binary_search_by_key(&chr.as_str(), |(chr, _)| chr.as_str()) {
        overrides.insert(ordered_nfd(&chr));
        let mut tex = tables.bibtex.default_map[index].1.clone();
        tex.alt = None;
        map.insert(chr, tex);
      }
    }
    if let Some(custom) = options.charmap {
      // Store custom entries under both normalization forms used by conversion.
      for (unicode, entry) in custom {
        map.insert(unicode.nfc().collect(), entry.clone());
        let chr = ordered_nfd(&unicode);
        overrides.insert(chr.clone());
        map.insert(chr, entry);
      }
    }
    let mut math_scripts = IndexMap::new();
    let mut text_script = IndexMap::new();
    // Classify both sides of final mappings once, including package layers and custom overrides.
    for (unicode, entry) in &mut map {
      if let Some(script) = entry.math.as_deref().and_then(ScriptMapping::math) {
        math_scripts.insert(unicode.clone(), script);
      }
      if let Some(script) = entry.text.as_deref().and_then(ScriptMapping::text) {
        text_script.insert(unicode.clone(), script);
      }
      if entry.combining || entry.text.as_deref().is_some_and(needs_control_sequence_separator) {
        entry.controlsequencespacer = true;
      }
    }
    Ok(Self { map, overrides, minimal, math_script: math_scripts, text_script, mode })
  }

  /// Create a translation context that borrows this map and owns its options.
  pub fn with_options(&self, options: TranslateOptions) -> Translation<'_> {
    Translation { transform: self, options, packages: IndexSet::new() }
  }

  /// Return the conversion mode selected when this transform was built.
  pub(crate) fn conversion_mode(&self) -> ConversionMode {
    self.mode
  }

  /// Whether this transform uses BibTeX formatting commands during markup conversion.
  pub(crate) fn bibtex_markup(&self) -> bool {
    !matches!(self.mode, ConversionMode::BibLaTeX | ConversionMode::BibLaTeXMinimal)
  }

  /// Identify simple Unicode script mappings for grouping before HTML title-case inference.
  ///
  /// Passthrough characters, ASCII, control sequences and mappings requiring packages retain normal conversion.
  pub(crate) fn script_mapping(&self, character: char) -> Option<(&'static str, &str)> {
    let chr = ordered_nfd(&character.to_string());
    // Return no script mapping for minimal mode, ASCII, and category-passthrough characters.
    // These characters are still translated later; minimal-table entries and overrides
    // remain eligible for script grouping in category-minimal modes (except ASCII).
    if self.mode == ConversionMode::Minimal
      || character.is_ascii()
      || (self.mode.is_category_minimal() && !self.minimal.contains(&chr) && minimal_passthrough(character) && !self.overrides.contains(&chr))
    {
      return None;
    }
    let chr = character.to_string();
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

  /// Apply creator-mode grouping or retain a marker for later control-word spacing.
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
      if creator_group(text) {
        return format!("{{{text}}}");
      }
      // Empty accent arguments count as a single character when wrapped as a group.
      // Original regex: /^\\(L|O|AE|AA|DH|DJ|OE|SS|TH|NG)\{\}$/i
      if let Some(control_sequence) = text.strip_prefix('\\').and_then(|text| text.strip_suffix("{}")) {
        if ["L", "O", "AE", "AA", "DH", "DJ", "OE", "SS", "TH", "NG"].iter().any(|name| control_sequence.eq_ignore_ascii_case(name)) {
          return format!("{{\\{control_sequence}}}");
        }
      }
      // Separate a one-character accent argument so bibtex creator counts it as one unit.
      // Original regex: /^\\([a-z])\{([a-z0-9])\}$/i
      if let [b'\\', control_sequence, b'{', argument, b'}'] = text.as_bytes() {
        if control_sequence.is_ascii_alphabetic() && argument.is_ascii_alphanumeric() {
          return format!("{{\\{} {}}}", char::from(*control_sequence), char::from(*argument));
        }
      }
      // Group remaining composite TeX expressions unless already enclosed in braces.
      // Original regexes: /[\\_^]/ and /(^\{)|(\}$)/
      if text.encode_utf16().count() > 2 && text.contains(['\\', '_', '^']) && !text.starts_with('{') && !text.ends_with('}') {
        return format!("{{{text}}}");
      }
    }
    format!("{text}{}", if controlsequencespacer { "\0" } else { "" })
  }

  /// Apply one combining mark, preferring explicit complete-sequence mappings.
  fn apply(&self, base_entry: &TeX, marks: &str) -> Option<TeX> {
    // Prefer exact mappings for the complete text/math sequence over synthesized accents.
    for mode in [Mode::Text, Mode::Math] {
      if let Some(resolved) = base_entry.get(mode).and_then(|text| self.map.get(&format!("{text}{marks}"))) {
        return Some(resolved.clone());
      }
    }
    // Otherwise use the combining-mark entry, which specifies its TeX control sequence and output mode.
    let combining_marks = &load_unicode_tables().combining_marks;
    let (_, mode_str, control_sequence) = combining_marks.get(combining_marks.binary_search_by_key(&marks, |(chr, _, _)| chr.as_str()).ok()?)?;
    let mode = if mode_str == "Text" { Mode::Text } else { Mode::Math };
    // Apply the entry only if the base character mapping supports its output mode.
    let character = base_entry.get(mode)?;
    // Original regex: /[a-z]/i
    let uses_control_word = control_sequence.bytes().any(|byte| byte.is_ascii_alphabetic());
    // A bare TeX control word represents one character despite its string length.
    let is_single = character.chars().count() == 1 || is_control_word(character);
    let tex = if uses_control_word && is_single {
      format!("\\{control_sequence} {character}")
    }
    else if uses_control_word || !is_single {
      format!("\\{control_sequence}{{{character}}}")
    }
    else {
      format!("\\{control_sequence}{character}")
    };
    let mut entry = TeX::in_mode(mode, tex);
    // A synthesized accent still uses the base character's TeX.
    entry.alt = base_entry.alt.clone();
    Some(entry)
  }
}

impl Translation<'_> {
  /// Convert text or markup to NFC LaTeX, accumulating package suggestions across calls.
  pub fn tolatex(&mut self, text: &str) -> String {
    match self.options.markup {
      Markup::Full | Markup::Minimal => {
        // Markup conversion shares the HTML renderer while retaining this transform's maps and options.
        let output = crate::html_to_latex::translate_markup(
          text,
          self.transform,
          self.options.markup,
          self.options.bracemath,
          self.options.preservecontrolsequencespacers,
        )
        .expect("invalid HTML in Unicode-to-LaTeX conversion");
        self.packages.extend(output.packages);
        output.latex
      }
      Markup::None => {
        // Plain text must bypass HTML escaping to avoid translating entity spellings.
        return self.text_to_latex(text);
      }
    }
  }

  /// Transform NFD input to NFC LaTeX, accumulating package suggestions across calls.
  fn text_to_latex(&mut self, text: &str) -> String {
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
    // Category-minimal modes inspect original scalars so a symbol's decomposition cannot
    // be mistaken for a letter or mark, and permitted decomposed text stays verbatim.
    let normalized = if self.transform.mode.is_category_minimal() { String::new() } else { ordered_nfd(text) };
    let units: Box<dyn Iterator<Item = Char<'_>>> = if self.transform.mode.is_category_minimal() {
      Box::new(text.char_indices().map(|(index, character)| Char::Single(&text[index..index + character.len_utf8()])))
    } else {
      Box::new(Chars(&normalized))
    };
    for unit in units {
      let matched = unit.matched();
      let chr = if self.transform.mode.is_category_minimal() { Cow::Owned(ordered_nfd(matched)) } else { Cow::Borrowed(matched) };
      let mapped = match unit {
        Char::Single(single) => {
          // In category-minimal modes, retain allowed characters verbatim unless the
          // minimal table or an explicit ASCII/custom override requires a mapping.
          // Other modes always look up the normalized input. A missing mapping is
          // retained verbatim by the fallback below.
          let preserve = self.transform.mode.is_category_minimal()
            && !self.transform.minimal.contains(chr.as_ref())
            && single.chars().all(minimal_passthrough)
            && !self.transform.overrides.contains(chr.as_ref());
          if preserve { None } else { self.transform.map.get(chr.as_ref()).cloned() }
        }
        Char::Tie(_) if self.transform.mode == ConversionMode::Minimal => None,
        Char::Tie(tie) => {
          // The tie sequence has a readable fallback when no explicit tie mapping exists.
          Some(self.transform.map.get(tie).cloned().unwrap_or_else(|| TeX::in_mode(Mode::Text, "ia".into())))
        }
        Char::Combined { .. } if self.transform.mode == ConversionMode::Minimal => None,
        Char::Combined { matched, base_char, marks } => {
          if let Some(entry) = self.transform.map.get(matched) {
            // Exact full-sequence mappings take precedence over decomposing and composing marks.
            Some(entry.clone())
          }
          else {
            let marks: Vec<char> = marks.chars().collect();
            let base_entry = self.transform.map.get(base_char).cloned().unwrap_or_else(|| TeX {
              text: Some(base_char.into()),
              math: Some(base_char.into()),
              ..TeX::default()
            });
            // Deterministic CCC order matches generated keys; prefer the longest exact recipe prefix.
            let resolved = (0..=marks.len()).rev().find_map(|length| {
              let prefix = marks[..length].iter().collect::<String>();
              self.transform.apply(&base_entry, &prefix).map(|entry| (entry, length))
            });
            let (entry, consumed) = resolved.unwrap_or((base_entry, 0));
            marks[consumed..].iter().try_fold(entry, |entry, mark| self.transform.apply(&entry, &mark.to_string()))
          }
        }
      };

      let was_mapped = mapped.is_some();
      // Preserve unsupported characters verbatim rather than dropping them.
      let mapped = mapped.unwrap_or_else(|| TeX::in_mode(Mode::Text, matched.into()));
      // in and out of math mode
      let switched = mapped.get(mode).is_none();
      if switched {
        // A mapping absent from the current mode requires switching before appending it.
        script.flush(&mut latex, self.transform, mode == Mode::Math);
        mode = mode.other();
        latex.push_str(delimiter(mode));
      }
      // controlsequencespacer \0 clean up below
      // A mapping may have no TeX in the final active mode; skip that unit.
      let Some(text) = mapped.get(mode) else {
        continue;
      };
      let script_mapping = if was_mapped || !self.transform.mode.is_category_minimal() {
        match mode {
          Mode::Math => self.transform.math_script.get(chr.as_ref()),
          Mode::Text => self.transform.text_script.get(chr.as_ref()),
        }
      } else {
        None
      };
      if let Some(script_mapping) = script_mapping {
        script.append(&mut latex, self.transform, mode, script_mapping, mapped.controlsequencespacer);
      } else {
        // Ordinary math or text mappings end the active script without inspecting emitted TeX.
        script.flush(&mut latex, self.transform, false);
        latex.push_str(&self.transform.braceorspace(mode, text, mapped.controlsequencespacer));
      }
      if let Some(packages) = mapped.alt {
        // Report packages required for the selected alternate mapping to the caller.
        self.packages.extend(packages);
      }
    }
    script.flush(&mut latex, self.transform, false);
    // might still be in math mode at the end
    if mode == Mode::Math {
      latex.push_str(delimiter(Mode::Text));
    }
    if !self.options.preservecontrolsequencespacers {
      latex = replace_control_sequence_spacers(&latex);
    }
    if self.transform.mode.is_category_minimal() { latex } else { latex.nfc().collect() }
  }
}

/// Thin WASM boundary for direct JavaScript calls and the convenience adapter.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
pub struct JsTransform(Transform);

#[cfg(target_arch = "wasm32")]
#[derive(Serialize)]
struct TranslationResult {
  latex: String,
  packages: Vec<String>,
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
impl JsTransform {
  /// Deserialize mapping options once, then retain the Rust transformer in WASM.
  #[wasm_bindgen(constructor)]
  pub fn new(mode: &str, options: JsValue) -> Result<JsTransform, JsError> {
    let options = serde_wasm_bindgen::from_value(options).map_err(|error| JsError::new(&error.to_string()))?;
    let mode = match mode {
      "bibtex" => ConversionMode::BibTeX,
      "bibtex-creator" => ConversionMode::BibTeXCreator,
      "biblatex" => ConversionMode::BibLaTeX,
      "minimal" => ConversionMode::Minimal,
      "bibtex-minimal" => ConversionMode::BibTeXMinimal,
      "biblatex-minimal" => ConversionMode::BibLaTeXMinimal,
      _ => return Err(JsError::new(&format!("unknown translation mode: {mode}"))),
    };
    Ok(Self(Transform::new(mode, options).map_err(|error| JsError::new(&error))?))
  }

  /// Return translated text and package hints as a JavaScript object.
  pub fn translate(&self, text: &str, bracemath: bool, preservecontrolsequencespacers: bool) -> Result<JsValue, JsValue> {
    let options = TranslateOptions { bracemath, preservecontrolsequencespacers, ..TranslateOptions::default() };
    // Keep the JavaScript API's package results scoped to this translation call.
    let mut translation = self.0.with_options(options);
    let latex = translation.tolatex(text);
    serde_wasm_bindgen::to_value(&TranslationResult {
      latex,
      packages: translation.packages.into_iter().collect(),
    })
    .map_err(|error| JsValue::from_str(&error.to_string()))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Cover grouping, normalization, math transitions, minimal passthrough, and spacing.
  #[test]
  fn translation_regressions() {
    for (mode, input, expected) in [
      (ConversionMode::BibLaTeX, "££p", "\\pounds\\pounds p"),
      (ConversionMode::BibLaTeX, "K\u{0305}", "$\\overline K$"),
      (ConversionMode::BibTeXCreator, "Nguyễn, Xuân Thắng", "Nguy{\\~{\\^e}}n, Xu{\\^a}n Th{\\u{\\'a}}ng"),
      (ConversionMode::BibLaTeX, "hello\nworld", "hello\nworld"),
      (ConversionMode::BibLaTeX, "a\r\nb\rc", "a\r\nb\rc"),
      (ConversionMode::Minimal, "ñ", "ñ"),
      (ConversionMode::BibTeXMinimal, "+<=>`|", "+$<$=$>$`\\textbar"),
      (ConversionMode::BibLaTeXMinimal, "+<=>`|", "+$<$=$>$`\\textbar"),
      (ConversionMode::BibTeXMinimal, "ǳ Ω {", "dz Ω \\textbraceleft"),
      (ConversionMode::BibLaTeXMinimal, "ǳ Ω {", "dz Ω \\{"),
      (ConversionMode::BibLaTeX, "\u{1d43}\u{1d47}", "\\textsuperscript{ab}"),
      (ConversionMode::BibLaTeX, "\u{2093}\u{2091}", "\\textsubscript{xe}"),
      (ConversionMode::BibLaTeX, "O\u{2087}\u{208b}\u{2093}", "O$_{7-x}$"),
      (ConversionMode::BibTeX, "O\u{2077}\u{207b}\u{2071} test", "O$^{7-i}$ test"),
    ] {
      assert_eq!(Transform::new(mode, MapOptions::default()).unwrap().with_options(TranslateOptions::default()).tolatex(input), expected);
    }
  }

  /// Report the package of a selected mapping, not packages offering unused alternatives.
  #[test]
  fn packages_follow_selected_mappings() {
    let default = Transform::new(ConversionMode::BibLaTeX, MapOptions::default()).unwrap();
    let mut translated = default.with_options(TranslateOptions::default());
    assert_eq!(translated.tolatex("→"), "$\\rightarrow$");
    assert!(translated.packages.is_empty());

    let selected = Transform::new(
      ConversionMode::BibLaTeX,
      MapOptions { packages: vec!["textcomp".into()], text: Some("→".into()), ..MapOptions::default() },
    )
    .unwrap();
    let mut translated = selected.with_options(TranslateOptions::default());
    assert_eq!(translated.tolatex("plain"), "plain");
    assert!(translated.packages.is_empty());
    assert_eq!(translated.tolatex("→"), "\\textrightarrow");
    assert_eq!(translated.packages.iter().map(String::as_str).collect::<Vec<_>>(), ["textcomp"]);

    let custom = [("→".into(), TeX::in_mode(Mode::Text, "arrow".into()))].into_iter().collect();
    let overridden = Transform::new(
      ConversionMode::BibLaTeX,
      MapOptions { packages: vec!["textcomp".into()], charmap: Some(custom), ..MapOptions::default() },
    )
    .unwrap();
    let mut translated = overridden.with_options(TranslateOptions::default());
    assert_eq!(translated.tolatex("→"), "arrow");
    assert!(translated.packages.is_empty());
  }

  /// Exercise plain text and both markup paths through the public translator.
  #[test]
  fn translation_markup_modes() {
    let transform = Transform::new(ConversionMode::BibTeX, MapOptions::default()).unwrap();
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
    let charmap = [("x".into(), TeX::in_mode(Mode::Text, "B".into())), (format!("B{marks}"), TeX::in_mode(Mode::Text, "mapped".into()))].into_iter().collect();
    let transform = Transform::new(ConversionMode::BibLaTeX, MapOptions { charmap: Some(charmap), ..MapOptions::default() }).unwrap();
    let mut translated = transform.with_options(TranslateOptions::default());

    assert_eq!(translated.tolatex(&format!("x{marks}")), "mapped");
    assert_eq!(translated.tolatex("x\u{0327}\u{0301}\u{0323}\u{0300}\u{0315}\u{0308}"), "mapped");
    assert_eq!(translated.tolatex("x\u{0327}\u{0323}\u{0301}\u{0308}\u{0300}\u{0315}"), "mapped");
  }

  /// Check that generated keys use deterministic mark order and remain binary-search sorted.
  #[test]
  fn generated_unicode_tables_are_ordered_and_sorted() {
    let tables = load_unicode_tables();
    for table in [&tables.minimal, &tables.bibtex, &tables.biblatex] {
      for (chr, _) in &table.default_map {
        assert_eq!(ordered_nfd(chr), *chr, "misordered mapping key: {chr:?}");
      }
      assert!(table.default_map.windows(2).all(|pair| pair[0].0 < pair[1].0));
      for (_, map) in &table.package_overrides {
        for (chr, _) in map {
          assert_eq!(ordered_nfd(chr), *chr, "misordered package mapping key: {chr:?}");
        }
        assert!(map.windows(2).all(|pair| pair[0].0 < pair[1].0));
      }
    }
    for (chr, _, _) in &tables.combining_marks {
      assert_eq!(ordered_nfd(chr), *chr, "misordered combining recipe key: {chr:?}");
    }
    assert!(tables.combining_marks.windows(2).all(|pair| pair[0].0 < pair[1].0));
  }

  /// Ensure both public APIs use the same HTML renderer and preserve the caller's transform.
  #[test]
  fn shared_html_markup_renderer() {
    let source = "<A HREF='https://example.test/a'>link</A><TD>left</TD><TD>right</TD>";
    let transform = Transform::new(ConversionMode::BibTeX, MapOptions::default()).unwrap();
    let mut translated = transform.with_options(TranslateOptions { markup: Markup::Full, ..TranslateOptions::default() });
    let actual = translated.tolatex(source);

    let converter = crate::html_to_latex::HtmlConverter::new(crate::html_to_latex::HtmlConverterPreferences {
      mode: ConversionMode::BibTeX,
      bibtex: true,
      ..crate::html_to_latex::HtmlConverterPreferences::default()
    })
    .unwrap();
    let expected = converter
      .tolatex(source, crate::html_to_latex::HtmlConverterOptions { html: true, ..crate::html_to_latex::HtmlConverterOptions::default() })
      .unwrap()
      .latex;
    assert_eq!(actual, expected);
    assert_eq!(actual, "\\href{https://example.test/a}{link} left  right ");

    let charmap = [(
      "Ω".into(),
      TeX {
        math: Some("\\Omega".into()),
        alt: Some(vec!["custom-package".into()]),
        ..TeX::default()
      },
    )]
    .into_iter()
    .collect();
    let mapped = Transform::new(ConversionMode::BibTeX, MapOptions { charmap: Some(charmap), ..MapOptions::default() }).unwrap();
    let mut translated = mapped.with_options(TranslateOptions { markup: Markup::Full, bracemath: true, ..TranslateOptions::default() });
    assert_eq!(translated.tolatex("<b>Ω</b>"), "\\textbf{{$\\Omega$}}");
    assert_eq!(translated.packages.iter().map(String::as_str).collect::<Vec<_>>(), ["custom-package"]);
    let mut translated = mapped.with_options(TranslateOptions { markup: Markup::Full, ..TranslateOptions::default() });
    assert_eq!(translated.tolatex("<b>Ω</b>"), "\\textbf{$\\Omega$}");
  }

  /// Preserve line-break decisions across nested and empty HTML nodes.
  #[test]
  fn html_line_breaks_across_nodes() {
    let transform = Transform::new(ConversionMode::BibTeX, MapOptions::default()).unwrap();
    let mut full = transform.with_options(TranslateOptions { markup: Markup::Full, ..TranslateOptions::default() });

    assert_eq!(full.tolatex("<span><br>start</span>"), "\nstart");
    assert_eq!(full.tolatex("a<span><!-- comment --><span></span><br>b</span><br>c"), "a\\\\\nb\\\\\nc");
    assert_eq!(full.tolatex("a\n<span><br>b</span>"), "a\n\nb");
    assert_eq!(full.tolatex("a<i><br>b</i><br>c"), "a\\emph{\\\\\nb}\\\\\nc");
  }

  /// Preserve disallowed source tags while translating allowlisted tags and text normally.
  #[test]
  fn minimal_markup_preserves_disallowed_tags() {
    let transform = Transform::new(ConversionMode::BibTeX, MapOptions::default()).unwrap();
    let mut minimal = transform.with_options(TranslateOptions { markup: Markup::Minimal, ..TranslateOptions::default() });
    let mut plain = transform.with_options(TranslateOptions::default());

    let source = "<widget title=\"a > b\"><I>word</I></widget>";
    let opening = plain.tolatex("<widget title=\"a > b\">");
    let closing = plain.tolatex("</widget>");
    assert_eq!(minimal.tolatex(source), format!("{opening}\\emph{{word}}{closing}"));
    assert_eq!(minimal.tolatex("<I>word</I>"), "\\emph{word}");
    assert_eq!(minimal.tolatex("a & b"), plain.tolatex("a & b"));

    let opening = plain.tolatex("<em>");
    let closing = plain.tolatex("</em>");
    assert_eq!(minimal.tolatex("<em>word</em>"), format!("{opening}word{closing}"));
  }

  /// Ignore declarations in full markup and preserve non-allowlisted wrappers in minimal markup.
  #[test]
  fn html_parser_recovery_and_literal_wrappers() {
    let transform = Transform::new(ConversionMode::BibTeX, MapOptions::default()).unwrap();
    let mut full = transform.with_options(TranslateOptions { markup: Markup::Full, ..TranslateOptions::default() });
    assert_eq!(full.tolatex("<!doctype><b>word</b>"), "\\textbf{word}");
    let mut minimal = transform.with_options(TranslateOptions { markup: Markup::Minimal, ..TranslateOptions::default() });
    let mut plain = transform.with_options(TranslateOptions::default());
    let opening = plain.tolatex("<widget title=\"a > b\">");
    let closing = plain.tolatex("</widget>");
    assert_eq!(minimal.tolatex("<widget title=\"a > b\"><b>x</b></widget>"), format!("{opening}\\textbf{{x}}{closing}"));
  }

  /// Ensure the converter and exported JSON agree on a real configured mapping.
  #[test]
  fn generated_json_matches_converter() {
    let serialized_table: serde_json::Value = serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/biblatex.json"))).unwrap();
    let expected = serialized_table["base"]["£"]["text"].as_str().unwrap();
    let actual = Transform::new(ConversionMode::BibLaTeX, MapOptions::default()).unwrap().with_options(TranslateOptions::default()).tolatex("£");
    assert_eq!(actual, expected);
  }

  /// Expand compatibility ligatures for every mode while preserving the reverse IJ control sequence.
  #[test]
  fn ligatures_are_unidirectional() {
    for mode in [ConversionMode::Minimal, ConversionMode::BibTeX, ConversionMode::BibLaTeX] {
      let transform = Transform::new(mode, MapOptions::default()).unwrap();
      assert_eq!(transform.with_options(TranslateOptions::default()).tolatex("ǳ ﬀ ﬁ ﬂ ﬃ ﬄ ﬆ ĳ ǉ ǌ"), "dz ff fi fl ffi ffl st ij lj nj");
    }
    let reverse: serde_json::Value = serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/latex2unicode.json"))).unwrap();
    assert_eq!(reverse["\\ij"], "ĳ");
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
    let template = Transform::new(ConversionMode::BibLaTeX, MapOptions { charmap: Some(charmap), ..MapOptions::default() }).unwrap();
    let mut converter = template.with_options(TranslateOptions { bracemath: true, preservecontrolsequencespacers: true, ..TranslateOptions::default() });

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
    assert_eq!(replace_control_sequence_spacers("\0\u{feff}\0\u{0085}\0\0x"), " \u{feff}{}\u{0085} x");
    assert_eq!(replace_control_sequence_spacers("\0\0 "), "{} ");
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
      ("^{é}", "^β", "^{éβ}"),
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
      let transform = Transform::new(ConversionMode::BibLaTeX, MapOptions { charmap: Some(charmap), ..MapOptions::default() }).unwrap();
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
      let transform = Transform::new(ConversionMode::BibLaTeX, MapOptions { charmap: Some(charmap), ..MapOptions::default() }).unwrap();
      assert_eq!(transform.with_options(TranslateOptions::default()).tolatex("xy"), expected);
    }
    let charmap = [("x".into(), TeX::in_mode(Mode::Text, "\\textsubscript{a}".into()))].into_iter().collect();
    let transform = Transform::new(ConversionMode::BibTeXCreator, MapOptions { charmap: Some(charmap), ..MapOptions::default() }).unwrap();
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
    let transform = Transform::new(ConversionMode::BibLaTeX, MapOptions { charmap: Some(charmap), ..MapOptions::default() }).unwrap();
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
    let transform = Transform::new(ConversionMode::BibLaTeX, MapOptions { charmap: Some(charmap), ..MapOptions::default() }).unwrap();
    assert_eq!(transform.with_options(TranslateOptions::default()).tolatex("xyz"), "$^{\\alpha{}b\\beta}$");
    assert_eq!(transform.with_options(TranslateOptions::default()).tolatex("vxy"), "$\\verb|}|^{\\alpha{}b}$");
  }

  /// Recognize grouped accents while rejecting line breaks and trailing text.
  #[test]
  fn grouped_accent_patterns() {
    for text in ["\\~{e}", "\\'{e}", "\\~\\foo", "\\~{a{b}}"] {
      assert!(grouped_accent(text), "{text:?}");
    }
    for text in ["\\x{e}", "\\~{e}tail", "\\~{e}\n", "\\~{e\nf}", "\\~{e\r}", "\\~{e\u{2028}f}", "\\~{e\u{2029}f}"] {
      assert!(!grouped_accent(text), "{text:?}");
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
    let transform = Transform::new(ConversionMode::BibLaTeX, MapOptions { charmap: Some(charmap), ..MapOptions::default() }).unwrap();
    let mut converter = transform.with_options(TranslateOptions::default());
    for (input, expected) in [("xx", "$^{aa}$"), ("xyx", "$^a_{b}^a$"), ("xzx", "$^a+^a$"), ("xtx", "$^a$t$^a$"), ("x", "$^a$")] {
      assert_eq!(converter.tolatex(input), expected);
    }
  }

  /// Preserve single-token unbracing on exit to text without reparsing emitted output.
  #[test]
  fn single_script_on_math_exit() {
    for (argument, expected) in [("a", "^a"), ("é", "^é"), ("𝒜", "^{𝒜}"), ("ab", "^{ab}"), ("\\alpha", "^{\\alpha}"), ("\n", "^{\n}")] {
      let charmap = [("x".into(), TeX::in_mode(Mode::Math, format!("^{{{argument}}}")))].into_iter().collect();
      let transform = Transform::new(ConversionMode::BibLaTeX, MapOptions { charmap: Some(charmap), ..MapOptions::default() }).unwrap();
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
    let input = format!("{tie}{combined}\nx\r\u{2028}\u{2029}");
    let units: Vec<_> = Chars(&input).collect();

    assert_eq!(units.iter().map(|unit| unit.matched()).collect::<Vec<_>>(), [tie, combined, "\n", "x", "\r", "\u{2028}", "\u{2029}"]);
    assert!(matches!(units[0], Char::Tie(_)));
    assert!(matches!(units[1], Char::Combined { .. }));
    assert!(matches!(units[2], Char::Single(_)));
    assert!(matches!(units[3], Char::Single(_)));
  }

  /// Keep marks after each line terminator in a separate char without a base character.
  #[test]
  fn marks_after_line_terminators() {
    for terminator in ["\n", "\r", "\u{2028}", "\u{2029}"] {
      let input = format!("e{terminator}\u{0308}\u{0301}x");
      let units: Vec<_> = Chars(&input).collect();

      assert_eq!(units.iter().map(|unit| unit.matched()).collect::<Vec<_>>(), ["e", terminator, "\u{0308}\u{0301}", "x"]);
      assert!(matches!(units[1], Char::Single(text) if text == terminator));
      assert!(matches!(units[2], Char::Combined { base_char: "", marks: "\u{0308}\u{0301}", .. }));
    }
  }
}
