//! Split title text into tokens for sentence and title casing.
//!
//! Tokens keep the input spelling and use Unicode scalar positions. Recognizers match from the
//! current position; the first matching rule wins so a general word rule does not split a special
//! form such as an email address or version.

use crate::prepositions::match_preposition;
use unicode_general_category::{GeneralCategory, get_general_category};

/// Return the longest nonempty prefix of `source` that passes `predicate`.
///
/// Return `None` if the first character fails the test. The returned slice ends at a UTF-8
/// character boundary.
fn prefix_while(source: &str, mut predicate: impl FnMut(char) -> bool) -> Option<&str> {
  let end = source.find(|character| !predicate(character)).unwrap_or(source.len());
  (end > 0).then_some(&source[..end])
}

/// Return a markup prefix from `<` through the first `>`, if one is complete.
///
/// A missing `>` returns `None`, so ordinary token rules can handle the input.
fn markup(source: &str) -> Option<&str> {
  source.strip_prefix('<')?;
  let end = source.find('>')? + 1;
  Some(&source[..end])
}

/// Return a version prefix such as `v2.1` or `2.1`, if it ends at a word boundary.
///
/// The suffix must contain at least one dot and digits on both sides. A longer word does not match.
fn version(source: &str) -> Option<&str> {
  let mut end = usize::from(source.starts_with('v'));
  end += prefix_while(&source[end..], |c| c.is_ascii_digit())?.len();
  let mut best = None;
  while source[end..].starts_with('.') {
    let Some(digits) = prefix_while(&source[end + 1..], |c| c.is_ascii_digit()) else { break };
    end += 1 + digits.len();
    let suffix_len = prefix_while(&source[end..], |c| c.is_ascii_lowercase()).map_or(0, str::len);
    end += suffix_len;
    if source[end..].chars().next().is_none_or(|c| !is_boundary_word_character(c)) {
      best = Some(&source[..end]);
    }
    // A letter suffix ends the version; a later dot cannot resume its numeric components.
    if suffix_len != 0 {
      break;
    }
  }
  // An earlier component may remain valid when a later one runs into a word character.
  best
}

/// Return an ASCII integer and lowercase ordinal suffix, if the suffix ends at a word boundary.
///
/// For example, `21st` matches but `21stPlace` does not.
fn ordinal(source: &str) -> Option<&str> {
  let digits = prefix_while(source, |c| c.is_ascii_digit())?;
  let rest = &source[digits.len()..];
  let suffix = ["st", "nd", "rd", "th"].into_iter().find(|suffix| rest.starts_with(suffix))?;
  let end = digits.len() + suffix.len();
  source[end..].chars().next().is_none_or(|c| !is_boundary_word_character(c)).then_some(&source[..end])
}

/// Return an ASCII hashtag such as `#abc` when it ends before a separator or input end.
///
/// The tag must start with an ASCII letter. Underscores count as separators.
fn hashtag(source: &str) -> Option<&str> {
  let rest = source.strip_prefix('#')?;
  if !rest.chars().next()?.is_ascii_alphabetic() {
    return None;
  }
  let end = 1 + prefix_while(rest, |c| c.is_ascii_alphanumeric())?.len();
  source[end..].chars().next().is_none_or(|c| !is_word_character(c)).then_some(&source[..end])
}

/// Return an ASCII handle with at least two alphanumeric characters and a valid ending.
///
/// Internal hyphens are allowed, but a hyphen cannot be the last character. A handle that is only
/// the prefix of a longer word does not match.
fn handle(source: &str) -> Option<&str> {
  let rest = source.strip_prefix('@')?;
  if !rest.chars().next()?.is_ascii_alphanumeric() {
    return None;
  }
  let candidate = prefix_while(rest, |c| c.is_ascii_alphanumeric() || c == '-')?;
  // A trailing hyphen rejects the entire handle, rather than accepting an earlier prefix.
  if candidate.len() < 2 || !candidate.as_bytes().last()?.is_ascii_alphanumeric() {
    return None;
  }
  let end = 1 + candidate.len();
  source[end..].chars().next().is_none_or(|c| !is_boundary_word_character(c) && !is_word_character(c) && c != '-').then_some(&source[..end])
}

/// Return a dotted initialism of at least two ASCII letters, if its end is clear.
///
/// The initialism must be followed by a non-word character or input end. This prevents a prefix
/// such as `U.S.A.` in `U.S.A.word` from matching.
fn initialism(source: &str) -> Option<&str> {
  let bytes = source.as_bytes();
  let mut end = 0;
  while end + 1 < bytes.len() && bytes[end].is_ascii_alphabetic() && bytes[end + 1] == b'.' {
    end += 2;
  }
  // Unlike handles, word joiners are allowed after an initialism.
  (end >= 4 && source[end..].chars().next().is_none_or(|c| !is_boundary_word_character(c) && category_flags(c) & CATEGORY_NUMBER == 0 && c != '\u{00ad}')).then_some(&source[..end])
}

/// A word's position in a hyphenated compound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompoundPosition {
  /// The first word.
  First,
  /// A word between the first and last.
  Inner,
  /// The last word.
  Last,
}

/// A word category used by casing rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WordKind {
  Plain,
  /// Whether normal word rules apply outside an inner compound position.
  Preposition {
    case_as_word: bool,
  },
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

/// The start of the title or of a new punctuation-led segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize))]
#[cfg_attr(target_arch = "wasm32", serde(tag = "type", content = "punctuation", rename_all = "camelCase"))]
pub(crate) enum SegmentStart {
  Title,
  Punctuation(char),
}

/// A token category, with extra casing data for words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokenKind {
  Word {
    /// Word category used by casing.
    kind: WordKind,
    /// Title or punctuation boundary before this word, if any.
    segment_start: Option<SegmentStart>,
    /// Position in a hyphenated compound, or `None` if it is not in one.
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
  /// Create a word token with no segment or compound position assigned yet.
  fn word(kind: WordKind) -> Self {
    Self::Word { kind, segment_start: None, compound_position: None }
  }

  /// Return whether this token is a word, including specialized word types.
  pub(crate) fn is_word(self) -> bool {
    matches!(self, Self::Word { .. })
  }

  /// Return this word's segment boundary, or `None` for other tokens.
  pub(crate) fn segment_start(self) -> Option<SegmentStart> {
    match self {
      Self::Word { segment_start, .. } => segment_start,
      _ => None,
    }
  }

  /// Return this token's classification for sentence casing and normal title casing.
  ///
  /// A preposition marked `case_as_word` is returned as `Plain`. Other token kinds return `None`.
  pub(crate) fn casing_word_kind(self) -> Option<WordKind> {
    match self {
      Self::Word { kind: WordKind::Preposition { case_as_word: true }, .. } => Some(WordKind::Plain),
      Self::Word { kind, .. } => Some(kind),
      _ => None,
    }
  }

  /// Return the JavaScript category name without Rust-only word details.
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
  /// Start position in Unicode scalar values, inclusive.
  pub(crate) start: usize,
  /// End position in Unicode scalar values, exclusive.
  pub(crate) end: usize,
  /// Category and casing information.
  pub(crate) kind: TokenKind,
  /// A pattern that marks the token's letters and numbers by case and type.
  pub(crate) shape: String,
}

impl TitleToken {
  /// Copy this token's original text from `characters`.
  ///
  /// The token's half-open scalar range must fit within the slice.
  pub(crate) fn text(&self, characters: &[char]) -> String {
    characters[self.start..self.end].iter().collect()
  }

  /// Count this token's UTF-16 code units.
  ///
  /// The token's half-open scalar range must fit within the slice.
  pub(crate) fn text_len(&self, characters: &[char]) -> usize {
    characters[self.start..self.end].iter().map(|character| character.len_utf16()).sum()
  }
}

/// Split title text into ordered tokens and mark word boundaries.
///
/// `characters` supplies the source as Unicode scalar values. If `recognize_markup` is true, each
/// complete `<...>` span becomes one markup token. Other tokens preserve source spelling and
/// separate whitespace, punctuation, words, and recognized addresses or numbers.
///
/// Words record the title start or a punctuation boundary followed by whitespace. A second pass
/// marks words in complete hyphenated compounds. This function always returns tokens; unmatched
/// characters become `Other` tokens.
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
    let token = TitleToken {
      start,
      end,
      kind,
      shape: token_shape(&characters[start..end]),
    };
    let token_text = token.text(characters);
    if kind == TokenKind::Other {
      let followed_by_whitespace = characters.get(end).is_some_and(|character| character.is_whitespace());
      // Only a separating whitespace character makes this punctuation a segment boundary.
      if token_text.len() == 1 && matches!(characters[start], '.' | '!' | '?' | ':') && followed_by_whitespace && segment_start != Some(SegmentStart::Title) {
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

/// Return the first token match at the start of `source`.
///
/// `position` selects the matching scalar in `characters`; `source` is its UTF-8 suffix. If no rule
/// matches, consume one scalar, except that `...` is kept together.
fn recognize<'source>(source: &'source str, characters: &[char], position: usize, recognize_markup: bool) -> (&'source str, TokenKind) {
  use TokenKind as Kind;

  // Keep markup and layout intact before text-oriented recognizers can absorb their contents.
  if recognize_markup && let Some(text) = markup(source) {
    (text, Kind::Markup)
  } else if let Some(text) = prefix_while(source, is_case_whitespace) {
    (text, Kind::Whitespace)
  }
  // Structured addresses and identifiers must win before general word recognition can split them.
  else if let Some(text) = website(source) {
    (text, Kind::Website)
  } else if let Some(text) = email(source) {
    (text, Kind::Email)
  } else if let Some(text) = handle(source) {
    (text, Kind::Handle)
  } else if let Some(text) = hashtag(source) {
    (text, Kind::Hashtag)
  }
  // Versus abbreviations and initialisms take precedence over overlapping prepositions.
  else if let Some(text) = acronym(source) {
    (text, Kind::word(WordKind::Acronym))
  } else if let Some(text) = preposition(source) {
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
  } else if let Some(token) = word(source) {
    token
  } else {
    // Keep an ellipsis together; otherwise consume one scalar so every iteration advances.
    let end = if source.starts_with("...") { 3 } else { characters[position].len_utf8() };
    (&source[..end], Kind::Other)
  }
}

/// Return a Unicode word, contraction, or dotted domain prefix from `source`.
///
/// The base word and each domain label need a letter. A contraction suffix may contain only
/// numbers. If a contraction is present, the match ends after it, even when a dot follows.
fn word(source: &str) -> Option<(&str, TokenKind)> {
  let base = prefix_while(source, is_word_character)?;
  if !base.chars().any(is_unicode_letter) {
    return None;
  }
  let mut end = base.len();
  // Contractions take precedence over domains and return before any following domain label.
  if let Some(apostrophe) = source[end..].chars().next().filter(|c| matches!(c, '\'' | '\u{2019}'))
    && let Some(suffix) = prefix_while(&source[end + apostrophe.len_utf8()..], is_word_character)
  {
    end += apostrophe.len_utf8() + suffix.len();
    return Some((&source[..end], TokenKind::word(WordKind::Contraction)));
  }
  let mut domain = false;
  while source[end..].starts_with('.') {
    let Some(label) = prefix_while(&source[end + 1..], is_word_character) else { break };
    // A numeric-only label is not part of a domain, even if a later label has a letter.
    if !label.chars().any(is_unicode_letter) {
      break;
    }
    end += 1 + label.len();
    domain = true;
  }
  Some((&source[..end], if domain { TokenKind::Domain } else { TokenKind::word(WordKind::Plain) }))
}

/// Return the token range for a complete hyphenated run starting at `start`.
///
/// `tokens` must be in source order. `characters` supplies the original separator text. Only a
/// hyphen or en dash joins word tokens; a run is rejected if another word or dash continues it.
/// The returned range is half-open and can be used to select the run directly.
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

/// Describe the case pattern of `characters` with marker letters.
///
/// Numbers become `d`, uppercase and titlecase letters become `X`, and lowercase-like letters
/// become `x`. Other characters remain unchanged.
fn token_shape(characters: &[char]) -> String {
  let mut shape = String::new();
  for character in characters {
    let category = category_flags(*character);
    shape.push(if category & CATEGORY_NUMBER != 0 {
      'd'
    } else if character.to_lowercase().eq(character.to_uppercase()) {
      *character
    } else if category & CATEGORY_UPPER_OR_TITLE != 0 {
      'X'
    } else if category & CATEGORY_LOWER_MODIFIER_OR_OTHER != 0 {
      'x'
    } else {
      *character
    });
  }
  shape
}

/// Return the original text covered by `token`'s half-open scalar range.
pub(crate) fn token_text(token: &TitleToken, characters: &[char]) -> String {
  token.text(characters)
}

/// Return the longest preposition at the start of `source`, without its delimiter.
///
/// Return `None` when no preposition begins here.
fn preposition(source: &str) -> Option<&str> {
  match_preposition(source)
}

/// Return a recognized dotted initialism or lowercase versus abbreviation.
///
/// `v.` and `vs.` require whitespace after the period. A standalone lowercase `v` may end at any
/// word boundary. Other forms follow the ordinary word rules.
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

/// Return an ASCII integer or dotted number at a word boundary.
///
/// Reject a candidate if a dot is followed by a Unicode number, rather than returning an ASCII
/// prefix. Letter-started forms such as `v2` are not numbers here.
fn number(source: &str) -> Option<&str> {
  let mut end = prefix_while(source, |c| c.is_ascii_digit())?.len();
  let mut best = None;
  loop {
    if source[end..].chars().next().is_none_or(|c| !is_boundary_word_character(c)) {
      best = Some(end);
    }
    let Some(rest) = source[end..].strip_prefix('.') else { break };
    let Some(digits) = prefix_while(rest, |c| c.is_ascii_digit()) else { break };
    end += 1 + digits.len();
  }
  // A later dotted component may fail its boundary, leaving an earlier component as the match.
  let end = best?;
  if let Some(remainder) = source[end..].strip_prefix('.')
    && remainder.chars().next().is_some_and(char::is_numeric)
  {
    // Reject the whole candidate instead of splitting off an ASCII prefix of a Unicode number.
    return None;
  }
  Some(&source[..end])
}

/// Return a complete ASCII email candidate at the start of `source`.
///
/// The candidate must have a nonempty local part and a dotted host. Malformed suffixes make the
/// whole candidate fail instead of returning a valid-looking prefix.
fn email(source: &str) -> Option<&str> {
  if !source.chars().next()?.is_ascii_alphanumeric() {
    return None;
  }
  // Validate the maximal candidate so malformed suffixes cannot leave a valid-looking email prefix.
  let candidate = prefix_while(source, |character| character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '%' | '+' | '-' | '@'))?;
  let (local, host) = candidate.split_once('@')?;
  (local.chars().all(|character| character.is_ascii_alphanumeric() || "._%+-".contains(character)) && host.contains('.') && host.chars().all(|character| character.is_ascii_alphanumeric() || ".-".contains(character)) && !host.starts_with('.') && !host.ends_with('.')).then_some(candidate)
}

/// Return whether `character` can continue a word.
///
/// Unicode letters, numbers, combining marks, soft hyphens, and word joiners count as word
/// characters.
fn is_word_character(character: char) -> bool {
  let categories = category_flags(character);
  categories & (CATEGORY_LETTER | CATEGORY_NUMBER | CATEGORY_MARK) != 0 || matches!(character, '\u{00ad}' | '\u{2060}')
}

/// Return whether a scalar is a Unicode word-boundary character.
///
/// This includes alphabetic characters, marks, decimal digits, connector punctuation, and join
/// controls; unlike title-word characters, it excludes other numbers and the two format marks.
fn is_boundary_word_character(character: char) -> bool {
  character.is_alphabetic() || category_flags(character) & CATEGORY_MARK != 0 || matches!(get_general_category(character), GeneralCategory::DecimalNumber | GeneralCategory::ConnectorPunctuation) || matches!(character, '\u{200c}' | '\u{200d}')
}

const CATEGORY_LETTER: u8 = 1;
const CATEGORY_NUMBER: u8 = 2;
const CATEGORY_MARK: u8 = 4;
const CATEGORY_UPPER_OR_TITLE: u8 = 8;
const CATEGORY_LOWER_MODIFIER_OR_OTHER: u8 = 16;

/// Return bit flags for `character`'s Unicode category and case.
///
/// The flags are shared by word-boundary checks and casing-shape generation.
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

/// Return whether `character` is in a Unicode letter category.
fn is_unicode_letter(character: char) -> bool {
  category_flags(character) & CATEGORY_LETTER != 0
}

/// Return whether `character` is whitespace used to separate tokens or define casing boundaries.
pub(crate) fn is_case_whitespace(character: char) -> bool {
  matches!(character, ' ' | '\t' | '\n' | '\u{00a0}')
}

/// Return whether `character` belongs to a Unicode punctuation category.
pub(crate) fn is_punctuation(character: char) -> bool {
  matches!(
    get_general_category(character),
    GeneralCategory::ConnectorPunctuation | GeneralCategory::DashPunctuation | GeneralCategory::OpenPunctuation | GeneralCategory::ClosePunctuation | GeneralCategory::InitialPunctuation | GeneralCategory::FinalPunctuation | GeneralCategory::OtherPunctuation
  )
}

/// Return a URL prefix with a dotted host whose labels each contain a Unicode letter.
///
/// Only lowercase `http://` and `https://` are accepted. The URL ends at whitespace, and trailing
/// `.`, `!`, or `?` characters are left for separate tokens. Malformed hosts return `None`.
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

  /// Check that prefix recognizers stop only at valid boundaries.
  #[test]
  fn anchored_recognizers_keep_boundaries() {
    assert_eq!(ordinal("21st"), Some("21st"));
    assert_eq!(ordinal("21stPlace"), None);
    assert_eq!(ordinal("21st_"), None);
    assert_eq!(version("v0.0"), Some("v0.0"));
    assert_eq!(hashtag("#ab"), Some("#ab"));
    assert_eq!(hashtag("#e_f"), Some("#e"));
    assert_eq!(hashtag("#ab\u{00e9}"), None);
    assert_eq!(hashtag("#ab_"), Some("#ab"));
    assert_eq!(handle("@ab"), Some("@ab"));
    assert_eq!(handle("@a"), None);
    assert_eq!(handle("@ab\u{00e9}"), None);
    assert_eq!(handle("@ab_"), None);
    assert_eq!(handle("@ab-"), None);
    assert_eq!(handle("@ab-!"), None);
    assert_eq!(handle("@ab-x"), Some("@ab-x"));
  }

  /// Check preposition boundaries and confirm that longer phrases win.
  #[test]
  fn preposition_handles_phrases_and_boundaries() {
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
      ("IN\u{00e9}muri", None),
      ("in\u{0301}", None),
      ("in\u{2060}", None),
      ("in_", None),
      ("or: results", Some("or")),
      ("OR:\u{00a0}results", Some("OR")),
      ("or:results", None),
      ("or:", None),
      ("next: results", None),
      ("vis-\u{00e0}-vis ", Some("vis-\u{00e0}-vis")),
      ("VIS-\u{00c0}-VIS ", None),
    ] {
      assert_eq!(preposition(source), expected, "{source:?}");
    }
  }

  /// Check that initialisms and numbers do not stop inside a word.
  #[test]
  fn initialism_and_number_enforce_boundaries() {
    assert_eq!(initialism("U.S.A."), Some("U.S.A."));
    assert_eq!(initialism("q.r."), Some("q.r."));
    assert_eq!(initialism("Q.r. example"), Some("Q.r."));
    assert_eq!(initialism("q.r.example"), None);
    assert_eq!(initialism("\u{03a9}.\u{03a3}."), None);
    assert_eq!(initialism("\u{24b6}.\u{24b6}."), None);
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
  fn markup_matches_complete_tags_only() {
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
  fn word_matches_unicode_components() {
    let word_text = "\u{0301}2\u{00ad}\u{2060}\u{00e9}";
    assert_eq!(word(&format!("{word_text}!")), Some((word_text, TokenKind::word(WordKind::Plain))));
    assert_eq!(word("12\u{0301}"), None);
    assert_eq!(word("x'123"), Some(("x'123", TokenKind::word(WordKind::Contraction))));
    assert_eq!(word("don't.example"), Some(("don't", TokenKind::word(WordKind::Contraction))));
    assert_eq!(word("\u{03b1}.\u{4f8b}"), Some(("\u{03b1}.\u{4f8b}", TokenKind::Domain)));
  }

  /// Preserve distinct boundary classes, dotted-component fallback, and UTF-8 token offsets.
  #[test]
  fn scanned_recognizers_cover_boundaries_and_fallbacks() {
    assert_eq!(version("v1.2.3A"), Some("v1.2"));
    assert_eq!(version("1.2a.3"), Some("1.2a"));
    assert_eq!(version("1.2\u{200d}"), None);
    assert_eq!(version("1.2\u{00ad}"), Some("1.2"));
    assert_eq!(number("1.2A"), None);
    assert_eq!(number("12\u{00b2}"), Some("12"));
    assert_eq!(number("12\u{200c}"), None);
    assert_eq!(ordinal("1st\u{203f}"), None);
    assert_eq!(ordinal("1st\u{2060}"), Some("1st"));
    assert_eq!(hashtag("#a\u{203f}"), Some("#a"));
    assert_eq!(hashtag("#a\u{0301}"), None);
    assert_eq!(handle("@ab\u{203f}"), None);
    assert_eq!(handle("@ab\u{00b2}"), None);
    assert_eq!(initialism("A.B.\u{2060}"), Some("A.B."));
    assert_eq!(initialism("A.B.\u{200c}"), None);
    assert_eq!(initialism("A.B.\u{00b2}"), None);
    assert_eq!(word("\u{00e9}.12.\u{03b1}"), Some(("\u{00e9}", TokenKind::word(WordKind::Plain))));
    assert_eq!(word("\u{00e9}\u{2019}\u{0301}.x"), Some(("\u{00e9}\u{2019}\u{0301}", TokenKind::word(WordKind::Contraction))));

    let characters: Vec<_> = "\u{1f600} \u{00e9}\u{2019}\u{0301} #a\u{203f}".chars().collect();
    let tokens = tokenize_title(&characters, true);
    let parts: Vec<_> = tokens.iter().map(|token| (token.start, token.end, token.text(&characters))).collect();
    assert_eq!(parts, [(0, 1, "\u{1f600}".into()), (1, 2, " ".into()), (2, 5, "\u{00e9}\u{2019}\u{0301}".into()), (5, 6, " ".into()), (6, 8, "#a".into()), (8, 9, "\u{203f}".into())]);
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

  /// Check that category flags match Unicode category results.
  #[test]
  fn category_flags_preserve_token_shapes() {
    use unicode_general_category::{GeneralCategory as Category, get_general_category};

    for character in ['A', 'a', '\u{01c5}', '\u{02b0}', '\u{6f22}', '7', '\u{00b2}', '\u{216b}', '\u{0301}', '\u{0903}', '\u{20dd}', '_', '\u{00ad}', '\u{2060}', '\u{24b6}'] {
      let category = get_general_category(character);
      let expected = u8::from(matches!(category, Category::UppercaseLetter | Category::LowercaseLetter | Category::TitlecaseLetter | Category::ModifierLetter | Category::OtherLetter))
        | (u8::from(matches!(category, Category::DecimalNumber | Category::LetterNumber | Category::OtherNumber)) << 1)
        | (u8::from(matches!(category, Category::NonspacingMark | Category::SpacingMark | Category::EnclosingMark)) << 2)
        | (u8::from(matches!(category, Category::UppercaseLetter | Category::TitlecaseLetter)) << 3)
        | (u8::from(matches!(category, Category::LowercaseLetter | Category::ModifierLetter | Category::OtherLetter)) << 4);
      assert_eq!(category_flags(character), expected, "U+{:04X}", character as u32);
    }

    assert_eq!(token_shape(&['7', 'A', 'a', '\u{01c5}', '\u{02b0}', '\u{6f22}', '\u{00b2}', '\u{0301}', '_']), "dXxX\u{02b0}\u{6f22}d\u{0301}_");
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
    assert_eq!(
      words,
      vec![
        ("configuration".into(), word(WordKind::Plain, Some(SegmentStart::Title), Some(CompoundPosition::First))),
        ("as".into(), word(WordKind::Preposition { case_as_word: true }, None, Some(CompoundPosition::Inner))),
        ("code".into(), word(WordKind::Plain, None, Some(CompoundPosition::Last))),
        ("next".into(), word(WordKind::Plain, None, None)),
        ("as".into(), word(WordKind::Preposition { case_as_word: true }, Some(SegmentStart::Punctuation(':')), Some(CompoundPosition::First))),
        ("built".into(), word(WordKind::Plain, None, Some(CompoundPosition::Last))),
        ("word".into(), word(WordKind::Plain, None, Some(CompoundPosition::First))),
        ("built".into(), word(WordKind::Plain, None, Some(CompoundPosition::Inner))),
        ("as".into(), word(WordKind::Preposition { case_as_word: true }, None, Some(CompoundPosition::Last))),
      ]
    );
  }

  #[test]
  /// Verify scalar offsets and pending segment starts around markup and astral characters.
  fn scalar_offsets_markup_and_pending_starts() {
    let characters: Vec<char> = "\u{1f600} <i>Inside</i>: Next. Final".chars().collect();
    let tokens = tokenize_title(&characters, true);
    let words: Vec<_> = tokens.iter().filter(|token| token.kind.is_word()).map(|token| (token.start, token.end, token.kind.casing_word_kind(), token.kind.segment_start())).collect();
    assert_eq!(
      words,
      vec![
        (5, 11, Some(WordKind::Plain), Some(SegmentStart::Title)),
        (17, 21, Some(WordKind::Plain), Some(SegmentStart::Punctuation(':'))),
        (23, 28, Some(WordKind::Plain), Some(SegmentStart::Punctuation('.'))),
      ]
    );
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
    for (source, expected) in [("the?\" in practice", None), ("the? \"in practice", Some(SegmentStart::Punctuation('?')))] {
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
