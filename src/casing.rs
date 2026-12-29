//! Apply sentence and title casing while preserving supported markup and protected text.
//!
//! The code removes supported tags before casing and records their positions. It uses those
//! positions to put tags and protected text back in the right place, even when a case change
//! expands one character into several.
//!
//! Sentence casing can leave a title unchanged when it already appears sentence-cased. It can also
//! keep balanced quoted text unchanged. Title casing follows the tokenizer's word types and keeps
//! recognized acronyms, mixed-case words, and Greek letters as written.
//!
//! Rendering can mark text with `<x-case-pending>`. `Off` keeps its spelling without adding
//! protection tags. `Strict` protects every marked group. `AsNeeded` protects a group only when
//! casing changed it or its original spelling needs protection.

use crate::tokenizer::{CompoundPosition, SegmentStart, TitleToken, TokenKind, WordKind, hyphenated_run, is_case_whitespace, is_punctuation, token_text, tokenize_title};
use unicode_general_category::{GeneralCategory, get_general_category};

/// Choose when title rendering marks text that later casers must leave unchanged.
///
/// `AsNeeded` marks a group if casing changes it or its words need protection. `Strict` marks
/// every group. `Off` keeps each group's original spelling but adds no protection markup.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum CaseProtection {
  #[default]
  AsNeeded,
  Off,
  Strict,
}

impl CaseProtection {
  /// Report whether this setting permits protection markup.
  ///
  /// # Arguments
  /// - `self`: The selected protection mode.
  ///
  /// # Returns
  /// `true` for modes that add protection markup.
  pub(crate) fn enabled(self) -> bool {
    !matches!(self, Self::Off)
  }
}

/// Check whether visible text contains a word that later casing could change.
///
/// Tags do not split words. A complete hyphenated word is checked as one unit. A word needs
/// protection when it has a lowercase letter and no uppercase or titlecase letter. Numbers and
/// uncased characters do not affect this check. Other tokens are checked by their literal text.
///
/// # Arguments
/// - `text`: Text that may contain supported markup.
///
/// # Returns
/// `true` when at least one visible word needs protection; otherwise, `false`.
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

/// Store a removed tag and its source and visible-text positions.
struct InlineMarkup {
  source_start: usize,
  position: usize,
  text: String,
}

/// Store visible text and the positions needed to restore removed tags and source ranges.
struct MarkupView {
  characters: Vec<char>,
  markup: Vec<InlineMarkup>,
  source_to_visible: Vec<usize>,
}

/// Store one token replacement and where each old character boundary moves.
struct CasingEdit {
  start: usize,
  end: usize,
  replacement: String,
  boundaries: Vec<usize>,
}

/// Find the ranges of complete, supported markup tags.
///
/// The returned ranges use character positions in `text`, not byte offsets. Each range includes
/// the opening `<` and ends just after the closing `>`. Incomplete tags are not included.
///
/// # Arguments
/// - `text`: Source text that may contain minimal HTML markup.
///
/// # Returns
/// Character ranges that cover complete supported tags, including both angle brackets.
fn markup_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
  use crate::htmlparser::{Body, Node, ParseOptions};

  if !text.contains('<') {
    return Vec::new();
  }

  let dom = crate::htmlparser::parse(text, ParseOptions { minimal_html: true });
  let mut ranges = Vec::new();
  let mut pending: Vec<_> = dom.iter().collect();
  while let Some(node) = pending.pop() {
    match node {
      Node::Tag(tag) => {
        if matches!(tag.body, Body::Incomplete) {
          // An unfinished opening tag is visible text, not a complete markup span.
          continue;
        }
        pending.extend(tag.children());
        ranges.push(tag.open.char_start..tag.open.char_end);
        if let Some(close) = &tag.close {
          ranges.push(close.char_start..close.char_end);
        }
      }
      // A complete stray closing tag is markup too; minimal mode keeps comments as text.
      Node::UnmatchedClose(range) => ranges.push(range.char_start..range.char_end),
      Node::Text(_) | Node::Comment(_) => {}
    }
  }
  ranges.sort_unstable_by_key(|range| (range.start, range.end));
  ranges.dedup();
  ranges
}

/// Remove supported tags and record their positions in the visible text.
///
/// The map includes boundaries inside tags. If tags share a visible position, their source order
/// is retained.
///
/// # Arguments
/// - `text`: Source text that may contain supported markup.
///
/// # Returns
/// Visible characters, the removed tags, and a map from every source boundary to a visible-text
/// boundary. Positions count characters, not bytes.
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
    } else {
      // Ordinary characters survive unchanged and advance the visible coordinate by one.
      source_to_visible[position] = characters.len();
      characters.push(source[position]);
      position += 1;
      source_to_visible[position] = characters.len();
    }
  }
  MarkupView { characters, markup, source_to_visible }
}

/// Map each source character boundary to its position after casing.
///
/// Some case changes expand a character. For example, lowercasing `\u{0130}` produces `i` and a
/// combining dot. This map keeps tags and protected text at the correct positions after such a
/// change. Each source character must be copied or replaced by its Unicode lowercase or uppercase
/// form.
///
/// # Arguments
/// - `source`: Original characters, in order.
/// - `replacement`: Cased text made by copying source characters or using their lowercase or
///   uppercase forms.
///
/// # Returns
/// A position for every source boundary, including the boundary before the first character and
/// after the last character. Positions count characters, not bytes.
fn replacement_boundaries(source: &[char], replacement: &str) -> Vec<usize> {
  let replacement: Vec<char> = replacement.chars().collect();
  let mut boundaries = vec![0; source.len() + 1];
  let mut output = 0;
  for (index, character) in source.iter().enumerate() {
    let lowercase: Vec<char> = character.to_lowercase().collect();
    let uppercase: Vec<char> = character.to_uppercase().collect();
    // Try the unchanged form first, then lowercase, then uppercase. This order keeps copied text
    // intact when a character has more than one matching form; uppercase may expand, as `ß` does.
    let output_length = if replacement[output..].starts_with(std::slice::from_ref(character)) {
      1
    } else if replacement[output..].starts_with(&lowercase) {
      lowercase.len()
    } else if replacement[output..].starts_with(&uppercase) {
      uppercase.len()
    } else {
      unreachable!("replacement must copy each input character or use its Unicode lowercase/uppercase form")
    };
    output += output_length;
    boundaries[index + 1] = output;
  }
  boundaries
}

/// Find where a source boundary moves after the edits.
///
/// # Arguments
/// - `position`: A source character boundary, not a byte offset.
/// - `edits`: Non-overlapping edits in source order. Each edit stores the new position of every
///   boundary inside it.
///
/// # Returns
/// The matching character boundary in the cased text.
fn output_boundary(position: usize, edits: &[CasingEdit]) -> usize {
  let mut delta = 0isize;
  for edit in edits {
    if position < edit.start {
      // Edits after this boundary cannot move it, so stop once they are reached.
      break;
    }
    if position <= edit.end {
      // Use the saved character-by-character map inside this edit. A total length change is not
      // enough to locate a boundary within the replacement.
      let output_start = (edit.start as isize + delta) as usize;
      return output_start + edit.boundaries[position - edit.start];
    }
    delta += edit.replacement.chars().count() as isize - (edit.end - edit.start) as isize;
  }
  (position as isize + delta) as usize
}

/// Put the original text back inside protected ranges after casing.
///
/// Merge ranges that overlap or touch. Replace them from right to left so an earlier range keeps
/// its position when text in a later range changes length.
///
/// # Arguments
/// - `source`: Original visible characters.
/// - `cased`: Visible text after the casing edits.
/// - `ranges`: Protected ranges in character positions, not byte offsets. Each range includes
///   its start and stops just before its end.
/// - `edits`: The edits used to map source positions into `cased`.
///
/// # Returns
/// Visible text with the original protected spelling restored.
fn restore_preserved_ranges(source: &[char], cased: &str, ranges: &[std::ops::Range<usize>], edits: &[CasingEdit]) -> String {
  let mut sorted = ranges.to_vec();
  sorted.sort_by_key(|range| (range.start, range.end));
  let mut merged: Vec<std::ops::Range<usize>> = Vec::new();
  for range in sorted {
    if let Some(previous) = merged.last_mut()
      && range.start <= previous.end
    {
      // Combine touching ranges too, so no later replacement can split one protected span.
      previous.end = previous.end.max(range.end);
    } else {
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

/// Reinsert removed tags at their new positions.
///
/// Tags at the same visible-text position keep their original source order.
///
/// # Arguments
/// - `text`: Visible text after casing and protection have been restored.
/// - `markup`: Removed tags with their original visible-text and source character positions.
/// - `edits`: The casing edits used to map original positions to new positions.
///
/// # Returns
/// Cased text with the removed tags reinserted.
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

/// Apply non-overlapping token edits in source order.
///
/// # Arguments
/// - `characters`: Original visible characters.
/// - `edits`: Replacements with a start-inclusive, end-exclusive source range, ordered left to
///   right.
///
/// # Returns
/// The text with each edit applied. Characters outside the edit ranges remain unchanged.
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

macro_rules! hyphen {
  () => {
    '-' | '\u{2010}' | '\u{2011}' | '\u{2013}'
  };
}

/// Separators used when splitting connected words for sentence casing.
static HYPHENS: [char; 4] = ['-', '\u{2010}', '\u{2011}', '\u{2013}'];

/// Sentence-case visible text while keeping tags and protected text in place.
///
/// Tags do not split words. The function changes whole words, treating each hyphenated word as
/// one unit. It starts a sentence at the title's start or after a period, question mark, or
/// exclamation mark followed by whitespace; other punctuation does not start a sentence. When
/// `guess` is true, text that already looks sentence-cased is returned unchanged. When
/// `preserve_quoted` is true, balanced quoted text keeps its original spelling. Protected ranges
/// always keep their original text.
///
/// # Arguments
/// - `text`: Text that may contain supported markup and protected spans.
/// - `guess`: Whether to leave text unchanged when it already appears sentence-cased.
/// - `preserve_quoted`: Whether to keep balanced quoted text unchanged.
///
/// # Returns
/// Sentence-cased text with its markup retained.
#[cfg(any(test, target_arch = "wasm32"))]
pub(crate) fn sentence_case_with_options(text: &str, guess: bool, preserve_quoted: bool) -> String {
  sentence_case_with_options_inner(text, guess, preserve_quoted, false)
}

/// Sentence-case rendered text and restore markup and protected text.
///
/// # Arguments
/// - `text`: Rendered text that may contain markup and case-protection markers.
/// - `guess`: Whether to keep text unchanged when it already appears sentence-cased.
/// - `preserve_quoted`: Whether to keep balanced quoted text unchanged.
/// - `internal_case_protection`: Whether `<x-case-pending>` marks protected groups.
///
/// # Returns
/// Sentence-cased text with its original markup restored.
fn sentence_case_with_options_inner(text: &str, guess: bool, preserve_quoted: bool, internal_case_protection: bool) -> String {
  // Classify the title from visible characters only; markup must not affect all-caps detection.
  let view = strip_markup(text);
  let visible: String = view.characters.iter().collect();
  let all_caps = visible.chars().flat_map(char::to_uppercase).collect::<String>() == visible;
  let all_lower = visible.chars().flat_map(char::to_lowercase).collect::<String>() == visible;
  let protected = nocase_ranges(text, internal_case_protection);
  let mut preserved: Vec<_> = protected.into_iter().map(|range| view.source_to_visible[range.start]..view.source_to_visible[range.end]).collect();
  // Check the whole visible title before collecting quote ranges. Quoted text still affects this
  // decision, even when it will be kept unchanged later.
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
    // Quote ranges use source positions, so map them to visible-text positions before restoring.
    preserved.extend(quoted_ranges(&source, &view.markup).into_iter().map(|range| view.source_to_visible[range.start]..view.source_to_visible[range.end]));
  }
  let mut edits = Vec::new();
  let mut index = 0;
  while index < tokens.len() {
    if let Some(run) = hyphenated_run(&tokens, &view.characters, index) {
      let run_tokens = &tokens[run.clone()];
      // Use the combined shape for casing; protected text is restored after all edits.
      let grouped_shape = run_tokens.iter().map(|token| if token.kind == TokenKind::Other { token_text(token, &view.characters) } else { token.shape.clone() }).collect::<String>();
      // Lowercase-leading compounds already look sentence-cased, so preserve the complete run.
      if !grouped_shape.starts_with('x') {
        let mut rendered = String::new();
        for token in run_tokens {
          if token.kind.is_word() {
            rendered.push_str(&sentence_word(token, &view.characters, all_caps, true));
          } else {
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

/// Check whether title casing may continue after a punctuation character.
///
/// Some opening and quote punctuation, plus hyphens, slashes, and quote marks, allow casing to continue.
///
/// # Arguments
/// - `character`: Punctuation immediately before a word.
///
/// # Returns
/// `true` when title casing may continue after this character.
fn permits_title_case_after(character: char) -> bool {
  matches!(get_general_category(character), GeneralCategory::OpenPunctuation | GeneralCategory::InitialPunctuation | GeneralCategory::FinalPunctuation) || matches!(character, hyphen!() | '/' | '"' | '`' | '\'') // '_' | ':'  )
}

/// Check whether a character is opening punctuation, such as an opening bracket or quote.
///
/// # Arguments
/// - `character`: Character to check.
///
/// # Returns
/// `true` when the character has the Unicode opening-punctuation category.
fn is_opening_punctuation(character: char) -> bool {
  get_general_category(character) == GeneralCategory::OpenPunctuation
}

/// Apply English title casing to visible text without changing markup or protected text.
///
/// Initials of the title and segments following terminal punctuation and whitespace are capitalized,
/// including small words. Other recognized articles, conjunctions, and prepositions remain
/// lowercase, including at the end of the title. Inner prepositions in hyphenated runs retain their
/// original case. Other words are capitalized, with recognized dotted acronyms and existing
/// mixed-case words and Greek letters preserved. A standalone lowercase `v` remains lowercase
/// as a likely abbreviation for versus. Tags are restored through the same token edit maps used
/// by other casing operations. Handles and hashtags count as title boundaries but are never cased.
///
/// # Arguments
/// - `text`: Title text that may contain supported markup and protected spans.
///
/// # Returns
/// Title-cased text with its markup and protected spelling retained.
pub(crate) fn title_case(text: &str) -> String {
  let view = strip_markup(text);
  let tokens = tokenize_title(&view.characters, false);
  // Ignore prepositions when deciding whether the title's main words are all uppercase.
  let cased_words: Vec<_> = tokens.iter().filter(|token| token.kind.is_word() && !matches!(token.kind.casing_word_kind(), Some(WordKind::Preposition { .. }))).collect();
  let all_caps = !cased_words.is_empty() && cased_words.iter().all(|token| !token.shape.contains('x'));
  let preserved: Vec<_> = nocase_ranges(text, false).into_iter().map(|range| view.source_to_visible[range.start]..view.source_to_visible[range.end]).collect();
  let mut edits = Vec::new();

  for token in &tokens {
    if !token.kind.is_word() {
      continue;
    }
    // Opening delimiters only allow capitalization at the title start or after whitespace.
    if let Some(punctuation_index) = token.start.checked_sub(1) {
      let preceding = view.characters[punctuation_index];
      let opening_at_boundary = punctuation_index == 0 || view.characters[punctuation_index - 1].is_whitespace();
      if is_punctuation(preceding) && (!permits_title_case_after(preceding) || (is_opening_punctuation(preceding) && !opening_at_boundary)) {
        continue;
      }
    }
    let original = token.text(&view.characters);
    // Keep prepositions inside a hyphenated run in their source case.
    if matches!(
      token.kind,
      TokenKind::Word {
        kind: WordKind::Preposition { .. },
        compound_position: Some(CompoundPosition::Inner),
        ..
      }
    ) {
      continue;
    }
    let rendered = title_case_word(token, &original, token.kind.segment_start().is_some(), all_caps);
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

/// Check whether an uppercase marker appears after a lowercase marker.
///
/// # Arguments
/// - `shape`: A case pattern that uses `x` for lowercase and `X` for uppercase.
///
/// # Returns
/// `true` if an `X` follows an `x`; otherwise, `false`.
fn has_inner_capital(shape: &str) -> bool {
  let mut lowercase_seen = false;
  shape.chars().any(|character| {
    let inner_capital = character == 'X' && lowercase_seen;
    lowercase_seen |= character == 'x';
    inner_capital
  })
}

/// Sentence-case a title, then decide which marked groups need protection markup.
///
/// The renderer marks eligible text groups before casing. Strict mode restores every marked
/// group; as-needed restores a group when casing changed it or its original words need protection.
/// Off mode restores the original spelling without adding protection markup. `guess` controls
/// whether already sentence-cased titles are left alone. `preserve_quoted` keeps balanced quoted
/// text unchanged. `case_protection` selects which marked groups receive protection markup.
///
/// # Arguments
/// - `text`: Rendered title text containing `<x-case-pending>` groups.
/// - `guess`: Whether to leave an already sentence-cased title unchanged.
/// - `preserve_quoted`: Whether to retain balanced quoted text as written.
/// - `case_protection`: The rule for adding protection markup to each marked group.
///
/// # Returns
/// Sentence-cased text with selected groups wrapped in protection markup.
pub(crate) fn sentence_case_title(text: &str, guess: bool, preserve_quoted: bool, case_protection: CaseProtection) -> String {
  let cased = sentence_case_with_options_inner(text, guess, preserve_quoted, true);
  let open = "<x-case-pending>";
  let close = "</x-case-pending>";
  let mut source_position = 0;
  let mut cased_position = 0;
  let mut output = String::with_capacity(cased.len());

  // Match each source group with its corresponding cased group. If either closing marker is
  // missing, stop; the remaining cased text is still appended below.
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
      } else {
        // Strict and as-needed preserve this group through later consumer casing.
        output.push_str("<x-case-protected>");
        output.push_str(original);
        output.push_str("</x-case-protected>");
      }
    } else if case_protection == CaseProtection::AsNeeded {
      // No protection is needed, so retain the source group's spelling.
      output.push_str(original);
    } else {
      // Keep the cased text if a future policy chooses neither preservation path.
      output.push_str(transformed);
    }
    source_position = source_close + close.len();
    cased_position = cased_close + close.len();
  }

  output.push_str(&cased[cased_position..]);
  output
}

/// Check whether visible title text already looks sentence-cased.
///
/// Markup is removed and nocase spans collapse to one space when their contents contain spacing.
/// Hyphenated runs count as one word. Only leading/whitespace-preceded word tokens longer than one
/// character count; prepositions, acronyms, and ordinals do not. If at least one counted
/// word has lowercase shape and those words tie or outnumber the other counted words, the title is
/// treated as already sentence-cased and left unchanged.
///
/// # Arguments
/// - `characters`: Visible title characters, without markup.
/// - `protected`: Ranges in character positions, ordered by start. Each range includes its start
///   and stops just before its end.
///
/// # Returns
/// `true` when the counted words support sentence case; otherwise, `false`.
fn looks_sentence_cased(characters: &[char], protected: &[std::ops::Range<usize>]) -> bool {
  let visible = visible_case_text(characters, protected);
  let characters: Vec<char> = visible.chars().collect();
  let tokens = tokenize_title(&characters, false);
  let (mut index, mut sentence_case, mut other_case) = (0, 0, 0);
  while index < tokens.len() {
    let run = hyphenated_run(&tokens, &characters, index).unwrap_or(index..index + 1);
    let token = &tokens[index];
    let shape = tokens[run.clone()].iter().map(|part| if part.kind == TokenKind::Other { token_text(part, &characters) } else { part.shape.clone() }).collect::<String>();
    let text_length = if run.len() == 1 { token.text_len(&characters) } else { characters[token.start..tokens[run.end - 1].end].len() };
    if !token.kind.is_word() || text_length <= 1 || matches!(token.kind.casing_word_kind(), Some(WordKind::Preposition { .. } | WordKind::Acronym | WordKind::Ordinal)) || (index != 0 && tokens[index - 1].kind != TokenKind::Whitespace) {
      // Guessing counts only leading words longer than one character, excluding special token classes.
      index = run.end;
      continue;
    }
    if !shape.contains('X') && shape.contains('x') {
      // Lowercase-shaped words support sentence case; uppercase-shaped words count against it.
      sentence_case += 1;
    } else {
      other_case += 1;
    }
    index = run.end;
  }
  sentence_case > 0 && sentence_case >= other_case
}

/// Choose the sentence-case spelling for one token.
///
/// `token` supplies the source range, shape, and capitalization state; `characters` supplies its
/// original spelling, `all_caps` controls title-wide uppercase handling, and `in_hyphenated_run`
/// lets one-letter components lowercase instead of being treated as standalone initials.
/// Non-word types pass through, while domains lowercase and ordinary words follow the decision
/// order below.
///
/// # Arguments
/// - `token`: Token type, position, and case pattern.
/// - `characters`: Original visible title characters.
/// - `all_caps`: Whether the visible title is entirely uppercase.
/// - `in_hyphenated_run`: Whether the word is part of a hyphenated word.
///
/// # Returns
/// The token's sentence-case spelling.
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
  // Sentence-ending punctuation starts a new sentence; colons do not, and title casing
  // recognizes additional punctuation.
  if matches!(token.kind.segment_start(), Some(SegmentStart::Title | SegmentStart::Punctuation('.' | '?' | '!'))) {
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

/// Choose the title-case spelling for one word.
///
/// `token` provides the subtype and case shape; `text` is its original spelling. `segment_start`
/// marks the first word of a segment. `all_caps` is true when the title has at least one
/// non-preposition word and none of those words have a lowercase shape marker.
///
/// # Arguments
/// - `token`: Token type, position, and case pattern.
/// - `text`: Original spelling of the word.
/// - `segment_start`: Whether this word starts the title or a new segment.
/// - `all_caps`: Whether the title's main words are all uppercase.
///
/// # Returns
/// The word's title-case spelling.
fn title_case_word(token: &TitleToken, text: &str, segment_start: bool, all_caps: bool) -> String {
  // Keep recognized abbreviations and number forms exactly as they appeared in the source.
  if token.kind.casing_word_kind() == Some(WordKind::Acronym) {
    return text.to_string();
  }
  // Keep the ordinal suffix/version prefix lowercase
  if matches!(token.kind.casing_word_kind(), Some(WordKind::Ordinal) | Some(WordKind::Version)) {
    return text.to_string();
  }
  if matches!(token.kind.casing_word_kind(), Some(WordKind::Preposition { .. })) {
    let compound_last = matches!(token.kind, TokenKind::Word { compound_position: Some(CompoundPosition::Last), .. });
    return title_case_preposition(text, segment_start || compound_last);
  }
  if segment_start {
    return capitalize_initial(text);
  }

  let shape = token.shape.chars().filter(|character| matches!(character, 'X' | 'x' | 'd')).collect::<String>();
  let has_upper = shape.contains('X');
  let has_lower = shape.contains('x');
  let mixed_case = has_inner_capital(&token.shape);
  if mixed_case || (!all_caps && has_upper && !has_lower) {
    // Keep existing mixed case and all-capital words unless the entire title is all caps.
    return text.to_string();
  }
  capitalize_word(text)
}

/// Case a preposition token, including phrases such as `according to`.
///
/// Capitalize its first component at a segment start or compound end. Keep spaces as they appear
/// in `text`.
///
/// # Arguments
/// - `text`: Preposition text, including its original spaces.
/// - `capitalize_first`: Whether to capitalize the first component.
///
/// # Returns
/// The preposition with the requested component capitalization.
fn title_case_preposition(text: &str, capitalize_first: bool) -> String {
  let mut output = String::new();
  let mut start = 0;
  for (index, character) in text.char_indices() {
    if matches!(character, ' ' | '\t' | '\n' | '\u{00a0}') {
      if start < index {
        let component = &text[start..index];
        // Capitalize only a first component that starts at the beginning of the phrase.
        if capitalize_first && start == 0 {
          output.push_str(&capitalize_initial(component));
        } else {
          output.extend(component.chars().flat_map(char::to_lowercase));
        }
      }
      output.push(character);
      start = index + character.len_utf8();
    }
  }
  if start < text.len() {
    let component = &text[start..];
    if capitalize_first && start == 0 {
      output.push_str(&capitalize_initial(component));
    } else {
      output.extend(component.chars().flat_map(char::to_lowercase));
    }
  }
  output
}

/// Check whether a character belongs to one of the Greek script blocks.
///
/// Greek letters can represent case-sensitive symbols, so title casing leaves them unchanged.
///
/// # Arguments
/// - `character`: Character to check.
///
/// # Returns
/// `true` when the character falls in a Greek script block.
fn is_greek_script(character: char) -> bool {
  matches!(character as u32, 0x0370..=0x03e1 | 0x03f0..=0x03ff | 0x1f00..=0x1fff)
}

/// Uppercase the first cased character and leave the rest unchanged.
///
/// Keep Greek characters unchanged because they can be case-sensitive symbols.
///
/// # Arguments
/// - `text`: Text whose first lowercase or uppercase character may need changing.
///
/// # Returns
/// Text with its first cased character uppercased, except for Greek characters.
fn capitalize_initial(text: &str) -> String {
  let mut output = String::new();
  let mut characters = text.chars();
  for character in characters.by_ref() {
    if character.is_lowercase() || character.is_uppercase() {
      // Greek initials can be mathematical symbols whose case must remain unchanged.
      if is_greek_script(character) {
        output.push(character);
      } else {
        output.extend(character.to_uppercase());
      }
      break;
    }
    output.push(character);
  }
  output.extend(characters);
  output
}

/// Uppercase the first cased character and lowercase the rest.
///
/// Keep Greek characters unchanged because they can be case-sensitive symbols.
///
/// # Arguments
/// - `text`: Word to capitalize.
///
/// # Returns
/// The word with its first cased character uppercased and later cased characters lowercased.
fn capitalize_word(text: &str) -> String {
  let mut capitalized = false;
  let mut output = String::new();
  for character in text.chars() {
    // Greek letters often denote case-sensitive symbols rather than English words.
    if !character.is_ascii() && is_greek_script(character) {
      output.push(character);
      capitalized |= character.is_lowercase() || character.is_uppercase();
    } else if !capitalized && (character.is_lowercase() || character.is_uppercase()) {
      output.extend(character.to_uppercase());
      capitalized = true;
    } else {
      output.extend(character.to_lowercase());
    }
  }
  output
}

/// Keep the first character and lowercase the remaining text.
///
/// # Arguments
/// - `text`: Text to change.
///
/// # Returns
/// The first character unchanged, followed by the lowercase form of the rest.
fn lowercase_after_first(text: &str) -> String {
  let mut characters = text.chars();
  let Some(first) = characters.next() else {
    return String::new();
  };
  first.to_string().chars().chain(characters.flat_map(char::to_lowercase)).collect()
}

/// Lowercase title-cased components after the first component of a hyphenated word.
///
/// Components already lowercase, mixed case, or acronym-shaped stay unchanged.
///
/// # Arguments
/// - `text`: Hyphenated text to adjust.
///
/// # Returns
/// Text with qualifying later components lowercased and the original separators retained.
fn lower_connected_inner_words(text: &str) -> String {
  let mut output = String::new();
  let mut start = 0;
  for (index, character) in text.char_indices() {
    if matches!(character, hyphen!()) {
      // Keep each separator attached to its preceding component while splitting.
      output.push_str(&text[start..index + character.len_utf8()]);
      start = index + character.len_utf8();
    }
  }
  output.push_str(&text[start..]);
  let mut parts = output.split_inclusive(&HYPHENS[..]).peekable();
  let mut result = String::new();
  let mut first = true;
  while let Some(part) = parts.next() {
    // split_inclusive keeps a trailing hyphen on its component; trim it only for casing.
    let has_separator = part.ends_with(&HYPHENS[..]);
    let word = part.trim_end_matches(&HYPHENS[..]);
    if first {
      // The connected word begins the sentence, so preserve its first component.
      result.push_str(word);
      first = false;
    } else if title_cased_word(word) {
      // Lower components with one uppercase initial and an otherwise lowercase remainder.
      result.extend(word.chars().flat_map(char::to_lowercase));
    } else {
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

/// Check whether a word starts uppercase and has only lowercase letters after it.
///
/// # Arguments
/// - `text`: Word to check.
///
/// # Returns
/// `true` when the first character is uppercase and every later character is lowercase.
fn title_cased_word(text: &str) -> bool {
  let mut characters = text.chars();
  characters.next().is_some_and(char::is_uppercase) && characters.all(char::is_lowercase)
}

/// Remove protected ranges for sentence-case guessing.
///
/// Keep one space where removed text contained spacing, so words on either side do not join.
///
/// # Arguments
/// - `characters`: Visible title characters.
/// - `protected`: Ranges in character positions, ordered by start. Each range includes its start
///   and stops just before its end.
///
/// # Returns
/// Visible text without the protected ranges, with a separator kept where needed.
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

/// Find the source ranges inside complete protected elements.
///
/// The parser reports character positions, not byte offsets. Nested ranges are merged. An
/// unclosed element does not protect the text after it.
///
/// # Arguments
/// - `text`: Text that may contain protection markup.
/// - `internal_case_protection`: Whether `<x-case-pending>` marks protected text.
///
/// # Returns
/// Ranges of protected text, in source-character positions. Each range includes its start and
/// stops just before its end.
///
/// # Panics
/// Panics if the HTML parser cannot process the input. The parser normally recovers from malformed
/// markup; a parser error here means the input could not be represented.
fn nocase_ranges(text: &str, internal_case_protection: bool) -> Vec<std::ops::Range<usize>> {
  // Avoid starting the HTML parser when there cannot be a tag.
  if !text.contains('<') {
    return Vec::new();
  }
  let dom = crate::htmlparser::parse(text, crate::htmlparser::ParseOptions { minimal_html: true });
  let mut ranges = Vec::new();
  let mut pending: Vec<_> = dom.iter().collect();
  while let Some(node) = pending.pop() {
    let crate::htmlparser::Node::Tag(tag) = node else { continue };
    pending.extend(tag.children());
    // Only the listed tags and attributes mark text as protected.
    let nocase = matches!(tag.name.as_str(), "nc" | "nocase")
      || (internal_case_protection && tag.name == "x-case-pending")
      || (tag.name == "span"
        && tag
          .attributes
          .iter()
          .any(|attr| attr.name == "class" && attr.value.as_ref().is_some_and(|value| htmlize::unescape_attribute(&value.value).split_ascii_whitespace().any(|class| class == "nocase"))));
    if !nocase {
      continue;
    }
    // An unclosed tag has no reliable end position, so leave its contents unprotected.
    let Some(close) = &tag.close else { continue };
    ranges.push(tag.open.char_end..close.char_start);
  }
  ranges.sort_by_key(|range| (range.start, range.end));
  let mut merged: Vec<std::ops::Range<usize>> = Vec::new();
  for range in ranges {
    if let Some(previous) = merged.last_mut()
      && range.start < previous.end
    {
      // Nested protected tags cover one continuous range of source text.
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

  /// Find protected text between its matching opening and closing tags.
  #[test]
  fn protection_uses_matching_html_ranges() {
    let text = "\u{00e9} <span data-x='>' class='no&#99;ase'>One <b>MiXeD</b></span> TAIL";
    let chars: Vec<char> = text.chars().collect();
    let ranges = nocase_ranges(text, false);
    assert_eq!(ranges.len(), 1);
    assert_eq!(chars[ranges[0].clone()].iter().collect::<String>(), "One <b>MiXeD</b>");
    assert!(nocase_ranges("\u{00e9} <nc>One <b>MiXeD</b>", false).is_empty());
    let nested = "<nc>One <nc>MiXeD</nc> Tail</nc>";
    let chars: Vec<char> = nested.chars().collect();
    let ranges = nocase_ranges(nested, false);
    assert_eq!(ranges.len(), 1);
    assert_eq!(chars[ranges[0].clone()].iter().collect::<String>(), "One <nc>MiXeD</nc> Tail");
  }

  /// Remove recognized tags but keep invalid tag-like text visible.
  #[test]
  fn casing_markup_uses_html_tokens() {
    let text = "\u{00e9} <\\value <b title='>'>One</b> </1> tail";
    let view = strip_markup(text);
    assert_eq!(view.characters.iter().collect::<String>(), "\u{00e9} <\\value One </1> tail");
    assert_eq!(view.markup.iter().map(|tag| tag.text.as_str()).collect::<Vec<_>>(), ["<b title='>'>", "</b>"]);
  }

  /// Use parser source spans while retaining complete unmatched closing tags.
  #[test]
  fn casing_markup_uses_parser_spans() {
    let text = "\u{00e9} <b title='>'>One</b> </nc> <i";
    let view = strip_markup(text);
    assert_eq!(view.characters.iter().collect::<String>(), "\u{00e9} One  <i");
    assert_eq!(view.markup.iter().map(|tag| tag.text.as_str()).collect::<Vec<_>>(), ["<b title='>'>", "</b>", "</nc>"]);

    let comment = strip_markup("One <!--comment--> Two");
    assert_eq!(comment.characters.iter().collect::<String>(), "One <!--comment--> Two");
    assert!(comment.markup.is_empty());
  }

  /// Case text regardless of HTML nesting, except explicitly protected content.
  #[test]
  fn casing_ignores_markup_depth() {
    assert_eq!(title_case("A <unsupported>the story</unsupported> continues"), "A <Unsupported>the Story</Unsupported> Continues");
    assert_eq!(sentence_case_with_options("A <unsupported>AND Story</unsupported> Continues", false, false), "A <unsupported>and story</unsupported> continues");
    assert_eq!(title_case("a <i>the story</i> and <nc>MiXeD Words</nc>"), "A <i>the Story</i> and <nc>MiXeD Words</nc>");
    assert_eq!(sentence_case_with_options("A <i>THE Story</i> and <nc>MiXeD Words</nc>", false, false), "A <i>the story</i> and <nc>MiXeD Words</nc>");
  }

  /// Treat unsupported HTML as text and retain supported tags.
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

  /// Place a tag after all characters produced by an uppercase expansion.
  #[test]
  fn title_case_keeps_markup_after_uppercase_expansion() {
    assert_eq!(title_case("\u{00df}<i>eta"), "SS<i>eta");
  }

  /// Allow opening delimiters to start words only at title/segment boundaries.
  #[test]
  fn title_case_respects_opening_punctuation_boundaries() {
    for (source, expected) in [("(word result", "(Word Result"), ("a (word result", "A (Word Result"), ("a(word result", "A(word Result"), ("a.(word result", "A.(word Result")] {
      assert_eq!(title_case(source), expected, "{source}");
    }
  }

  /// Capitalize a word after a Unicode hyphen in a title.
  #[test]
  fn title_case_after_unicode_hyphen() {
    assert_eq!(title_case("Elongated single\u{2010}domain ferromagnetic particles"), "Elongated Single\u{2010}Domain Ferromagnetic Particles");
  }
}

/// Find balanced quoted ranges that do not cross a line feed.
///
/// Quotes inside markup tags are ignored. A pair is returned only when both delimiters occur on
/// the same line.
///
/// # Arguments
/// - `characters`: Original source characters.
/// - `markup`: Removed tags with their source-character positions.
///
/// # Returns
/// Ranges for balanced quoted text, in character positions. Each range includes its opening quote
/// and stops just after its closing quote.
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
      '\u{201c}' => Some('\u{201d}'),
      '\u{2018}' => Some('\u{2019}'),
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
