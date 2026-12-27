use std::borrow::Cow;

/// Remove braces around single control-sequence arguments in a TeX mapping key.
///
/// Return a borrowed string when it needs no change. Keep literal groups, multi-token groups,
/// and groups followed by whitespace intact. Add a separator when needed so an unbraced control
/// word does not absorb the next letter.
pub(crate) fn normalize_tex_mapping_key(source: &str) -> Cow<'_, str> {
  if !source.contains("{\\") {
    return Cow::Borrowed(source);
  }

  let chars: Vec<char> = source.chars().collect();
  let mut output = String::with_capacity(source.len());
  let mut position = 0;
  while position < chars.len() {
    if chars[position] != '\\' || position + 1 == chars.len() {
      output.push(chars[position]);
      position += 1;
      continue;
    }

    // Copy the complete control word or single-character control symbol.
    output.push('\\');
    position += 1;
    let control_word = chars[position].is_alphabetic();
    output.push(chars[position]);
    position += 1;
    if control_word {
      while position < chars.len() && chars[position].is_alphabetic() {
        output.push(chars[position]);
        position += 1;
      }
    }

    // Only groups holding exactly one control sequence can be unbraced.
    while chars.get(position) == Some(&'{') && chars.get(position + 1) == Some(&'\\') && position + 2 < chars.len() {
      let start = position + 2;
      let argument_word = chars[start].is_alphabetic();
      let mut end = start + 1;
      if argument_word {
        while end < chars.len() && chars[end].is_alphabetic() {
          end += 1;
        }
      }
      if chars.get(end) != Some(&'}') {
        break;
      }
      // Whitespace after a group is content; after a control word it would be consumed as a delimiter.
      if argument_word && chars.get(end + 1).is_some_and(|character| character.is_whitespace()) {
        break;
      }
      output.push('\\');
      output.extend(&chars[start..end]);
      position = end + 1;
      if argument_word && chars.get(position).is_some_and(|character| character.is_alphabetic()) {
        output.push(' ');
      }
    }
  }
  Cow::Owned(output)
}
