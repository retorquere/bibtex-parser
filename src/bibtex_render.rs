//! Interpret raw BibTeX entries, render TeX fields, and apply library-level policies.

use std::{collections::HashMap, num::NonZeroUsize};

use crate::{Annotation, AnnotationContent, CrossRefSource, FieldValue, JabRefGroup, Library, Name, Options, PARSER_DATA, ParseError, ParsedEntry, ParsedLibrary, VERBATIM_FIELDS, casing, crossref_inherit, default_remove_outer_braces, parse_jabref_metadata, tex};

const NAME_FIELDS: &[&str] = &[
  "afterword",
  "author",
  "annotator",
  "bookauthor",
  "collaborator",
  "commentator",
  "director",
  "editor",
  "editora",
  "editorb",
  "editors",
  "foreword",
  "holder",
  "introduction",
  "namea",
  "nameb",
  "namec",
  "scriptwriter",
  "shortauthor",
  "shorteditor",
  "sortname",
  "translator",
];

const TITLE_FIELDS: &[&str] = &["title", "subtitle", "series", "shorttitle", "booktitle", "origtitle", "maintitle", "eventtitle"];

const RICHTEXT_FIELDS: &[&str] = &["annotation", "comment", "annote", "review", "notes", "note"];

const LIST_FIELDS: &[&str] = &[
  "address",
  "entryset",
  "institution",
  "labelname",
  "language",
  "list?",
  "location",
  "organization",
  "origlocation",
  "origpublisher",
  "origlanguage",
  "pageref",
  "publisher",
  "related",
  "relatedoptions",
  "school",
  "xdata",
];

/// Return whether `field` is one of the numbered export fields kept verbatim.
fn is_sequence_verbatim_field(field: &str) -> bool {
  ["keywords+duplicate-", "citeulike-linkout-", "bdsk-url-"]
    .iter()
    .any(|prefix| field.strip_prefix(prefix).is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())))
}

/// Split a value at unescaped separators outside brace groups.
fn split_top_level(input: &str, separator: char) -> Vec<String> {
  let mut parts = Vec::new();
  let mut part = String::new();
  let mut depth = 0usize;
  let mut escaped = false;
  for ch in input.chars() {
    if escaped {
      // Escaped separators and braces are literal content.
      part.push(ch);
      escaped = false;
      continue;
    }
    match ch {
      '\\' => escaped = true,
      '{' => depth += 1,
      '}' => depth = depth.saturating_sub(1),
      _ => {}
    }
    // Separators split only after the current group has closed.
    if ch == separator && depth == 0 {
      parts.push(part.trim().to_string());
      part.clear();
    } else {
      part.push(ch);
    }
  }
  parts.push(part.trim().to_string());
  parts
}

/// Split a name list at top-level `and` tokens surrounded by ASCII whitespace.
fn split_names(input: &str) -> Vec<String> {
  let chars: Vec<char> = input.chars().collect();
  let mut result = Vec::new();
  let mut start = 0;
  let mut depth = 0usize;
  let mut escaped = false;
  let mut index = 0;
  while index < chars.len() {
    let ch = chars[index];
    if escaped {
      escaped = false;
      index += 1;
      continue;
    }
    if ch == '\\' {
      escaped = true;
    } else if ch == '{' {
      depth += 1;
    } else if ch == '}' {
      depth = depth.saturating_sub(1);
    } else if depth == 0 && index + 3 <= chars.len() {
      let token: String = chars[index..index + 3].iter().collect();
      // Do not split inside a group or on a substring such as `Anderson`.
      // Require `and` to be a complete token at the current top-level depth.
      if token.eq_ignore_ascii_case("and") && index > 0 && chars[index - 1].is_ascii_whitespace() && index + 3 < chars.len() && chars[index + 3].is_ascii_whitespace() {
        result.push(chars[start..index].iter().collect::<String>().trim().to_string());
        index += 3;
        while index < chars.len() && chars[index].is_ascii_whitespace() {
          index += 1;
        }
        start = index;
        continue;
      }
    }
    index += 1;
  }
  result.push(chars[start..].iter().collect::<String>().trim().to_string());
  result.into_iter().filter(|name| !name.is_empty()).collect()
}

/// Split list fields on commas where required, and other name lists on `and`.
fn split_literal_list(field: &str, input: &str) -> Vec<String> {
  if matches!(field, "entryset" | "related" | "relatedoptions" | "xdata") {
    split_top_level(input, ',').into_iter().filter(|item| !item.is_empty()).collect()
  } else {
    split_names(input)
  }
}

/// Split a name into words at ASCII whitespace outside brace groups.
fn split_name_words(input: &str) -> Vec<String> {
  let mut words = Vec::new();
  let mut word = String::new();
  let (mut depth, mut escaped) = (0usize, false);
  for character in input.chars() {
    if escaped {
      word.push(character);
      escaped = false;
    } else if character == '\\' {
      word.push(character);
      escaped = true;
    } else if character == '{' {
      depth += 1;
      word.push(character);
    } else if character == '}' {
      depth = depth.saturating_sub(1);
      word.push(character);
    } else if character.is_ascii_whitespace() && depth == 0 {
      if !word.is_empty() {
        words.push(std::mem::take(&mut word));
      }
    } else {
      word.push(character);
    }
  }
  if !word.is_empty() {
    words.push(word);
  }
  words
}

/// Remove one outer brace pair from a name part when it encloses the whole part.
fn clean_name_part(value: &str) -> String {
  let value = value.trim();
  if value.starts_with('{') && value.ends_with('}') && value.len() >= 2 { value[1..value.len() - 1].trim().to_string() } else { value.to_string() }
}

/// Parse one name using extended-name, comma-separated, or first-last syntax.
///
/// The name is split at root-level commas before rendering, so a comma inside a brace group
/// stays part of a component.
pub(crate) fn parse_name(input: &str, entry_key: &str, renderer: &mut tex::LibraryRenderer) -> Name {
  // A fully braced name is an indivisible literal rather than a family/given name pair.
  let unwrapped = remove_outer_braces(input);
  if unwrapped != input {
    return Name {
      name: Some(renderer.render(&unwrapped, tex::RenderContext::field(tex::RenderMode::Text, false, false)).trim().to_string()),
      ..Name::default()
    };
  }
  let source = input.trim();
  // Split at root-level text before rendering: rendering drops group delimiters, so a comma
  // inside a brace group such as `{Roe, Inc.}` would otherwise become a name separator.
  let mut parts = renderer.render_name_parts(source);
  if parts.len() == 3 && parts[2].is_empty() {
    // Ignore the trailing empty part before applying BibTeX comma-name rules.
    parts.pop();
  }
  // Treat comma-separated parts as extended properties only when every part has a valid key=value signature.
  let extended = parts.len() > 1 && parts.iter().all(|part| part.split_once('=').is_some_and(|(key, _)| is_extended_name_key(key.trim())));
  if extended {
    let mut name = Name::default();
    for part in parts {
      let Some((key, value)) = part.split_once('=') else {
        continue;
      };
      let key = key.trim().to_ascii_lowercase();
      let value = clean_name_part(value);
      match key.as_str() {
        "given" if !value.is_empty() => name.first_name = Some(value),
        "family" if !value.is_empty() => name.last_name = Some(value),
        "given-i" if !value.is_empty() => name.initial = Some(value),
        "useprefix" => name.useprefix = Some(value.eq_ignore_ascii_case("true")),
        "juniorcomma" => name.juniorcomma = Some(value.eq_ignore_ascii_case("true")),
        // Keep nonempty extension properties instead of discarding unknown keys.
        _ if !value.is_empty() => {
          name.extra.insert(key, value);
        }
        _ => {}
      }
    }
    return name;
  }

  // BibTeX comma form is `family, suffix, given`; without commas names use first-last rules.
  // More than three comma parts are diagnosed and discarded, retaining only these first fields.
  if parts.len() > 1 {
    if parts.len() > 3 {
      let joined = parts.join(", ");
      let key_prefix = if entry_key.is_empty() { String::new() } else { format!("@{entry_key}: ") };
      renderer.errors.push(ParseError {
        error: format!("{key_prefix}unexpected {}-part name \"{joined}\", dropping \"{}\"", parts.len(), parts[3..].join(", ")),
        input: joined,
      });
    }
    let (last_name, suffix, first_name) = match parts.as_slice() {
      [last, first] => (last.as_str(), None, Some(first.as_str())),
      [last, suffix, first, ..] => (last.as_str(), Some(suffix.as_str()), Some(first.as_str())),
      [last] => (last.as_str(), None, None),
      [] => ("", None, None),
    };
    let last_name = clean_name_part(last_name);
    let mut name = Name {
      last_name: (!last_name.is_empty()).then_some(last_name.clone()),
      first_name: first_name.map(clean_name_part).filter(|name| !name.is_empty()),
      suffix: suffix.map(clean_name_part).filter(|name| !name.is_empty()),
      ..Name::default()
    };
    // A lowercase particle sequence in the family slot becomes the prefix; the final token is the surname.
    if let Some((split, _)) = last_name
      .char_indices()
      .rev()
      .find(|(index, ch)| *ch == ' ' && *index > 0 && *index + ch.len_utf8() < last_name.len() && last_name[..*index].chars().all(|prefix| prefix.is_ascii_lowercase() || matches!(prefix, '.' | '\'' | ' ')))
    {
      name.prefix = Some(last_name[..split].to_string());
      name.last_name = Some(last_name[split + 1..].to_string());
    }
    return name;
  }

  let words: Vec<String> = split_name_words(source)
    .iter()
    .map(|word| renderer.render(word, tex::RenderContext::field(tex::RenderMode::Text, false, false)).trim().to_string())
    .filter(|word| !word.is_empty())
    .map(|word| clean_name_part(&word))
    .collect();
  if words.len() <= 1 {
    return Name { last_name: words.first().cloned(), ..Name::default() };
  }
  let prefix_index = words.iter().position(|word| word.chars().next().is_some_and(|ch| ch.is_ascii_lowercase()));
  // Lowercase particles mark the prefix; all-uppercase names use the final token as family name.
  match prefix_index {
    None => Name {
      first_name: Some(words[..words.len() - 1].join(" ")),
      last_name: words.last().cloned(),
      ..Name::default()
    },
    Some(0) => Name {
      first_name: Some(words[..words.len() - 1].join(" ")),
      last_name: words.last().cloned(),
      ..Name::default()
    },
    Some(index) => {
      let postfix = words.iter().enumerate().skip(index + 1).find(|(_, word)| word.chars().next().is_some_and(|ch| !ch.is_ascii_lowercase())).map(|(i, _)| i);
      if let Some(postfix) = postfix {
        Name {
          first_name: Some(words[..index].join(" ")),
          prefix: Some(words[index..postfix].join(" ")),
          last_name: Some(words[postfix..].join(" ")),
          ..Name::default()
        }
      } else {
        Name {
          first_name: Some(words[..words.len() - 1].join(" ")),
          last_name: words.last().cloned(),
          ..Name::default()
        }
      }
    }
  }
}

/// Check whether a key uses letters, with at most one hyphen joining two letter groups.
fn is_extended_name_key(key: &str) -> bool {
  let is_letters = |segment: &str| !segment.is_empty() && segment.chars().all(|character| character.is_ascii_alphabetic());
  match key.split_once('-') {
    Some((prefix, suffix)) => is_letters(prefix) && is_letters(suffix) && !suffix.contains('-'),
    None => is_letters(key),
  }
}

/// Choose the parser mode for a field.
///
/// A matching `verbatimFields` entry wins immediately. Otherwise an explicit `fieldMode` disables
/// ordinary default lists, even when its value is unrecognized and leaves the mode as `literal`.
/// Built-in keyword and numbered export-field patterns still force `verbatim`, overriding
/// configured modes. Without an override, the last matching default list wins.
pub(crate) fn field_mode(field: &str, options: &Options) -> String {
  if options.verbatim_fields.iter().any(|pattern| wildflower::Pattern::new(pattern.to_lowercase()).matches(field)) {
    return "verbatim".to_owned();
  }

  let configured = options.field_mode.get(field);
  let has_override = configured.is_some();
  let mut mode = "literal";
  let matches_verbatim_pattern = field == "keywords" || is_sequence_verbatim_field(field);
  for (candidate, matches_default) in [
    ("namelist", !has_override && NAME_FIELDS.contains(&field)),
    ("title", !has_override && TITLE_FIELDS.contains(&field)),
    ("verbatim", !has_override && VERBATIM_FIELDS.contains(&field)),
    ("richtext", !has_override && RICHTEXT_FIELDS.contains(&field)),
    ("literallist", !has_override && LIST_FIELDS.iter().any(|pattern| wildflower::Pattern::new(pattern.to_lowercase()).matches(field))),
  ] {
    if configured.is_some_and(|configured| configured == candidate) || matches_default {
      mode = candidate;
    }
    if matches_verbatim_pattern {
      mode = "verbatim";
    }
  }
  mode.to_string()
}

/// Split a Biber annotation field name into its base field and annotation name.
fn annotation_parts(field: &str) -> Option<(String, String)> {
  if let Some(field) = field.strip_suffix("+an") {
    return Some((field.to_owned(), "default".to_owned()));
  }
  field.split_once("+an:").map(|(field, name)| (field.to_owned(), name.to_owned()))
}

/// Parse Biber annotation clauses and retain each clause's scope and index.
pub(crate) fn parse_annotation(input: &str) -> Vec<Annotation> {
  let mut output = Vec::new();
  for annotation in split_annotation(input, ';') {
    let Some((key, value)) = annotation.split_once('=') else {
      continue;
    };
    let key = key.trim();
    let parsed = parse_annotation_content(value);

    if let Some((index, part)) = key.split_once(':')
      && let Ok(index) = index.parse::<usize>()
    {
      if let Some(index) = NonZeroUsize::new(index) {
        output.push(Annotation::Part { index, name: part.to_owned(), value: parsed });
      }
      continue;
    }
    if let Ok(index) = key.parse::<usize>() {
      if let Some(index) = NonZeroUsize::new(index) {
        output.push(Annotation::Item { index, value: parsed });
      }
    } else {
      output.push(Annotation::Field { value: parsed });
    }
  }
  output
}

/// Parse quoted content as one value, or unquoted content as a comma-separated list.
fn parse_annotation_content(value: &str) -> AnnotationContent {
  let values = split_annotation(value, ',');
  if values.len() == 1 && value.trim().starts_with('"') {
    AnnotationContent::Text(parse_annotation_literal(values[0]))
  } else {
    AnnotationContent::List(values.into_iter().map(parse_annotation_literal).collect())
  }
}

/// Split clauses or values without splitting inside quoted text.
fn split_annotation(input: &str, separator: char) -> Vec<&str> {
  let mut parts = Vec::new();
  let mut start = 0;
  let mut quoted = false;
  let mut escaped = false;
  for (index, character) in input.char_indices() {
    if quoted && escaped {
      escaped = false;
      continue;
    }
    if quoted && character == '\\' {
      escaped = true;
      continue;
    }
    if character == '"' {
      quoted = !quoted;
    } else if character == separator && !quoted {
      parts.push(&input[start..index]);
      start = index + character.len_utf8();
    }
  }
  parts.push(&input[start..]);
  parts
}

/// Remove matching quotes and decode escaped quotes.
///
/// Keep other backslashes and their following characters unchanged.
fn parse_annotation_literal(value: &str) -> String {
  let value = value.trim();
  let Some(contents) = value.strip_prefix('"').and_then(|value| value.strip_suffix('"')) else {
    return value.to_owned();
  };
  let mut decoded = String::new();
  let mut characters = contents.chars();
  while let Some(character) = characters.next() {
    if character == '\\' {
      match characters.next() {
        Some('"') => decoded.push('"'),
        Some(escaped) => {
          decoded.push('\\');
          decoded.push(escaped);
        }
        None => decoded.push('\\'),
      }
    } else {
      decoded.push(character);
    }
  }
  decoded
}

/// Finalize the rendered text in each annotation clause.
fn finalize_annotation_value(annotations: &mut [Annotation], collapse_markup: bool) {
  for annotation in annotations {
    let value = match annotation {
      Annotation::Field { value } | Annotation::Item { value, .. } | Annotation::Part { value, .. } => value,
    };
    finalize_annotation_content(value, collapse_markup);
  }
}

/// Finalize markup in a single annotation value or each item in its list.
fn finalize_annotation_content(content: &mut AnnotationContent, collapse_markup: bool) {
  match content {
    AnnotationContent::Text(text) => *text = tex::finalize_markup(text, collapse_markup),
    AnnotationContent::List(values) => {
      for value in values {
        *value = tex::finalize_markup(value, collapse_markup);
      }
    }
  }
}

/// Remove one outer brace pair when it encloses the complete balanced value.
///
/// Return the input unchanged if it has no such pair.
fn remove_outer_braces(value: &str) -> String {
  if !value.starts_with('{') || !value.ends_with('}') || value.len() < 2 {
    return value.to_string();
  }
  let inner = &value[1..value.len() - 1];
  let mut depth = 0usize;
  let mut escaped = false;
  for ch in inner.chars() {
    if escaped {
      escaped = false;
      continue;
    }
    match ch {
      '\\' => escaped = true,
      '{' => depth += 1,
      '}' if depth == 0 => return value.to_string(),
      '}' => depth -= 1,
      _ => {}
    }
  }
  if depth == 0 { inner.to_string() } else { value.to_string() }
}

/// Return fields that should lose one outer brace pair.
///
/// Use the configured list when it differs from the defaults. Otherwise derive the list from
/// field modes and include keyword fields.
fn remove_outer_braces_fields(options: &Options) -> Vec<String> {
  if options.remove_outer_braces != default_remove_outer_braces() {
    return options.remove_outer_braces.clone();
  }
  let mut fields = vec!["doi".to_string()];
  fields.extend(NAME_FIELDS.iter().chain(TITLE_FIELDS).chain(VERBATIM_FIELDS).chain(RICHTEXT_FIELDS).chain(LIST_FIELDS).map(|field| (*field).to_string()));
  fields.push("keywords".to_string());
  fields.extend(options.field_mode.keys().cloned());
  fields.retain(|field| matches!(field_mode(field, options).as_str(), "title" | "verbatim"));
  fields.sort();
  fields.dedup();
  fields
}

/// Return the indices of entries referenced as inheritance parents by `entry`.
///
/// `crossref` and `xref` name one parent each. `xdata` is a comma-separated parent key list;
/// text values are split on commas and trimmed, while the default literal-list parse yields one
/// parent per item, also trimmed. Keys absent from `keys` and blank keys are skipped. Parents are
/// returned in `crossref`, `xref`, then `xdata` order, so earlier parents win inheritance ties.
fn crossref_parent_indices(entry: &ParsedEntry, keys: &HashMap<String, usize>) -> Vec<usize> {
  let mut parents = Vec::new();
  for field in ["crossref", "xref", "xdata"] {
    let items: Vec<&str> = match entry.fields.get(field) {
      Some(FieldValue::Text(value)) if field == "xdata" => value.split(',').map(str::trim).collect(),
      Some(FieldValue::Text(value)) => vec![value.as_str()],
      Some(FieldValue::List(items)) => items.iter().map(String::as_str).collect(),
      Some(FieldValue::Annotation(_) | FieldValue::Names(_) | FieldValue::Options(_)) | None => continue,
    };
    for item in items {
      let item = item.trim();
      if item.is_empty() {
        continue;
      }
      if let Some(&index) = keys.get(&item.to_uppercase()) {
        parents.push(index);
      }
    }
  }
  parents
}

/// Apply type remappings and allowed parent fields through the cross-reference graph.
///
/// `crossref`, `xref`, and each key in an `xdata` list act as inheritance fields. Parents are
/// processed before descendants even when the input lists a parent after its child; shared parents
/// are processed once. Type-specific field remappings run before the allowed-field pass, and
/// `noCrossRef` fields are excluded from ordinary inheritance.
fn apply_crossref_inheritance(entries: &mut [ParsedEntry], enabled: bool) {
  if !enabled {
    return;
  }
  let keys: HashMap<String, usize> = entries.iter().enumerate().filter_map(|(idx, entry)| if entry.key.is_empty() { None } else { Some((entry.key.to_uppercase(), idx)) }).collect();

  // Topological ordering: ancestors are unshifted and children appended, so chains inherit
  // complete ancestor data before descendants are visited.
  let mut order = Vec::new();
  for entry in entries.iter() {
    let child_key = entry.key.to_uppercase();
    for parent_index in crossref_parent_indices(entry, &keys) {
      let parent_key = entries[parent_index].key.to_uppercase();
      if !order.contains(&parent_key) {
        order.insert(0, parent_key);
      }
      // Record the child once even when several parents supply fields to it.
      if !order.contains(&child_key) {
        order.push(child_key.clone());
      }
    }
  }

  let allowed = &PARSER_DATA.cross_reference_data;
  let mappings = &PARSER_DATA.cross_reference_map;
  for key in order {
    let Some(&child_index) = keys.get(&key) else {
      continue;
    };
    for parent_index in crossref_parent_indices(&entries[child_index], &keys) {
      let child_type = entries[child_index].entry.clone();
      let parent_type = entries[parent_index].entry.clone();

      // Specific child/parent mappings run before wildcard mappings. Inheritance fills only
      // falsey destinations, so the first meaningful value wins over later defaults.
      for child_mapping in [mappings.get(&child_type), mappings.get("*")].into_iter().flatten() {
        for field_mapping in [child_mapping.get(&parent_type), child_mapping.get("*")].into_iter().flatten() {
          for (child_field, parent_field) in field_mapping {
            inherit_crossref_field(entries, child_index, parent_index, child_field, parent_field);
          }
        }
        for field in allowed.allowed.get(&child_type).into_iter().flatten() {
          // Exclusions apply to ordinary same-name inheritance, not explicit remappings above.
          if allowed.no_cross_ref.contains(field) {
            continue;
          }
          inherit_crossref_field(entries, child_index, parent_index, field, field);
        }
      }
    }
  }
}

/// Copy a present parent field into a missing or empty child field.
///
/// Record the parent key and field as the source. Never replace a child value that counts as
/// present for inheritance.
fn inherit_crossref_field(entries: &mut [ParsedEntry], child_index: usize, parent_index: usize, child_field: &str, parent_field: &str) {
  let Some(parent_value) = entries[parent_index].fields.get(parent_field).cloned() else {
    return;
  };
  if !crossref_inherit(&parent_value) || entries[child_index].fields.get(child_field).is_some_and(crossref_inherit) {
    return;
  }
  entries[child_index].fields.insert(child_field.to_string(), parent_value);
  entries[child_index].crossref.insert(
    child_field.to_string(),
    CrossRefSource {
      parent: entries[parent_index].key.clone(),
      field: parent_field.to_string(),
    },
  );
}

/// Parse raw fields into typed values using the default options.
pub fn reparse(verbatim: Library) -> ParsedLibrary {
  reparse_with_options(verbatim, &Options::default())
}

/// Parse raw fields into typed values using the supplied options.
///
/// Apply field modes and brace removal before parsing values. Keep raw parse errors first, then
/// append errors found while rendering.
pub fn reparse_with_options(verbatim: Library, options: &Options) -> ParsedLibrary {
  futures_util::FutureExt::now_or_never(reparse_with_yield(verbatim, options, || std::future::ready(()))).expect("synchronous reparsing does not suspend")
}

/// Parse entries, render their fields, and apply cross-reference inheritance.
///
/// Extract JabRef metadata before inheritance. Yield after each 1,000 completed entries, never
/// partway through one field. Append rendering errors after raw parse errors.
pub(crate) async fn reparse_with_yield<F, Fut>(verbatim: Library, options: &Options, mut yield_now: F) -> ParsedLibrary
where
  F: FnMut() -> Fut,
  Fut: std::future::Future<Output = ()>,
{
  let case_protection = match options.case_protection.as_str() {
    "off" => casing::CaseProtection::Off,
    "strict" => casing::CaseProtection::Strict,
    _ => casing::CaseProtection::AsNeeded,
  };
  let mut renderer = tex::LibraryRenderer::new(options.unsupported, !options.rich_url, case_protection);
  // Process preambles first so their control sequence definitions are available to later strings.
  for preamble in &verbatim.preambles {
    let _ = renderer.render(preamble, tex::RenderContext::field(tex::RenderMode::Text, false, false));
  }
  let mut strings = verbatim.strings;
  for value in strings.values_mut() {
    *value = renderer.render(value, tex::RenderContext::field(tex::RenderMode::Text, false, false));
  }
  let remove_brace_fields = remove_outer_braces_fields(options);
  let (comments, mut jabref) = parse_jabref_metadata(verbatim.comments);
  let mut entries = Vec::with_capacity(verbatim.entries.len());
  for (index, entry) in verbatim.entries.into_iter().enumerate() {
    // Prefer a nonempty `langid`, then `hyphenation`; `language` is consulted only when enabled.
    let mut langid = entry.fields.get("langid").filter(|value| !value.is_empty()).or_else(|| entry.fields.get("hyphenation")).map(|value| value.to_lowercase()).unwrap_or_default();
    if langid.is_empty() && options.language_as_langid {
      langid = entry.fields.get("language").map(|value| value.to_lowercase()).unwrap_or_default();
    }
    // Language selection gates title casing only; every language still receives TeX rendering.
    let english = options.english.iter().any(|language| language.to_lowercase() == langid);
    let mut fields = HashMap::new();
    let mut verbatim = HashMap::new();
    let mut mode = HashMap::new();
    let mut keywords = Vec::new();
    for (field, value) in entry.fields {
      if value.trim().is_empty() {
        continue;
      }
      verbatim.insert(field.clone(), value.clone());

      if annotation_parts(&field).is_some() {
        mode.insert(field.clone(), "annotations".to_string());
        fields.insert(field.clone(), FieldValue::Annotation(parse_annotation(&value)));
        continue;
      }

      if field == "groups" {
        let groups = split_top_level(&value, ',').into_iter().flat_map(|group| split_top_level(&group, ';')).filter(|group| !group.is_empty());

        /// Add a citation key to every matching group in this subtree.
        fn insert(groups: &mut [JabRefGroup], name: &str, key: &str) {
          for group in groups {
            if group.name == name {
              group.entries.push(key.to_string());
            }
            insert(&mut group.groups, name, key);
          }
        }

        for group in groups {
          insert(&mut jabref.root, &group, &entry.key);
        }
        // no continue here, retain groups
      }

      // Merge duplicate keyword fields into one vector without sorting or removing repeats.
      if field == "keywords" || field.starts_with("keywords+duplicate-") {
        let value = if remove_brace_fields.contains(&field) { remove_outer_braces(&value) } else { value };
        // Braces keep embedded punctuation inside one keyword during list splitting.
        let parts = split_top_level(&value, ',').into_iter().flat_map(|part| split_top_level(&part, ';')).filter(|keyword| !keyword.is_empty());
        keywords.extend(parts.map(|keyword| renderer.render(&keyword, tex::RenderContext::field(tex::RenderMode::Text, false, false)).trim().to_string()));
        continue;
      }

      let current_mode = field_mode(&field, options);
      mode.insert(field.clone(), current_mode.clone());
      let mut value = value;
      // `removeOuterBraces` removes one root Group only when it is the entire field value.
      if remove_brace_fields.contains(&field) {
        value = remove_outer_braces(&value);
      }
      if matches!(field.as_str(), "year" | "month") {
        if let Some(integer) = parse_integer_string(&value) {
          value = integer;
        } else if field == "month" {
          value = normalize_month(&value);
        }
      }
      if current_mode == "verbatim" {
        if field == "ids" {
          let items = value.split(',').map(|item| item.trim().to_string()).collect();
          fields.insert(field, FieldValue::List(items));
          continue;
        }
        if field == "options" {
          let options = value.split(',').filter_map(|option| option.split_once('=')).map(|(key, value)| (key.trim().to_string(), value.trim().to_string())).collect();
          mode.insert(field.clone(), "options".to_string());
          fields.insert(field, FieldValue::Options(options));
          continue;
        }
        // Preserve the field text without interpreting TeX
        fields.insert(field, FieldValue::Text(value));
        continue;
      }
      // Literal lists split the AST before stringifying each element, so braced `and`
      // remains content rather than becoming a separator.
      if current_mode == "literallist" {
        let items = split_literal_list(&field, &value).iter().map(|element| renderer.render(element, tex::RenderContext::field(tex::RenderMode::Text, false, false)).trim().to_string()).collect();
        fields.insert(field, FieldValue::List(items));
        continue;
      }
      if current_mode != "verbatim" && current_mode != "namelist" {
        // Unknown policy strings retain the default as-needed behavior.
        let protect_title = current_mode == "title" && english;
        // Pass 0 marks root groups and inline math before the sentence-case pass.
        let context = tex::RenderContext::field(tex::RenderMode::from_field_mode(&current_mode), protect_title, protect_title);
        value = renderer.render(&value, context);
        if protect_title {
          // Sentence casing runs after TeX rendering, with original groups restored
          // according to the configured `as-needed`, `strict`, or `off` mode.
          value = casing::sentence_case_title(&value, options.sentence_case.guess, options.sentence_case.preserve_quoted, case_protection);
        }
      }
      let parsed = match current_mode.as_str() {
        "namelist" => FieldValue::Names(split_names(&value).iter().map(|name| parse_name(name, &entry.key, &mut renderer)).collect()),

        "literallist" => unreachable!("literal lists are parsed before rendering"),

        _ => FieldValue::Text(value.trim().to_string()),
      };
      fields.insert(field, parsed);
    }

    if !keywords.is_empty() {
      mode.insert("keywords".to_string(), "verbatimlist".to_string());
      fields.insert("keywords".to_string(), FieldValue::List(keywords));
    }

    entries.push(ParsedEntry {
      input: entry.input,
      entry: entry.entry,
      key: entry.key,
      fields,
      verbatim,
      mode,
      crossref: HashMap::new(),
    });
    if (index + 1) % 1000 == 0 {
      yield_now().await;
    }
  }
  // Keep distinct internal wrappers through normalization; only delivered values use HTML spans.
  for value in strings.values_mut() {
    *value = tex::finalize_markup(value, options.collapse_markup);
  }
  for entry in &mut entries {
    for (field, value) in &mut entry.fields {
      if matches!(entry.mode.get(field).map(String::as_str), Some("verbatim" | "verbatimlist")) {
        continue;
      }
      match value {
        FieldValue::Options(_) => {}

        FieldValue::Annotation(annotations) => {
          finalize_annotation_value(annotations, options.collapse_markup);
        }

        FieldValue::Text(text) => *text = tex::finalize_markup(text, options.collapse_markup),

        FieldValue::List(items) => {
          for item in items {
            *item = tex::finalize_markup(item, options.collapse_markup);
          }
        }

        FieldValue::Names(names) => {
          for name in names {
            for text in [&mut name.name, &mut name.last_name, &mut name.first_name, &mut name.prefix, &mut name.suffix, &mut name.initial].into_iter().flatten() {
              *text = tex::finalize_markup(text, options.collapse_markup);
            }
          }
        }
      }
    }
  }
  // Inherited fields are already typed and rendered in their parent's context, not the child's.
  apply_crossref_inheritance(entries.as_mut_slice(), options.apply_crossref);
  let mut errors = verbatim.errors;
  errors.extend(renderer.errors);
  ParsedLibrary {
    entries,
    strings,
    comments,
    errors,
    preambles: verbatim.preambles,
    jabref,
  }
}

/// Normalize an optionally negative ASCII integer without limiting its size.
///
/// Return `None` for invalid syntax. Remove leading zeroes and convert negative zero to `0`.
fn parse_integer_string(value: &str) -> Option<String> {
  let value = value.trim();
  let (negative, digits) = value.strip_prefix('-').map_or((false, value), |digits| (true, digits));
  if digits.is_empty() || !digits.chars().all(|character| character.is_ascii_digit()) {
    return None;
  }
  let digits = digits.trim_start_matches('0');
  if digits.is_empty() {
    Some("0".to_string())
  } else if negative {
    Some(format!("-{digits}"))
  } else {
    Some(digits.to_string())
  }
}

/// Convert an English month name to its unpadded number.
///
/// Return other input trimmed but unchanged.
fn normalize_month(value: &str) -> String {
  let value = value.trim();
  let month = match value.to_ascii_lowercase().as_str() {
    "jan" | "january" => "1",
    "feb" | "february" => "2",
    "mar" | "march" => "3",
    "apr" | "april" => "4",
    "may" => "5",
    "jun" | "june" => "6",
    "jul" | "july" => "7",
    "aug" | "august" => "8",
    "sep" | "september" => "9",
    "oct" | "october" => "10",
    "nov" | "november" => "11",
    "dec" | "december" => "12",
    _ => return value.to_string(),
  };
  month.to_string()
}

#[cfg(test)]
mod render_tests {
  use super::is_sequence_verbatim_field;
  use crate::{FieldValue, Options, parse};

  /// Recognize only the three numbered export-field families with nonempty ASCII digits.
  #[test]
  fn numbered_verbatim_fields_require_ascii_digits() {
    for field in ["keywords+duplicate-0", "citeulike-linkout-17", "bdsk-url-123"] {
      assert!(is_sequence_verbatim_field(field), "{field}");
    }
    for field in ["keywords+duplicate-", "keywords+duplicate-١", "citeulike-linkout-2x", "bdsk-url-1-more", "url-1"] {
      assert!(!is_sequence_verbatim_field(field), "{field}");
    }
  }

  #[test]
  fn compound_math_control_sequence_36_37() {
    for (value, expected) in [
      (r#"$\sigma\_$v and w"#, "σ_v and w"),
      (r#"25 $^\circ$C"#, "25 °C"),
      (r#"\ensuremath{x^2}"#, "x²"),
      (r#"\ensuremath{\frac{3}{2}}"#, "³⁄₂"),
      (r#"\ensuremath{\frac{1}{7}}"#, "\u{2150}"),
      (r#"$\hat{q}$"#, "q̂"),
      (r#"$\hat{\iota}$"#, "\u{03b9}\u{0302}"),
      (r#"$\frac{dN}{d\eta}$"#, "<sup>dN</sup>⁄<sub>dη</sub>"),
      (r#"$$x^2$$"#, "x²"),
      (r#"$$\frac{a}{b}$$"#, "ᵃ⁄<sub>b</sub>"),
    ] {
      let source = format!("@misc{{a,note={{{value}}}}}");
      let parsed = parse(&source, Options::default());
      assert!(parsed.errors.is_empty(), "{value}: {:?}", parsed.errors);
      assert_eq!(parsed.entries[0].fields["note"], FieldValue::Text(expected.into()));
    }
  }

  /// Check that `\ensuremath` renders its argument in math mode, then restores the enclosing mode.
  #[test]
  fn ensuremath_restores_enclosing_rendering_mode() {
    // Text ligatures after the command show that scalar text rendering resumed after the math group.
    let text = parse(r"@misc{a,note={\ensuremath{x^2} -- y}}", Options::default());
    assert!(text.errors.is_empty(), "{:?}", text.errors);
    assert_eq!(text.entries[0].fields["note"], FieldValue::Text("x² – y".into()));

    // Rich-text fields regain paragraph handling after the command instead of staying in math mode.
    let rich = parse(r"@misc{a,note={\ensuremath{x}\par y}}", Options::default());
    assert!(rich.errors.is_empty(), "{:?}", rich.errors);
    assert_eq!(rich.entries[0].fields["note"], FieldValue::Text("x<p>y".into()));

    // Inside math, the surrounding math mode remains active after the nested `\ensuremath`.
    let math = parse(r"@misc{a,note={$a \ensuremath{b^2} c$}}", Options::default());
    assert!(math.errors.is_empty(), "{:?}", math.errors);
    assert_eq!(math.entries[0].fields["note"], FieldValue::Text("ab²c".into()));

    // Math mode applies to the argument only; `\ensuremath` in text still uses text mappings.
    let accent = parse(r"@misc{a,note={\ensuremath{\alpha} -- \'e}}", Options::default());
    assert!(accent.errors.is_empty(), "{:?}", accent.errors);
    assert_eq!(accent.entries[0].fields["note"], FieldValue::Text("α – e\u{301}".into()));
  }
}
