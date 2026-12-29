//! Match the title-casing prepositions and short phrases.

/// Phrases are ordered like their former prioritized alternatives so longer expressions
/// are tried before their standalone components.
const PHRASES: &[&str] = &[
  "as long as",
  "as soon as",
  "regardless of",
  "subsequent to",
  "according to",
  "pursuant to",
  "rather than",
  "apart from",
  "as regards",
  "aside from",
  "because of",
  "except for",
  "instead of",
  "outside of",
  "inside of",
  "ahead of",
  "close to",
  "far from",
  "out from",
  "owing to",
  "prior to",
  "right of",
  "where as",
  "back to",
  "near to",
  "next to",
  "such as",
  "that of",
  "as for",
  "as per",
  "due to",
  "out of",
  "as if",
  "as of",
  "on to",
  "up to",
  "vis-à-vis",
  "notwithstanding",
  "throughout",
  "underneath",
  "alongside",
  "forenenst",
  "although",
  "against",
  "amongst",
  "apropos",
  "astride",
  "athwart",
  "barring",
  "because",
  "beneath",
  "besides",
  "between",
  "despite",
  "through",
  "thruout",
  "towards",
  "without",
  "across",
  "amidst",
  "anenst",
  "around",
  "before",
  "behind",
  "beside",
  "beyond",
  "during",
  "except",
  "inside",
  "modulo",
  "toward",
  "unless",
  "versus",
  "within",
  "about",
  "above",
  "afore",
  "after",
  "along",
  "among",
  "aside",
  "below",
  "circa",
  "given",
  "since",
  "under",
  "until",
  "while",
  "amid",
  "apud",
  "atop",
  "down",
  "from",
  "into",
  "lest",
  "like",
  "near",
  "next",
  "onto",
  "over",
  "plus",
  "sans",
  "than",
  "thru",
  "till",
  "unto",
  "upon",
  "when",
  "with",
  "and",
  "but",
  "for",
  "nor",
  "off",
  "out",
  "per",
  "pro",
  "qua",
  "the",
  "van",
  "via",
  "von",
  "yet",
  "al",
  "an",
  "as",
  "at",
  "by",
  "ca",
  "d'",
  "de",
  "et",
  "if",
  "in",
  "of",
  "on",
  "or",
  "so",
  "to",
  "up",
  "vs",
  "a",
  "b",
  "c",
  "d",
  "e",
  "f",
  "g",
  "h",
  "j",
  "k",
  "l",
  "m",
  "n",
  "o",
  "p",
  "q",
  "r",
  "s",
  "t",
  "u",
  "w",
  "x",
  "y",
  "z",
];

/// Return the longest matching preposition at the beginning of `source`.
///
/// Matching follows ASCII case folding (Unicode case folding for `or:`), accepts only the
/// parser's four separator spaces, and
/// requires a separator or end of input after the phrase. The single-letter alternatives are
/// lowercase-only so uppercase initials remain words.
pub(crate) fn match_preposition(source: &str) -> Option<&str> {
  if let Some(end) = phrase_end(source, "or:", false, true)
    && source[end..].chars().next().is_some_and(is_preposition_space)
  {
    return Some(&source[..end - 1]);
  }

  for phrase in PHRASES {
    let lowercase_only = phrase.len() == 1;
    if let Some(end) = phrase_end(source, phrase, lowercase_only, false)
      && source[end..].chars().next().is_none_or(is_preposition_space)
    {
      return Some(&source[..end]);
    }
  }

  None
}

/// Return the byte offset after `phrase` when it matches at the start of `source`.
///
/// A space in the phrase consumes one or more accepted source spaces. Letters use Unicode
/// simple-case equivalence, except the accented `à` in `vis-à-vis`, which must match exactly.
fn phrase_end(source: &str, phrase: &str, lowercase_only: bool, unicode_case: bool) -> Option<usize> {
  let mut source_offset = 0;
  let mut phrase_chars = phrase.chars();
  while let Some(expected) = phrase_chars.next() {
    if expected == ' ' {
      let start = source_offset;
      while let Some(character) = source[source_offset..].chars().next().filter(|character| is_preposition_space(*character)) {
        source_offset += character.len_utf8();
      }
      if source_offset == start {
        return None;
      }
      continue;
    }

    let actual = source[source_offset..].chars().next()?;
    let equal = if lowercase_only || expected == '\u{00e0}' {
      actual == expected
    } else if unicode_case {
      case_equivalent(actual, expected)
    } else {
      actual.is_ascii() && expected.is_ascii() && actual.eq_ignore_ascii_case(&expected)
    };
    if !equal {
      return None;
    }
    source_offset += actual.len_utf8();
  }
  Some(source_offset)
}

/// Return whether two characters have the same single-character uppercase mapping.
fn case_equivalent(left: char, right: char) -> bool {
  left == right || left.to_uppercase().eq(right.to_uppercase())
}

/// Return whether a character is one of the whitespace separators accepted by prepositions.
fn is_preposition_space(character: char) -> bool {
  matches!(character, ' ' | '\t' | '\n' | '\u{00a0}')
}

#[cfg(test)]
mod tests {
  use super::match_preposition;

  /// Prefer whole phrases and retain their original source spacing.
  #[test]
  fn phrase_match_preserves_spacing_and_boundaries() {
    assert_eq!(match_preposition("according\tto Results"), Some("according\tto"));
    assert_eq!(match_preposition("as long asx"), Some("as"));
    assert_eq!(match_preposition("in\u{2003}"), None);
  }

  /// Keep the special colon form and lowercase-only short alternatives distinct.
  #[test]
  fn special_and_single_letter_matches_keep_case_rules() {
    assert_eq!(match_preposition("OR:\u{00a0}results"), Some("OR"));
    assert_eq!(match_preposition("or:results"), None);
    assert_eq!(match_preposition("a "), Some("a"));
    assert_eq!(match_preposition("A "), None);
    assert_eq!(match_preposition("ſince "), None);
    assert_eq!(match_preposition("vis-\u{00e0}-vis "), Some("vis-\u{00e0}-vis"));
    assert_eq!(match_preposition("VIS-\u{00c0}-VIS "), None);
  }
}
