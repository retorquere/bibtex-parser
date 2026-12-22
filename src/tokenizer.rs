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
  source.strip_prefix('<')?;
  let end = source.find('>')?;
  Some(&source[..end + 1])
}

/// Count leading ASCII digits and return their byte length.
///
/// ASCII digits occupy one byte each, so this count can also be used as a UTF-8 slice offset.
fn ascii_digits(source: &str) -> usize {
  source.bytes().take_while(u8::is_ascii_digit).count()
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

/// Recognize `#` followed by an ASCII letter and any further ASCII alphanumeric characters.
///
/// The boundary check prevents accepting a tag prefix of a longer word.
fn tag(source: &str) -> Option<&str> {
  static TAG: OnceLock<Regex> = OnceLock::new();
  TAG.get_or_init(|| Regex::new(r"^#[A-Za-z][A-Za-z0-9]*\b").expect("tag pattern is valid")).find(source).map(|matched| matched.as_str())
}

/// Recognize a handle with at least two ASCII alphanumeric or hyphen characters, ending alphanumerically.
///
/// The boundary check prevents accepting a handle prefix of a longer word.
fn handle(source: &str) -> Option<&str> {
  static HANDLE: OnceLock<Regex> = OnceLock::new();
  HANDLE
    .get_or_init(|| Regex::new(r"^(?P<handle>@[A-Za-z0-9]{2,})\b").expect("handle pattern is valid"))
    .captures(source)?
    .name("handle")
    .map(|matched| matched.as_str())
}

/// Return the longest Unicode word prefix, or `None` when the first character is not a word character.
///
/// The shared predicate keeps word recognition consistent with token-boundary checks.
fn word_run(source: &str) -> Option<&str> {
  prefix_while(source, is_word_character)
}

/// Read consecutive ASCII uppercase-letter-and-period pairs as a dotted initialism.
///
/// At least two pairs are required to distinguish an initialism from an ordinary abbreviation;
/// the caller separately verifies that the result ends at a word boundary.
fn initialism(source: &str) -> Option<&str> {
  static INITIALISM: OnceLock<Regex> = OnceLock::new();
  INITIALISM
    .get_or_init(|| Regex::new(r"^(?:[A-Z]\.){2,}").expect("initialism pattern is valid"))
    .find(source)
    .map(|matched| matched.as_str())
}

/// Accept a candidate only when it ends at input end or before a non-word character.
///
/// The boundary is checked but not consumed, leaving it available to the next token.
fn bounded<'source>(source: &'source str, text: Option<&'source str>) -> Option<&'source str> {
  let text = text?;
  (!source[text.len()..].chars().next().is_some_and(is_word_character)).then_some(text)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum TokenKind {
  Word,
  Domain,
  Whitespace,
  Number,
  Email,
  Handle,
  Tag,
  Website,
  Markup,
  Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum TokenSubtype {
  Word,
  Preposition,
  Acronym,
  Contraction,
  Ordinal,
}

#[derive(Debug, Clone)]
pub(crate) struct TitleToken {
  pub(crate) start: usize,
  pub(crate) end: usize,
  pub(crate) kind: TokenKind,
  pub(crate) subtype: TokenSubtype,
  pub(crate) shape: String,
  /// This word begins the title or a segment following recognized punctuation.
  pub(crate) segment_start: bool,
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
/// distinguish prepositions, contractions, acronyms, domains, URLs, handles, tags, numbers, and ordinals.
/// Rule order protects these forms from being split by general word recognition. A segment begins
/// at the start of the title or after terminal punctuation followed by whitespace. Word-like tokens
/// consume pending starts.
pub(crate) fn tokenize_title(characters: &[char], recognize_markup: bool) -> Vec<TitleToken> {
  let (mut position, mut segment_start) = (0, true);
  let source: String = characters.iter().collect();
  let mut remaining = source.as_str();
  let mut tokens = Vec::new();
  while position < characters.len() {
    let start = position;
    let (text, kind, subtype) = recognize(remaining, characters, position, recognize_markup);
    // Recognizers slice the UTF-8 source by bytes; tokens expose offsets into `characters`.
    let end = start + text.chars().count();
    remaining = &remaining[text.len()..];

    let token = TitleToken {
      start,
      end,
      kind,
      subtype,
      shape: token_shape(&characters[start..end]),
      segment_start: kind == TokenKind::Word && segment_start,
    };
    let token_text = token.text(characters);
    if kind == TokenKind::Other {
      // These abbreviations introduce examples, not new title segments.
      let abbreviation = characters[start] == '.' && tokens.last().is_some_and(|previous: &TitleToken| {
        previous.end == start && previous.kind == TokenKind::Domain && matches!(previous.text(characters).to_ascii_lowercase().as_str(), "i.e" | "e.g")
      });
      // These punctuation marks start a new segment even when compactly joined to the next word.
      if !abbreviation && token_text.len() == 1 && matches!(characters[start], '.' | '!' | '?' | ':') {
        segment_start = true;
      }
    }
    // Only word-like tokens identify the next phrase's first word; punctuation and spacing can
    // appear between a boundary and that word, so they do not consume the pending state.
    if matches!(kind, TokenKind::Word | TokenKind::Number | TokenKind::Email | TokenKind::Handle | TokenKind::Tag | TokenKind::Domain | TokenKind::Website) {
      segment_start = false;
    }
    tokens.push(token);
    position = end.max(position + 1);
  }

  // A `v` in a hyphenated word is a component, not the versus abbreviation.
  let mut index = 0;
  while index < tokens.len() {
    if let Some(run) = hyphenated_run(&tokens, characters, index) {
      for token in &mut tokens[run.clone()] {
        if token.subtype == TokenSubtype::Acronym && token.text(characters) == "v" {
          token.subtype = TokenSubtype::Word;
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
fn recognize<'source>(source: &'source str, characters: &[char], position: usize, recognize_markup: bool) -> (&'source str, TokenKind, TokenSubtype) {
  use TokenKind as Kind;
  use TokenSubtype as Subtype;

  // Keep markup and layout intact before text-oriented recognizers can absorb their contents.
  if recognize_markup && let Some(text) = markup(source) {
    (text, Kind::Markup, Subtype::Word)
  }
  else if let Some(text) = prefix_while(source, is_case_whitespace) {
    (text, Kind::Whitespace, Subtype::Word)
  }
  // Structured addresses and identifiers must win before general word recognition can split them.
  else if let Some(text) = website(source) {
    (text, Kind::Website, Subtype::Word)
  }
  else if let Some(text) = email(source) {
    (text, Kind::Email, Subtype::Word)
  }
  else if let Some(text) = handle(source) {
    (text, Kind::Handle, Subtype::Word)
  }
  else if let Some(text) = tag(source) {
    (text, Kind::Tag, Subtype::Word)
  }
  else if !inside_markup(characters, position) && let Some(text) = preposition(source) {
    // Inside markup, leave text to ordinary word recognition; elsewhere, identify prepositions
    // before domains and contractions can absorb the same prefix.
    (text, Kind::Word, Subtype::Preposition)
  }
  // Classify letter-based forms before numeric and general-word rules can consume their prefixes.
  else if let Some(text) = acronym(source) {
    (text, Kind::Word, Subtype::Acronym)
  }
  // An ordinal is a specialized form of an integer and must take precedence over the number rule.
  else if let Some(text) = ordinal(source) {
    (text, Kind::Word, Subtype::Ordinal)
  }
  // Keep numeric runs separate from words, which may also contain digits.
  else if let Some(text) = number(source) {
    (text, Kind::Number, Subtype::Word)
  }
  else if let Some(token) = word(source) {
    token
  }
  else {
    // Keep an ellipsis together; otherwise consume one scalar so every iteration advances.
    let end = if source.starts_with("...") { 3 } else { characters[position].len_utf8() };
    (&source[..end], Kind::Other, Subtype::Word)
  }
}

/// Recognize a Unicode word containing a letter, optionally followed by a contraction or domain.
///
/// Requiring a letter rejects runs made only of digits or marks. Domain labels must also contain a
/// letter, and a domain keeps the subtype of its initial word.
fn word(source: &str) -> Option<(&str, TokenKind, TokenSubtype)> {
  let text = word_run(source)?;
  if !text.chars().any(is_unicode_letter) {
    return None;
  }
  let mut end = text.len();
  let mut subtype = TokenSubtype::Word;
  if let Some(quote @ ('\'' | '\u{2019}')) = source[end..].chars().next()
    && let Some(contraction) = word_run(&source[end + quote.len_utf8()..])
  {
    // Treat any following word run as the contraction suffix, including a numeric-only suffix.
    end += quote.len_utf8() + contraction.len();
    subtype = TokenSubtype::Contraction;
  }
  let mut kind = TokenKind::Word;
  while let Some(suffix) = source[end..].strip_prefix('.')
    && let Some(label) = word_run(suffix)
    && label.chars().any(is_unicode_letter)
  {
    end += 1 + label.len();
    kind = TokenKind::Domain;
  }
  Some((&source[..end], kind, subtype))
}

/// Determine whether the scalar offset is inside an HTML-style markup element.
///
/// Only complete tags before `start` affect depth. Closing tags decrement it, declarations
/// beginning with `!` are ignored, and other opening tags increment it. This small scan is used to
/// avoid classifying markup contents as prepositions; it is not intended to validate HTML.
fn inside_markup(characters: &[char], start: usize) -> bool {
  let (mut position, mut depth) = (0, 0usize);
  while position < start {
    if characters[position] == '<'
      && let Some(relative_end) = characters[position..start].iter().position(|character| *character == '>')
    {
      let end = position + relative_end;
      if characters.get(position + 1) == Some(&'/') {
        depth = depth.saturating_sub(1);
      }
      else if characters.get(position + 1) != Some(&'!') {
        depth += 1;
      }
      position = end + 1;
      continue;
    }
    position += 1;
  }
  depth > 0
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
  if tokens.get(start)?.kind != TokenKind::Word {
    return None;
  }
  let mut end = start;
  while end + 2 < tokens.len() && tokens[end + 1].kind == TokenKind::Other && matches!(token_text(&tokens[end + 1], characters).as_str(), "-" | "\u{2013}") && tokens[end + 2].kind == TokenKind::Word {
    end += 2;
  }
  // Reject a prefix when another word or supported dash could continue the same compound.
  let boundary = end + 1 == tokens.len() || (tokens[end + 1].kind != TokenKind::Word && !(tokens[end + 1].kind == TokenKind::Other && matches!(token_text(&tokens[end + 1], characters).as_str(), "-" | "\u{2013}")));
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
    shape.push(if is_unicode_number(*character) {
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

/// Match the longest English preposition or multiword preposition at the current position.
///
/// Checking every candidate allows a shorter valid phrase to match when a longer phrase fails its
/// word boundary.
fn preposition(source: &str) -> Option<&str> {
  // The candidate table contains words, so non-letter starts cannot match any entry.
  if !source.chars().next()?.is_alphabetic() {
    return None;
  }
  PREPOSITIONS.iter().filter_map(|preposition| match_preposition(source, preposition)).max_by_key(|text| text.len())
}

/// Match a preposition without regard to case, allowing supported whitespace between its words.
///
/// Require a word boundary after the phrase so a preposition is not taken from the start of a
/// longer word.
fn match_preposition<'source>(source: &'source str, preposition: &str) -> Option<&'source str> {
  let mut remaining = source;
  for expected in preposition.chars() {
    if expected == ' ' {
      // Require a separator between phrase words and consume all supported spacing there.
      let rest = remaining.trim_start_matches(is_case_whitespace);
      if rest.len() == remaining.len() {
        return None;
      }
      remaining = rest;
    }
    else {
      let actual = remaining.chars().next()?;
      if !actual.eq_ignore_ascii_case(&expected) {
        // A partial phrase is not a match; the caller can try another candidate instead.
        return None;
      }
      remaining = &remaining[actual.len_utf8()..];
    }
  }
  // Accept only if the next character is not part of a word; leave that boundary unconsumed.
  (!remaining.chars().next().is_some_and(is_word_character)).then_some(&source[..source.len() - remaining.len()])
}

/// Recognize dotted initialisms and lowercase versus abbreviations.
///
/// Dotted `v.` and `vs.` require following whitespace; standalone `v` may end at any word
/// boundary. Uppercase aliases and a terminal `vs.` follow ordinary word and punctuation rules.
fn acronym(source: &str) -> Option<&str> {
  for abbreviation in ["vs.", "v."] {
    if let Some(remainder) = source.strip_prefix(abbreviation)
      && remainder.chars().next().is_some_and(is_case_whitespace)
    {
      return Some(&source[..abbreviation.len()]);
    }
  }
  if source.starts_with('v') && word(source).is_some_and(|(text, kind, _)| text == "v" && kind == TokenKind::Word) {
    return Some(&source[..1]);
  }
  bounded(source, initialism(source))
}

/// Recognize an ASCII integer or dotted version at a word boundary.
///
/// Letter-started forms such as `v2` are left to word recognition. A following Unicode numeric
/// character rejects the candidate rather than allowing a misleading ASCII-only prefix.
fn number(source: &str) -> Option<&str> {
  let mut end = ascii_digits(source);
  if end == 0 {
    return None;
  }
  while let Some(suffix) = source[end..].strip_prefix('.') {
    let digits = ascii_digits(suffix);
    if digits == 0 {
      // Leave a trailing period as punctuation; a Unicode numeric after it is rejected below.
      break;
    }
    end += 1 + digits;
  }
  let text = bounded(source, Some(&source[..end]))?;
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
  is_unicode_letter(character) || is_unicode_number(character) || is_unicode_mark(character) || matches!(character, '\u{00ad}' | '\u{2060}')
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

/// Return whether a character belongs to any Unicode number category.
fn is_unicode_number(character: char) -> bool {
  category_flags(character) & CATEGORY_NUMBER != 0
}

/// Return whether a character is a nonspacing, spacing, or enclosing mark.
fn is_unicode_mark(character: char) -> bool {
  category_flags(character) & CATEGORY_MARK != 0
}

/// Identify whitespace characters treated as token separators by this tokenizer.
pub(crate) fn is_case_whitespace(character: char) -> bool {
  matches!(character, ' ' | '\t' | '\n' | '\r' | '\u{00a0}')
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

  /// Preserve custom boundaries and restrict dotted initialisms to ASCII uppercase letters.
  #[test]
  fn anchored_regex_recognizers_keep_boundaries() {
    assert_eq!(ordinal("21st"), Some("21st"));
    assert_eq!(ordinal("21stPlace"), None);
    assert_eq!(ordinal("21st_"), None);
    assert_eq!(tag("#ab"), Some("#ab"));
    assert_eq!(tag("#abé"), None);
    assert_eq!(tag("#ab_"), None);
    assert_eq!(handle("@ab"), Some("@ab"));
    assert_eq!(handle("@a"), None);
    assert_eq!(handle("@abé"), None);
    assert_eq!(handle("@ab_"), None);
    assert_eq!(handle("@ab-"), None);
    assert_eq!(handle("@ab-!"), None);
    assert_eq!(handle("@ab-x"), Some("@ab-x"));
    assert_eq!(initialism("U.S.A."), Some("U.S.A."));
    assert_eq!(initialism("Ω.Σ."), None);
    assert_eq!(initialism("Ⓐ.Ⓐ."), None);
    assert_eq!(initialism("A."), None);
  }

  #[test]
  /// Verify token-rule priority, boundary rejection, and handling of Unicode edge cases.
  fn recognition_priority_and_boundaries() {
    use TokenKind::*;
    use TokenSubtype as Subtype;

    for (source, text, kind, subtype) in [
      ("according\tto Results", "according\tto", Word, Subtype::Preposition),
      ("as long asx", "as", Word, Subtype::Preposition),
      ("of", "of", Word, Subtype::Preposition),
      ("a-Plane", "a", Word, Subtype::Preposition),
      ("in, cells", "in", Word, Subtype::Preposition),
      ("inside.example", "inside", Word, Subtype::Preposition),
      ("and's", "and", Word, Subtype::Preposition),
      ("DNA Results", "DNA", Word, Subtype::Word),
      ("U.S.A. Results", "U.S.A.", Word, Subtype::Acronym),
      ("\u{24b6}.\u{24b6}.", "\u{24b6}", Other, Subtype::Word),
      ("vs. Results", "vs.", Word, Subtype::Acronym),
      ("v. Results", "v.", Word, Subtype::Acronym),
      ("v Results", "v", Word, Subtype::Acronym),
      ("v", "v", Word, Subtype::Acronym),
      ("v-shaped", "v", Word, Subtype::Word),
      ("v.example", "v.example", Domain, Subtype::Word),
      ("V Results", "V", Word, Subtype::Word),
      ("vs.", "vs", Word, Subtype::Word),
      ("VS. Results", "VS", Word, Subtype::Word),
      ("i.e. Results", "i.e", Domain, Subtype::Word),
      ("e.g. Results", "e.g", Domain, Subtype::Word),
      ("i.e.\tResults", "i.e", Domain, Subtype::Word),
      ("i.e.", "i.e", Domain, Subtype::Word),
      ("i.e., Results", "i.e", Domain, Subtype::Word),
      ("i.e.example", "i.e.example", Domain, Subtype::Word),
      ("21st Results", "21st", Word, Subtype::Ordinal),
      ("21ST Results", "21ST", Word, Subtype::Word),
      ("v2.1 Results", "v2", Word, Subtype::Word),
      ("2.1 Results", "2.1", Number, Subtype::Word),
      ("2.\u{663}", "2", Other, Subtype::Word),
      ("don't.example", "don't.example", Domain, Subtype::Contraction),
      ("x'123", "x'123", Word, Subtype::Contraction),
      ("\u{301}\u{e9}2.example", "\u{301}\u{e9}2.example", Domain, Subtype::Word),
      ("\u{b2}Title", "\u{b2}Title", Word, Subtype::Word),
      ("\u{b2} Results", "\u{b2}", Other, Subtype::Word),
      ("a+b@example.org", "a+b@example.org", Email, Subtype::Word),
      ("@ab Results", "@ab", Handle, Subtype::Word),
      ("@ab\u{e9}", "@", Other, Subtype::Word),
      ("https://\u{e9}.example/path?!", "https://\u{e9}.example/path", Website, Subtype::Word),
      ("http://a.b.2/path", "http", Word, Subtype::Word),
      ("... Results", "...", Other, Subtype::Word),
    ] {
      let characters: Vec<char> = source.chars().collect();
      let tokens = tokenize_title(&characters, true);
      let token = &tokens[0];
      assert_eq!((token.text(&characters), token.kind, token.subtype), (text.to_owned(), kind, subtype), "{source:?}",);
    }
    let characters: Vec<_> = "plane-v".chars().collect();
    let tokens = tokenize_title(&characters, true);
    assert_eq!(tokens[2].subtype, Subtype::Word);
  }

  #[test]
  /// Verify hyphenated runs return a half-open range that can be sliced or consumed.
  fn hyphenated_runs_return_token_ranges() {
    let characters: Vec<char> = "r-Plane title".chars().collect();
    let tokens = tokenize_title(&characters, false);

    let run = hyphenated_run(&tokens, &characters, 0).unwrap();
    assert_eq!(run, 0..3);
    assert_eq!(run.len(), 3);
    assert_eq!(tokens[run].iter().map(|token| token.kind).collect::<Vec<_>>(), vec![TokenKind::Word, TokenKind::Other, TokenKind::Word]);
    assert!(hyphenated_run(&tokens, &characters, 3).is_none());
  }

  #[test]
  /// Verify scalar offsets and pending segment starts around markup and astral characters.
  fn scalar_offsets_markup_and_pending_starts() {
    let characters: Vec<char> = "\u{1f600} <i>Inside</i>: Next. Final".chars().collect();
    let tokens = tokenize_title(&characters, true);
    let words: Vec<_> = tokens.iter().filter(|token| token.kind == TokenKind::Word).map(|token| (token.start, token.end, token.subtype, token.segment_start)).collect();
    assert_eq!(words, vec![(5, 11, TokenSubtype::Word, true), (17, 21, TokenSubtype::Word, true), (23, 28, TokenSubtype::Word, true),]);
  }

  #[test]
  /// Punctuation starts a segment with or without whitespace, and quotes do not consume that start.
  fn punctuation_marks_segment_starts() {
    for punctuation in [".", "?", "!", ":"] {
      for separator in ["", " ", "\t", "\n", "\u{a0}", "\u{2003}"] {
        let source = format!("the{punctuation}{separator}in practice");
        let characters: Vec<_> = source.chars().collect();
        let tokens = tokenize_title(&characters, false);
        let segment_starts: Vec<_> = tokens.iter().filter(|token| token.kind == TokenKind::Word).map(|token| token.segment_start).collect();
        assert_eq!(segment_starts, [true, true, false], "{source}");
      }
    }
    for source in ["the?\" in practice", "the? \"in practice"] {
      let characters: Vec<_> = source.chars().collect();
      let tokens = tokenize_title(&characters, false);
      let word_start = tokens.iter().find(|token| token.text(&characters) == "in").unwrap().segment_start;
      assert!(word_start, "{source}");
    }
    let characters: Vec<_> = "https://example.org/a:b after".chars().collect();
    let tokens = tokenize_title(&characters, false);
    assert_eq!(tokens[0].kind, TokenKind::Website);
    assert!(!tokens.iter().find(|token| token.text(&characters) == "after").unwrap().segment_start);
    for source in ["one,in practice", "one, in practice"] {
      let characters: Vec<_> = source.chars().collect();
      let tokens = tokenize_title(&characters, false);
      assert!(!tokens.iter().find(|token| token.text(&characters) == "in").unwrap().segment_start, "{source}");
    }
  }

  #[test]
  /// Example abbreviations do not start a new segment, including before a comma.
  fn example_abbreviations_preserve_segment() {
    for abbreviation in ["i.e.", "e.g.", "I.E.", "E.G."] {
      for separator in [" ", ", "] {
        let source = format!("examples {abbreviation}{separator}in practice");
        let characters: Vec<_> = source.chars().collect();
        let tokens = tokenize_title(&characters, false);
        assert!(!tokens.iter().find(|token| token.text(&characters) == "in").unwrap().segment_start, "{source}");
      }
    }
  }
}
