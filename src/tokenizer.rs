//! Split title text into tokens without changing its source. Rule priority determines token
//! categories used by sentence casing and title casing in `tex`. Each recognizer matches a prefix,
//! and the first matching rule wins so special forms are not split by more general rules.
//! Unicode character classes share predicates, while UTF-8 byte offsets are converted to Unicode
//! scalar indices for token ranges.

use crate::prepositions::PREPOSITIONS;
use regex::Regex;
use std::sync::OnceLock;
use unicode_general_category::{GeneralCategory, get_general_category};

/// Return the longest nonempty prefix whose characters satisfy `predicate`.
///
/// `str::find` returns a byte offset at a character boundary, so the resulting slice is valid UTF-8.
fn prefix_while(source: &str, mut predicate: impl FnMut(char) -> bool) -> Option<&str> {
  let end = source.find(|character| !predicate(character)).unwrap_or(source.len());
  (end > 0).then_some(&source[..end])
}

/// Recognize a tag from `<` through its first `>`.
///
/// An unfinished tag opener is left for ordinary tokenization rather than consuming the rest.
fn markup(source: &str) -> Option<&str> {
  static MARKUP: OnceLock<Regex> = OnceLock::new();
  MARKUP.get_or_init(|| Regex::new(r"^<[^>]*>").expect("markup pattern is valid")).find(source).map(|matched| matched.as_str())
}

/// Recognize an `v` followed by [0-9]+(\.[0-9]+)+
///
/// Requiring a boundary prevents the version no to be extracted from a text run
fn version(source: &str) -> Option<&str> {
  static VERSION: OnceLock<Regex> = OnceLock::new();
  VERSION
    .get_or_init(|| Regex::new(r"^v?[0-9]+(?:\.[0-9]+)+\b").expect("version pattern is valid"))
    .find(source)
    .map(|matched| matched.as_str())
}

/// Recognize an ASCII integer followed by a lowercase ordinal suffix at a word boundary.
///
/// Requiring a boundary prevents a prefix such as `21st` in `21stPlace` from becoming an ordinal.
fn ordinal(source: &str) -> Option<&str> {
  static ORDINAL: OnceLock<Regex> = OnceLock::new();
  ORDINAL
    .get_or_init(|| Regex::new(r"^[0-9]+(?:st|nd|rd|th)\b").expect("ordinal pattern is valid"))
    .find(source)
    .map(|matched| matched.as_str())
}

/// Recognize a hashtag with ASCII alphanumerics, ending before a tokenizer word character.
///
/// Underscores are separators here, matching the tokenizer's word-character definition.
fn hashtag(source: &str) -> Option<&str> {
  static HASHTAG: OnceLock<Regex> = OnceLock::new();
  HASHTAG
    .get_or_init(|| Regex::new(r"^(?P<hashtag>#[A-Za-z][A-Za-z0-9]*)(?:[^\p{L}\p{N}\p{M}\u{00ad}\u{2060}]|$)").expect("hashtag pattern is valid"))
    .captures(source)?
    .name("hashtag")
    .map(|matched| matched.as_str())
}

/// Recognize a handle with at least two ASCII alphanumeric or hyphen characters, ending alphanumerically.
///
/// The boundary check prevents accepting a handle prefix of a longer word.
fn handle(source: &str) -> Option<&str> {
  static HANDLE: OnceLock<Regex> = OnceLock::new();
  HANDLE
    .get_or_init(|| Regex::new(r"^(?P<handle>@[A-Za-z0-9][A-Za-z0-9-]*[A-Za-z0-9])(?:[^\w\p{N}\u{00ad}\u{2060}-]|$)").expect("handle pattern is valid"))
    .captures(source)?
    .name("handle")
    .map(|matched| matched.as_str())
}

/// Read consecutive ASCII letter-and-period pairs as a dotted initialism.
///
/// At least two pairs are required to distinguish an initialism from an ordinary abbreviation.
/// Since the match ends in punctuation, require an explicit non-word delimiter or input end
/// rather than using `\b`, which can also match between the final period and a following word.
fn initialism(source: &str) -> Option<&str> {
  static INITIALISM: OnceLock<Regex> = OnceLock::new();
  INITIALISM
    .get_or_init(|| Regex::new(r"^(?P<initialism>(?:[A-Za-z]\.){2,})(?:[^\w\p{N}\u{00ad}]|$)").expect("initialism pattern is valid"))
    .captures(source)?
    .name("initialism")
    .map(|matched| matched.as_str())
}

/// Position of a word within a hyphenated compound, independent of title or segment position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompoundPosition {
  First,
  Inner,
  Last,
}

/// Classification of a word token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WordKind {
  Plain,
  /// Whether to use ordinary-word rules outside inner-compound title casing.
  Preposition { case_as_word: bool },
  Acronym,
  Contraction,
  Ordinal,
  Version,
}

impl WordKind {
  /// Return the JavaScript name for this word classification.
  #[cfg(target_arch = "wasm32")]
  pub(crate) fn external_name(self) -> &'static str {
    match self {
      Self::Plain => "plain",
      Self::Preposition { .. } => "preposition",
      Self::Acronym => "acronym",
      Self::Contraction => "contraction",
      Self::Ordinal => "ordinal",
      Self::Version => "version",
    }
  }
}

/// The beginning of a title or a segment introduced by punctuation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize))]
#[cfg_attr(target_arch = "wasm32", serde(tag = "type", content = "punctuation", rename_all = "camelCase"))]
pub(crate) enum SegmentStart {
  Title,
  Punctuation(char),
}

/// Token category and data specific to that category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokenKind {
  Word {
    /// Word classification and its casing rules.
    kind: WordKind,
    /// Boundary starting this segment, if any.
    segment_start: Option<SegmentStart>,
    /// Position in a hyphenated compound, or `None` outside a compound.
    compound_position: Option<CompoundPosition>,
  },
  /// A dot-separated sequence of letter-bearing labels.
  Domain,
  Whitespace,
  Number,
  Email,
  Handle,
  Hashtag,
  Website,
  Markup,
  Other,
}

impl TokenKind {
  /// Create a word whose position is populated during tokenization.
  fn word(kind: WordKind) -> Self {
    Self::Word { kind, segment_start: None, compound_position: None }
  }

  /// Return whether this category is a word, regardless of its classification.
  pub(crate) fn is_word(self) -> bool {
    matches!(self, Self::Word { .. })
  }

  /// Return the boundary starting this word's segment, if any.
  pub(crate) fn segment_start(self) -> Option<SegmentStart> {
    match self {
      Self::Word { segment_start, .. } => segment_start,
      _ => None,
    }
  }

  /// Return the classification used by sentence casing and ordinary title-casing rules.
  ///
  /// Prepositions marked to use ordinary-word rules are treated as plain words here. Title
  /// casing handles inner compound prepositions separately using their actual kind.
  pub(crate) fn casing_word_kind(self) -> Option<WordKind> {
    match self {
      Self::Word { kind: WordKind::Preposition { case_as_word: true }, .. } => Some(WordKind::Plain),
      Self::Word { kind, .. } => Some(kind),
      _ => None,
    }
  }

  /// Return the JavaScript token category, excluding Rust-only word metadata.
  #[cfg(target_arch = "wasm32")]
  pub(crate) fn external_name(self) -> &'static str {
    match self {
      Self::Word { .. } => "word",
      Self::Domain => "domain",
      Self::Whitespace => "whitespace",
      Self::Number => "number",
      Self::Email => "email",
      Self::Handle => "handle",
      Self::Hashtag => "hashtag",
      Self::Website => "website",
      Self::Markup => "markup",
      Self::Other => "other",
    }
  }
}

#[derive(Debug, Clone)]
pub(crate) struct TitleToken {
  pub(crate) start: usize,
  pub(crate) end: usize,
  pub(crate) kind: TokenKind,
  pub(crate) shape: String,
}

impl TitleToken {
  /// Recover this token's text from its half-open Unicode scalar range.
  ///
  /// Collecting only the selected characters preserves the original spelling and leaves adjacent
  /// whitespace, markup, and punctuation untouched.
  pub(crate) fn text(&self, characters: &[char]) -> String {
    characters[self.start..self.end].iter().collect()
  }

  /// Count UTF-16 code units in this token.
  ///
  /// This preserves the length measure used by consumers that operate on UTF-16 strings.
  pub(crate) fn text_len(&self, characters: &[char]) -> usize {
    characters[self.start..self.end].iter().map(|character| character.len_utf16()).sum()
  }
}

/// Tokenize title text and mark words at title-segment boundaries.
///
/// `characters` contains the rendered field as Unicode scalar values. Keeping markup, whitespace,
/// and punctuation separate lets downstream casing preserve their exact text. Specialized tokens
/// distinguish prepositions, contractions, acronyms, domains, URLs, handles, hashtags, numbers, ordinals and versions.
/// Rule order protects these forms from being split by general word recognition. A segment begins
/// at the start of the title or after terminal punctuation followed by whitespace; word-like
/// tokens consume pending starts.
/// The initial boundary is distinct from punctuation boundaries.
/// A second pass marks each word's position in a hyphenated compound and recognizes its prepositions.
pub(crate) fn tokenize_title(characters: &[char], recognize_markup: bool) -> Vec<TitleToken> {
  let (mut position, mut segment_start) = (0, Some(SegmentStart::Title));
  let source: String = characters.iter().collect();
  let mut remaining = source.as_str();
  let mut tokens = Vec::new();
  while position < characters.len() {
    let start = position;
    let (text, mut kind) = recognize(remaining, characters, position, recognize_markup);
    // Recognizers slice the UTF-8 source by bytes; tokens expose offsets into `characters`.
    let end = start + text.chars().count();
    remaining = &remaining[text.len()..];

    if let TokenKind::Word { segment_start: word_segment_start, .. } = &mut kind {
      *word_segment_start = segment_start;
    }
    let token = TitleToken { start, end, kind, shape: token_shape(&characters[start..end]) };
    let token_text = token.text(characters);
    if kind == TokenKind::Other {
      let followed_by_whitespace = characters.get(end).is_some_and(|character| character.is_whitespace());
      // Only a separating whitespace character makes this punctuation a segment boundary.
      if token_text.len() == 1
        && matches!(characters[start], '.' | '!' | '?' | ':')
        && followed_by_whitespace
        && segment_start != Some(SegmentStart::Title)
      {
        // Punctuation before the first word must not replace the initial title boundary.
        segment_start = Some(SegmentStart::Punctuation(characters[start]));
      }
    }
    // Only word-like tokens identify the next phrase's first word; punctuation and spacing can
    // appear between a boundary and that word, so they do not consume the pending state.
    if matches!(kind, TokenKind::Word { .. } | TokenKind::Number | TokenKind::Email | TokenKind::Handle | TokenKind::Hashtag | TokenKind::Domain | TokenKind::Website) {
      segment_start = None;
    }
    tokens.push(token);
    position = end.max(position + 1);
  }

  // Compound membership is known only after tokenization; classify its components together.
  let mut index = 0;
  while index < tokens.len() {
    if let Some(run) = hyphenated_run(&tokens, characters, index) {
      for (offset, token) in tokens[run.clone()].iter_mut().enumerate() {
        let text = token.text(characters);
        if let TokenKind::Word { kind, compound_position, .. } = &mut token.kind {
          *compound_position = Some(if offset == 0 {
            CompoundPosition::First
          } else if offset + 1 == run.len() {
            CompoundPosition::Last
          } else {
            CompoundPosition::Inner
          });
          // A compound's `v` is a component, not the standalone versus abbreviation.
          if *kind == WordKind::Acronym && text == "v" {
            *kind = WordKind::Plain;
          }
          // Classify matched components so inner compound prepositions retain their source case.
          if *kind == WordKind::Plain && preposition(&text) == Some(text.as_str()) {
            *kind = WordKind::Preposition { case_as_word: true };
          }
        }
      }
      index = run.end;
    } else {
      index += 1;
    }
  }
  tokens
}

/// Apply token rules in priority order and return the first match.
///
/// `position` is a scalar offset into `characters`; `source` is the corresponding UTF-8 suffix.
/// The final fallback consumes one character (or an ellipsis) so progress is guaranteed.
fn recognize<'source>(source: &'source str, characters: &[char], position: usize, recognize_markup: bool) -> (&'source str, TokenKind) {
  use TokenKind as Kind;

  // Keep markup and layout intact before text-oriented recognizers can absorb their contents.
  if recognize_markup && let Some(text) = markup(source) {
    (text, Kind::Markup)
  }
  else if let Some(text) = prefix_while(source, is_case_whitespace) {
    (text, Kind::Whitespace)
  }
  // Structured addresses and identifiers must win before general word recognition can split them.
  else if let Some(text) = website(source) {
    (text, Kind::Website)
  }
  else if let Some(text) = email(source) {
    (text, Kind::Email)
  }
  else if let Some(text) = handle(source) {
    (text, Kind::Handle)
  }
  else if let Some(text) = hashtag(source) {
    (text, Kind::Hashtag)
  }
  // Versus abbreviations and initialisms take precedence over overlapping prepositions.
  else if let Some(text) = acronym(source) {
    (text, Kind::word(WordKind::Acronym))
  }
  else if let Some(text) = preposition(source) {
    (text, Kind::word(WordKind::Preposition { case_as_word: false }))
  }
  // An ordinal is a specialized form of an integer and must take precedence over the number rule.
  else if let Some(text) = ordinal(source) {
    (text, Kind::word(WordKind::Ordinal))
  }
  // A version is a specialized form of an integer and must take precedence over the number rule.
  else if let Some(text) = version(source) {
    (text, Kind::word(WordKind::Version))
  }
  // Keep numeric runs separate from words, which may also contain digits.
  else if let Some(text) = number(source) {
    (text, Kind::Number)
  }
  else if let Some(token) = word(source) {
    token
  }
  else {
    // Keep an ellipsis together; otherwise consume one scalar so every iteration advances.
    let end = if source.starts_with("...") { 3 } else { characters[position].len_utf8() };
    (&source[..end], Kind::Other)
  }
}

/// Recognize a letter-bearing Unicode word, optional contraction, and letter-bearing domain labels.
///
/// The single pattern keeps the shared Unicode word shape consistent across the base, contraction,
/// and domain labels. Only the base and domain labels require a letter; contraction suffixes may be
/// numeric-only, matching the tokenizer's existing behavior. A contraction ends the token even if
/// a dot follows, since apostrophes are not valid within a domain label.
fn word(source: &str) -> Option<(&str, TokenKind)> {
  static WORD: OnceLock<Regex> = OnceLock::new();
  let captures = WORD
    .get_or_init(|| {
      Regex::new(
        r"^(?P<base>[\p{L}\p{N}\p{M}\u{00ad}\u{2060}]*?\p{L}[\p{L}\p{N}\p{M}\u{00ad}\u{2060}]*)(?P<contraction>['’][\p{L}\p{N}\p{M}\u{00ad}\u{2060}]+)?(?P<domain>(?:\.[\p{L}\p{N}\p{M}\u{00ad}\u{2060}]*?\p{L}[\p{L}\p{N}\p{M}\u{00ad}\u{2060}]*)*)",
      )
      .expect("word pattern is valid")
    })
    .captures(source)?;
  let contraction = captures.name("contraction");
  let text = if let Some(contraction) = contraction {
    &source[..contraction.end()]
  } else {
    captures.get(0)?.as_str()
  };
  let kind = if contraction.is_some() {
    TokenKind::word(WordKind::Contraction)
  } else if captures.name("domain").is_some_and(|domain| !domain.is_empty()) {
    TokenKind::Domain
  } else {
    TokenKind::word(WordKind::Plain)
  };
  Some((text, kind))
}

/// Find the token range for a complete hyphenated run.
///
/// The returned range is half-open, so it can select the run from `tokens` directly; its length is
/// also the number of tokens a caller can consume to skip the run. Only `-` and en dash join words,
/// and the complete run must be followed by a boundary.
///
/// # Arguments
/// * `tokens` — Ordered title tokens.
/// * `characters` — Source characters used to recover separator text.
/// * `start` — Index of the first token to check.
pub(crate) fn hyphenated_run(tokens: &[TitleToken], characters: &[char], start: usize) -> Option<std::ops::Range<usize>> {
  if !tokens.get(start)?.kind.is_word() {
    return None;
  }
  let mut end = start;
  while end + 2 < tokens.len() && tokens[end + 1].kind == TokenKind::Other && matches!(token_text(&tokens[end + 1], characters).as_str(), "-" | "\u{2013}") && tokens[end + 2].kind.is_word() {
    end += 2;
  }
  // Reject a prefix when another word or supported dash could continue the same compound.
  let boundary = end + 1 == tokens.len() || (!tokens[end + 1].kind.is_word() && !(tokens[end + 1].kind == TokenKind::Other && matches!(token_text(&tokens[end + 1], characters).as_str(), "-" | "\u{2013}")));
  (end > start && boundary).then_some(start..end + 1)
}

/// Replace letters and numbers with markers that describe a token's casing pattern.
///
/// Numbers become `d`, uppercase/titlecase letters `X`, and lowercase-like letters `x`; uncased
/// characters and punctuation remain unchanged. Numbers are tested first so numeric characters
/// are not mistaken for uncased letters.
fn token_shape(characters: &[char]) -> String {
  let mut shape = String::new();
  for character in characters {
    let category = category_flags(*character);
    shape.push(if category & CATEGORY_NUMBER != 0 {
      'd'
    }
    else if character.to_lowercase().eq(character.to_uppercase()) {
      *character
    }
    else if category & CATEGORY_UPPER_OR_TITLE != 0 {
      'X'
    }
    else if category & CATEGORY_LOWER_MODIFIER_OR_OTHER != 0 {
      'x'
    }
    else {
      *character
    });
  }
  shape
}

/// Recover a token's original text using its half-open Unicode scalar range.
pub(crate) fn token_text(token: &TitleToken, characters: &[char]) -> String {
  token.text(characters)
}

/// Match the longest preposition at the current position, leaving its delimiter unconsumed.
fn preposition(source: &str) -> Option<&str> {
  let captures = PREPOSITIONS.captures(source)?;
  captures
    .name("or_colon")
    .or_else(|| captures.name("preposition"))
    .map(|matched| matched.as_str())
}

/// Recognize dotted initialisms and lowercase versus abbreviations.
///
/// Dotted `v.` and `vs.` require following whitespace; standalone `v` may end at any word
/// boundary. Uppercase aliases and a terminal `vs.` follow ordinary word and punctuation rules.
fn acronym(source: &str) -> Option<&str> {
  // Require a separator after the period so it is not consumed as sentence punctuation.
  for abbreviation in ["vs.", "v."] {
    if let Some(remainder) = source.strip_prefix(abbreviation)
      && remainder.chars().next().is_some_and(is_case_whitespace)
    {
      return Some(&source[..abbreviation.len()]);
    }
  }
  // Use word recognition to avoid taking the `v` prefix of a word or domain.
  if source.starts_with('v') && word(source).is_some_and(|(text, kind)| text == "v" && kind.is_word()) {
    return Some(&source[..1]);
  }
  initialism(source)
}

/// Recognize an ASCII integer or dotted version at a word boundary.
///
/// Letter-started forms such as `v2` are left to word recognition. A following Unicode numeric
/// character rejects the candidate rather than allowing a misleading ASCII-only prefix.
fn number(source: &str) -> Option<&str> {
  static NUMBER: OnceLock<Regex> = OnceLock::new();
  let captures = NUMBER
    .get_or_init(|| Regex::new(r"^(?P<number>[0-9]+(?:\.[0-9]+)*)\b").expect("number pattern is valid"))
    .captures(source)?;
  let text = captures.name("number")?.as_str();
  if let Some(remainder) = source[text.len()..].strip_prefix('.')
    && remainder.chars().next().is_some_and(char::is_numeric)
  {
    // Reject the whole candidate instead of splitting off an ASCII prefix of a Unicode number.
    return None;
  }
  Some(text)
}

/// Recognize an ASCII email candidate before word or domain rules can split it.
fn email(source: &str) -> Option<&str> {
  if !source.chars().next()?.is_ascii_alphanumeric() {
    return None;
  }
  // Validate the maximal candidate so malformed suffixes cannot leave a valid-looking email prefix.
  let candidate = prefix_while(source, |character| character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '%' | '+' | '-' | '@'))?;
  let (local, host) = candidate.split_once('@')?;
  (local.chars().all(|character| character.is_ascii_alphanumeric() || "._%+-".contains(character)) && host.contains('.') && host.chars().all(|character| character.is_ascii_alphanumeric() || ".-".contains(character)) && !host.starts_with('.') && !host.ends_with('.')).then_some(candidate)
}

/// Identify characters that may continue a word: Unicode letters, numbers, marks, and joiners.
///
/// Combining marks and soft/word joiners remain attached to neighboring letters instead of
/// creating separate punctuation tokens.
fn is_word_character(character: char) -> bool {
  let categories = category_flags(character);
  categories & (CATEGORY_LETTER | CATEGORY_NUMBER | CATEGORY_MARK) != 0 || matches!(character, '\u{00ad}' | '\u{2060}')
}

const CATEGORY_LETTER: u8 = 1;
const CATEGORY_NUMBER: u8 = 2;
const CATEGORY_MARK: u8 = 4;
const CATEGORY_UPPER_OR_TITLE: u8 = 8;
const CATEGORY_LOWER_MODIFIER_OR_OTHER: u8 = 16;

/// Encode Unicode letter, number, mark, and case categories as bit flags.
///
/// Sharing this classification keeps word boundaries and casing-shape generation consistent.
fn category_flags(character: char) -> u8 {
  let category = get_general_category(character);
  u8::from(matches!(
    category,
    GeneralCategory::UppercaseLetter | GeneralCategory::LowercaseLetter | GeneralCategory::TitlecaseLetter | GeneralCategory::ModifierLetter | GeneralCategory::OtherLetter
  )) | (u8::from(matches!(category, GeneralCategory::DecimalNumber | GeneralCategory::LetterNumber | GeneralCategory::OtherNumber)) << 1)
    | (u8::from(matches!(category, GeneralCategory::NonspacingMark | GeneralCategory::SpacingMark | GeneralCategory::EnclosingMark)) << 2)
    | (u8::from(matches!(category, GeneralCategory::UppercaseLetter | GeneralCategory::TitlecaseLetter)) << 3)
    | (u8::from(matches!(category, GeneralCategory::LowercaseLetter | GeneralCategory::ModifierLetter | GeneralCategory::OtherLetter)) << 4)
}

/// Return whether a character belongs to any Unicode letter category.
fn is_unicode_letter(character: char) -> bool {
  category_flags(character) & CATEGORY_LETTER != 0
}

/// Identify whitespace characters treated as token separators by this tokenizer.
pub(crate) fn is_case_whitespace(character: char) -> bool {
  matches!(character, ' ' | '\t' | '\n' | '\u{00a0}')
}

/// Recognize a URL with a dotted host whose labels each contain a Unicode letter.
///
/// Only lowercase `http://` and `https://` prefixes are accepted. Requiring nonempty,
/// letter-bearing labels prevents malformed hosts from swallowing following text. The token ends
/// at whitespace, with terminal punctuation left for separate tokenization.
fn website(source: &str) -> Option<&str> {
  let rest = source.strip_prefix("https://").or_else(|| source.strip_prefix("http://"))?;
  let host_end = rest.find(|character| !is_word_character(character) && character != '.').unwrap_or(rest.len());
  let host = rest[..host_end].trim_end_matches('.');
  let labels: Vec<_> = host.split('.').collect();
  if labels.len() < 2 || labels.iter().any(|label| label.is_empty() || !label.chars().any(is_unicode_letter)) {
    return None;
  }

  Some(prefix_while(source, |character| !is_case_whitespace(character))?.trim_end_matches(['.', '!', '?']))
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Measure first-use and repeated tokenization separately.
  ///
  /// Seven trials alternate input traversal order and report the median to reduce order and
  /// scheduling noise. Run with release optimizations; `TOKENIZER_BENCH_ITERATIONS` can override
  /// the 2,000-iteration default, and invalid values are reported as errors.
  #[test]
  #[ignore = "manual tokenizer benchmark; use --release --ignored --nocapture"]
  fn benchmark_tokenization() {
    use std::{hint::black_box, time::Instant};

    let inputs: Vec<Vec<char>> = include_str!("../test/other/sentence-case-utf16.bib")
      .lines()
      .chain([
        "A TITLE: AN EXPLANATION",
        "The Effect of DNA on RNA in Cells",
        "According to the State-of-the-Art Results",
        "Email a+b@example.org or Visit https://example.org/path?!",
        "An Ex<i>ample</i> with \u{1f600} and \u{301}\u{e9} Unicode",
      ])
      .map(|source| source.chars().collect())
      .collect();
    let started = Instant::now();
    black_box(tokenize_title(black_box(&inputs[0]), true));
    println!("first tokenization: {:?}", started.elapsed());

    let iterations = std::env::var("TOKENIZER_BENCH_ITERATIONS").map(|value| value.parse::<usize>().expect("benchmark iterations must be an integer")).unwrap_or(2_000);
    let mut trials = Vec::new();
    for trial in 0..7 {
      let started = Instant::now();
      for iteration in 0..iterations {
        for offset in 0..inputs.len() {
          let index = if (trial + iteration) % 2 == 0 { offset } else { inputs.len() - offset - 1 };
          black_box(tokenize_title(black_box(&inputs[index]), true));
        }
      }
      trials.push(started.elapsed());
    }
    trials.sort();
    println!("{} inputs x {iterations} iterations; trials: {trials:?}; median: {:?}", inputs.len(), trials[3]);
  }

  /// Preserve custom boundaries for anchored recognizers.
  #[test]
  fn anchored_regex_recognizers_keep_boundaries() {
    assert_eq!(ordinal("21st"), Some("21st"));
    assert_eq!(ordinal("21stPlace"), None);
    assert_eq!(ordinal("21st_"), None);
    assert_eq!(version("v0.0"), Some("v0.0"));
    assert_eq!(hashtag("#ab"), Some("#ab"));
    assert_eq!(hashtag("#e_f"), Some("#e"));
    assert_eq!(hashtag("#abé"), None);
    assert_eq!(hashtag("#ab_"), Some("#ab"));
    assert_eq!(handle("@ab"), Some("@ab"));
    assert_eq!(handle("@a"), None);
    assert_eq!(handle("@abé"), None);
    assert_eq!(handle("@ab_"), None);
    assert_eq!(handle("@ab-"), None);
    assert_eq!(handle("@ab-!"), None);
    assert_eq!(handle("@ab-x"), Some("@ab-x"));
  }

  /// Require whitespace or end-of-input after prepositions; `or:` requires whitespace, with phrase precedence preserved.
  #[test]
  fn preposition_regex_handles_phrases_and_boundaries() {
    for (source, expected) in [
      ("according\tto Results", Some("according\tto")),
      ("as long asx", Some("as")),
      ("d' results", Some("d'")),
      ("d'x", None),
      ("v.example", None),
      ("a ", Some("a")),
      ("b ", Some("b")),
      ("A ", None),
      ("B ", None),
      ("in", Some("in")),
      ("in.", None),
      ("in,", None),
      ("in\t", Some("in")),
      ("in\u{00a0}", Some("in")),
      ("in\u{2003}", None),
      ("INémuri", None),
      ("in\u{0301}", None),
      ("in\u{2060}", None),
      ("in_", None),
      ("or: results", Some("or")),
      ("OR:\u{00a0}results", Some("OR")),
      ("or:results", None),
      ("or:", None),
      ("next: results", None),
      ("vis-à-vis ", Some("vis-à-vis")),
      ("VIS-À-VIS ", None),
    ] {
      assert_eq!(preposition(source), expected, "{source:?}");
    }
  }

  /// Ensure dotted initialisms and numeric tokens do not stop at word-character prefixes.
  #[test]
  fn initialism_and_number_regexes_enforce_boundaries() {
    assert_eq!(initialism("U.S.A."), Some("U.S.A."));
    assert_eq!(initialism("q.r."), Some("q.r."));
    assert_eq!(initialism("Q.r. example"), Some("Q.r."));
    assert_eq!(initialism("q.r.example"), None);
    assert_eq!(initialism("Ω.Σ."), None);
    assert_eq!(initialism("Ⓐ.Ⓐ."), None);
    assert_eq!(initialism("A."), None);
    assert_eq!(initialism("U.S.A.word"), None);
    assert_eq!(initialism("U.S.A._"), None);
    assert_eq!(number("21"), Some("21"));
    assert_eq!(number("21_"), None);
    assert_eq!(number("2.1."), Some("2.1"));
    assert_eq!(number("2.\u{0663}"), None);
  }

  /// Keep markup matching through the first closing angle bracket, including across lines.
  #[test]
  fn markup_regex_matches_complete_tags_only() {
    assert_eq!(markup("<>"), Some("<>"));
    assert_eq!(markup("<a\nb>tail"), Some("<a\nb>"));
    assert_eq!(markup("<a"), None);
    assert_eq!(markup("text<a>"), None);
  }

  /// Classify prepositions identically inside and outside nested markup.
  #[test]
  fn markup_depth_does_not_change_preposition_classification() {
    let characters: Vec<char> = "<i><b>of time</b></i> of time".chars().collect();
    for recognize_markup in [false, true] {
      let tokens = tokenize_title(&characters, recognize_markup);
      let prepositions: Vec<_> = tokens.iter().filter(|token| token.text(&characters) == "of").map(|token| token.kind.casing_word_kind()).collect();
      assert_eq!(prepositions, [Some(WordKind::Preposition { case_as_word: false }); 2]);
    }
  }

  /// Keep long unmarked input practical while preserving every word and separator token.
  #[test]
  fn large_plain_input_tokenizes_completely() {
    let characters: Vec<char> = "word ".repeat(20_000).chars().collect();
    let tokens = tokenize_title(&characters, false);

    assert_eq!(tokens.len(), 40_000);
    assert_eq!(tokens.iter().filter(|token| token.kind.is_word()).count(), 20_000);
  }

  /// Match words, numeric contraction suffixes, and Unicode domain labels.
  #[test]
  fn word_regex_matches_unicode_components() {
    let word_text = "\u{0301}2\u{00ad}\u{2060}é";
    assert_eq!(word(&format!("{word_text}!")), Some((word_text, TokenKind::word(WordKind::Plain))));
    assert_eq!(word("12\u{0301}"), None);
    assert_eq!(word("x'123"), Some(("x'123", TokenKind::word(WordKind::Contraction))));
    assert_eq!(word("don't.example"), Some(("don't", TokenKind::word(WordKind::Contraction))));
    assert_eq!(word("α.例"), Some(("α.例", TokenKind::Domain)));
  }

  /// Split contractions from following periods rather than absorbing them into domain tokens.
  #[test]
  fn contraction_before_period_is_not_a_domain() {
    let characters: Vec<char> = "don't.example".chars().collect();
    let tokens = tokenize_title(&characters, true);
    assert_eq!(tokens.len(), 3);
    assert_eq!(tokens[0].text(&characters), "don't");
    assert_eq!(tokens[0].kind.casing_word_kind(), Some(WordKind::Contraction));
    assert_eq!(tokens[1].text(&characters), ".");
    assert_eq!(tokens[1].kind, TokenKind::Other);
    assert_eq!(tokens[2].text(&characters), "example");
    assert_eq!(tokens[2].kind.casing_word_kind(), Some(WordKind::Plain));
  }

  /// Keep category flags equivalent to the Unicode general-category mapping.
  #[test]
  fn category_flags_preserve_token_shapes() {
    use unicode_general_category::{GeneralCategory as Category, get_general_category};

    for character in ['A', 'a', 'ǅ', 'ʰ', '漢', '7', '²', 'Ⅻ', '\u{0301}', '\u{0903}', '\u{20dd}', '_', '\u{00ad}', '\u{2060}', 'Ⓐ'] {
      let category = get_general_category(character);
      let expected = u8::from(matches!(
        category,
        Category::UppercaseLetter | Category::LowercaseLetter | Category::TitlecaseLetter | Category::ModifierLetter | Category::OtherLetter
      )) | (u8::from(matches!(category, Category::DecimalNumber | Category::LetterNumber | Category::OtherNumber)) << 1)
        | (u8::from(matches!(category, Category::NonspacingMark | Category::SpacingMark | Category::EnclosingMark)) << 2)
        | (u8::from(matches!(category, Category::UppercaseLetter | Category::TitlecaseLetter)) << 3)
        | (u8::from(matches!(category, Category::LowercaseLetter | Category::ModifierLetter | Category::OtherLetter)) << 4);
      assert_eq!(category_flags(character), expected, "U+{:04X}", character as u32);
    }

    assert_eq!(token_shape(&['7', 'A', 'a', 'ǅ', 'ʰ', '漢', '²', '\u{0301}', '_']), "dXxXʰ漢d\u{0301}_");
  }

  #[test]
  /// Verify token-rule priority, boundary rejection, and handling of Unicode edge cases.
  fn recognition_priority_and_boundaries() {
    use TokenKind::{Domain, Email, Handle, Other, Website};
    use WordKind::{Acronym, Contraction, Ordinal, Plain, Preposition, Version};
    let word = TokenKind::word;
    let preposition = word(Preposition { case_as_word: false });

    for (source, text, kind) in [
      ("according\tto Results", "according\tto", preposition),
      ("as long asx", "as", preposition),
      ("of", "of", preposition),
      ("a-Plane", "a", word(Plain)),
      ("in, cells", "in", word(Plain)),
      ("inside.example", "inside.example", Domain),
      ("and's", "and's", word(Contraction)),
      ("DNA Results", "DNA", word(Plain)),
      ("U.S.A. Results", "U.S.A.", word(Acronym)),
      ("\u{24b6}.\u{24b6}.", "\u{24b6}", Other),
      ("vs. Results", "vs.", word(Acronym)),
      ("v. Results", "v.", word(Acronym)),
      ("v Results", "v", word(Acronym)),
      ("v", "v", word(Acronym)),
      ("v-shaped", "v", word(Plain)),
      ("v.example", "v.example", Domain),
      ("V Results", "V", word(Plain)),
      ("V\tResults", "V", word(Plain)),
      ("V", "V", word(Plain)),
      ("V, Results", "V", word(Plain)),
      ("V.example", "V.example", Domain),
      ("vs.", "vs", word(Plain)),
      ("VS. Results", "VS", word(Plain)),
      ("i.e. Results", "i.e.", word(Acronym)),
      ("e.g. Results", "e.g.", word(Acronym)),
      ("i.e.\tResults", "i.e.", word(Acronym)),
      ("i.e.", "i.e.", word(Acronym)),
      ("i.e., Results", "i.e.", word(Acronym)),
      ("i.e.example", "i.e.example", Domain),
      ("21st Results", "21st", word(Ordinal)),
      ("21ST Results", "21ST", word(Plain)),
      ("v2.1 Results", "v2.1", word(Version)),
      ("2.1 Results", "2.1", word(Version)),
      // ("2.\u{663}", "2.\u{663}", word(Version)),
      ("don't.example", "don't", word(Contraction)),
      ("x'123", "x'123", word(Contraction)),
      ("\u{301}\u{e9}2.example", "\u{301}\u{e9}2.example", Domain),
      ("\u{b2}Title", "\u{b2}Title", word(Plain)),
      ("\u{b2} Results", "\u{b2}", Other),
      ("a+b@example.org", "a+b@example.org", Email),
      ("@ab Results", "@ab", Handle),
      ("@ab\u{e9}", "@", Other),
      ("https://\u{e9}.example/path?!", "https://\u{e9}.example/path", Website),
      ("http://a.b.2/path", "http", word(Plain)),
      ("... Results", "...", Other),
    ] {
      let characters: Vec<char> = source.chars().collect();
      let tokens = tokenize_title(&characters, true);
      let token = &tokens[0];
      assert_eq!(token.text(&characters), text, "{source:?}");
      // Word positions are assigned separately; compare only the casing classification here.
      if matches!((token.kind, kind), (TokenKind::Word { .. }, TokenKind::Word { .. })) {
        assert_eq!(token.kind.casing_word_kind(), kind.casing_word_kind(), "{source:?}");
      } else {
        assert_eq!(token.kind, kind, "{source:?}");
      }
    }
    let characters: Vec<_> = "plane-v".chars().collect();
    let tokens = tokenize_title(&characters, true);
    assert_eq!(tokens[2].kind.casing_word_kind(), Some(WordKind::Plain));
    let characters: Vec<_> = "plane-V Results".chars().collect();
    let tokens = tokenize_title(&characters, true);
    assert_eq!(tokens[2].kind.casing_word_kind(), Some(WordKind::Plain));
  }

  #[test]
  /// Recognize versus abbreviations before overlapping entries in the preposition table.
  fn acronyms_precede_prepositions() {
    for (source, expected) in [("v Results", "v"), ("v. Results", "v."), ("vs. Results", "vs.")] {
      let characters: Vec<_> = source.chars().collect();
      let tokens = tokenize_title(&characters, true);
      assert_eq!((tokens[0].text(&characters).as_str(), tokens[0].kind.casing_word_kind()), (expected, Some(WordKind::Acronym)), "{source}");
    }
  }

  #[test]
  /// Verify hyphenated runs return a half-open range that can be sliced or consumed.
  fn hyphenated_runs_return_token_ranges() {
    let characters: Vec<char> = "r-Plane title".chars().collect();
    let tokens = tokenize_title(&characters, false);

    let run = hyphenated_run(&tokens, &characters, 0).unwrap();
    assert_eq!(run, 0..3);
    assert_eq!(run.len(), 3);
    assert!(tokens[run.start].kind.is_word());
    assert_eq!(tokens[run.start + 1].kind, TokenKind::Other);
    assert!(tokens[run.end - 1].kind.is_word());
    assert!(hyphenated_run(&tokens, &characters, 3).is_none());
  }

  #[test]
  /// Classify compound prepositions and distinguish compound positions from segment starts.
  fn compound_positions_and_prepositions() {
    let characters: Vec<_> = "configuration-as-code next: as-built word-built-as!".chars().collect();
    let tokens = tokenize_title(&characters, false);
    let words: Vec<_> = tokens.iter().filter(|token| token.kind.is_word()).map(|token| (token.text(&characters), token.kind)).collect();
    let word = |kind, segment_start, compound_position| TokenKind::Word { kind, segment_start, compound_position };
    assert_eq!(words, vec![
      ("configuration".into(), word(WordKind::Plain, Some(SegmentStart::Title), Some(CompoundPosition::First))),
      ("as".into(), word(WordKind::Preposition { case_as_word: true }, None, Some(CompoundPosition::Inner))),
      ("code".into(), word(WordKind::Plain, None, Some(CompoundPosition::Last))),
      ("next".into(), word(WordKind::Plain, None, None)),
      ("as".into(), word(WordKind::Preposition { case_as_word: true }, Some(SegmentStart::Punctuation(':')), Some(CompoundPosition::First))),
      ("built".into(), word(WordKind::Plain, None, Some(CompoundPosition::Last))),
      ("word".into(), word(WordKind::Plain, None, Some(CompoundPosition::First))),
      ("built".into(), word(WordKind::Plain, None, Some(CompoundPosition::Inner))),
      ("as".into(), word(WordKind::Preposition { case_as_word: true }, None, Some(CompoundPosition::Last))),
    ]);
  }

  #[test]
  /// Verify scalar offsets and pending segment starts around markup and astral characters.
  fn scalar_offsets_markup_and_pending_starts() {
    let characters: Vec<char> = "\u{1f600} <i>Inside</i>: Next. Final".chars().collect();
    let tokens = tokenize_title(&characters, true);
    let words: Vec<_> = tokens.iter().filter(|token| token.kind.is_word()).map(|token| (token.start, token.end, token.kind.casing_word_kind(), token.kind.segment_start())).collect();
    assert_eq!(words, vec![(5, 11, Some(WordKind::Plain), Some(SegmentStart::Title)), (17, 21, Some(WordKind::Plain), Some(SegmentStart::Punctuation(':'))), (23, 28, Some(WordKind::Plain), Some(SegmentStart::Punctuation('.'))),]);
  }

  #[test]
  /// Unambiguous punctuation starts a segment, and quotes do not consume that start.
  fn punctuation_marks_segment_starts() {
    for punctuation in [".", "?", "!", ":"] {
      for separator in ["", " ", "\t", "\n", "\u{a0}", "\u{2003}"] {
        // A period joining two words forms a domain rather than a segment boundary.
        if punctuation == "." && separator.is_empty() {
          continue;
        }
        let source = format!("the{punctuation}{separator}in practice");
        let characters: Vec<_> = source.chars().collect();
        let tokens = tokenize_title(&characters, false);
        let segment_starts: Vec<_> = tokens.iter().filter(|token| token.kind.is_word()).map(|token| token.kind.segment_start()).collect();
        let expected = if separator.is_empty() { None } else { Some(SegmentStart::Punctuation(punctuation.chars().next().unwrap())) };
        assert_eq!(segment_starts, [Some(SegmentStart::Title), expected, None], "{source}");
      }
    }
    for (source, expected) in [
      ("the?\" in practice", None),
      ("the? \"in practice", Some(SegmentStart::Punctuation('?'))),
    ] {
      let characters: Vec<_> = source.chars().collect();
      let tokens = tokenize_title(&characters, false);
      let word_start = tokens.iter().find(|token| token.text(&characters) == "in").unwrap().kind.segment_start();
      assert_eq!(word_start, expected, "{source}");
    }
    let characters: Vec<_> = "https://example.org/a:b after".chars().collect();
    let tokens = tokenize_title(&characters, false);
    assert_eq!(tokens[0].kind, TokenKind::Website);
    assert_eq!(tokens.iter().find(|token| token.text(&characters) == "after").unwrap().kind.segment_start(), None);
    let characters: Vec<_> = "the.in practice".chars().collect();
    let tokens = tokenize_title(&characters, false);
    assert_eq!((tokens[0].text(&characters).as_str(), tokens[0].kind), ("the.in", TokenKind::Domain));
    for source in ["one,in practice", "one, in practice"] {
      let characters: Vec<_> = source.chars().collect();
      let tokens = tokenize_title(&characters, false);
      assert_eq!(tokens.iter().find(|token| token.text(&characters) == "in").unwrap().kind.segment_start(), None, "{source}");
    }
  }

  #[test]
  /// Initial punctuation preserves the title boundary, while a leading number consumes it.
  fn title_boundary_precedes_punctuation_and_is_consumed() {
    let characters: Vec<_> = ": First 2nd. Next".chars().collect();
    let tokens = tokenize_title(&characters, false);
    assert_eq!(tokens.iter().find(|token| token.text(&characters) == "First").unwrap().kind.segment_start(), Some(SegmentStart::Title));
    assert_eq!(tokens.iter().find(|token| token.text(&characters) == "Next").unwrap().kind.segment_start(), Some(SegmentStart::Punctuation('.')));

    let characters: Vec<_> = "2 First".chars().collect();
    let tokens = tokenize_title(&characters, false);
    assert_eq!(tokens.iter().find(|token| token.text(&characters) == "First").unwrap().kind.segment_start(), None);
  }

  #[test]
  /// Example abbreviations do not start a new segment, including before a comma.
  fn example_abbreviations_preserve_segment() {
    for abbreviation in ["i.e.", "e.g.", "I.E.", "E.G.", "q.r.", "Q.r."] {
      for separator in [" ", ", "] {
        let source = format!("examples {abbreviation}{separator}in practice");
        let characters: Vec<_> = source.chars().collect();
        let tokens = tokenize_title(&characters, false);
        assert_eq!(tokens.iter().find(|token| token.text(&characters) == "in").unwrap().kind.segment_start(), None, "{source}");
      }
    }
  }
}
