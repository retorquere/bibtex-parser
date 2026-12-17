use unicode_normalization::{UnicodeNormalization, char::canonical_combining_class};

/// Decompose to NFD, then sort each mark run by CCC and code point for deterministic ties.
pub(crate) fn ordered_nfd(text: &str) -> String {
  let mut decomposed: Vec<char> = text.nfd().collect();
  let mut index = 0;
  while index < decomposed.len() {
    // Starters delimit mark runs and remain fixed in the sequence.
    if canonical_combining_class(decomposed[index]) == 0 {
      index += 1;
      continue;
    }

    let start = index;
    while index < decomposed.len() && canonical_combining_class(decomposed[index]) != 0 {
      index += 1;
    }
    decomposed[start..index].sort_by_key(|character| (canonical_combining_class(*character), *character as u32));
  }
  decomposed.into_iter().collect()
}

#[cfg(test)]
mod tests {
  use super::ordered_nfd;

  /// Sort by CCC first and use code point order to resolve equal-CCC marks.
  #[test]
  fn mark_order_is_deterministic_for_equal_classes() {
    assert_eq!(ordered_nfd("a\u{0301}\u{0300}"), "a\u{0300}\u{0301}");
    assert_eq!(ordered_nfd("a\u{0300}\u{0301}"), "a\u{0300}\u{0301}");
    assert_eq!(ordered_nfd("é\u{0327}"), "e\u{0327}\u{0301}");
  }
}
