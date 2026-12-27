//! Apply title and sentence casing to rendered text while preserving markup and protected spans.
//!
//! Both casers extract minimal HTML tags, retaining their original text and positions. This gives
//! tokenization continuous visible text even when markup occurs inside a word. They also locate
//! protected elements in the input and map their contents to visible character ranges.
//!
//! When guessing is enabled and the visible title is neither all uppercase nor all lowercase,
//! sentence casing removes protected ranges, retaining one space for each range containing
//! whitespace. It tokenizes the result and counts eligible lowercase-shaped and other words.
//! At least one lowercase-shaped word is required; if those words equal or outnumber the others,
//! the original title is returned unchanged. Sentence casing locates quoted ranges after this
//! decision, so quoted text participates in guessing even when quoted-text preservation is enabled.
//!
//! The visible text is tokenized into words and other title elements. Whole-title and token
//! properties determine which words to case and how, producing nonoverlapping edits. Each edit
//! maps original character boundaries to replacement boundaries, accounting for Unicode casing
//! that expands a character. After applying the edits, the casers restore protected source text
//! and reinsert the original tags at their translated positions.
//!
//! In the English-title pipeline, the renderer supplies `<x-case-pending>` around text whose
//! capitalization must be kept, including eligible brace groups and inline math. The caser sees
//! only these markers, not the source syntax. After casing, `sentence_case_title` restores the
//! original text and replaces the pending tags with `<x-case-protected>` tags in strict mode,
//! never in off mode, and in as-needed mode if the transformed text differs or a token or
//! hyphenated run has lowercase-shaped letters without uppercase/titlecase letters. Otherwise,
//! it removes the pending tags without replacing them. Other tokens are checked as literal text
//! rather than by case shape.
//!
//! Final rendering converts `<x-case-protected>` to `<span class="nocase">`, signaling to
//! consumers that apply casing after this library returns the title to leave that text unchanged.

use crate::tokenizer::{CompoundPosition, SegmentStart, TitleToken, TokenKind, WordKind, hyphenated_run, is_case_whitespace, tokenize_title, token_text};
use regex::Regex;
use std::sync::LazyLock;
use unicode_general_category::{GeneralCategory, get_general_category};

/// Case-protection settings for title rendering.
///
/// `as-needed` protects marked groups when sentence casing changes their text or their words have
/// lowercase-shaped forms. `strict` protects every marked group and preserves its source spelling.
/// `off` preserves marked-group spelling without adding protection markup.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum CaseProtection {
  #[default]
  AsNeeded,
  Off,
  Strict,
}

impl CaseProtection {
  /// Whether title rendering may emit case-preserving spans.
  pub(crate) fn enabled(self) -> bool {
    !matches!(self, Self::Off)
  }
}

/// Detect whether rendered title text contains a token that needs case protection.
///
/// Inline markup is replaced by word joiners before tokenization, so formatting tags don't split
/// a word or create a casing boundary. Tokens are checked individually, except complete
/// hyphenated runs, which are checked as one unit. A unit needs protection when its casing shape
/// contains at least one lowercase-like letter (`x`) and no uppercase/titlecase letter (`X`);
/// numbers and uncased characters do not affect that test. `Other` tokens use their literal text
/// because their token shape is not a x/X letter-casing summary.
pub(crate) fn needs_case_protection(text: &str) -> bool {
  let mut characters: Vec<char> = text.chars().collect();
  for tag in strip_markup(text).markup {
    let end = tag.source_start + tag.text.chars().count();
    // Preserve source offsets while preventing markup tags from splitting visible words.
    characters[tag.source_start..end].fill('\u{2060}');
  }
  let tokens = tokenize_title(&characters, false);
  let mut index = 0;
  while index < tokens.len() {
    // Check a complete hyphenated word as one casing unit; otherwise check one token at a time.
    let run = hyphenated_run(&tokens, &characters, index).unwrap_or(index..index + 1);
    let shape = tokens[run.clone()].iter().map(|token| if token.kind == TokenKind::Other { token_text(token, &characters) } else { token.shape.clone() }).collect::<String>();
    // Lowercase-like letters without any uppercase/titlecase letters indicate case protection.
    if shape.contains('x') && !shape.contains('X') {
      return true;
    }
    index = run.end;
  }
  false
}

/// A removed tag and its positions in both the source and markup-free visible text.
struct InlineMarkup {
  source_start: usize,
  position: usize,
  text: String,
}

/// The tokenizable text plus maps needed to restore source ranges and tags later.
struct MarkupView {
  characters: Vec<char>,
  markup: Vec<InlineMarkup>,
  source_to_visible: Vec<usize>,
}

/// One token replacement and a map from each old character boundary to its new position.
struct CasingEdit {
  start: usize,
  end: usize,
  replacement: String,
  boundaries: Vec<usize>,
}

/// Extract complete minimal HTML markup ranges as Unicode-scalar offsets.
fn markup_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
  use crate::html5parser::{ParseOptions, TokenKind};

  let mut ranges = Vec::new();
  let mut opening = None;
  for token in crate::html5parser::tokenize_with_options(text, ParseOptions { minimal_html: true }) {
    match token.kind {
      TokenKind::OpenTag => opening = Some(token.char_start - 1),
      TokenKind::OpenTagEnd => {
        if let Some(start) = opening.take() {
          ranges.push(start..token.char_end + 1);
        }
      }
      TokenKind::CloseTag if text.as_bytes().get(token.byte_end) == Some(&b'>') => {
        ranges.push(token.char_start - 2..token.char_end + 1);
      }
      _ => {}
    }
  }
  ranges
}

/// Remove rendered tags without losing where they occurred between visible characters.
///
/// `source_to_visible` maps every source character boundary, including boundaries inside a tag,
/// to a visible-text character boundary. Tags at the same visible position retain source order.
fn strip_markup(text: &str) -> MarkupView {
  let source: Vec<char> = text.chars().collect();
  let mut characters = Vec::with_capacity(source.len());
  let mut markup = Vec::new();
  let mut source_to_visible = vec![0; source.len() + 1];
  let mut position = 0;
  let mut ranges = markup_ranges(text).into_iter().peekable();
  while position < source.len() {
    if ranges.peek().is_some_and(|range| range.start == position) {
      let end = ranges.next().expect("peeked markup range").end;
      // Tags are zero-width to tokenization; every source boundary inside one maps here.
      markup.push(InlineMarkup {
        source_start: position,
        position: characters.len(),
        text: source[position..end].iter().collect(),
      });
      source_to_visible[position..=end].fill(characters.len());
      position = end;
      source_to_visible[position] = characters.len();
    }
    else {
      // Ordinary characters survive unchanged and advance the visible coordinate by one.
      source_to_visible[position] = characters.len();
      characters.push(source[position]);
      position += 1;
      source_to_visible[position] = characters.len();
    }
  }
  MarkupView { characters, markup, source_to_visible }
}

/// Keep track of where to put markup and protected text after changing a word's case.
///
/// The caser removes tags while processing whole words, then puts them back. Changing case can
/// change the number of Unicode characters: lowercasing `İ` produces `i` plus a combining dot.
/// For example, `İ<i>X</i>` becomes `i̇<i>x</i>`; the tag must go after the dot, not before it.
/// The returned offsets also locate the start and end of protected text.
///
/// Each entry maps a boundary in the source word to a character offset in the replacement. For
/// `İX` lowercased to `i` plus a combining dot and `x`, the source boundaries `[0, 1, 2]` map to
/// `[0, 2, 3]`. Each input character is either copied or replaced by its Unicode lowercase or
/// uppercase form; other replacements violate the caller contract.
fn replacement_boundaries(source: &[char], replacement: &str) -> Vec<usize> {
  let replacement: Vec<char> = replacement.chars().collect();
  let mut boundaries = vec![0; source.len() + 1];
  let mut output = 0;
  for (index, character) in source.iter().enumerate() {
    let lowercase: Vec<char> = character.to_lowercase().collect();
    let uppercase: Vec<char> = character.to_uppercase().collect();
    // Check unchanged, lowercase, then uppercase forms in order; uppercase can expand, as with ß -> SS.
    let output_length = if replacement[output..].starts_with(std::slice::from_ref(character)) {
      1
    }
    else if replacement[output..].starts_with(&lowercase) {
      lowercase.len()
    }
    else if replacement[output..].starts_with(&uppercase) {
      uppercase.len()
    }
    else {
      unreachable!("replacement must copy each input character or use its Unicode lowercase/uppercase form")
    };
    output += output_length;
    boundaries[index + 1] = output;
  }
  boundaries
}

/// Translate one visible-source boundary through prior edits and the map of any containing edit.
fn output_boundary(position: usize, edits: &[CasingEdit]) -> usize {
  let mut delta = 0isize;
  for edit in edits {
    if position < edit.start {
      // Later edits cannot affect a boundary before them; apply only shifts from preceding edits.
      break;
    }
    if position <= edit.end {
      // A boundary inside or at the end of this edit needs its exact per-character mapping; the
      // total length delta only locates boundaries after the whole edit.
      let output_start = (edit.start as isize + delta) as usize;
      return output_start + edit.boundaries[position - edit.start];
    }
    delta += edit.replacement.chars().count() as isize - (edit.end - edit.start) as isize;
  }
  (position as isize + delta) as usize
}

/// Restore original protected spans over cased text using token-edit boundary maps.
/// Overlapping ranges are merged, then applied right-to-left so replacements cannot shift later offsets.
fn restore_preserved_ranges(source: &[char], cased: &str, ranges: &[std::ops::Range<usize>], edits: &[CasingEdit]) -> String {
  let mut sorted = ranges.to_vec();
  sorted.sort_by_key(|range| (range.start, range.end));
  let mut merged: Vec<std::ops::Range<usize>> = Vec::new();
  for range in sorted {
    if let Some(previous) = merged.last_mut() && range.start <= previous.end {
      previous.end = previous.end.max(range.end);
    }
    else {
      merged.push(range);
    }
  }

  let mut output: Vec<char> = cased.chars().collect();
  for range in merged.iter().rev() {
    let start = output_boundary(range.start, edits);
    let end = output_boundary(range.end, edits);
    output.splice(start..end, source[range.clone()].iter().copied());
  }
  output.into_iter().collect()
}

/// Reinsert tags after casing, preserving source order when several tags share one visible boundary.
fn restore_markup(text: &str, markup: &[InlineMarkup], edits: &[CasingEdit]) -> String {
  let characters: Vec<char> = text.chars().collect();
  let mut insertions: Vec<_> = markup.iter().map(|tag| (output_boundary(tag.position, edits), tag.source_start, &tag.text)).collect();
  insertions.sort_by_key(|(position, source_start, _)| (*position, *source_start));
  let mut output = String::with_capacity(text.len());
  let mut cursor = 0;
  for (position, _, tag) in insertions {
    // Copy visible output up to the tag, then continue from that same zero-width boundary.
    output.extend(characters[cursor..position].iter());
    output.push_str(tag);
    cursor = position;
  }
  output.extend(characters[cursor..].iter());
  output
}

/// Apply token edits in source order; the tokenizer guarantees that their ranges do not overlap.
fn apply_casing_edits(characters: &[char], edits: &[CasingEdit]) -> String {
  let mut output = String::new();
  let mut cursor = 0;
  for edit in edits {
    output.extend(characters[cursor..edit.start].iter());
    output.push_str(&edit.replacement);
    cursor = edit.end;
  }
  output.extend(characters[cursor..].iter());
  output
}

/// Sentence-case visible text without allowing tags to split words.
///
/// Algorithm:
/// 1. Remove tags, recording each one at its position in the visible text.
/// 2. Measure all-caps/guess state and map protected or quoted source ranges into visible offsets.
/// 3. Tokenize the continuous visible text; make casing edits to whole words, treating hyphenated
///    runs as one unit.
/// 4. Apply edits, map old character boundaries through replacements, and restore protected and
///    quoted source ranges.
/// 5. Reinsert each tag at its translated position.
///
/// Sentence segments begin at the title start or after a period token; other punctuation does not
/// create a sentence boundary.
///
/// Tokenizer and sentence-case tests cover casing, markup placement, and protected ranges.
#[cfg(any(test, target_arch = "wasm32"))]
pub(crate) fn sentence_case_with_options(text: &str, guess: bool, preserve_quoted: bool) -> String {
  sentence_case_with_options_inner(text, guess, preserve_quoted, false)
}

/// Sentence-case rendered text, optionally honoring root-group markers produced by the TeX renderer.
fn sentence_case_with_options_inner(text: &str, guess: bool, preserve_quoted: bool, internal_case_protection: bool) -> String {
  // Classify the title from visible characters only; markup must not affect all-caps detection.
  let view = strip_markup(text);
  let visible: String = view.characters.iter().collect();
  let all_caps = visible.chars().flat_map(char::to_uppercase).collect::<String>() == visible;
  let all_lower = visible.chars().flat_map(char::to_lowercase).collect::<String>() == visible;
  let protected = nocase_ranges(text, internal_case_protection);
  let mut preserved: Vec<_> = protected.into_iter().map(|range| view.source_to_visible[range.start]..view.source_to_visible[range.end]).collect();
  if guess && !all_caps && !all_lower && looks_sentence_cased(&view.characters, &preserved) {
    // Guessing is a whole-title decision, so preserve the complete source including its tags.
    return text.to_string();
  }
  // Keep single-token all-caps identifiers intact even when guessing is disabled.
  if all_caps && !view.characters.iter().any(|character| is_case_whitespace(*character)) {
    return text.to_string();
  }

  let source: Vec<char> = text.chars().collect();
  // Token offsets now refer to visible text, so translate original protected ranges once here.
  let tokens = tokenize_title(&view.characters, false);
  if preserve_quoted {
    preserved.extend(quoted_ranges(&source, &view.markup).into_iter().map(|range| view.source_to_visible[range.start]..view.source_to_visible[range.end]));
  }
  let mut edits = Vec::new();
  let mut index = 0;
  while index < tokens.len() {
    if let Some(run) = hyphenated_run(&tokens, &view.characters, index) {
      let run_tokens = &tokens[run.clone()];
      // Use the combined shape for casing; protected text is restored after all edits.
      let grouped_shape = run_tokens.iter().map(|token| if token.kind == TokenKind::Other {
        token_text(token, &view.characters)
      }
      else {
        token.shape.clone()
      }).collect::<String>();
      // Lowercase-leading compounds already look sentence-cased, so preserve the complete run.
      if !grouped_shape.starts_with('x') {
        let mut rendered = String::new();
        for token in run_tokens {
          if token.kind.is_word() {
            rendered.push_str(&sentence_word(token, &view.characters, all_caps, true));
          }
          else {
            rendered.push_str(&token_text(token, &view.characters));
          }
        }
        let start = tokens[index].start;
        let finish = tokens[run.end - 1].end;
        let original: String = view.characters[start..finish].iter().collect();
        if rendered != original {
          // Save an internal boundary map because a tag may sit inside this token run.
          edits.push(CasingEdit {
            start,
            end: finish,
            boundaries: replacement_boundaries(&view.characters[start..finish], &rendered),
            replacement: rendered,
          });
        }
      }
      index = run.end;
      continue;
    }

    let token = &tokens[index];
    // Case every visible token first; protected source spans are overlaid after all edits.
    if token.kind.is_word() || matches!(token.kind, TokenKind::Domain) {
      let rendered = sentence_word(token, &view.characters, all_caps, false);
      let original = token.text(&view.characters);
      if rendered != original {
        edits.push(CasingEdit {
          start: token.start,
          end: token.end,
          boundaries: replacement_boundaries(&view.characters[token.start..token.end], &rendered),
          replacement: rendered,
        });
      }
    }
    index += 1;
  }

  // Casing ignores protection boundaries; then original protected text is pasted over its output.
  let visible_cased = apply_casing_edits(&view.characters, &edits);
  let visible_restored = restore_preserved_ranges(&view.characters, &visible_cased, &preserved, &edits);
  restore_markup(&visible_restored, &view.markup, &edits)
}

/// Apply English title casing to visible text while preserving markup and protected spans.
///
/// Initials of the title and segments following terminal punctuation and whitespace are capitalized,
/// including small words. Words immediately preceded by punctuation otherwise retain their source
/// case, except when the preceding punctuation is a quote mark.
/// Recognized articles, conjunctions, and prepositions otherwise remain lowercase except at the
/// beginning or end of the title. Prepositions strictly inside a hyphenated run retain their
/// original case. Other words are capitalized, with recognized dotted acronyms and existing
/// mixed-case words and Greek letters preserved. A standalone lowercase `v` remains lowercase
/// as a likely abbreviation for versus. Tags are restored through the same token edit maps used
/// by other casing operations. Handles and hashtags count as title boundaries but are never cased.
pub(crate) fn title_case(text: &str) -> String {
  let view = strip_markup(text);
  let tokens = tokenize_title(&view.characters, false);
  let cased_words: Vec<_> = tokens.iter().filter(|token| token.kind.is_word() && !matches!(token.kind.casing_word_kind(), Some(WordKind::Preposition { .. }))).collect();
  let all_caps = !cased_words.is_empty() && cased_words.iter().all(|token| !token.shape.contains('x'));
  let word_token_indices: Vec<_> = tokens
    .iter()
    .enumerate()
    .filter(|(_, token)| matches!(token.kind, TokenKind::Word { .. } | TokenKind::Domain | TokenKind::Handle | TokenKind::Hashtag))
    .map(|(index, _)| index)
    .collect();
  let first_word_index = word_token_indices.first().copied();
  let last_word_index = word_token_indices.last().copied();
  let preserved: Vec<_> = nocase_ranges(text, false).into_iter().map(|range| view.source_to_visible[range.start]..view.source_to_visible[range.end]).collect();
  let mut edits = Vec::new();

  for (index, token) in tokens.iter().enumerate() {
    // Keep hyphenated compounds and quotes under their own casing rules; other adjacent punctuation
    // protects the following word from title casing.
    let preceded_by_punctuation = index.checked_sub(1).and_then(|previous| tokens.get(previous)).is_some_and(|previous| {
      let text = &view.characters[previous.start..previous.end];
      previous.end == token.start
        && previous.kind == TokenKind::Other
        && text.iter().all(|character| {
          matches!(
            get_general_category(*character),
            GeneralCategory::ConnectorPunctuation
              | GeneralCategory::DashPunctuation
              | GeneralCategory::OpenPunctuation
              | GeneralCategory::ClosePunctuation
              | GeneralCategory::InitialPunctuation
              | GeneralCategory::FinalPunctuation
              | GeneralCategory::OtherPunctuation
          )
        })
        && !(text.len() == 1
          && matches!(
            text[0],
            '/' | '[' | '(' | '-' | '\u{2013}' | '"' | '\'' | '`' | '‘' | '’' | '‚' | '‛' | '“' | '”' | '„' | '‟' | '«' | '»' | '‹' | '›'
          ))
    });
    if !token.kind.is_word() || preceded_by_punctuation {
      continue;
    }
    let start = first_word_index == Some(index);
    let end = last_word_index == Some(index);
    let original = token.text(&view.characters);
    // Preserve prepositions only between the two ends of a compound.
    if matches!(token.kind, TokenKind::Word { kind: WordKind::Preposition { .. }, compound_position: Some(CompoundPosition::Inner), .. }) {
      continue;
    }
    let rendered = title_case_word(token, &original, start, end, token.kind.segment_start().is_some(), all_caps);
    if rendered != original {
      edits.push(CasingEdit {
        start: token.start,
        end: token.end,
        boundaries: replacement_boundaries(&view.characters[token.start..token.end], &rendered),
        replacement: rendered,
      });
    }
  }

  let visible_cased = apply_casing_edits(&view.characters, &edits);
  let visible_restored = restore_preserved_ranges(&view.characters, &visible_cased, &preserved, &edits);
  restore_markup(&visible_restored, &view.markup, &edits)
}

/// Check whether a casing shape contains an uppercase character after a lowercase character.
///
/// # Arguments
/// * `shape` — Token casing markers, where `x` is lowercase and `X` is uppercase.
fn has_inner_capital(shape: &str) -> bool {
  let mut lowercase_seen = false;
  shape.chars().any(|character| {
    let inner_capital = character == 'X' && lowercase_seen;
    lowercase_seen |= character == 'x';
    inner_capital
  })
}

/// Apply whole-title casing, then resolve root-group markers against each group's transformed span.
///
/// The renderer marks eligible AST root groups before casing. Strict mode restores every marked
/// span; as-needed restores a span when casing changed it or its original words need protection.
/// Off mode restores the original spelling without adding protection markup.
pub(crate) fn sentence_case_title(text: &str, guess: bool, preserve_quoted: bool, case_protection: CaseProtection) -> String {
  let cased = sentence_case_with_options_inner(text, guess, preserve_quoted, true);
  let open = "<x-case-pending>";
  let close = "</x-case-pending>";
  let mut source_position = 0;
  let mut cased_position = 0;
  let mut output = String::with_capacity(cased.len());

  while let (Some(source_open), Some(cased_open)) = (text[source_position..].find(open), cased[cased_position..].find(open)) {
    let source_open = source_position + source_open;
    let cased_open = cased_position + cased_open;
    let source_content_start = source_open + open.len();
    let cased_content_start = cased_open + open.len();
    let Some(source_close) = text[source_content_start..].find(close) else {
      break;
    };
    let Some(cased_close) = cased[cased_content_start..].find(close) else {
      break;
    };
    let source_close = source_content_start + source_close;
    let cased_close = cased_content_start + cased_close;
    let original = &text[source_content_start..source_close];
    let transformed = &cased[cased_content_start..cased_close];

    output.push_str(&cased[cased_position..cased_open]);
    let preserve = match case_protection {
      CaseProtection::Off => true,
      CaseProtection::Strict => true,
      // As-needed protects text only when casing changed it or its original form needs it.
      CaseProtection::AsNeeded => original != transformed || needs_case_protection(original),
    };
    if preserve {
      if case_protection == CaseProtection::Off {
        // Off keeps the source spelling without adding protection markup.
        output.push_str(original);
      }
      else {
        // Strict and as-needed preserve this group through later consumer casing.
        output.push_str("<x-case-protected>");
        output.push_str(original);
        output.push_str("</x-case-protected>");
      }
    }
    else if case_protection == CaseProtection::AsNeeded {
      // No protection is needed, so retain the source group's spelling.
      output.push_str(original);
    }
    else {
      // Defensive fallback: current policies either preserve above or select the as-needed path.
      output.push_str(transformed);
    }
    source_position = source_close + close.len();
    cased_position = cased_close + close.len();
  }

  output.push_str(&cased[cased_position..]);
  output
}

/// Determine whether visible title text already follows sentence-case capitalization.
///
/// Markup is removed and nocase spans collapse to one space when their contents contain spacing.
/// Hyphenated runs count as one word. Only leading/whitespace-preceded word tokens longer than one
/// UTF-16 code unit count; prepositions, acronyms, and ordinals do not. If at least one counted
/// word has lowercase shape and those words tie or outnumber the other counted words, the title is
/// treated as already sentence-cased and left unchanged.
fn looks_sentence_cased(characters: &[char], protected: &[std::ops::Range<usize>]) -> bool {
  let visible = visible_case_text(characters, protected);
  let characters: Vec<char> = visible.chars().collect();
  let tokens = tokenize_title(&characters, false);
  let (mut index, mut sentence_case, mut other_case) = (0, 0, 0);
  while index < tokens.len() {
    let run = hyphenated_run(&tokens, &characters, index).unwrap_or(index..index + 1);
    let token = &tokens[index];
    let shape = tokens[run.clone()].iter().map(|part| if part.kind == TokenKind::Other { token_text(part, &characters) } else { part.shape.clone() }).collect::<String>();
    let text_length = if run.len() == 1 { token.text_len(&characters) } else { characters[token.start..tokens[run.end - 1].end].iter().map(|character| character.len_utf16()).sum() };
    if !token.kind.is_word() || text_length <= 1 || matches!(token.kind.casing_word_kind(), Some(WordKind::Preposition { .. } | WordKind::Acronym | WordKind::Ordinal)) || (index != 0 && tokens[index - 1].kind != TokenKind::Whitespace) {
      // Guessing counts only leading words longer than one character, excluding special token classes.
      index = run.end;
      continue;
    }
    if !shape.contains('X') && shape.contains('x') {
      // Lowercase-shaped words support sentence case; uppercase-shaped words count against it.
      sentence_case += 1;
    }
    else {
      other_case += 1;
    }
    index = run.end;
  }
  sentence_case > 0 && sentence_case >= other_case
}

/// Render one word token according to sentence position, subtype, and capitalization shape.
///
/// `token` supplies the source range, shape, and capitalization state; `characters` supplies its
/// original spelling, `all_caps` controls title-wide uppercase handling, and `in_hyphenated_run`
/// lets one-letter components lowercase instead of being treated as standalone initials.
/// Non-word types pass through, while domains lowercase and ordinary words follow the decision
/// order below.
fn sentence_word(token: &TitleToken, characters: &[char], all_caps: bool, in_hyphenated_run: bool) -> String {
  let text = token.text(characters);
  // Domains are case-insensitive, so their labels are always lowercased.
  if matches!(token.kind, TokenKind::Domain) {
    return text.chars().flat_map(char::to_lowercase).collect();
  }
  // Punctuation, websites, and other non-word token types are left untouched; URLs may be case-sensitive.
  if !token.kind.is_word() {
    return text;
  }
  // Preserve uppercase `I`, including when the hyphenated-word rule would lowercase initials.
  if text == "I" {
    return text;
  }
  // Preserve the conventional capitalization of contractions such as `I'll` and `I'm`.
  if text.starts_with("I'") {
    return lowercase_after_first(&text);
  }
  // Only periods start new sentence segments; title casing recognizes additional punctuation.
  if matches!(token.kind.segment_start(), Some(SegmentStart::Title | SegmentStart::Punctuation('.'))) {
    return if all_caps { lowercase_after_first(&text) } else { lower_connected_inner_words(&text) };
  }
  // Prepositions are normally already lowercase, but normalize them defensively.
  if matches!(token.kind.casing_word_kind(), Some(WordKind::Preposition { .. })) {
    return text.chars().flat_map(char::to_lowercase).collect();
  }
  // Acronyms keep the spelling supplied by the source.
  if token.kind.casing_word_kind() == Some(WordKind::Acronym) {
    return text;
  }
  // Lowercase article A; preserve other one-letter capitals only when they stand alone.
  if text.chars().count() == 1 && text.chars().next().is_some_and(char::is_uppercase) {
    return if text == "A" || in_hyphenated_run { text.chars().flat_map(char::to_lowercase).collect() } else { text };
  }
  let shape = token.shape.chars().filter(|character| matches!(character, '-' | 'X' | 'x' | 'd')).collect::<String>();
  if !shape.is_empty() && shape.chars().all(|character| matches!(character, 'X' | 'd')) {
    // All-caps words and numbers are lowercased only when the whole title is all-caps.
    return if all_caps { text.chars().flat_map(char::to_lowercase).collect() } else { text };
  }
  let mut has_lower = false;
  let mixed_case = token.shape.chars().any(|character| {
    if character == 'x' {
      has_lower = true;
    }
    character == 'X' && has_lower
  });
  if mixed_case {
    // Preserve camel-case and other mixed-case tokens.
    return text;
  }
  text.chars().flat_map(char::to_lowercase).collect()
}

/// Case one title token, capitalizing segment initials and applying small-word exceptions.
///
/// `token` provides the subtype and case shape; `text` is its original spelling. `start` and
/// `end` mark the first and last word, domain, handle, or hashtag in the title. `segment_start`
/// marks the first word of a segment. `all_caps` is true when the title has at least one
/// non-preposition word and none of those words have a lowercase shape marker.
fn title_case_word(token: &TitleToken, text: &str, start: bool, end: bool, segment_start: bool, all_caps: bool) -> String {
  if token.kind.casing_word_kind() == Some(WordKind::Acronym) {
    return text.to_string();
  }
  // Keep the ordinal suffix/version prefix lowercase
  if matches!(token.kind.casing_word_kind(), Some(WordKind::Ordinal) | Some(WordKind::Version)) {
    return text.to_string();
  }
  if matches!(token.kind.casing_word_kind(), Some(WordKind::Preposition { .. })) {
    return title_case_preposition(text, start, end, segment_start);
  }
  if segment_start {
    return capitalize_initial(text);
  }

  let shape = token.shape.chars().filter(|character| matches!(character, 'X' | 'x' | 'd')).collect::<String>();
  let has_upper = shape.contains('X');
  let has_lower = shape.contains('x');
  let mixed_case = has_inner_capital(&token.shape);
  if mixed_case || (!all_caps && has_upper && !has_lower) {
    return text.to_string();
  }
  capitalize_word(text)
}

/// Case a tokenizer-classified preposition token, which may contain one word or a multiword phrase
/// such as `according to`; each component follows title-segment and title-boundary rules.
/// Tokens start and end with a component; intervening whitespace is preserved exactly.
///
/// `text` is the original token. `start` and `end` indicate whether it is the first or last
/// word, domain, handle, or hashtag in the title. `segment_start` marks the first word of a segment;
/// it takes precedence over title-boundary casing for the first component.
fn title_case_preposition(text: &str, start: bool, end: bool, segment_start: bool) -> String {
  static COMPONENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\x20\t\n\u{00a0}]+").expect("preposition component pattern is valid"));
  COMPONENT.replace_all(text, |captures: &regex::Captures<'_>| {
    let matched = captures.get(0).expect("component regex always has a full match");
    let component = matched.as_str();
    let first = matched.start() == 0;
    let last = matched.end() == text.len();
    if segment_start && first {
      capitalize_initial(component)
    }
    else if (start && first) || (end && last) {
      capitalize_word(component)
    }
    else {
      component.chars().flat_map(char::to_lowercase).collect()
    }
  }).into_owned()
}

static GREEK: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^\p{Greek}$").expect("Greek script pattern is valid"));

/// Uppercase the first cased character without changing the rest or case-sensitive Greek symbols.
fn capitalize_initial(text: &str) -> String {
  let mut output = String::new();
  let mut characters = text.chars();
  for character in characters.by_ref() {
    if character.is_lowercase() || character.is_uppercase() {
      // Greek initials can be mathematical symbols whose case must remain unchanged.
      if GREEK.is_match(character.encode_utf8(&mut [0; 4])) {
        output.push(character);
      }
      else {
        output.extend(character.to_uppercase());
      }
      break;
    }
    output.push(character);
  }
  output.extend(characters);
  output
}

/// Uppercase the first cased character and lowercase subsequent ones, preserving Greek letters.
fn capitalize_word(text: &str) -> String {
  let mut capitalized = false;
  let mut output = String::new();
  for character in text.chars() {
    // Greek letters often denote case-sensitive symbols rather than English words.
    if !character.is_ascii() && GREEK.is_match(character.encode_utf8(&mut [0; 4])) {
      output.push(character);
      capitalized |= character.is_lowercase() || character.is_uppercase();
    }
    else if !capitalized && (character.is_lowercase() || character.is_uppercase()) {
      output.extend(character.to_uppercase());
      capitalized = true;
    }
    else {
      output.extend(character.to_lowercase());
    }
  }
  output
}

/// Retain the first character and lowercase the rest of a word.
fn lowercase_after_first(text: &str) -> String {
  let mut characters = text.chars();
  let Some(first) = characters.next() else {
    return String::new();
  };
  first.to_string().chars().chain(characters.flat_map(char::to_lowercase)).collect()
}

/// Lowercase title-cased components after hyphens when a connected word begins a sentence.
fn lower_connected_inner_words(text: &str) -> String {
  let mut output = String::new();
  let mut start = 0;
  for (index, character) in text.char_indices() {
    if matches!(character, '-' | '–') {
      // Keep each separator attached to its preceding component while splitting.
      output.push_str(&text[start..index + character.len_utf8()]);
      start = index + character.len_utf8();
    }
  }
  output.push_str(&text[start..]);
  let mut parts = output.split_inclusive(['-', '–']).peekable();
  let mut result = String::new();
  let mut first = true;
  while let Some(part) = parts.next() {
    // split_inclusive keeps a trailing hyphen on its component; trim it only for casing.
    let has_separator = part.ends_with('-') || part.ends_with('–');
    let word = part.trim_end_matches(['-', '–']);
    if first {
      // The connected word begins the sentence, so preserve its first component.
      result.push_str(word);
      first = false;
    }
    else if title_cased_word(word) {
      // Lower components with one uppercase initial and an otherwise lowercase remainder.
      result.extend(word.chars().flat_map(char::to_lowercase));
    }
    else {
      // Preserve components that are already lowercase, acronym-shaped, or mixed-case.
      result.push_str(word);
    }
    if has_separator {
      // Reattach the original separator after the component's casing decision.
      result.push(part.chars().last().unwrap_or('-'));
    }
    if parts.peek().is_none() && word.is_empty() {
      result.push_str(word);
    }
  }
  result
}

/// Return whether a segment has one uppercase first letter and only lowercase letters after it.
fn title_cased_word(text: &str) -> bool {
  let mut characters = text.chars();
  characters.next().is_some_and(char::is_uppercase) && characters.all(char::is_lowercase)
}

/// Omit protected visible-character ranges during guessing, retaining one separator for whitespace.
fn visible_case_text(characters: &[char], protected: &[std::ops::Range<usize>]) -> String {
  let mut index = 0;
  let mut visible = String::new();
  for range in protected {
    visible.extend(&characters[index..range.start]);
    // A space within omitted content still separates the surrounding words.
    if characters[range.clone()].iter().any(|character| is_case_whitespace(*character)) {
      visible.push(' ');
    }
    index = range.end;
  }
  visible.extend(&characters[index..]);
  visible
}

/// Find balanced protected element contents as half-open Unicode-scalar source ranges.
///
/// The HTML parser supplies Unicode-scalar offsets; nested protected elements are merged so callers
/// can process the ranges once in source order. Unclosed elements do not protect following text.
fn nocase_ranges(text: &str, internal_case_protection: bool) -> Vec<std::ops::Range<usize>> {
  if !text.contains('<') {
    return Vec::new();
  }
  let dom = crate::html5parser::parse_with_options(text, crate::html5parser::ParseOptions { minimal_html: true }).expect("invalid HTML while locating protected title text");
  let mut ranges = Vec::new();
  let mut pending: Vec<_> = dom.iter().collect();
  while let Some(node) = pending.pop() {
    let crate::html5parser::Node::Tag(tag) = node else { continue };
    pending.extend(tag.children());
    let nocase = matches!(tag.name.as_str(), "nc" | "nocase")
      || (internal_case_protection && tag.name == "x-case-pending")
      || (tag.name == "span" && tag.attributes.iter().any(|attr| {
        attr.name.value.eq_ignore_ascii_case("class")
          && attr.value.as_ref().is_some_and(|value| htmlize::unescape_attribute(&value.value).split_ascii_whitespace().any(|class| class == "nocase"))
      }));
    if !nocase {
      continue;
    }
    // Only the matching closing tag protects content; nested closes cannot close the wrapper.
    let Some(close) = &tag.close else { continue };
    ranges.push(tag.open.char_end..close.char_start);
  }
  ranges.sort_by_key(|range| (range.start, range.end));
  let mut merged: Vec<std::ops::Range<usize>> = Vec::new();
  for range in ranges {
    if let Some(previous) = merged.last_mut() && range.start < previous.end {
      previous.end = previous.end.max(range.end);
    } else {
      merged.push(range);
    }
  }
  merged
}

#[cfg(test)]
mod html_protection_tests {
  use super::{needs_case_protection, nocase_ranges, sentence_case_with_options, strip_markup, title_case};

  /// Locate protected Unicode text between the matching opening and closing tag boundaries.
  #[test]
  fn protection_uses_matching_html_ranges() {
    let text = "é <span data-x='>' class='no&#99;ase'>One <b>MiXeD</b></span> TAIL";
    let chars: Vec<char> = text.chars().collect();
    let ranges = nocase_ranges(text, false);
    assert_eq!(ranges.len(), 1);
    assert_eq!(chars[ranges[0].clone()].iter().collect::<String>(), "One <b>MiXeD</b>");
    assert!(nocase_ranges("é <nc>One <b>MiXeD</b>", false).is_empty());
    let nested = "<nc>One <nc>MiXeD</nc> Tail</nc>";
    let chars: Vec<char> = nested.chars().collect();
    let ranges = nocase_ranges(nested, false);
    assert_eq!(ranges.len(), 1);
    assert_eq!(chars[ranges[0].clone()].iter().collect::<String>(), "One <nc>MiXeD</nc> Tail");
  }

  /// Use tokenizer ranges for markup while leaving invalid tag prefixes visible.
  #[test]
  fn casing_markup_uses_html_tokens() {
    let text = "é <\\value <b title='>'>One</b> </1> tail";
    let view = strip_markup(text);
    assert_eq!(view.characters.iter().collect::<String>(), "é <\\value One </1> tail");
    assert_eq!(view.markup.iter().map(|tag| tag.text.as_str()).collect::<Vec<_>>(), ["<b title='>'>", "</b>"]);
  }

  /// Ignore element depth for casing while preserving explicitly protected content.
  #[test]
  fn casing_ignores_markup_depth() {
    assert_eq!(title_case("A <unsupported>the story</unsupported> continues"), "A <Unsupported>the Story</Unsupported> Continues");
    assert_eq!(sentence_case_with_options("A <unsupported>AND Story</unsupported> Continues", false, false), "A <unsupported>and story</unsupported> continues");
    assert_eq!(title_case("a <i>the story</i> and <nc>MiXeD Words</nc>"), "A <i>the Story</i> and <nc>MiXeD Words</nc>");
    assert_eq!(sentence_case_with_options("A <i>THE Story</i> and <nc>MiXeD Words</nc>", false, false), "A <i>the story</i> and <nc>MiXeD Words</nc>");
  }

  /// Treat unsupported HTML as text, while retaining minimal markup inside it.
  #[test]
  fn casing_only_interprets_minimal_markup() {
    let text = r#"A <a Href="HELLO">Mixed <i>Title</i></a> End"#;
    let view = strip_markup(text);
    assert_eq!(view.characters.iter().collect::<String>(), r#"A <a Href="HELLO">Mixed Title</a> End"#);
    assert_eq!(view.markup.iter().map(|tag| tag.text.as_str()).collect::<Vec<_>>(), ["<i>", "</i>"]);
    assert_eq!(sentence_case_with_options(text, false, false), r#"A <a href="HELLO">mixed <i>title</i></a> end"#);
    assert_eq!(title_case(r#"a <a href="example">title</a> end"#), r#"A <a Href="Example">Title</A> End"#);
    assert!(needs_case_protection(r#"<a href="foo">ABC</a>"#));
  }

  /// Keep markup after the complete uppercase expansion of the preceding character.
  #[test]
  fn title_case_keeps_markup_after_uppercase_expansion() {
    assert_eq!(title_case("ß<i>eta"), "SS<i>eta");
  }
}

/// Find balanced, line-local quoted ranges, excluding HTML-tokenizer markup.
fn quoted_ranges(characters: &[char], markup: &[InlineMarkup]) -> Vec<std::ops::Range<usize>> {
  let mut ranges = Vec::new();
  let mut index = 0;
  while index < characters.len() {
    if let Some(tag) = markup.iter().find(|tag| tag.source_start == index) {
      // Quotes in tag attributes are syntax, not part of the quoted title text.
      index += tag.text.chars().count();
      continue;
    }
    let closing = match characters[index] {
      '“' => Some('”'),
      '‘' => Some('’'),
      '"' => Some('"'),
      _ => None,
    };
    if let Some(closing) = closing {
      // Quoted protection is line-local; an unmatched opener does not protect later lines.
      let start = index;
      let mut end = index + 1;
      while end < characters.len() && characters[end] != closing && characters[end] != '\n' {
        end += 1;
      }
      if end < characters.len() && characters[end] == closing {
        // Only balanced quote pairs are preserved as a range.
        ranges.push(start..end + 1);
        index = end + 1;
        continue;
      }
    }
    index += 1;
  }
  ranges
}
