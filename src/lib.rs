//! The parser first reads BibTeX directives into raw field strings. It then parses each field
//! according to its mode. The scanner handles entries, recovery, and string joins. The `tex`
//! module reads and renders TeX. The `casing` and `tokenizer` modules handle title casing.
//! Synchronous and asynchronous entry points use the same parsing and normalization steps.
//!
//! See the [Rust guide](https://retorque.re/bibtex-parser/documents/Rust.html) for installation and usage.
//! The generated [Unicode-to-LaTeX mapping tables](https://retorque.re/bibtex-parser/documents/Unicode.html) list the package mappings.
//! The source code and issue tracker are on [GitHub](https://github.com/retorquere/bibtex-parser).

use serde::{Deserialize, Serialize};
use std::{
  collections::{BTreeMap, HashMap},
  num::NonZeroUsize,
  sync::LazyLock,
};
use unicode_normalization::UnicodeNormalization;

mod bibtex_parser;
mod bibtex_render;
#[path = "../shared/canonical_order.rs"]
mod canonical_order;
mod casing;
#[path = "../shared/combining_mode.rs"]
mod combining_mode;
mod html_to_latex;
/// Source-spanned HTML fragment tokenizer, parser and serializer.
pub(crate) mod htmlparser;
mod prepositions;
mod tex;
mod tokenizer;
#[path = "../shared/unicode_tables.rs"]
mod unicode_tables;
mod unicode_to_latex;

pub(crate) use bibtex_parser::{Parser, VERBATIM_FIELDS};
#[cfg(target_arch = "wasm32")]
pub(crate) use bibtex_render::reparse_with_yield;
#[cfg(test)]
pub(crate) use bibtex_render::{field_mode, parse_annotation, parse_name};
pub use bibtex_render::{reparse, reparse_with_options};

pub use html_to_latex::{LatexOutput, TransformOptions};
pub use unicode_to_latex::{CharMap, ConversionMode, MapOptions, Markup, TeX, replace_control_sequence_spacers};

/// Persistent configuration for Unicode and markup conversion.
#[derive(Clone)]
pub struct TransformConfig {
  /// Unicode mapping mode. Creator conversion uses BibTeX creator mode for BibTeX.
  pub mode: ConversionMode,
  /// Select BibTeX rather than BibLaTeX formatting control sequences, including in minimal mode.
  pub bibtex: bool,
  /// Infer case protection for capitalized words.
  pub brace_protection: bool,
  /// Extend active math runs across unmapped ASCII alphanumerics; defaults to false.
  /// Ignored for creator conversion; explicit math spans enable it independently.
  pub math_alpha_num: bool,
  /// Consecutive opening and closing characters interpreted as quotation delimiters.
  pub quotes: String,
  /// Character maps, package preferences and overrides.
  pub mappings: MapOptions,
}

impl Default for TransformConfig {
  /// Use default mappings and BibLaTeX formatting.
  ///
  /// Do not infer case protection or continue math across unmapped characters.
  fn default() -> Self {
    Self {
      mode: ConversionMode::BibLaTeX,
      bibtex: false,
      brace_protection: false,
      math_alpha_num: false,
      quotes: String::new(),
      mappings: MapOptions::default(),
    }
  }
}

/// Convert Unicode text, minimal HTML, or full HTML to LaTeX.
pub struct Transform {
  text: unicode_to_latex::Transform,
  creator: unicode_to_latex::Transform,
  config: TransformConfig,
}

impl Transform {
  /// Build the text and creator converters from this configuration.
  ///
  /// Return an error if the mapping configuration is invalid. Creator conversion does not
  /// extend math across unmapped characters outside explicit math spans.
  pub fn new(config: TransformConfig) -> Result<Self, String> {
    let text = unicode_to_latex::Transform::new(config.clone())?;
    // BibTeX creator names require their own grouping policy; other styles retain their mode.
    let creator_mode = if config.mode == ConversionMode::BibTeX { ConversionMode::BibTeXCreator } else { config.mode };
    // Creator names always keep unmapped text out of math, regardless of the configured extension.
    let creator = unicode_to_latex::Transform::new(TransformConfig {
      mode: creator_mode,
      math_alpha_num: false,
      ..config.clone()
    })?;
    Ok(Self { text, creator, config })
  }

  /// Convert text or markup to LaTeX and report the packages needed by the result.
  ///
  /// Return an error for invalid markup or quote settings. The returned LaTeX uses NFC
  /// normalization and includes caller-supplied packages and any stopgap alternatives.
  pub fn tolatex(&self, source: &str, mut options: TransformOptions) -> Result<LatexOutput, String> {
    let source = sanitize(source);
    // Use the creator transformer to suppress math_alpha_num even for styles without a distinct creator mode.
    let transform = if options.creator { &self.creator } else { &self.text };
    // Creator input is a person or organization name, never a title to be title-cased.
    if options.creator {
      options.title_case = false;
    }
    // Explicit markup selection takes precedence over the legacy HTML switch throughout rendering.
    match options.markup {
      Some(Markup::Minimal) => options.html = false,
      Some(Markup::Full) => options.html = true,
      _ => {}
    }
    let mut output = if options.markup == Some(Markup::None) {
      // Plain text bypasses markup parsing and quote replacement, preserving the original transform behavior.
      let mut translation = transform.with_options(unicode_to_latex::TranslateOptions {
        bracemath: options.bracemath,
        preservecontrolsequencespacers: options.control_sequence_spacers,
        ..unicode_to_latex::TranslateOptions::default()
      });
      let latex = translation.tolatex(&source);
      LatexOutput {
        latex,
        packages: translation.packages.into_iter().collect(),
      }
    } else {
      let source = html_to_latex::replace_quotes(&source, &self.config.quotes)?;
      html_to_latex::convert(&source, &self.config, &options, transform)?
    };
    let mut packages: indexmap::IndexSet<String> = options.packages.into_iter().collect();
    packages.extend(output.packages);
    output.packages = packages.into_iter().collect();
    // Normalize after all markup fragments and control-sequence spacers are joined.
    output.latex = output.latex.nfc().collect();
    Ok(output)
  }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// One BibTeX entry as read by the verbatim parser.
pub struct Entry {
  /// The trimmed source text for this entry.
  pub input: String,
  /// The entry type, normalized to lowercase.
  #[serde(rename = "type")]
  pub entry: String,
  /// The citation key, preserved as written; whitespace and `\"#%'(),={}~` delimit it.
  pub key: String,
  /// Field names are lowercase; duplicate fields use a `+duplicate-N` suffix.
  pub fields: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// A recoverable parsing error and the source text associated with it.
pub struct ParseError {
  /// Error description, including the source location.
  pub error: String,
  /// The malformed entry text, or an empty string for unresolved strings.
  pub input: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Results produced by [`parse_verbatim`]. Entries remain in source order.
pub struct Library {
  /// Successfully read entries.
  pub entries: Vec<Entry>,
  /// Resolved `@string` declarations, with uppercase keys.
  pub strings: HashMap<String, String>,
  /// Contents of `@comment` directives.
  pub comments: Vec<String>,
  /// Errors encountered while parsing; parsing continues after malformed entries.
  pub errors: Vec<ParseError>,
  /// Values from `@preamble` directives.
  pub preambles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// A JabRef group; nested groups are stored in their parent's `groups` vector.
pub struct JabRefGroup {
  /// The group name.
  pub name: String,
  /// Citation keys belonging to this group after intersection/union calculations.
  pub entries: Vec<String>,
  /// Child groups in the hierarchy.
  pub groups: Vec<JabRefGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Metadata imported from JabRef's `jabref-meta:` comments.
pub struct JabRefMetadata {
  /// Top-level groups; nested groups are available through each group's `groups` field.
  pub root: Vec<JabRefGroup>,
  /// Base directory for attachment paths.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub file_directory: Option<String>,
  /// JabRef group metadata format version.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub groupsversion: Option<u32>,
  /// JabRef database type.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub database_type: Option<String>,
}

/// Split JabRef metadata at separators and remove line breaks.
///
/// A backslash makes the next character literal. Empty records are not returned.
fn decode_jabref(input: &str, separator: char) -> Vec<String> {
  let mut records = vec![String::new()];
  let mut chars = input.chars().peekable();
  while let Some(ch) = chars.next() {
    match ch {
      '\\' => {
        if let Some(escaped) = chars.next() {
          records[0].push(escaped);
        }
      }
      '\n' => {}
      ch if ch == separator => records.insert(0, String::new()),
      ch => records[0].push(ch),
    }
  }
  records.reverse();
  records.retain(|record| !record.is_empty());
  records
}

/// Find the group at a path of child indexes.
///
/// Return `None` if the path is empty or any index is out of range.
fn jabref_group_at_path_mut<'a>(groups: &'a mut [JabRefGroup], path: &[usize]) -> Option<&'a mut JabRefGroup> {
  let (index, remainder) = path.split_first()?;
  let group = groups.get_mut(*index)?;
  if remainder.is_empty() { Some(group) } else { jabref_group_at_path_mut(&mut group.groups, remainder) }
}

/// Import JabRef groups from metadata comments and return unrelated comments unchanged.
///
/// Independent groups keep their listed keys, intersections retain only keys in the parent,
/// unions add parent keys, and query groups are not parsed. A malformed record stops processing
/// its encoded tree because later hierarchy levels may depend on the missing group path.
fn parse_jabref_metadata(comments: Vec<String>) -> (Vec<String>, JabRefMetadata) {
  let mut metadata = JabRefMetadata::default();
  let mut kept = Vec::new();
  let mut decoded = HashMap::<String, Vec<String>>::new();

  for comment in comments {
    let Some(rest) = comment.strip_prefix("jabref-meta:") else {
      kept.push(comment);
      continue;
    };
    let rest = rest.trim_start();
    let Some((kind, payload)) = rest.split_once(':') else {
      // Preserve malformed metadata verbatim rather than silently dropping the source comment.
      kept.push(comment);
      continue;
    };
    // Preserve input-order precedence: a later declaration of the same kind replaces the earlier one.
    decoded.insert(kind.to_string(), decode_jabref(payload, ';'));
  }

  if let Some(value) = decoded.get("groupsversion").and_then(|values| values.first()) {
    metadata.groupsversion = value.trim().parse::<u32>().ok();
  }
  metadata.file_directory = decoded.get("fileDirectory").and_then(|values| values.first()).cloned();
  metadata.database_type = decoded.get("databaseType").and_then(|values| values.first()).cloned();

  // Track the latest group path at each depth so subsequent records attach to their immediate parent.
  let mut levels = Vec::<Vec<usize>>::new();
  for tree in ["groupstree", "grouping"] {
    let Some(encoded_groups) = decoded.get(tree) else {
      continue;
    };
    for encoded in encoded_groups {
      let mut fields = decode_jabref(encoded, ';');
      let Some(level_type_name) = fields.first().cloned() else {
        // Tree records are ordered by hierarchy, so later groups may depend on this record.
        break;
      };
      fields.remove(0);
      let level_and_type = decode_jabref(&level_type_name, ':');
      let Some(level_type) = level_and_type.first() else {
        break;
      };
      let Some((level, group_type)) = level_type.split_once(' ') else {
        break;
      };
      let Ok(level) = level.parse::<usize>() else {
        break;
      };
      if group_type == "AllEntriesGroup" {
        // JabRef's synthetic all-entries group is a root marker, not a named child group.
        continue;
      }
      let Some(name) = level_and_type.get(1) else {
        break;
      };
      let intersection = fields.first().and_then(|field| decode_jabref(field, ';').first().cloned()).unwrap_or_default();
      if !fields.is_empty() {
        fields.remove(0);
      }
      let mut group = JabRefGroup {
        name: name.clone(),
        // The `grouping` records describe hierarchy only; `groupstree` carries memberships.
        entries: if tree == "grouping" { Vec::new() } else { fields.iter().filter_map(|field| decode_jabref(field, ';').first().cloned()).collect() },
        groups: Vec::new(),
      };

      // Root groups start new branches; nested groups require the previously recorded parent path.
      if level == 1 {
        let root_index = metadata.root.len();
        metadata.root.push(group);
        let path = vec![root_index];
        if levels.len() < level {
          levels.push(path);
        } else {
          levels[level - 1] = path;
        }
      } else if let Some(parent_path) = levels.get(level - 2).cloned() {
        let Some(parent) = jabref_group_at_path_mut(&mut metadata.root, &parent_path) else {
          // Do not attach an orphan at the wrong level when an earlier path is invalid.
          continue;
        };
        let parent_entries = parent.entries.clone();
        // JabRef encodes membership as intersection (1), union (2), or independent (0).
        // Union appends only missing parent keys so the child's entry order is retained.
        match intersection.as_str() {
          "1" => group.entries.retain(|key| parent_entries.contains(key)),
          "2" => {
            let inherited: Vec<_> = parent_entries.into_iter().filter(|key| !group.entries.contains(key)).collect();
            group.entries.extend(inherited);
          }
          _ => {}
        }
        let child_index = parent.groups.len();
        parent.groups.push(group);
        let mut path = parent_path;
        path.push(child_index);
        if levels.len() < level {
          levels.push(path);
        } else {
          levels[level - 1] = path;
        }
      }
    }
  }
  (kept, metadata)
}

#[derive(Deserialize)]
struct CrossReferenceData {
  allowed: HashMap<String, Vec<String>>,
  no_cross_ref: Vec<String>,
}

type CrossReferenceMap = HashMap<String, HashMap<String, HashMap<String, String>>>;

#[derive(Deserialize)]
struct ParserData {
  cross_reference_data: CrossReferenceData,
  cross_reference_map: CrossReferenceMap,
  default_english: Vec<String>,
}

const PARSER_DATA_COMPRESSED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/parser_data.deflate"));
static PARSER_DATA: LazyLock<ParserData> = LazyLock::new(|| {
  let bytes = miniz_oxide::inflate::decompress_to_vec(PARSER_DATA_COMPRESSED).expect("generated parser data must be a valid raw DEFLATE stream");
  let (data, remaining): (ParserData, _) = postcard::take_from_bytes(&bytes).expect("generated parser data must be valid Postcard");
  assert!(remaining.is_empty(), "generated parser data must not have trailing bytes");
  data
});

/// Tell whether a field value counts as present for cross-reference inheritance.
///
/// Empty text and options maps count as absent. Lists and other structured values count as
/// present, even when they contain no items.
fn crossref_inherit(value: &FieldValue) -> bool {
  match value {
    FieldValue::Text(value) => !value.is_empty(),
    FieldValue::Annotation(_) | FieldValue::Names(_) | FieldValue::List(_) => true,
    FieldValue::Options(_) => false,
  }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrossRefSource {
  pub parent: String,
  pub field: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UnsupportedHandler {
  TeX,
  Text,
  Ignore,
  Throw,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
/// Configuration for verbatim and full BibTeX parsing.
pub struct Options {
  /// Stop after this many entries. `None` and `Some(0)` both mean no limit.
  pub max_entries: Option<usize>,
  /// Additional predefined strings, matched without regard to key case.
  pub strings: HashMap<String, String>,
  /// Apply inherited cross-reference fields from the target entry to its children.
  pub apply_crossref: bool,
  /// Case-insensitive field-name patterns that select verbatim mode.
  ///
  /// Fields such as `url` are normally parsed in verbatim mode, where TeX control sequences are treated
  /// as regular text. Patterns use `*` for any number of characters and `?` for one character;
  /// each pattern must match the complete field name. A backslash escapes wildcard characters.
  pub verbatim_fields: Vec<String>,
  /// Fields whose single outer brace layer should be removed before reparsing.
  ///
  /// BibTeX data often wraps fields in double braces as a workaround for case handling. Listed
  /// fields have one outer group ignored when the complete field value is exactly one group.
  pub remove_outer_braces: Vec<String>,
  /// Explicit mode overrides for specific fields. These precede the default field-mode tables.
  pub field_mode: HashMap<String, String>,
  /// Language identifiers whose titles receive sentence casing; an empty list disables it.
  ///
  /// Bib(La)TeX treats English entries differently from other languages: English titles are
  /// conventionally title-cased and braced words carry case protection. This parser converts
  /// English-like titles to sentence case for consumers such as Zotero. If no language field is
  /// present, Bib(La)TeX assumes English; include the empty string in custom language lists to
  /// preserve that default. Sentence casing is heuristic and does not use natural-language
  /// processing, so results should be reviewed. The WASM adapter exposes the default language
  /// list as `english`; custom arrays replace it exactly.
  pub english: Vec<String>,
  /// Use the `language` field as a fallback when neither `langid` nor `hyphenation` is present.
  ///
  /// Some sources use `language` for this purpose despite the usual `langid` and `hyphenation`
  /// fields; enable this option to include that fallback.
  pub language_as_langid: bool,
  /// Controls for guessing and applying sentence case to titles.
  pub sentence_case: SentenceCaseOptions,
  /// Title case-protection policy: `off`, `as-needed`, or `strict`.
  ///
  /// In `as-needed` mode, mixed-case words inside root groups are inferred to need no-case
  /// protection. This avoids treating ordinary `\\textit{...}` emphasis as intentional case
  /// protection when authors may not expect the braces to affect title casing. `strict` preserves
  /// protection exactly as entered; `off` disables protection.
  pub case_protection: String,
  /// Merge adjacent equal markup spans separated only by whitespace (default true).
  pub collapse_markup: bool,
  #[serde(rename = "richURL")]
  pub rich_url: bool,
  /// Policy for rendering unknown TeX control sequences and environments.
  pub unsupported: Option<UnsupportedHandler>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
/// Sentence-case controls used while normalizing English title fields.
pub struct SentenceCaseOptions {
  /// Skip sentence casing when the parser guesses a title is already sentence-cased.
  ///
  /// Some English titles are already sentence-cased or all-uppercase. When this option is on,
  /// a title with enough sentence-case words that are not prepositions, acronyms, or ordinals is
  /// returned unchanged.
  pub guess: bool,
  /// Retain capitalization inside quoted portions of a title.
  ///
  /// When enabled, quoted titles are preserved as entered while other title text is
  /// sentence-cased.
  pub preserve_quoted: bool,
}

impl Default for SentenceCaseOptions {
  /// Enable guessing and quoted-text preservation by default.
  fn default() -> Self {
    Self { guess: true, preserve_quoted: true }
  }
}

impl Default for Options {
  /// Configure rendered, unlimited parsing with built-in English, field, and inheritance defaults.
  fn default() -> Self {
    Self {
      max_entries: None,
      strings: HashMap::new(),
      apply_crossref: true,
      verbatim_fields: default_verbatim_fields(),
      remove_outer_braces: default_remove_outer_braces(),
      field_mode: HashMap::new(),
      english: default_english(),
      language_as_langid: false,
      sentence_case: SentenceCaseOptions::default(),
      case_protection: "as-needed".to_string(),
      collapse_markup: true,
      rich_url: true,
      unsupported: None,
    }
  }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// A name parsed from a name-list field such as `author` or `editor`.
pub struct Name {
  /// An unparsed literal name, used when the input wraps a whole name in braces.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub name: Option<String>,
  /// Family name.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub last_name: Option<String>,
  /// Given name.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub first_name: Option<String>,
  /// Family-name prefix, such as `van`.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub prefix: Option<String>,
  /// Name suffix, such as `Jr.`.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub suffix: Option<String>,
  /// Initials supplied by an extended-name field.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub initial: Option<String>,
  /// Extended-name `useprefix` property.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub useprefix: Option<bool>,
  /// Extended-name `juniorcomma` property.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub juniorcomma: Option<bool>,
  /// Unrecognized extended-name properties, retained as strings.
  #[serde(flatten)]
  pub extra: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
/// A Biber annotation value, quoted as one string or unquoted as a comma-separated list.
pub enum AnnotationContent {
  /// One quoted annotation value.
  Text(String),
  /// Unquoted annotation values split at commas.
  List(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "camelCase")]
/// One Biber annotation clause, with its source scope and one-based selector.
pub enum Annotation {
  /// Annotation attached to the whole field.
  Field { value: AnnotationContent },
  /// Annotation attached to one list item.
  Item { index: NonZeroUsize, value: AnnotationContent },
  /// Annotation attached to one named part of a list item.
  Part { index: NonZeroUsize, name: String, value: AnnotationContent },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
/// Typed representation of a parsed field value.
pub enum FieldValue {
  /// Scalar text, including fields whose TeX markup is not yet rendered.
  Text(String),

  /// Parsed names from name-list fields.
  Names(Vec<Name>),

  /// Elements from literal-list and keyword fields.
  List(Vec<String>),

  /// Annotation attached to a field.
  Annotation(Vec<Annotation>),

  /// Parsed key/value pairs from the verbatim BibLaTeX `options` field.
  Options(BTreeMap<String, String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// An entry after reparsing its fields according to their assigned modes.
pub struct ParsedEntry {
  /// Original trimmed entry source.
  pub input: String,

  /// Lowercase entry type.
  #[serde(rename = "type")]
  pub entry: String,

  /// Citation key.
  pub key: String,

  /// Parsed field values.
  pub fields: HashMap<String, FieldValue>,

  /// Verbatim field values of parsed fields (names, annotations and options).
  pub verbatim: HashMap<String, String>,

  /// Parser mode assigned to each field (for example, `title` or `namelist`).
  pub mode: HashMap<String, String>,

  /// Field inherited from a cross-referenced parent entry.
  #[serde(skip_serializing_if = "HashMap::is_empty")]
  #[serde(default)]
  pub crossref: HashMap<String, CrossRefSource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Results from [`parse`], including TeX rendering and field interpretation.
pub struct ParsedLibrary {
  /// Entries in source order.
  pub entries: Vec<ParsedEntry>,
  /// Resolved `@string` declarations.
  pub strings: HashMap<String, String>,
  /// Contents of `@comment` directives.
  pub comments: Vec<String>,
  /// Recoverable parsing errors.
  pub errors: Vec<ParseError>,
  /// Values from `@preamble` directives.
  pub preambles: Vec<String>,
  /// JabRef metadata extracted from `jabref-meta:` comments.
  #[serde(default)]
  pub jabref: JabRefMetadata,
}

/// Return the built-in month and journal strings, keyed by uppercase name.
fn default_strings() -> HashMap<String, String> {
  [
    ("JAN", "01"),
    ("JANUARY", "01"),
    ("FEB", "02"),
    ("FEBRUARY", "02"),
    ("MAR", "03"),
    ("MARCH", "03"),
    ("APR", "04"),
    ("APRIL", "04"),
    ("MAY", "05"),
    ("JUN", "06"),
    ("JUNE", "06"),
    ("JUL", "07"),
    ("JULY", "07"),
    ("AUG", "08"),
    ("AUGUST", "08"),
    ("SEP", "09"),
    ("SEPTEMBER", "09"),
    ("OCT", "10"),
    ("OCTOBER", "10"),
    ("NOV", "11"),
    ("NOVEMBER", "11"),
    ("DEC", "12"),
    ("DECEMBER", "12"),
    ("ACMCS", "ACM Computing Surveys"),
    ("ACTA", "Acta Informatica"),
    ("CACM", "Communications of the ACM"),
    ("IBMJRD", "IBM Journal of Research and Development"),
    ("IBMSJ", "IBM Systems Journal"),
    ("IEEESE", "IEEE Transactions on Software Engineering"),
    ("IEEETC", "IEEE Transactions on Computers"),
    ("IEEETCAD", "IEEE Transactions on Computer-Aided Design of Integrated Circuits"),
    ("IPL", "Information Processing Letters"),
    ("JACM", "Journal of the ACM"),
    ("JCSS", "Journal of Computer and System Sciences"),
    ("SCP", "Science of Computer Programming"),
    ("SICOMP", "SIAM Journal on Computing"),
    ("TOCS", "ACM Transactions on Computer Systems"),
    ("TODS", "ACM Transactions on Database Systems"),
    ("TOG", "ACM Transactions on Graphics"),
    ("TOMS", "ACM Transactions on Mathematical Software"),
    ("TOOIS", "ACM Transactions on Office Information Systems"),
    ("TOPLAS", "ACM Transactions on Programming Languages and Systems"),
    ("TCS", "Theoretical Computer Science"),
  ]
  .into_iter()
  .map(|(key, value)| (key.to_string(), value.to_string()))
  .collect()
}

/// Return the language identifiers that the parser treats as English by default.
fn default_english() -> Vec<String> {
  PARSER_DATA.default_english.clone()
}

/// Return the default field names parsed in verbatim mode.
fn default_verbatim_fields() -> Vec<String> {
  VERBATIM_FIELDS.iter().map(|field| (*field).to_string()).collect()
}

/// Return the default field names that may lose one outer brace group during parsing.
fn default_remove_outer_braces() -> Vec<String> {
  [
    "doi",
    "keywords",
    "title",
    "subtitle",
    "series",
    "shorttitle",
    "booktitle",
    "origtitle",
    "maintitle",
    "eventtitle",
    "eprint",
    "file",
    "files",
    "pdf",
    "groups",
    "ids",
    "url",
    "verba",
    "verbb",
    "verbc",
  ]
  .into_iter()
  .map(str::to_string)
  .collect()
}

/// Remove carriage returns and replace paragraph separators with line feeds.
pub(crate) fn sanitize(input: &str) -> String {
  input.replace('\r', "").replace('\u{2029}', "\n\n")
}

/// Parse BibTeX directives without rendering TeX or interpreting field modes.
pub fn parse_verbatim(input: &str, options: Options) -> Library {
  Parser::new(input, options).parse()
}

/// Parse BibTeX and render its fields into typed values.
pub fn parse(input: &str, options: Options) -> ParsedLibrary {
  reparse_with_options(parse_verbatim(input, options.clone()), &options)
}

/// Apply English title casing while keeping markup and protected text in place.
///
/// Articles, coordinating conjunctions, and prepositions recognized by the tokenizer remain
/// lowercase except at the start of a segment following terminal punctuation and whitespace.
/// Inner prepositions in a hyphenated run retain their original case. Greek letters,
/// recognized dotted acronyms, standalone lowercase `v`, and mixed-case words otherwise retain
/// their source spelling.
pub fn to_title_case(input: &str) -> String {
  casing::title_case(&sanitize(input))
}

/// Render LaTeX text as a literal field value and convert TeX symbols to Unicode.
///
/// This function processes a string containing LaTeX markup (such as `{\\'e}`, `\textsuperscript{th}`,
/// or `{\\"a}`) and returns the rendered result with LaTeX converted to Unicode characters and
/// markup converted to HTML tags. This is equivalent to rendering the text as a literal field in a
/// BibTeX entry.
///
/// # Arguments
///
/// * `input` - LaTeX text to parse and render
///
/// # Returns
///
/// The rendered text with LaTeX converted to Unicode, HTML markup, and special TeX constructs
/// processed. For example, `{\\'e}` becomes `\u{00e9}`.
///
/// # Example
///
/// ```ignore
/// assert_eq!(latex2unicode("{\\\\'e}"), "\u{00e9}");
/// assert_eq!(latex2unicode("\\textbf{bold}"), "<b>bold</b>");
/// ```
pub fn latex2unicode(input: &str) -> String {
  let input = sanitize(input);
  let mut renderer = tex::LibraryRenderer::new(None, false, casing::CaseProtection::default());
  tex::finalize_markup(renderer.render(&input, tex::RenderContext::field(tex::RenderMode::Text, false, false)).trim(), true)
}

#[cfg(target_arch = "wasm32")]
mod wasm_bindings {
  use serde::Serialize;
  use std::collections::HashMap;
  use wasm_bindgen::prelude::*;

  use super::{
    Options, Parser, parse, parse_verbatim, reparse_with_yield,
    tokenizer::{SegmentStart, TokenKind, tokenize_title},
  };

  #[derive(Serialize)]
  #[serde(rename_all = "camelCase")]
  struct Token {
    #[serde(rename = "type")]
    token_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<&'static str>,
    text: String,
    shape: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    segment_start: Option<SegmentStart>,
  }

  /// Install the browser-console panic hook once when the WASM module is initialized.
  #[wasm_bindgen(start)]
  pub fn start() {
    console_error_panic_hook::set_once();
  }

  #[wasm_bindgen(inline_js = "export function playnice() { return new Promise(resolve => setTimeout(resolve, 0)); }")]
  extern "C" {
    /// Yield to the JavaScript event loop via a timer so cooperative parsing does not starve UI work.
    async fn playnice();
  }

  /// Decode optional JavaScript options, defaulting omitted/null options and surfacing type errors.
  fn decode_options(options: Option<JsValue>) -> Result<Options, JsValue> {
    options.map(|value| serde_wasm_bindgen::from_value(value).map_err(|error| JsValue::from_str(&error.to_string()))).transpose().map(Option::unwrap_or_default)
  }

  /// Serialize Rust maps as plain JavaScript objects rather than key/value pair arrays.
  fn encode_result<T: Serialize>(value: &T) -> Result<JsValue, JsValue> {
    value.serialize(&serde_wasm_bindgen::Serializer::new().serialize_maps_as_objects(true)).map_err(|error| JsValue::from_str(&error.to_string()))
  }

  /// Return all generated Unicode mapping tables for JavaScript callers.
  ///
  /// Tables are decoded from the embedded compressed payload on first use;
  /// callers must initialize the WASM module before calling this function.
  #[wasm_bindgen(js_name = unicodeTables)]
  pub fn unicode_tables_js() -> Result<JsValue, JsValue> {
    encode_result(crate::unicode_to_latex::load_unicode_tables())
  }

  /// Tokenize input text and return its recognized tokens.
  #[wasm_bindgen(js_name = tokenize)]
  pub fn tokenize_js(input: &str) -> Result<JsValue, JsValue> {
    let input = super::sanitize(input);
    let characters: Vec<_> = input.chars().collect();
    let tokens: Vec<_> = tokenize_title(&characters, false)
      .into_iter()
      .map(|token| Token {
        token_type: token.kind.external_name(),
        kind: match token.kind {
          TokenKind::Word { kind, .. } => Some(kind.external_name()),
          _ => None,
        },
        text: token.text(&characters),
        shape: token.shape,
        segment_start: token.kind.segment_start(),
      })
      .collect();
    encode_result(&tokens)
  }

  /// Parse a BibTeX string and return the verbatim result as a JavaScript object.
  #[wasm_bindgen(js_name = parseVerbatim)]
  pub fn parse_verbatim_js(input: &str, options: Option<JsValue>) -> Result<JsValue, JsValue> {
    let options = decode_options(options)?;
    encode_result(&parse_verbatim(input, options))
  }

  /// Parse a BibTeX string and return the initial typed result as a JavaScript object.
  #[wasm_bindgen(js_name = parse)]
  pub fn parse_js(input: &str, options: Option<JsValue>) -> Result<JsValue, JsValue> {
    let options = decode_options(options)?;
    encode_result(&parse(input, options))
  }

  /// Parse raw BibTeX cooperatively, yielding between directive batches and returning a JS object.
  #[wasm_bindgen(js_name = parseVerbatimAsync)]
  pub async fn parse_verbatim_async_js(input: String, options: Option<JsValue>) -> Result<JsValue, JsValue> {
    let options = decode_options(options)?;
    let library = Parser::new(&input, options).parse_with_yield(playnice).await;
    encode_result(&library)
  }

  /// Parse and render BibTeX cooperatively, yielding between directive and entry batches.
  #[wasm_bindgen(js_name = parseAsync)]
  pub async fn parse_async_js(input: String, options: Option<JsValue>) -> Result<JsValue, JsValue> {
    let options = decode_options(options)?;
    let verbatim = Parser::new(&input, options.clone()).parse_with_yield(playnice).await;
    let library = reparse_with_yield(verbatim, &options, playnice).await;
    encode_result(&library)
  }

  /// Apply sentence casing using optional `guess` and `preserveQuoted` flags.
  ///
  /// Reject removed sub-sentence options rather than silently ignoring them.
  #[wasm_bindgen(js_name = toSentenceCase)]
  pub fn to_sentence_case_js(input: &str, options: Option<JsValue>) -> Result<String, JsValue> {
    let input = super::sanitize(input);
    let options = options.map(|value| serde_wasm_bindgen::from_value::<HashMap<String, bool>>(value).map_err(|error| JsValue::from_str(&error.to_string()))).transpose()?.unwrap_or_default();
    if options.contains_key("subSentenceCapitalization") {
      return Err(JsValue::from_str("subSentenceCapitalization is no longer supported"));
    }
    Ok(super::casing::sentence_case_with_options(&input, options.get("guess").copied().unwrap_or(false), options.get("preserveQuoted").copied().unwrap_or(true)))
  }

  /// Apply English title casing while preserving inline markup and no-case spans.
  #[wasm_bindgen(js_name = toTitleCase)]
  pub fn to_title_case_js(input: &str) -> String {
    super::to_title_case(input)
  }
}

// --- Tests ---
#[cfg(test)]
mod tests {
  use super::{FieldValue, Name, Options, ParsedLibrary, Transform, TransformConfig, TransformOptions, field_mode, parse, parse_verbatim, reparse_with_options};

  /// Ensure public parsing and conversion inputs drop carriage returns and turn paragraph
  /// separators into line feeds before internal processing.
  #[test]
  fn public_text_entry_points_sanitize_input() {
    let raw = parse_verbatim("@article{k,title={a\rb}}", Options::default());
    assert_eq!(raw.entries[0].input, "@article{k,title={ab}}");
    // BibTeX parsing uses the same sanitization as every other source-string entry point.
    let raw = parse_verbatim("@article{k,title={a\u{2029}b}}", Options::default());
    assert_eq!(raw.entries[0].input, "@article{k,title={a\n\nb}}");

    let transform = Transform::new(TransformConfig::default()).unwrap();
    let options = TransformOptions::default();
    let expected = transform.tolatex("ab", options.clone()).unwrap().latex;
    assert_eq!(transform.tolatex("a\rb", options).unwrap().latex, expected);
    assert_eq!(super::to_title_case("a\rb"), super::to_title_case("ab"));
    assert_eq!(super::latex2unicode("a\rb"), super::latex2unicode("ab"));
  }

  /// Parse a fixture with default options and fail immediately on recoverable parse errors.
  fn fixture(source: &str) -> ParsedLibrary {
    let parsed = parse(source, Options::default());
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors.first());
    parsed
  }

  #[test]
  /// Checks the final library pass merges JabRef metadata and inherited crossref fields.
  fn library_finalization_renders_comments_and_inherits_crossref() {
    let source = "@comment{jabref-meta: groupsversion: 3}\n@book{parent, title={Parent title}, author={Doe, John}}\n@inbook{child, crossref={parent}, chapter={A}}";
    let raw = parse_verbatim(source, Options::default());
    assert_eq!(raw.comments, ["jabref-meta: groupsversion: 3"]);

    let parsed = parse(source, Options::default());
    assert_eq!(parsed.jabref.groupsversion, Some(3));
    assert!(matches!(parsed.entries[1].fields.get("title"), Some(FieldValue::Text(title)) if title == "Parent title"));
    assert!(matches!(parsed.entries[1].fields.get("author"), Some(FieldValue::Names(names)) if names.iter().any(|name| name.last_name.as_deref() == Some("Doe") && name.first_name.as_deref() == Some("John"))));
    assert_eq!(parsed.entries[1].crossref.get("title").unwrap().field, "title");
    assert!(parsed.comments.is_empty());
  }

  #[test]
  /// Verify type remappings, allowed fields, and child-value precedence during inheritance.
  fn crossref_uses_type_mappings_and_allowed_fields() {
    let parsed = parse("@periodical{p,title={Transactions}}\n@article{a,crossref={p}}", Options::default());
    assert_eq!(parsed.entries[1].fields.get("journaltitle"), Some(&FieldValue::Text("Transactions".into())));
    assert_eq!(parsed.entries[1].crossref.get("journaltitle"), Some(&super::CrossRefSource { parent: "p".into(), field: "title".into() }));
  }

  #[test]
  /// Verify `xref` inherits fields the same way `crossref` does.
  fn xref_inherits_parent_fields() {
    let parsed = parse("@book{p, title={Parent title}, author={Doe, John}}\n@inbook{c, xref={p}, chapter={A}}", Options::default());
    assert!(matches!(parsed.entries[1].fields.get("title"), Some(FieldValue::Text(title)) if title == "Parent title"));
    assert_eq!(parsed.entries[1].crossref.get("title"), Some(&super::CrossRefSource { parent: "p".into(), field: "title".into() }));
  }

  #[test]
  /// Verify each comma-separated `xdata` key inherits fields, with earlier entries taking precedence.
  fn xdata_list_inherits_from_each_parent() {
    let source = "@book{p1, title={First title}, author={Doe, John}}\n@book{p2, isbn={978-3-16-148410-0}, author={Roe, Jane}}\n@inbook{c, xdata={ p1 , p2 }, chapter={A}}";
    let parsed = parse(source, Options::default());
    assert!(matches!(parsed.entries[2].fields.get("title"), Some(FieldValue::Text(title)) if title == "First title"));
    assert!(matches!(parsed.entries[2].fields.get("isbn"), Some(FieldValue::Text(isbn)) if isbn == "978-3-16-148410-0"));
    assert!(matches!(parsed.entries[2].fields.get("author"), Some(FieldValue::Names(names)) if names.iter().any(|name| name.last_name.as_deref() == Some("Doe"))));
    assert_eq!(parsed.entries[2].crossref.get("isbn"), Some(&super::CrossRefSource { parent: "p2".into(), field: "isbn".into() }));
  }

  #[test]
  /// Verify `xdata` inherits fields from its named data entry.
  fn xdata_inherits_from_named_entry() {
    let parsed = parse("@xdata{x, publisher={Springer}}\n@book{b, xdata={x}, title={T}}", Options::default());
    assert_eq!(parsed.entries[1].fields.get("publisher"), Some(&FieldValue::List(vec!["Springer".into()])));
    assert_eq!(parsed.entries[1].crossref.get("publisher"), Some(&super::CrossRefSource { parent: "x".into(), field: "publisher".into() }));
  }

  #[test]
  /// Verify nested JabRef memberships and the handling of metadata versus ordinary comments.
  fn parses_jabref_group_tree_hierarchy() {
    let parsed = parse(include_str!("../test/better-bibtex/import/Jabref groups import does not work #717.3.8.bib"), Options::default());
    assert_eq!(parsed.jabref.database_type.as_deref(), Some("bibtex"));
    assert_eq!(parsed.jabref.root.len(), 1, "{:?}", parsed.jabref);
    assert_eq!(parsed.jabref.root[0].groups.len(), 2, "{:?}", parsed.jabref);
    assert_eq!(parsed.jabref.root[0].name, "my-main-group-3");
    assert_eq!(parsed.jabref.root[0].groups[0].name, "my-subgroup-3");
    assert_eq!(parsed.jabref.root[0].groups[0].groups[0].name, "sub-sub-group-3");
  }

  #[test]
  /// Checks nested values, string expansion, and duplicate-field suffixing.
  fn parses_nested_values_and_duplicate_fields() {
    let result = parse_verbatim("@string{venue={Journal}} @article{key,title={A {nested} title},journal=venue # { ! },note={one},note={two}}", Options::default());
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let fields = &result.entries[0].fields;
    assert_eq!(fields["title"], "A {nested} title");
    assert_eq!(fields["journal"], "Journal ! ");
    assert_eq!(fields["note+duplicate-1"], "two");
  }

  #[test]
  /// Preserve punctuation and Unicode in citation keys without losing following fields or entries.
  fn parses_citation_keys_with_punctuation() {
    let mut keys: Vec<String> = ['!', '?', '$', '@'].into_iter().map(|character| format!("{character}start")).collect();
    keys.extend([
      "end!".into(),
      "cafe\u{301}".into(),
      "a[*]b".into(),
      "\u{5f20}\u{4e09}2024".into(),
      "\u{4e2d}\u{6587}!\u{5f15}\u{6587}".into(),
      "\u{6587}\u{732e}\u{0662}".into(),
      "\u{1f600}\u{7814}\u{7a76}".into(),
      "\u{301}key".into(),
    ]);
    keys.extend((b'!'..=b'~').map(char::from).filter(|character| !r##"\"#%'(),={}~"##.contains(*character)).map(|character| format!("a{character}b")));
    for key in keys {
      let source = format!("@misc{{{key}, title={{T}}}}\n@misc{{next,title={{Next}}}}");
      let result = parse(&source, Options::default());
      assert!(result.errors.is_empty(), "{key}: {:?}", result.errors);
      assert_eq!(result.entries.len(), 2, "{key}");
      assert_eq!(result.entries[0].key, key);
      assert_eq!(result.entries[0].fields["title"], FieldValue::Text("T".into()));
      assert_eq!(result.entries[1].key, "next");
    }
    let result = parse("@misc(a!b, title={T}) @misc(end!)", Options::default());
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.entries[0].key, "a!b");
    assert_eq!(result.entries[0].fields["title"], FieldValue::Text("T".into()));
    assert_eq!(result.entries[1].key, "end!");
  }

  #[test]
  /// Retain keyless entries, comments between tokens, and malformed-entry recovery.
  fn citation_key_boundaries_preserve_entry_parsing() {
    let result = parse_verbatim("@misc{title={T}} @misc{,title={U}} @misc{key% comment\n,title={V}} @misc{a'b={X}}", Options::default());
    // assert!(result.errors.is_empty(), "{:?}", result.errors);
    println!("{:?}", result);
    assert_eq!(result.entries.len(), 4);
    assert_eq!(result.entries[0].key, "");
    assert_eq!(result.entries[0].fields["title"], "T");
    assert_eq!(result.entries[1].key, "");
    assert_eq!(result.entries[1].fields["title"], "U");
    assert_eq!(result.entries[2].key, "key");
    assert_eq!(result.entries[2].fields["title"], "V");
    assert_eq!(result.entries[3].key, "");
    assert_eq!(result.entries[3].fields["a'b"], "X");

    let result = parse_verbatim("@misc{broken!key\n@misc{next,title={Next}}", Options::default());
    assert!(!result.errors.is_empty());
    assert_eq!(result.entries.last().unwrap().key, "next");
    assert_eq!(result.entries.last().unwrap().fields["title"], "Next");
  }

  #[test]
  /// Keep literal control sequence delimiters and contents from affecting surrounding field parsing.
  fn verbatim_control_words_preserve_literal_field_contents() {
    for (value, expected) in [
      (r#"{before \verb|} $ % \textbf{raw| after}"#, r#"before } $ % \textbf{raw after"#),
      (r#""before \verb!{ " raw! after""#, "before { \" raw after"),
      // (r#"{\verb{unbalanced } braces{}"#, "unbalanced } braces"),
      (r#"{\verb}unbalanced { braces}}"#, "unbalanced { braces"),
      (r#"{\verb*literal } {*}"#, "literal } {"),
      (r#"{\verb%literal $ { %}"#, "literal $ {"),
      (r#"{before\verb||after}"#, "beforeafter"),
      (r#"{\\verb|ordinary|}"#, "<br>verb|ordinary|"),
      (r#"{before \path{a{b} after}}"#, "before a{b} after"),
      (r#"{\path{a\{b\} c}}"#, r#"a\{b\} c"#),
      (r#"{\path{C:\raw_%$#file} after}"#, r#"C:\raw_%$#file after"#),
      (r#"{before \path|} $ % \textbf{raw| after}"#, r#"before } $ % \textbf{raw after"#),
      (r#""before \path!{ " raw! after""#, "before { \" raw after"),
      (r#"{\path}unbalanced { braces}}"#, "unbalanced { braces"),
      (r#"{before\path{}after}"#, "beforeafter"),
    ] {
      let source = format!("@misc{{entry,note={value},year={{2026}}}}");
      let raw = parse_verbatim(&source, Options::default());
      assert!(raw.errors.is_empty(), "{value}: {:?}", raw.errors);
      assert_eq!(raw.entries[0].fields["note"], &value[1..value.len() - 1]);
      let parsed = fixture(&source);
      assert_eq!(parsed.entries[0].fields["note"], FieldValue::Text(expected.into()));
      assert_eq!(parsed.entries[0].fields["year"], FieldValue::Text("2026".into()));
    }
  }

  #[test]
  /// Verify case-insensitive verbatim-field glob matching from string patterns.
  fn verbatim_fields_match_glob_patterns() {
    let options: Options = serde_json::from_value(serde_json::json!({
        "verbatimFields": ["TITLE", "file*", "custom?", "*notes", "x.y", "a[b]"]
    }))
    .unwrap();
    for field in ["title", "file", "files", "filepath", "customa", "custom1", "mynotes", "x.y", "a[b]"] {
      assert_eq!(super::field_mode(field, &options), "verbatim", "{field}");
    }
    for field in ["subtitle", "profile", "custom", "customaa", "xay", "ab", "^title$"] {
      assert_ne!(super::field_mode(field, &options), "verbatim", "{field}");
    }
  }

  #[test]
  /// Verifies ids stay verbatim while every comma splits a trimmed list item.
  fn ids_verbatim_values_split_every_comma() {
    let parsed = parse("@book{x,ids={ one , {two, inside} }}", Options::default());
    assert_eq!(parsed.entries[0].mode["ids"], "verbatim");
    assert_eq!(parsed.entries[0].fields["ids"], FieldValue::List(vec!["one".into(), "{two".into(), "inside}".into()]));
  }

  #[test]
  /// Verifies options retain their source text and expose parsed key/value pairs as a typed field.
  fn options_verbatim_values_parse_as_trimmed_map() {
    let parsed = parse("@book{x,options={ foo = bar , url=https://example.test/?a=b }}", Options::default());
    assert_eq!(parsed.entries[0].mode["options"], "options");
    assert_eq!(parsed.entries[0].fields["options"], FieldValue::Options(std::collections::BTreeMap::from([("foo".into(), "bar".into()), ("url".into(), "https://example.test/?a=b".into()),])));
    assert_eq!(parsed.entries[0].verbatim["options"], " foo = bar , url=https://example.test/?a=b ");
  }

  #[test]
  /// Preserve whitespace and control symbols in verbatim field values.
  fn verbatim_fields_preserve_whitespace() {
    let parsed = parse("@book{x,url={ https://example.org/a   b/\\~wilkins\t},doi={first\n    second}}", Options::default());
    assert_eq!(parsed.entries[0].fields["url"], FieldValue::Text(" https://example.org/a   b/\\~wilkins\t".into()));
    assert_eq!(parsed.entries[0].fields["doi"], FieldValue::Text("first\n    second".into()));
  }

  #[test]
  /// Preserve literal backslashes and their following whitespace in verbatim fields.
  fn verbatim_fields_preserve_backslash_words() {
    let source = "@misc{a, file={C:\\Users\\Wu et al.pdf}, custom={\\textbf more \t text \\a word \\ifdefined x \\fi}}";
    let options = Options {
      verbatim_fields: vec!["custom".into()],
      ..Options::default()
    };
    let parsed = parse(source, options);
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
    let entry = &parsed.entries[0];
    assert_eq!(entry.mode["file"], "verbatim");
    assert_eq!(entry.verbatim["file"], r"C:\Users\Wu et al.pdf");
    assert_eq!(entry.fields["file"], FieldValue::Text(r"C:\Users\Wu et al.pdf".into()));
    assert_eq!(entry.fields["custom"], FieldValue::Text("\\textbf more \t text \\a word \\ifdefined x \\fi".into()));
  }

  #[test]
  /// Confirms a TeX control sequence and both braced arguments remain distinct AST nodes.
  fn tex_parser_preserves_control_sequence_nodes_and_arguments() {
    let source = r"\href{https://example.org}{label}";
    let ast = super::tex::parse(source);
    let Some(super::tex::Node::ControlSequence { name, arguments, span }) = ast.content.first() else {
      panic!("expected a TeX control sequence node");
    };
    assert_eq!(name, "href");
    assert_eq!(span.start.offset, 0);
    assert_eq!(span.end.offset, 5);
    assert_eq!(ast.span.end.offset, source.chars().count());
    assert_eq!(arguments.len(), 2);
    assert_eq!(
      arguments[0],
      [super::tex::Node::String(
        "https://example.org".into(),
        super::tex::SourceSpan {
          start: super::tex::SourcePosition { offset: 6, line: 1, column: 7 },
          end: super::tex::SourcePosition { offset: 25, line: 1, column: 26 },
        },
      )]
    );
    assert!(matches!(
        arguments[0].as_slice(),
        [super::tex::Node::String(text, _)] if text == "https://example.org"
    ));
    assert!(matches!(
        arguments[1].as_slice(),
        [super::tex::Node::Group(children, _)] if matches!(children.as_slice(), [super::tex::Node::String(text, _)] if text == "label")
    ));
  }

  #[test]
  /// Checks whitespace and paragraph breaks remain as distinct AST nodes.
  fn tex_parser_preserves_whitespace_parbreaks_and_comments() {
    let nodes = super::tex::parse("alpha  \n\n% comment\n beta gamma");
    assert!(nodes.content.iter().any(|node| matches!(node, super::tex::Node::Whitespace(_, _))));
    assert!(nodes.content.iter().any(|node| matches!(node, super::tex::Node::Parbreak(_))));
    assert_eq!(super::tex::render("alpha  \n\n% comment\n beta gamma", "title"), "alpha % comment beta gamma");
    assert_eq!(super::tex::render(r"foo\ bar", "title"), "foo bar");
    assert_eq!(super::tex::render("A.  \n   B", "literal"), "A. B");
    let nbsp = super::tex::parse("a\u{00a0}b");
    assert!(matches!(
        nbsp.content.as_slice(),
        [super::tex::Node::String(text, _)] if text == "a\u{00a0}b"
    ));
    assert_eq!(super::tex::render("00\u{2009}text", "literal"), "00\u{2009}text");
    assert_eq!(super::tex::render("aa\u{2005}bb", "literal"), "aa\u{2005}bb");
  }

  #[test]
  /// Checks scalar spans, malformed-group recovery, and comment-boundary metadata.
  fn tex_parser_matches_source_span_and_recovery_contract() {
    let malformed = super::tex::parse("a {b");
    assert_eq!(malformed.span.start.offset, 0);
    assert_eq!(malformed.span.end.offset, 4);
    assert!(matches!(
        malformed.content.as_slice(),
        [
            super::tex::Node::String(text, super::tex::SourceSpan { start: super::tex::SourcePosition { offset: 0, .. }, end: super::tex::SourcePosition { offset: 1, .. } }),
            super::tex::Node::Whitespace(text_space, _),
            super::tex::Node::String(open, super::tex::SourceSpan { start: super::tex::SourcePosition { offset: 2, .. }, end: super::tex::SourcePosition { offset: 3, .. } }),
            super::tex::Node::String(tail, super::tex::SourceSpan { start: super::tex::SourcePosition { offset: 3, .. }, end: super::tex::SourcePosition { offset: 4, .. } }),
        ] if text == "a" && text_space == " " && open == "{" && tail == "b"
    ));

    let unicode = super::tex::parse("\u{1f600}x");
    assert!(matches!(
        unicode.content.as_slice(),
        [super::tex::Node::String(text, span)]
            if text == "\u{1f600}x"
                && span.start.offset == 0
                && span.end.offset == 2
                && span.end.column == 3
    ));
  }

  #[test]
  /// Checks matched nested environments and unmatched begin/end control sequences remain structurally distinct.
  fn tex_parser_matches_environment_recovery_contract() {
    let nested = super::tex::parse(r"\begin{a}x\begin{b}y\end{b}z\end{a}");
    assert!(matches!(
        nested.content.as_slice(),
        [super::tex::Node::Environment { name, content, span }]
            if name == "a"
                && span.start.offset == 0
                && span.end.offset == 35
                && matches!(content.as_slice(), [
                    super::tex::Node::String(x, _),
                    super::tex::Node::Environment { name: inner, .. },
                    super::tex::Node::String(z, _),
                ] if x == "x" && inner == "b" && z == "z")
    ));

    let unmatched = super::tex::parse(r"\begin{a}x\end{b}tail");
    assert!(matches!(
        unmatched.content.as_slice(),
        [
            super::tex::Node::ControlSequence { name: begin, span, .. },
            super::tex::Node::String(x, _),
            super::tex::Node::ControlSequence { name: end, .. },
            super::tex::Node::String(tail, _),
        ] if begin == "begin" && span.end.offset == 6 && x == "x" && end == "end" && tail == "tail"
    ));

    let inner_unmatched = super::tex::parse(r"\begin{a}x\begin{b}y\end{a}");
    assert!(matches!(
        inner_unmatched.content.as_slice(),
        [super::tex::Node::Environment { name, content, span }]
            if name == "a"
                && span.end.offset == 27
                && matches!(content.as_slice(), [
                    super::tex::Node::String(x, _),
                    super::tex::Node::ControlSequence { name: begin, .. },
                    super::tex::Node::String(y, _),
                ] if x == "x" && begin == "begin" && y == "y")
    ));
  }

  #[test]
  /// Checks alternate math delimiters create math nodes and `verb` preserves its literal body.
  fn tex_parser_handles_alternate_math_and_verb_syntax() {
    let inline = super::tex::parse(r"\(\frac n 2\)");
    let display = super::tex::parse(r"\[\frac n 2\]");
    assert_eq!(inline, display);
    assert_eq!(super::tex::render(r"\(\frac n 2\)", "title"), "\u{207f}\u{2044}\u{2082}");
    assert_eq!(super::tex::render(r"\[\frac n 2\]", "title"), "\u{207f}\u{2044}\u{2082}");
    assert_eq!(super::tex::render(r"\verb+http://example/~user+", "literal"), "http://example/~user");
  }

  #[test]
  /// Checks custom control sequence bodies expand and nested ifdefined blocks are skipped.
  fn tex_parser_expands_control_sequences_and_skips_conditionals() {
    assert_eq!(super::tex::render(r"\newcommand{\hello}{Hello} \newcommand{\greeting}{\hello{} world} \greeting", "title"), "Hello world");

    let conditional = super::tex::render(r"before \ifdefined\first hidden \ifdefined\second nested\fi fallback\else other\fi after", "title");
    assert!(conditional.contains("before"));
    assert!(conditional.contains("after"));
    assert!(!conditional.contains("hidden"));
    assert!(!conditional.contains("nested"));
    assert!(!conditional.contains("fallback"));
    assert!(!conditional.contains("other"));
  }

  #[test]
  /// Checks absent custom-command arguments remain distinct from parsed empty arguments.
  fn tex_parser_recovers_from_incomplete_newcommand() {
    for source in [r"\newcommand", r"\newcommand "] {
      let parsed = super::tex::parse(source);
      assert!(matches!(
        parsed.content.as_slice(),
        [super::tex::Node::ControlSequence { name, arguments, .. }] if name == "newcommand" && arguments.is_empty()
      ));
      let _ = super::tex::render(source, "title");
    }
  }

  #[test]
  /// Checks that custom-control sequence arity and default parameters do not enter replacement text.
  fn tex_parser_matches_parameterized_custom_control_sequence_behavior() {
    assert_eq!(super::tex::render(r"\newcommand{\hello}[1]{Hello #1} \hello{world}", "literal"), "Hello #1world");
    assert_eq!(super::tex::render(r"\newcommand{\greet}[2][Hi]{#1 #2} \greet[Howdy]{friend}", "literal"), "#1 #2[Howdy]friend");
  }

  #[test]
  /// Verify preamble definitions remain available while rendering subsequent entry fields.
  fn preamble_definitions_expand_in_entry_fields() {
    assert_eq!(
      super::tex::render(r"\newcommand{\mnras}{Monthly Notices of the Royal Astronomical Society} {\mnras}", "title"),
      "<span class=\"nocase\">Monthly Notices of the Royal Astronomical Society</span>"
    );
    let library = parse_verbatim(
      r"@preamble{\newcommand{\mnras}{Monthly Notices of the Royal Astronomical Society}}
@ARTICLE{test,
  journal = {\mnras},
  title = {Example}
}",
      Options::default(),
    );
    let parsed = reparse_with_options(library, &Options::default());
    let journal = parsed.entries[0]
      .fields
      .get("journal")
      .and_then(|value| match value {
        FieldValue::Text(value) => Some(value.as_str()),
        _ => None,
      })
      .unwrap();
    assert_eq!(journal, "Monthly Notices of the Royal Astronomical Society");

    let from_string = parse(
      r"@string{define={\newcommand{\x}{Expanded}}}
@book{x,title={\x}}",
      Options::default(),
    );
    assert_eq!(from_string.entries[0].fields.get("title"), Some(&FieldValue::Text("Expanded".into())));
  }

  #[test]
  /// Checks nested environments become nested AST nodes before rich-text rendering.
  fn tex_parser_nests_environment_nodes() {
    assert_eq!(super::tex::render(r"\begin{em}inside\end{em}", "literal"), "<i>inside</i>");
    assert_eq!(super::tex::render(r"\begin{quotation}start \begin{em}inside\end{em} end\end{quotation}", "richtext"), "<blockquote>start <i>inside</i> end</blockquote>");
  }

  #[test]
  /// Checks bold declarations and formatting environments apply only within their enclosing scope.
  fn tex_formatting_environments_scope_declarations() {
    for mode in ["literal", "richtext", "title"] {
      assert_eq!(super::tex::render(r"normal \bf bold text", mode), "normal <b>bold text</b>");
      assert_eq!(super::tex::render(r"normal {\bf bold text} normal", mode), "normal <b>bold text</b> normal");
      for (name, expected) in [
        ("em", "<i>inside</i>"),
        ("it", "<i>inside</i>"),
        ("sl", "<i>inside</i>"),
        ("bf", "<b>inside</b>"),
        ("sc", "<span style=\"font-variant:small-caps;\">inside</span>"),
        ("tt", "<code>inside</code>"),
      ] {
        assert_eq!(super::tex::render(&format!(r"\begin{{{name}}}inside\end{{{name}}} normal"), mode), format!("{expected} normal"), "{name} in {mode}");
      }
      assert_eq!(super::tex::render(r"\begin{bf}bold \em and italics\end{bf} normal", mode), "<b>bold <i>and italics</i></b> normal");
    }
    let parsed = parse(r#"@article{test, title = "Normal and \em italics and \begin{bf}bold \em and italics\end{bf} {\bf and bold} and normal"}"#, Options::default());
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
    assert_eq!(parsed.entries[0].fields["title"], FieldValue::Text("Normal and <i>italics and <b>bold <i>and italics</i> and bold</b> and normal</i>".into()));
  }

  #[test]
  /// Checks declarations, single-token style arguments, lists, and quotes in their TeX modes.
  fn tex_visitor_renders_declarations_lists_and_quotes() {
    assert_eq!(super::tex::render(r"\bf bold \em italic", "literal"), "<b>bold <i>italic</i></b>");
    assert_eq!(super::tex::render(r"\begin{itemize}\item First\item Second\end{itemize}", "richtext"), "<ul><li>First<li>Second</ul>");
    assert_eq!(super::tex::render(r"\begin{enumerate}\item First\item Second\end{enumerate}", "richtext"), "<ol><li>First<li>Second</ol>");
    assert_eq!(super::tex::render(r"\enquote{quoted}", "literal"), "\u{201c}quoted\u{201d}");
    assert_eq!(super::tex::render(r"\textbf abc", "literal"), "<b>a</b>bc");
    assert_eq!(super::tex::render(r"\LaTeX", "literal"), "L\u{1d2c}T<sub>E</sub>X");
    assert_eq!(super::tex::render(r"a\par~\par b", "richtext"), "a<p>b");
    assert_eq!(super::tex::render("a\nb", "richtext"), "a b");
    assert_eq!(super::tex::render(r"\url{http://example.org/\textbf{MiX}}", "literal"), r#"<a href="http://example.org/\textbf{MiX}">http://example.org/\textbf{MiX}</a>"#);
    assert_eq!(super::tex::render(r"dash -- em --- quotes ``quoted''", "literal"), "dash \u{2013} em \u{2014} quotes \u{201c}quoted\u{201d}");
    assert_eq!(super::tex::render(r"\mathrm{Roman}\rlap{over}\textsl{italic}\bar{abc}", "literal"), "Romanover<i>italic</i>a\u{0305}b\u{0305}c\u{0305}");
    assert_eq!(super::tex::render(r"a\hspace{1em}b\hspace{0pt}c", "literal"), "a bc");
    assert_eq!(super::tex::render(r"foo\undefined bar", "literal"), "foobar");
    assert_eq!(super::tex::render("An {unusual name}", "title"), "An <span class=\"nocase\">unusual name</span>");
    assert_eq!(super::tex::render("An $n$", "title"), "An <span class=\"nocase\">n</span>");
  }

  #[test]
  /// Verify adjacent markup collapse is enabled by default and can be explicitly disabled.
  fn collapse_markup_option_defaults_on_and_can_be_disabled() {
    let source = r"@book{x,title={\textit{one} \textit{two}}}";
    let field_mode = std::collections::HashMap::from([("title".to_string(), "literal".to_string())]);
    let collapsed = parse(source, Options { field_mode: field_mode.clone(), ..Options::default() });
    assert_eq!(collapsed.entries[0].fields["title"], FieldValue::Text("<i>one two</i>".into()));

    let separate = parse(
      source,
      Options {
        field_mode,
        collapse_markup: false,
        ..Options::default()
      },
    );
    assert_eq!(separate.entries[0].fields["title"], FieldValue::Text("<i>one</i> <i>two</i>".into()));

    let cased = parse(r"@book{x,title={\textit{The} \textit{Title}}}", Options { collapse_markup: false, ..Options::default() });
    assert_eq!(cased.entries[0].fields["title"], FieldValue::Text("<i>The</i> <i>Title</i>".into()));

    let marked = "<x-case-pending><i>The</i></x-case-pending> <x-case-pending><i>Title</i></x-case-pending>";
    let restored = super::casing::sentence_case_title(marked, false, true, super::casing::CaseProtection::Off);
    assert_eq!(restored, "<i>The</i> <i>Title</i>");
    assert_eq!(super::tex::collapse_markup(&restored), "<i>The Title</i>");
  }

  #[test]
  /// Merge formatting exposed by case-protection collapse while preserving casing boundaries.
  fn collapse_markup_revisits_formatting_after_case_protection() {
    let parsed = parse(
      r#"@article{test, title = "A \emph{A} \emph{{A}} {\emph{A}} {\emph{{A}}} {{\emph{A}}}"}"#,
      Options {
        case_protection: "strict".to_string(),
        ..Options::default()
      },
    );
    let expected = "A <span class=\"nocase\"><i>A A</i></span> <i>a a</i> <span class=\"nocase\"><i>A</i></span>";
    assert_eq!(parsed.entries[0].fields["title"], FieldValue::Text(expected.into()));
    assert_eq!(super::tex::collapse_markup(expected), expected);
  }

  #[test]
  /// Keep mixed wrapper boundaries intact and emit HTML even when collapsing is disabled.
  fn collapse_markup_distinguishes_nocase_and_smallcaps() {
    let internal = "<x-case-protected><x-smallcaps>A</x-smallcaps></x-case-protected> <x-smallcaps>B</x-smallcaps> <x-case-protected>C</x-case-protected>";
    let expected = "<span class=\"nocase\"><span style=\"font-variant:small-caps;\">A</span></span> <span style=\"font-variant:small-caps;\">B</span> <span class=\"nocase\">C</span>";
    assert_eq!(super::tex::collapse_markup(internal), internal);
    assert_eq!(super::tex::finalize_markup(internal, true), expected);
    assert_eq!(super::tex::finalize_markup(internal, false), expected);
    assert_eq!(
      super::tex::collapse_markup("<x-case-protected><x-smallcaps>A</x-smallcaps></x-case-protected> <x-case-protected><x-smallcaps>B</x-smallcaps></x-case-protected>"),
      "<x-case-protected><x-smallcaps>A B</x-smallcaps></x-case-protected>"
    );
    assert_eq!(
      super::casing::sentence_case_with_options("A <x-case-protected>nASA <x-smallcaps>NAME</x-smallcaps> TAIL</x-case-protected> Title", false, false,),
      "A <x-case-protected>nASA <x-smallcaps>NAME</x-smallcaps> TAIL</x-case-protected> title"
    );
    assert_eq!(
      super::casing::sentence_case_with_options("A <span class=\"nocase\">nASA <span style=\"font-variant:small-caps;\">NAME</span> TAIL</span> Title", false, false,),
      "A <span class=\"nocase\">nASA <span style=\"font-variant:small-caps;\">NAME</span> TAIL</span> title"
    );
    assert_eq!(super::casing::sentence_case_with_options("A <nc>nASA <nc>NAME</nc> TAIL</nc> Title", false, false,), "A <nc>nASA <nc>NAME</nc> TAIL</nc> title");
    assert_eq!(super::casing::sentence_case_with_options("A <nc>First Second Third</nc> many Study", true, false,), "A <nc>First Second Third</nc> many Study");
    assert_eq!(
      super::casing::sentence_case_with_options("A <span class=\"nocase\">First Second Third</span> many Study", true, false,),
      "A <span class=\"nocase\">First Second Third</span> many Study"
    );
    for collapse_markup in [false, true] {
      let parsed = parse(
        r"@article{test,title={A {{\textsc{B}}} {\textsc{c}} {D}}}",
        Options {
          case_protection: "strict".to_string(),
          collapse_markup,
          ..Options::default()
        },
      );
      println!("{:?}", parsed);
      assert_eq!(
        parsed.entries[0].fields["title"],
        FieldValue::Text("A <span class=\"nocase\"><span style=\"font-variant:small-caps;\">B</span></span> <span style=\"font-variant:small-caps;\">c</span> <span class=\"nocase\">D</span>".into())
      );
    }
  }

  #[test]
  /// Checks title rendering for `off`, `as-needed`, and `strict` case protection.
  fn tex_visitor_honors_case_protection_modes() {
    let mut diagnostics = super::tex::LibraryRenderer::default();
    assert_eq!(diagnostics.render_with_case_protection("An {unusual name}", "title", super::casing::CaseProtection::Off,), "An unusual name");
    assert_eq!(diagnostics.render_with_case_protection("An {unusual name}", "title", super::casing::CaseProtection::AsNeeded,), "An <x-case-protected>unusual name</x-case-protected>");
    assert_eq!(diagnostics.render_with_case_protection("An {unusual name}", "title", super::casing::CaseProtection::Strict,), "An <x-case-protected>unusual name</x-case-protected>");
    let mut strict_renderer = super::tex::LibraryRenderer::new(None, false, super::casing::CaseProtection::Strict);
    assert_eq!(strict_renderer.render("An $n$", super::tex::RenderContext::field(super::tex::RenderMode::Text, true, true,),), "An <x-case-pending>n</x-case-pending>");
    assert_eq!(
      strict_renderer.render("{Astrophysical} {$\\rightarrow$} {Reactions}", super::tex::RenderContext::field(super::tex::RenderMode::Text, true, true,),),
      "<x-case-pending>Astrophysical</x-case-pending> <x-case-pending>\u{2192}</x-case-pending> <x-case-pending>Reactions</x-case-pending>"
    );
    assert_eq!(
      super::casing::sentence_case_title(
        "<x-case-pending>Astrophysical</x-case-pending> <x-case-pending>\u{2192}</x-case-pending> <x-case-pending>Reactions</x-case-pending>",
        false,
        true,
        super::casing::CaseProtection::Strict,
      ),
      "<x-case-protected>Astrophysical</x-case-protected> <x-case-protected>\u{2192}</x-case-protected> <x-case-protected>Reactions</x-case-protected>"
    );
    assert_eq!(
      strict_renderer.render(r"{\mbox{$\mu$}} {J}", super::tex::RenderContext::field(super::tex::RenderMode::Text, true, true,),),
      "<x-case-pending>\u{1d707}</x-case-pending> <x-case-pending>J</x-case-pending>"
    );
    assert_eq!(
      super::casing::sentence_case_title("<x-case-pending>\u{1d707}</x-case-pending> <x-case-pending>J</x-case-pending>", false, true, super::casing::CaseProtection::Strict,),
      "<x-case-protected>\u{1d707}</x-case-protected> <x-case-protected>J</x-case-protected>"
    );
    assert_eq!(diagnostics.render_with_case_protection(r"A\hspace{1em}B", "title", super::casing::CaseProtection::Strict,), "A B");
    assert_eq!(
      super::casing::sentence_case_title("<x-case-pending>Generating Bayesian</x-case-pending> networks", false, true, super::casing::CaseProtection::Off,),
      "Generating Bayesian networks"
    );
    let href = parse(
      r"@article{x,title={\href{https://example.test}{Home}}}",
      Options {
        case_protection: "strict".to_string(),
        ..Options::default()
      },
    );
    assert_eq!(href.entries[0].fields["title"], FieldValue::Text("<a href=\"https://example.test\">Home</a>".to_string()));
    for (title, expected) in [
      (r"Stability {Analysis} and {\emph{Optimization}}", "Stability Analysis and <i>optimization</i>"),
      ("{NASA} and {the} study", "NASA and <span class=\"nocase\">the</span> study"),
      ("{van der Waals} interactions", "<span class=\"nocase\">van der Waals</span> interactions"),
      ("{TitleCase} {alllower}", "TitleCase <span class=\"nocase\">alllower</span>"),
    ] {
      let parsed = parse(&format!("@book{{case,title={{{title}}}}}"), Options::default());
      assert_eq!(parsed.entries[0].fields["title"], FieldValue::Text(expected.into()));
    }
    let markup_title = parse(r"@article{x,title={A {\em A} \begin{em}A\end{em} \begin{em}{A}\end{em} {A \em A}}}", Options::default());
    assert_eq!(markup_title.entries[0].fields["title"], FieldValue::Text("A <i>a a A</i> A <i>A</i>".into()));
    let quoted = parse(r"@article{x,langid={en},title={Blah and \enquote{enquote}.}}", Options::default());
    assert_eq!(quoted.entries[0].fields["title"], FieldValue::Text("Blah and \u{201c}<span class=\"nocase\">enquote</span>\u{201d}.".into()));
    let options = Options { english: vec!["en".into()], ..Options::default() };
    let grouped_markup = parse(r"@book{x,langid={en},title={Reading {{HLA Hart}}'s: {{{\emph{The Concept}}}}{\emph{ of }}{{{\emph{Law}}}}}}", options);
    assert_eq!(grouped_markup.entries[0].fields["title"], FieldValue::Text("Reading HLA Hart's: <i>The Concept of Law</i>".into()));
    let hyphenated = parse("@book{x,title={Symphony {No.}~3 in {E-flat} major}}", Options::default());
    assert_eq!(hyphenated.entries[0].fields["title"], FieldValue::Text("Symphony No.\u{00a0}3 in E-flat major".into()));
  }

  #[test]
  /// Preserve a literal less-than sign from math in a sentence-cased title.
  fn math_prefix_preserves_literal_less_than() {
    let parsed = parse(r"@online{x, title={{$<\backslash$}input {{Wiki}} .:. {{goLaTeX}} - {{Mein LaTeX}}-{{Forum}}}}", Options::default());
    assert_eq!(parsed.entries[0].fields["title"], FieldValue::Text("<\\input Wiki .:. goLaTeX - Mein LaTeX-Forum".into()),);
  }

  #[test]
  /// Ensures compound initials lowercase while standalone and sentence-initial capitals remain.
  fn sentence_case_lowercases_capitals_inside_hyphenated_words() {
    assert_eq!(super::casing::sentence_case_with_options("A K-Cap'01", false, true), "A k-cap'01");
    assert_eq!(super::casing::sentence_case_with_options("A K Barker", false, true), "A K barker");
    assert_eq!(super::casing::sentence_case_with_options("K-Cap Proceedings", false, true), "K-cap proceedings");
    assert_eq!(super::casing::sentence_case_with_options("A WORD-AS-WORD example", false, false), "A WORD-AS-WORD example");
    assert_eq!(super::casing::sentence_case_with_options("as-built Big", true, false), "as-built Big");
  }

  #[test]
  /// Checks sentence-case delegation while preserving markup and protected text.
  fn sentence_case_delegates_to_core() {
    assert_eq!(super::casing::sentence_case_with_options("A TITLE: AN EXPLANATION", false, true), "A title: an explanation");
    assert_eq!(super::casing::sentence_case_with_options("An <i>ex</i>ample Title", false, false), "An <i>ex</i>ample title");
    assert_eq!(super::casing::sentence_case_with_options("An Ex<i>ample</i>", false, false), "An ex<i>ample</i>");
    assert_eq!(super::casing::sentence_case_with_options("A \u{0130}<i>X</i>", false, false), "A i\u{0307}<i>x</i>");
    assert_eq!(super::casing::sentence_case_with_options("A Study of \"DNA SEQUENCING\" in Cells", false, true,), "A study of \"DNA SEQUENCING\" in cells");
    assert_eq!(super::casing::sentence_case_with_options("A Title <span class=\"nocase\">nASA Name</span> of Cells", false, false,), "A title <span class=\"nocase\">nASA Name</span> of cells");
  }

  #[test]
  /// Preserves uppercase `I` without changing lowercase `i` into a capital.
  fn sentence_case_keeps_first_person_pronoun_uppercase() {
    assert_eq!(super::casing::sentence_case_with_options("but i just don't see it", false, false), "but i just don't see it");
    assert_eq!(super::casing::sentence_case_with_options("I think so", false, false), "I think so");
    assert_eq!(super::casing::sentence_case_with_options("a I-shaped object", false, false), "a I-shaped object");
  }

  #[test]
  /// Parse nocase attributes and nested elements while preserving exact source markup and Unicode.
  fn casing_parses_nocase_elements() {
    for (source, expected) in [
      ("\u{00c9} <span id='x' class='other nocase'>MiXeD Word</span> Title", "\u{00c9} <span id='x' class='other nocase'>MiXeD Word</span> title"),
      ("A <span class=nocase data-x='>'>MiXeD <b>Word</b></span> Title", "A <span class=nocase data-x='>'>MiXeD <b>Word</b></span> title"),
      ("A <nc>MiXeD <span>Word</span> Tail</nc> Title", "A <nc>MiXeD <span>Word</span> Tail</nc> title"),
      ("A <SPAN CLASS='x nocase'>MiXeD Word</SPAN> Title", "A <SPAN CLASS='x nocase'>MiXeD Word</SPAN> title"),
      ("A <span class='no&#99;ase'><nc>MiXeD Word</nc> Tail</span> Title", "A <span class='no&#99;ase'><nc>MiXeD Word</nc> Tail</span> title"),
      ("A <span class='not-nocase'>MiXeD Title</span> Word", "A <span class='not-nocase'>MiXeD title</span> word"),
    ] {
      assert_eq!(super::casing::sentence_case_with_options(source, false, false), expected, "{source}");
    }
    assert_eq!(super::to_title_case("a <span id='x' class='other nocase'>mixed words</span> and more"), "A <span id='x' class='other nocase'>mixed words</span> and More");
    assert_eq!(
      super::casing::sentence_case_with_options("A <span id='x' class='other nocase'>First Second Third</span> many Study", true, false),
      "A <span id='x' class='other nocase'>First Second Third</span> many Study"
    );
  }

  #[test]
  /// Preserve initial articles only at the title start or after sentence-ending punctuation.
  fn sentence_case_preserves_article_after_segment_boundary() {
    for punctuation in [".", "?", "!", ":"] {
      for space in ["", " ", "\t", "\n", "\u{a0}", "\u{2003}"] {
        // A period joining two words forms a domain rather than a segment boundary.
        if punctuation == "." && space.is_empty() {
          continue;
        }
        let source = format!("A the{punctuation}{space}A review");
        // Only sentence-ending punctuation followed by whitespace starts a new sentence.
        let next_article = if matches!(punctuation, "." | "?" | "!") && !space.is_empty() { "A" } else { "a" };
        let expected = format!("A the{punctuation}{space}{next_article} review");
        assert_eq!(super::casing::sentence_case_with_options(&source, false, false), expected);
        let lowercase = format!("A the{punctuation}{space}a review");
        assert_eq!(super::casing::sentence_case_with_options(&lowercase, false, false), lowercase);
        let title = format!("a word{punctuation}{space}in practice");
        let next_word = if space.is_empty() { "in" } else { "In" };
        assert_eq!(super::to_title_case(&title), format!("A Word{punctuation}{space}{next_word} Practice"));
      }
    }
    assert_eq!(super::casing::sentence_case_with_options("A TITLE? A REVIEW", false, false), "A title? A review");
    assert_eq!(super::casing::sentence_case_with_options("A title? <i>A</i> review", false, false), "A title? <i>A</i> review");
    assert_eq!(super::casing::sentence_case_with_options("A title?\" A review", false, false), "A title?\" a review");
    assert_eq!(super::casing::sentence_case_with_options("A title? \"A review", false, false), "A title? \"A review");
    assert_eq!(
      super::casing::sentence_case_with_options("Where Is the Diversity in Publishing? The 2019 Diversity Baseline Survey Results | Lee & Low Blog", false, false),
      "Where is the diversity in publishing? The 2019 diversity baseline survey results | lee & low blog"
    );
    assert_eq!(super::casing::sentence_case_with_options("A title. <i>A</i> review", false, false), "A title. <i>A</i> review");
    assert_eq!(super::casing::sentence_case_with_options("A title: Well-Known Facts. Well-Known Results", false, false), "A title: well-known facts. Well-known results");
  }

  #[test]
  /// Reject the removed colon-specific setting when decoding parser options.
  fn sentence_case_rejects_removed_sub_sentence_option() {
    assert!(serde_json::from_value::<super::SentenceCaseOptions>(serde_json::json!({"subSentence": false})).is_err());
  }

  #[test]
  /// Confirms removed protection markers do not protect caller-supplied text during casing.
  fn sentence_case_does_not_treat_internal_markers_as_input_protection() {
    assert_eq!(super::casing::sentence_case_with_options("A Mm<x-case-pending>\u{00b2}</x-case-pending> Size", false, false,), "A mm<x-case-pending>\u{00b2}</x-case-pending> size");
    assert_eq!(super::casing::sentence_case_with_options("A MM<x-case-pending>X</x-case-pending> SIZE", false, false,), "A mm<x-case-pending>x</x-case-pending> size");
    assert_eq!(super::casing::sentence_case_with_options("A <x-case-protected>First</x-case-protected> Title", false, false,), "A <x-case-protected>first</x-case-protected> title");
  }

  #[test]
  /// Checks fixture-compatible hyphen casing, small-word exceptions, acronyms, and markup.
  fn title_case_handles_word_rules_and_markup() {
    for (source, expected) in [
      ("the lord of the rings", "The Lord of the Rings"),
      ("The lord of the rings", "The Lord of the Rings"),
      ("a TALE OF TWO CITIES", "A Tale of Two Cities"),
      ("war and peace", "War and Peace"),
      ("a study of DNA in cells", "A Study of DNA in Cells"),
      ("according to the rules", "According to the Rules"),
      ("birds according to", "Birds according to"),
      ("Growth on r-Plane sapphire", "Growth on R-Plane Sapphire"),
      ("The rise of e-Commerce", "The Rise of E-Commerce"),
      ("NASA", "NASA"),
      ("The <i>lord</i> of <nocase>nASA</nocase>", "The <i>Lord</i> of <nocase>nASA</nocase>"),
      ("The start. the second part.", "The Start. The Second Part."),
      ("the \u{03c7} and \u{03a3} descriptors in caf\u{00e9}", "The \u{03c7} and \u{03a3} Descriptors in Caf\u{00e9}"),
      ("the \u{03ac}\u{03bb}\u{03c6}\u{03b1} and \u{1ff7} symbols", "The \u{03ac}\u{03bb}\u{03c6}\u{03b1} and \u{1ff7} Symbols"),
      ("A \u{03a1}\u{0391}\u{0394}\u{0399}\u{039f} SYSTEM", "A \u{03a1}\u{0391}\u{0394}\u{0399}\u{039f} System"),
      ("a <i>\u{03c7}</i> descriptor", "A <i>\u{03c7}</i> Descriptor"),
      ("Bayesian network models in cyber security: a systematic review", "Bayesian Network Models in Cyber Security: A Systematic Review"),
      ("a title:according to the rules", "A Title:according to the Rules"),
      ("a title: <i>in</i> the garden", "A Title: <i>In</i> the Garden"),
      ("a <nocase>mixed words</nocase> and apps", "A <nocase>mixed words</nocase> and Apps"),
      ("a,word result", "A,word Result"),
      ("a \"word\" result", "A \"Word\" Result"),
      ("a \u{201c}word\u{201d} result", "A \u{201c}Word\u{201d} Result"),
      ("a 'word' result", "A 'Word' Result"),
      ("a (word result", "A (Word Result"),
      ("a [word result", "A [Word Result"),
      ("a {word result", "A {Word Result"),
      ("a title: <nocase>iPhone</nocase> and apps", "A Title: <nocase>iPhone</nocase> and Apps"),
      ("eCommerce and apps: iPhone accessories", "ECommerce and Apps: IPhone Accessories"),
      ("integers (i.e. in practice)", "Integers (i.e. in Practice)"),
    ] {
      assert_eq!(super::to_title_case(source), expected, "{source}");
    }
  }

  #[test]
  /// Preserve whitespace while lowercasing prepositions outside segment initials.
  fn title_case_preserves_preposition_spacing() {
    for (source, expected) in [
      ("according  TO results", "According  to Results"),
      ("results ACCORDING \t\u{00a0} TO ", "Results according \t\u{00a0} to "),
      ("results: AS   LONG AS needed", "Results: AS   long as Needed"),
    ] {
      assert_eq!(super::to_title_case(source), expected, "{source:?}");
    }
  }

  #[test]
  /// Preserve uppercase single-letter initials, including `A`, within a mixed-case title.
  fn title_case_preserves_uppercase_single_letter_initials() {
    for (source, expected) in [
      ("war A tale of two cities", "War A Tale of Two Cities"),
      ("war a tale of two cities", "War a Tale of Two Cities"),
      ("A tale", "A Tale"),
      ("tale A", "Tale A"),
      ("war B tale", "War B Tale"),
    ] {
      assert_eq!(super::to_title_case(source), expected, "{source}");
    }
  }

  #[test]
  /// Preserves Greek letter case at title-segment boundaries and within mixed-script words.
  fn title_case_never_capitalizes_greek_letters() {
    for (source, expected) in [
      ("\u{03b1} and \u{03b2}: \u{03b3} rays", "\u{03b1} and \u{03b2}: \u{03b3} Rays"),
      ("a title. \u{03b4} waves: <i>\u{03b5}</i> particles", "A Title. \u{03b4} Waves: <i>\u{03b5}</i> Particles"),
      ("a\u{03b1} and \u{03b1}a with \u{03a3} and \u{03c3}", "A\u{03b1} and \u{03b1}a with \u{03a3} and \u{03c3}"),
      ("\u{03b1}\u{301} and \u{03ac}\u{03bb}\u{03c6}\u{03b1}", "\u{03b1}\u{301} and \u{03ac}\u{03bb}\u{03c6}\u{03b1}"),
    ] {
      assert_eq!(super::to_title_case(source), expected, "{source}");
    }
  }

  #[test]
  /// Preserve lowercase ordinal suffixes and lowercase uppercase suffixes in sentence case.
  fn casing_handles_ordinal_suffixes() {
    assert_eq!(super::to_title_case("Volume 2nd edition"), "Volume 2nd Edition");
    assert_eq!(super::casing::sentence_case_with_options("2ND EDITION", false, false), "2nd edition");
  }

  #[test]
  /// Preserve lowercase versus abbreviations and uppercase single-letter words and compounds.
  fn title_case_preserves_versus_abbreviation() {
    for (source, expected) in [
      ("v", "v"),
      ("smith v jones", "Smith v Jones"),
      ("smith v. jones", "Smith v. Jones"),
      ("v smith", "v Smith"),
      ("smith v", "Smith v"),
      ("smith: v jones", "Smith: v Jones"),
      ("smith <i>v</i> jones", "Smith <i>v</i> Jones"),
      ("smith V jones", "Smith V Jones"),
      ("chapter V revisited", "Chapter V Revisited"),
      ("V smith", "V Smith"),
      ("smith V\tjones", "Smith V\tJones"),
      ("smith V", "Smith V"),
      ("v-plane and plane-v", "V-Plane and Plane-V"),
      ("plane-V shape", "Plane-V Shape"),
      ("v2 engine", "V2 Engine"),
    ] {
      assert_eq!(super::to_title_case(source), expected, "{source}");
    }
  }

  #[test]
  /// Keeps prepositions lowercase before trailing handles and hashtags without changing those tokens.
  fn title_case_counts_handles_and_hashtags_as_word_boundaries() {
    let source = "Biologists have identified more than 400 different plant species growing in @BadlandsNPS #DYK #biodoversity";
    let expected = "Biologists Have Identified More than 400 Different Plant Species Growing in @BadlandsNPS #DYK #biodoversity";
    assert_eq!(super::to_title_case(source), expected);
  }

  #[test]
  /// Confirms a hyphen does not prevent a recognized preposition from staying lowercase.
  fn title_case_keeps_preposition_rules_before_hyphens() {
    assert_eq!(super::to_title_case("Defect reduction in (1120\u{0304}) a-Plane"), "Defect Reduction in (1120\u{0304}) A-Plane");
    assert_eq!(super::to_title_case("Defect reduction in (110\u{0304}0) m-Plane"), "Defect Reduction in (110\u{0304}0) M-Plane");
  }

  #[test]
  /// Preserve the source case of prepositions inside hyphenated runs, including across markup.
  fn title_case_preserves_mid_run_prepositions() {
    for (source, expected) in [
      ("configuration-as-code", "Configuration-as-Code"),
      ("configuration-As-code", "Configuration-As-Code"),
      ("configuration-AS-code", "Configuration-AS-Code"),
      ("configuration\u{2013}as\u{2013}code", "Configuration\u{2013}as\u{2013}Code"),
      ("configuration-<i>as</i>-code", "Configuration-<i>as</i>-Code"),
      ("configuration-<i>a</i>s-code", "Configuration-<i>a</i>s-Code"),
      ("configuration-some-code", "Configuration-Some-Code"),
      ("part-a-whole", "Part-a-Whole"),
      ("part-b-whole", "Part-b-Whole"),
      ("part-A-whole", "Part-A-Whole"),
      ("part-B-whole", "Part-B-Whole"),
      ("part-v-whole", "Part-V-Whole"),
      ("as-built configuration", "As-Built Configuration"),
      ("configuration-built-as", "Configuration-Built-As"),
    ] {
      assert_eq!(super::to_title_case(source), expected, "{source}");
    }
  }

  #[test]
  /// Checks text ligature conversion for the shared bibliography fixture.
  fn parses_text_ligature_fixture_like_default_case() {
    let parsed = fixture(include_str!("../test/better-bibtex/export/Better BibLaTeX.001.biblatex"));
    assert_eq!(parsed.entries[0].fields["pages"], FieldValue::Text("493\u{2013}518".into()));
  }

  #[test]
  /// Checks style control sequences consume one unbraced character, a group, or a nested control sequence.
  fn tex_style_control_sequences_consume_single_unbraced_argument() {
    for (source, expected) in [
      (r"Stability analysis and \emph optimization", "Stability analysis and <i>o</i>ptimization"),
      (r"\emph{optimization}", "<i>optimization</i>"),
      (r"\emph \textbf{optimization}", "<i><b>optimization</b></i>"),
      (r"\textbf optimization", "<b>o</b>ptimization"),
      (r"\mkbibbold optimization", "<b>o</b>ptimization"),
      (r"\textit optimization", "<i>o</i>ptimization"),
      (r"\textsl optimization", "<i>o</i>ptimization"),
      (r"\mkbibemph optimization", "<i>o</i>ptimization"),
      (r"\textsc optimization", "<span style=\"font-variant:small-caps;\">o</span>ptimization"),
      (r"\texttt optimization", "<code>o</code>ptimization"),
      ("\\emph \u{1f600}optimization", "<i>\u{1f600}</i>optimization"),
    ] {
      let parsed = parse(&format!("@article{{x,note={{{source}}}}}"), Options::default());
      assert_eq!(parsed.entries[0].fields["note"], FieldValue::Text(expected.into()), "{source}");
    }
  }

  #[test]
  /// Checks rendered output for common text markup control sequences.
  fn parses_text_markup_fixture_like_default_case() {
    let parsed = fixture(include_str!("../test/better-bibtex/export/Better BibLaTeX.007.biblatex"));
    let FieldValue::Text(title) = &parsed.entries[0].fields["title"] else {
      panic!("title should be scalar text");
    };
    assert_eq!(
      title,
      "Test of markupconversion: Italics, bold, superscript, subscript, and small caps: Mitochondrial DNA\u{2082} sequences suggest unexpected phylogenetic position of Corso-Sardinian grass snakes (<i>Natrix cetti</i>) and <b>do not</b> support their <span style=\"font-variant:small-caps;\">species status</span>, with notes on phylogeography and subspecies delineation of grass snakes."
    );
  }

  #[test]
  /// Checks rich-text list and paragraph rendering against an existing fixture snapshot.
  fn parses_richtext_itemize_fixture_like_default_case() {
    let parsed = fixture(include_str!("../test/better-bibtex/export/Unicode \u{00f8} in author name is exported with trailing space which does not work in bibtex #1538.bibtex"));
    let FieldValue::Text(note) = &parsed.entries[0].fields["note"] else {
      panic!("note should be scalar text");
    };
    assert!(note.contains("<ul><li>Clean experiment"));
    assert!(note.contains("<p><li>The amount of work"));
  }

  #[test]
  /// Convert Cyrillic control sequences with braced, unbraced, and multi-token arguments.
  fn parses_cyrchar_mappings() {
    for (source, expected) in [
      (r"\cyrchar\CYRA\cyrchar\cyrn", "\u{0410}\u{043d}"),
      (r"{\cyrchar\CYRA}", "\u{0410}"),
      (r"\cyrchar{\CYRA}", "\u{0410}"),
      (r"\cyrchar{\'\CYRG}", "\u{0413}\u{301}"),
      (r"\cyrchar{\'{\CYRG}}", "\u{0413}\u{301}"),
    ] {
      let parsed = fixture(&format!(r"@article{{a,title={{{source}}}}}"));
      assert_eq!(parsed.entries[0].fields["title"], FieldValue::Text(expected.into()), "{source}");
    }

    let parsed = parse(r"@article{a,note={\cyrchar{\UNKNOWN}}}", Options::default());
    assert_eq!(parsed.entries[0].fields["note"], FieldValue::Text(r"\cyrchar{\UNKNOWN}".into()));
    assert_eq!(parsed.errors.len(), 1);
    assert_eq!(parsed.errors[0].error, r"unhandled control sequence \cyrchar{\UNKNOWN}");
  }

  #[test]
  /// Checks unknown control sequences and environments are retained and reported once by kind.
  fn tex_visitor_reports_unsupported_constructs() {
    let parsed = parse(r"@article{k,title={\unknown one \unknown two},note={\begin{custom}\inside body\end{custom}}}", Options::default());
    assert_eq!(parsed.errors.len(), 2);
    assert!(parsed.errors.iter().any(|error| { error.error == "unhandled control sequence \\unknown" && error.input == r"\unknown" }));
    assert!(
      parsed
        .errors
        .iter()
        .any(|error| { error.error.starts_with("unhandled environment custom (\\begin{custom}") && error.input.starts_with(r"\begin{custom}") && error.input.ends_with(r"\end{custom}") })
    );
    assert!(parsed.errors.iter().all(|error| !error.error.contains("control sequence \\inside")));

    let ignored = parse(
      r"@article{k,note={before \unknown after}}",
      Options {
        unsupported: Some(crate::UnsupportedHandler::Ignore),
        ..Options::default()
      },
    );
    assert_eq!(ignored.errors.len(), 1);
    assert!(matches!(
        &ignored.entries[0].fields["note"],
        FieldValue::Text(note) if note == "before after"
    ));

    let mut name_accent_state = super::tex::LibraryRenderer::default();
    name_accent_state.unsupported = Some(crate::UnsupportedHandler::Ignore);
    assert_eq!(name_accent_state.render(r"\'{a b}", super::tex::RenderContext::field(super::tex::RenderMode::Text, false, false,),), "");
    assert_eq!(name_accent_state.errors.len(), 1);
    assert_eq!(name_accent_state.errors[0].input, r"\'{a b}");

    let nested_accent = parse(r"@book{x,title={\'{\a}}}", Options { english: Vec::new(), ..Options::default() });
    assert!(matches!(
        &nested_accent.entries[0].fields["title"],
        FieldValue::Text(title) if title == "\u{0301}"
    ));
    assert!(nested_accent.errors.is_empty());

    let standalone = parse(r"@book{x,title={\a}}", Options { english: Vec::new(), ..Options::default() });
    assert_eq!(standalone.entries[0].fields["title"], FieldValue::Text(String::new()));
    assert!(standalone.errors.is_empty());
  }

  #[test]
  /// Checks unbraced fraction arguments and script fallback in an existing math-title fixture.
  fn parses_fraction_control_sequences_in_math_mode_from_existing_fixture() {
    let parsed = fixture(include_str!("../test/better-bibtex/export/Math parts in title #113.biblatex"));
    assert!(matches!(
        &parsed.entries[0].fields["title"],
        FieldValue::Text(title) if title.contains("\u{207f}\u{2044}\u{2082}") && !title.contains("\\frac")
    ));

    let unbraced = parse(r"@article{u,title={ $\frac n 2$ }}", Options::default());
    let braced = parse(r"@article{b,title={ $\frac{n}{2}$ }}", Options::default());
    let unbraced_title = &unbraced.entries[0].fields["title"];
    let braced_title = &braced.entries[0].fields["title"];
    assert_eq!(unbraced_title, braced_title);
    assert_eq!(unbraced_title, &FieldValue::Text("\u{207f}\u{2044}\u{2082}".into()));
    let scripts = parse("@book{x,abstract={$x^2_{e}$}}", Options::default());
    assert_eq!(scripts.entries[0].fields["abstract"], FieldValue::Text("x\u{00b2}\u{2091}".into()));
  }

  #[test]
  /// Check direct `\a` accent aliases, ignored non-aliases, and spacing for empty accents.
  fn legacy_a_accent_aliases_require_direct_adjacency() {
    for (source, expected) in [(r"\a={a}", "a\u{0304}"), (r"\a'{e}", "e\u{0301}"), (r"\a`{e}", "e\u{0300}"), (r"\'{\a}", "\u{0301}"), (r"\^{}", "\u{0302}"), (r"\^", "\u{0302}"), (r"x\^{}y", "x \u{0302}y")] {
      assert_eq!(super::tex::render(source, "literal"), expected, "{source}");
    }
    for (source, expected) in [(r"\a", ""), (r"\a{x}", "x"), (r"\a {x}", "x"), (r"left\a {x}right", "left xright"), (r"\a+", "+")] {
      assert_eq!(super::tex::render(source, "literal"), expected, "{source}");
    }
  }

  #[test]
  /// Verifies callers can use the raw parser without reparsing its fields.
  fn verbatim_parser_is_callable_without_reparsing() {
    let source = include_str!("../test/better-bibtex/import/Better BibTeX.014.bib");
    let raw = super::parse_verbatim(source, Options::default());
    assert_eq!(raw.entries[0].fields["title"], r"\textbackslash\textbackslash\{\}: \\{}");
    let parsed = parse(source, Options::default());
    assert!(matches!(&parsed.entries[0].fields["title"], super::FieldValue::Text(_)));
  }

  #[test]
  /// Matches the existing default snapshot for text control sequences and escaped braces.
  fn parses_bibtex_escape_fixture_like_default_case() {
    let parsed = fixture(include_str!("../test/better-bibtex/import/Better BibTeX.014.bib"));
    let entry = &parsed.entries[0];
    assert_eq!(entry.key, "BibTeXEscapeTest1");
    assert_eq!(entry.mode["title"], "title");
    assert_eq!(entry.fields["title"], FieldValue::Text(r"\\{}:".into()));
  }

  #[test]
  /// Checks field modes and preserves raw annotation source beside typed clauses.
  fn parses_plus_field_fixture_like_default_case() {
    let parsed = fixture(include_str!("../test/other/plus-field.bib"));
    let entry = &parsed.entries[0];
    assert_eq!(entry.key, "9.8:11");
    assert_eq!(entry.mode["author"], "namelist");
    assert_eq!(entry.mode["author+an:username"], "annotations");
    assert_eq!(
      entry.fields["author+an:username"],
      FieldValue::Annotation(vec![super::Annotation::Item {
        index: std::num::NonZeroUsize::new(1).unwrap(),
        value: super::AnnotationContent::Text("@ausername".into()),
      }])
    );
    assert_eq!(entry.verbatim["author+an:username"], "1=\"@ausername\"");
    assert_eq!(entry.fields["date"], FieldValue::Text("2014".into()));
  }

  #[test]
  /// Checks field-, item-, and part-scoped annotations retain typed scopes and one-based indexes.
  fn parses_all_annotation_scopes() {
    let annotations = super::parse_annotation("field=whole;1=first;2=second,extra;3:given=Given;3:family=Family;4=last");
    assert_eq!(
      annotations,
      vec![
        super::Annotation::Field {
          value: super::AnnotationContent::List(vec!["whole".into()])
        },
        super::Annotation::Item {
          index: std::num::NonZeroUsize::new(1).unwrap(),
          value: super::AnnotationContent::List(vec!["first".into()]),
        },
        super::Annotation::Item {
          index: std::num::NonZeroUsize::new(2).unwrap(),
          value: super::AnnotationContent::List(vec!["second".into(), "extra".into()]),
        },
        super::Annotation::Part {
          index: std::num::NonZeroUsize::new(3).unwrap(),
          name: "given".into(),
          value: super::AnnotationContent::List(vec!["Given".into()]),
        },
        super::Annotation::Part {
          index: std::num::NonZeroUsize::new(3).unwrap(),
          name: "family".into(),
          value: super::AnnotationContent::List(vec!["Family".into()]),
        },
        super::Annotation::Item {
          index: std::num::NonZeroUsize::new(4).unwrap(),
          value: super::AnnotationContent::List(vec!["last".into()]),
        },
      ]
    );
  }

  #[test]
  /// Decodes JSON annotation strings before splitting list and clause separators.
  fn parses_annotation_json_strings_as_literals() {
    let annotations = super::parse_annotation(r##"field="say, \"hi\"; \\textit";1=bare,"two, values""##);
    assert_eq!(
      annotations,
      vec![
        super::Annotation::Field {
          value: super::AnnotationContent::Text("say, \"hi\"; \\\\textit".into(),)
        },
        super::Annotation::Item {
          index: std::num::NonZeroUsize::new(1).unwrap(),
          value: super::AnnotationContent::List(vec!["bare".into(), "two, values".into(),]),
        },
      ]
    );
  }

  #[test]
  /// Parses the supplied BibLaTeX annotation directly from its raw field text.
  fn parses_annotation_from_raw_source() {
    let parsed = super::parse(
      r#"@ONLINE{10.15:104,
  ENTRYSUBTYPE       = {Twitter profile},
  AUTHOR             = {{APA Style}},
  AUTHOR+an:username = {1="@APA\_Style"},
  TITLE              = {Tweets},
  EPRINT             = {Twitter},
  URL                = {https://twitter.com/APA_Style},
  URLDATE            = {2019-11-01}
}"#,
      super::Options::default(),
    );
    assert_eq!(
      parsed.entries[0].fields["author+an:username"],
      super::FieldValue::Annotation(vec![super::Annotation::Item {
        index: std::num::NonZeroUsize::new(1).unwrap(),
        value: super::AnnotationContent::Text("@APA\\_Style".into()),
      }])
    );
    assert_eq!(parsed.entries[0].verbatim["author+an:username"], "1=\"@APA\\_Style\"");
  }

  #[test]
  /// Exercise TeX rendering and literal-name handling in parsed name components.
  fn name_names_render_tex_sequences() {
    let parsed = parse("@article{foo, author={H\\\"{a}gg, Nils and Nonnenmacher, St{\\'e}phane and Lecomte, J\\'{e}r\\^{o}me and Nested, J\\'{e}r\\^{\\a}me and D\\'{\\i}az, Carlos}}", Options::default());
    let authors = match &parsed.entries[0].fields["author"] {
      FieldValue::Names(authors) => authors,
      other => panic!("expected names, got {other:?}"),
    };
    assert_eq!(authors[0].last_name.as_deref(), Some("Ha\u{0308}gg"));
    assert_eq!(authors[1].last_name.as_deref(), Some("Nonnenmacher"));
    assert_eq!(authors[1].first_name.as_deref(), Some("Ste\u{0301}phane"));
    assert_eq!(authors[2].first_name.as_deref(), Some("Je\u{0301}ro\u{0302}me"));
    assert_eq!(authors[3].first_name.as_deref(), Some("Je\u{0301}r \u{0302}me"));
    assert_eq!(authors[4].last_name.as_deref(), Some("Di\u{0301}az"));

    let empty_control_sequence_argument = parse(r"@book{x,author={de'{\mbox} Medici, Lorenzo}}", Options::default());
    let FieldValue::Names(names) = &empty_control_sequence_argument.entries[0].fields["author"] else {
      panic!("expected names");
    };
    assert_eq!(names[0].prefix.as_deref(), Some("de'"));
    assert_eq!(names[0].last_name.as_deref(), Some("Medici"));

    let grouped_family = parse(r"@book{x,author={Giuseppe {De Giacomo} and Riccardo {De Masellis}}}", Options::default());
    let FieldValue::Names(names) = &grouped_family.entries[0].fields["author"] else {
      panic!("expected names");
    };
    assert_eq!(names[0].first_name.as_deref(), Some("Giuseppe"));
    assert_eq!(names[0].last_name.as_deref(), Some("De Giacomo"));
    assert_eq!(names[1].first_name.as_deref(), Some("Riccardo"));
    assert_eq!(names[1].last_name.as_deref(), Some("De Masellis"));

    let nbsp_separator = parse("@book{x,author={A\u{00a0}and\u{00a0}B}}", Options::default());
    assert!(matches!(
        nbsp_separator.entries[0].fields.get("author"),
        Some(FieldValue::Names(names)) if names.len() == 1 && names[0].last_name.as_deref() == Some("A\u{00a0}and\u{00a0}B")
    ));

    let mut session = super::tex::LibraryRenderer::default();
    let narrow_space = super::parse_name("van\u{2005}Loon, John", "", &mut session);
    assert_eq!(narrow_space.last_name.as_deref(), Some("van\u{2005}Loon"));
    assert_eq!(narrow_space.prefix, None);
  }

  #[test]
  /// Verify multiline string declarations use the same layout normalization as rendered fields.
  fn string_values_collapse_multiline_whitespace() {
    let parsed = parse(
      "@STRING{PHILTR-B = \"Philosophical Transactions of the Royal Society of London.\n                      Series B.  Biological Sciences\"}\n@STRING{BOUNDARY = {  alpha\n  beta  }}",
      Options::default(),
    );
    assert_eq!(parsed.strings.get("PHILTR-B"), Some(&"Philosophical Transactions of the Royal Society of London. Series B. Biological Sciences".to_string()));
    assert_eq!(parsed.strings.get("BOUNDARY").map(String::as_str), Some(" alpha beta "));
  }

  #[test]
  /// Checks conversion of Better BibTeX's extended name-property syntax.
  fn parses_extended_name_fixture_like_default_case() {
    let parsed = fixture(include_str!("../test/other/stray-marker.bib"));
    let super::FieldValue::Names(author) = &parsed.entries[0].fields["author"] else {
      panic!("author should be parsed as a name list");
    };
    assert_eq!(author.len(), 1);
    assert_eq!(author[0].first_name.as_deref(), Some("Philippe"));
    assert_eq!(author[0].last_name.as_deref(), Some("Duchamp"));
    assert_eq!(author[0].initial.as_deref(), Some("Ph"));
    assert_eq!(parsed.entries[0].mode["author"], "namelist");

    let ordinary = parse("@book{x,author={A=B, John}}", Options::default());
    assert!(matches!(
        ordinary.entries[0].fields.get("author"),
        Some(FieldValue::Names(names)) if names[0].last_name.as_deref() == Some("A=B") && names[0].first_name.as_deref() == Some("John")
    ));

    let custom = parse("@book{x,author={foo=bar, given=Jane}}", Options::default());
    assert!(matches!(
        custom.entries[0].fields.get("author"),
        Some(FieldValue::Names(names)) if names[0].extra.get("foo").map(String::as_str) == Some("bar")
    ));
  }

  #[test]
  /// Checks both existing URL and href title cases are assigned title mode.
  fn parses_two_latex_tilde_entries_like_default_case() {
    let parsed = fixture(include_str!("../test/better-bibtex/import/Better BibTeX.006.bib"));
    assert_eq!(parsed.entries.len(), 2);
    assert_eq!(parsed.entries[0].key, "test-ticket1661");
    assert_eq!(parsed.entries[1].key, "test-ticket1661a");
    assert_eq!(parsed.entries[0].mode["title"], "title");
    assert_eq!(parsed.entries[1].mode["title"], "title");
  }

  #[test]
  /// Checks quotation rendering for the shared rich-text fixture.
  fn parses_richtext_quotation_fixture_like_default_case() {
    let parsed = fixture(include_str!("../test/other/quotation-18.bib"));
    let entry = &parsed.entries[0];
    assert_eq!(entry.key, "demonstration");
    assert_eq!(entry.mode["note"], "richtext");
    let expected_environment = "<blockquote>sdadsafsf</blockquote>";
    let expected_note = "<blockquote>sdadsafsf</blockquote><p>PRIME und SAT sind exponenziall ybd gelten in der Praxis als nicht lo\u{308}sbar. (<a href=\"zotero://open-pdf/library/items/VAB33DNE?page=30\">note on p.30</a>) <p>";
    assert!(expected_note.starts_with(expected_environment));
    assert_eq!(entry.fields["note"], FieldValue::Text(expected_note.into()));
  }

  #[test]
  /// Checks name, literal-list, and verbatim modes in a BibLaTeX entry.
  fn parses_verbatim_string_fixture_like_default_case() {
    let parsed = fixture(include_str!("../test/other/verbatim-string.bib"));
    let entry = &parsed.entries[0];
    assert_eq!(entry.entry, "inbook");
    assert_eq!(entry.key, "Laskar2013");
    assert_eq!(entry.mode["doi"], "verbatim");
    assert_eq!(entry.mode["url"], "verbatim");
    assert_eq!(entry.mode["publisher"], "literallist");
    assert_eq!(entry.mode["editor"], "namelist");
  }

  #[test]
  /// Checks all declarations in the shared strings fixture are retained.
  fn parses_builtin_string_table_fixture_like_default_case() {
    let parsed = fixture(include_str!("../test/other/strings.bib"));
    assert!(parsed.entries.is_empty());
    assert_eq!(parsed.strings.len(), 336);
    assert_eq!(parsed.strings["A&A"], "Astronomy and Astrophysics");
  }

  #[test]
  /// Checks Unicode quote and dash rendering in the default fixture output.
  fn parses_unicode_abstract_fixture_like_default_case() {
    let parsed = fixture(include_str!("../test/other/textquotedblleft_13.bib"));
    let entry = &parsed.entries[0];
    assert_eq!(entry.key, "Stahl2015");
    assert_eq!(entry.mode["title"], "title");
    assert_eq!(entry.mode["abstract"], "literal");
    let FieldValue::Names(authors) = &entry.fields["author"] else {
      panic!("author should be parsed as a name list");
    };
    assert_eq!(authors.len(), 2);
    assert_eq!(authors[0].last_name.as_deref(), Some("Stahl"));
    assert_eq!(
            entry.fields["abstract"],
            FieldValue::Text(
                "Infants use \u{201c}unexpectedness\u{201d} as a \"cue\" for learning. Stahl and Feigenson studied how babies reacted when objects behaved in surprising ways (see the Perspective by Schulz). Babies who saw apparently solid and weighty objects moving through a wall or past the edge of a table without falling looked intently at them. When given the opportunity to explore these peculiar objects, they did so by banging them on the floor\u{2014}as if to test their solidity\u{2014}or dropping them\u{2014}as if to test their weightiness.".into()
            )
        );
  }

  #[test]
  /// Checks name splitting, literal month normalization, and title mode on a real fixture.
  fn parses_multi_author_month_fixture_like_default_case() {
    let parsed = fixture(include_str!("../test/other/mid-word-capital.bib"));
    let entry = &parsed.entries[0];
    let FieldValue::Names(authors) = &entry.fields["author"] else {
      panic!("author should be parsed as a name list");
    };
    assert_eq!(authors.len(), 9);
    assert_eq!(authors[0].first_name.as_deref(), Some("Benjamin"));
    assert_eq!(authors[0].last_name.as_deref(), Some("Leung"));
    assert_eq!(authors[5].first_name.as_deref(), Some("Bo"));
    assert_eq!(authors[5].last_name.as_deref(), Some("Hyun Kong"));
    assert_eq!(entry.fields["month"], FieldValue::Text("2".into()));
    assert_eq!(entry.mode["title"], "title");

    let editor = parse("@book{x,editor={Ryszard Michalski, Jaime G. Carbonell, and Tom M. Mitchell}}", Options::default());
    let FieldValue::Names(editors) = &editor.entries[0].fields["editor"] else {
      panic!("editor should be a name list");
    };
    assert_eq!(editors[0].last_name.as_deref(), Some("Ryszard Michalski"));
    assert_eq!(editors[0].first_name.as_deref(), Some("Jaime G. Carbonell"));
  }

  #[test]
  /// A comma inside a brace group is content, not a name separator, in every name syntax.
  fn name_commas_inside_groups_do_not_split() {
    let expected = Name {
      last_name: Some("Roe, Inc.".into()),
      first_name: Some("Jane".into()),
      ..Name::default()
    };
    for source in [
      "@misc{a, author={{Roe, Inc.}, Jane}}",
      "@misc{a, author={Jane {Roe, Inc.}}}",
      "@misc{a, author={family={Roe, Inc.}, given=Jane}}",
      "@misc{a, author={given=Jane, family={Roe, Inc.}}}",
    ] {
      let parsed = parse(source, Options::default());
      assert!(parsed.errors.is_empty(), "{source}: {:?}", parsed.errors.first());
      let FieldValue::Names(names) = &parsed.entries[0].fields["author"] else {
        panic!("{source}: author should be parsed as a name list");
      };
      assert_eq!(names, &[expected.clone()], "{source}");
    }

    // The suffix slot is still recognized around a group containing commas.
    let parsed = parse("@misc{a, author={{Roe, Inc.}, Jr., Jane}}", Options::default());
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors.first());
    let FieldValue::Names(names) = &parsed.entries[0].fields["author"] else {
      panic!("author should be parsed as a name list");
    };
    assert_eq!(names[0].last_name.as_deref(), Some("Roe, Inc."));
    assert_eq!(names[0].suffix.as_deref(), Some("Jr."));
    assert_eq!(names[0].first_name.as_deref(), Some("Jane"));

    // Root-level commas still separate parts, and TeX inside each part still renders.
    let parsed = parse("@misc{a, author={H\\'{e}ne, Nils and Roe, Jr., Jane,}}", Options::default());
    let FieldValue::Names(names) = &parsed.entries[0].fields["author"] else {
      panic!("author should be parsed as a name list");
    };
    assert_eq!(names[0].last_name.as_deref(), Some("He\u{0301}ne"));
    assert_eq!(names[0].first_name.as_deref(), Some("Nils"));
    assert_eq!(names[1].last_name.as_deref(), Some("Roe"));
    assert_eq!(names[1].suffix.as_deref(), Some("Jr."));
    assert_eq!(names[1].first_name.as_deref(), Some("Jane"));
  }

  #[test]
  /// Checks recovery from an empty field and normalization of a double-braced institution.
  fn parses_double_comma_fixture_like_default_case() {
    let parsed = fixture(include_str!("../test/better-bibtex/import/double-comma.bib"));
    let entry = &parsed.entries[0];
    assert_eq!(entry.entry, "techreport");
    assert_eq!(entry.key, "TBD");
    assert_eq!(entry.fields["institution"], FieldValue::List(vec!["Research Institute X".into()]));
    assert_eq!(entry.mode["url"], "verbatim");
    assert_eq!(entry.fields["accessed"], FieldValue::Text("2023-01-13".into()));
  }

  #[test]
  /// Split literal lists at unprotected `and` separators while preserving braced phrases.
  fn literal_list_split_respects_braced_and() {
    let parsed = parse("@book{x,publisher={{Henry Holt and Co.}}}", Options::default());
    assert_eq!(parsed.entries[0].fields["publisher"], FieldValue::List(vec!["Henry Holt and Co.".into()]));
    let punctuated = parse("@book{x,publisher={Holt, Rinehart, and Winston}}", Options::default());
    assert_eq!(punctuated.entries[0].fields["publisher"], FieldValue::List(vec!["Holt, Rinehart,".into(), "Winston".into()]));
  }

  #[test]
  /// Parses BibLaTeX comma-separated fields as literal lists.
  fn separated_biblatex_fields_split_on_commas() {
    let source = "@book{x,entryset={A, {B,C}},related={ref1,ref2},relatedoptions={dataonly,skipbib},xdata={parent}}";
    let parsed = parse(source, Options::default());
    for field in ["entryset", "related", "relatedoptions", "xdata"] {
      assert_eq!(parsed.entries[0].mode[field], "literallist");
    }
    assert_eq!(parsed.entries[0].fields["entryset"], FieldValue::List(vec!["A".into(), "B,C".into()]));
    assert_eq!(parsed.entries[0].fields["related"], FieldValue::List(vec!["ref1".into(), "ref2".into()]));
    assert_eq!(parsed.entries[0].fields["relatedoptions"], FieldValue::List(vec!["dataonly".into(), "skipbib".into()]));
    assert_eq!(parsed.entries[0].fields["xdata"], FieldValue::List(vec!["parent".into()]));
  }

  #[test]
  /// Checks top-level keyword splitting and TeX rendering.
  fn splits_and_renders_keyword_fields() {
    let parsed = parse("@article{k, keywords={zeta, alpha; beta}}", Options::default());
    let FieldValue::List(keywords) = parsed.entries[0].fields["keywords"].clone() else {
      panic!("keywords should be a list");
    };
    assert_eq!(keywords, ["zeta", "alpha", "beta"]);
    assert_eq!(parsed.entries[0].mode["keywords"], "verbatimlist");

    let double_braced = parse("@article{k, keywords={{Thermal comfort; Overheating; Energy policy}}}", Options::default());
    assert_eq!(double_braced.entries[0].fields["keywords"], FieldValue::List(vec!["Thermal comfort".into(), "Overheating".into(), "Energy policy".into(),]));

    let collated = parse("@article{k, keywords={Forskningspolitik, F\u{00f6}renta staterna, Zebra, zebra}}", Options::default());
    let FieldValue::List(keywords) = collated.entries[0].fields["keywords"].clone() else {
      panic!("keywords should be a list");
    };
    assert_eq!(keywords.len(), 4);
    assert!(keywords.contains(&"Forskningspolitik".to_string()));
    assert!(keywords.contains(&"F\u{00f6}renta staterna".to_string()));

    let whitespace = fixture("@article{k, keywords={alpha,\n   beta}}");
    assert_eq!(whitespace.entries[0].fields["keywords"], FieldValue::List(vec!["alpha".into(), "beta".into()]));

    let rendered = parse(r"@article{k, keywords={\textbf{alpha,beta}; \emph{gamma}}}", Options::default());
    assert_eq!(rendered.entries[0].fields["keywords"], FieldValue::List(vec!["<b>alpha,beta</b>".into(), "<i>gamma</i>".into()]));
  }

  /// Force known numbered export fields to verbatim while rejecting incomplete or nonnumeric suffixes.
  #[test]
  fn numbered_export_fields_are_verbatim() {
    let options = Options::default();
    for field in ["keywords", "keywords+duplicate-1", "citeulike-linkout-12", "bdsk-url-0"] {
      assert_eq!(field_mode(field, &options), "verbatim", "{field}");
    }
    for field in ["keywords+duplicate-", "keywords+duplicate-1a", "citeulike-linkout-x", "bdsk-url-"] {
      assert_eq!(field_mode(field, &options), "literal", "{field}");
    }
  }

  /// Checks user field-mode overrides and single outer-brace stripping.
  #[test]
  fn field_mode_overrides_and_outer_braces_match_reference_behavior() {
    let mut field_mode = std::collections::HashMap::new();
    field_mode.insert("customfield".to_string(), "verbatim".to_string());
    field_mode.insert("publisher".to_string(), "literal".to_string());
    let mut remove_outer_braces = vec!["doi".to_string()];
    remove_outer_braces.push("customfield".to_string());

    let parsed = parse("@article{k, doi={{10.1234/example}}, customfield={{literal value}}, publisher={Press}, listx={One and Two}}", Options { field_mode, remove_outer_braces, ..Options::default() });

    assert_eq!(parsed.entries[0].mode["doi"], "verbatim");
    assert_eq!(parsed.entries[0].fields["doi"], FieldValue::Text("10.1234/example".into()));
    assert_eq!(parsed.entries[0].mode["customfield"], "verbatim");
    assert_eq!(parsed.entries[0].fields["customfield"], FieldValue::Text("literal value".into()));
    assert_eq!(parsed.entries[0].mode["publisher"], "literal");
    assert_eq!(parsed.entries[0].fields["publisher"], FieldValue::Text("Press".into()));
    assert_eq!(parsed.entries[0].mode["listx"], "literallist");
  }

  #[test]
  /// Checks map/source string preloads and the maximum-entry stop condition.
  fn supports_preloaded_strings_and_max_entry_limit() {
    let options = Options {
      max_entries: Some(1),
      strings: [("custom".to_string(), "From options".to_string())].into(),
      apply_crossref: true,
      verbatim_fields: vec![],
      remove_outer_braces: vec![],
      field_mode: std::collections::HashMap::new(),
      ..Options::default()
    };
    let parsed = parse_verbatim("@article{one, journal=custom}\n@article{two}", options);
    assert_eq!(parsed.entries.len(), 1);
    assert_eq!(parsed.entries[0].fields["journal"], "From options");
  }

  #[test]
  /// Checks comment forms, concatenated preambles, and recovery at the next directive.
  fn parses_comments_preambles_and_recovers_from_bad_entries() {
    let parsed = super::parse_verbatim(
      "% ignored @article{not-an-entry}\n@comment{block {comment}}\n@comment line comment\n@preamble{\"prefix\" # {suffix}}\n@article{bad, title={unclosed\n@book{good, title={ok}}",
      Options::default(),
    );
    assert_eq!(parsed.comments, ["block {comment}", "line comment"]);
    assert_eq!(parsed.preambles, ["\"prefix\" # {suffix}"]);
    assert_eq!(parsed.errors.len(), 1);
    assert_eq!(parsed.entries.len(), 2);
    assert_eq!(parsed.entries[1].key, "good");
    assert_eq!(parsed.entries[1].fields["title"], "ok");
  }
}
