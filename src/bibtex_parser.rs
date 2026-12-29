//! Scan BibTeX directives into source-preserving entries and declarations.

use std::collections::{HashMap, HashSet};

use crate::{
  Entry, Library, Options, ParseError, default_strings,
  tex::{self, verbatim_range},
};

/// Built-in field names parsed in verbatim mode.
///
/// JabRef's `groups` field is nonstandard and must stay verbatim.
pub(crate) const VERBATIM_FIELDS: &[&str] = &["execute", "doi", "eprint", "file", "files", "pdf", "groups", "ids", "options", "url", "verba", "verbb", "verbc"];

pub(crate) struct Parser {
  chars: Vec<char>,
  pos: usize,
  parsing: String,
  library: Library,
  defaults: HashMap<String, String>,
  max_entries: usize,
  verbatim_patterns: Vec<String>,
  verbatim_fields: HashSet<String>,
}

impl Parser {
  /// Create a parser and combine built-in strings with caller-provided strings.
  ///
  /// The input is sanitized so carriage returns are removed and paragraph separators become
  /// line feeds, matching every other public source-string entry point. Caller-provided values
  /// replace built-in values with the same case-insensitive key. The caller's `verbatim_fields`
  /// list is copied onto the parser with each field lowercased for case-insensitive matching.
  pub(crate) fn new(input: &str, options: Options) -> Self {
    let Options { max_entries, strings, .. } = options;
    let mut defaults = default_strings();
    defaults.extend(strings.into_iter().map(|(key, value)| (key.to_uppercase(), value)));
    Self {
      chars: crate::sanitize(input).chars().collect(),
      pos: 0,
      parsing: String::new(),
      library: Library::default(),
      defaults,
      max_entries: max_entries.unwrap_or(0),
      verbatim_patterns: options.verbatim_fields.iter().map(|field| field.to_lowercase()).collect(),
      verbatim_fields: HashSet::new(),
    }
  }

  /// Copy the source characters in the half-open range `start..end`.
  fn text(&self, start: usize, end: usize) -> String {
    self.chars[start..end].iter().collect()
  }

  /// Return whether `field` is parsed verbatim according to the configured patterns.
  ///
  /// Lowercased field names are matched against the lowercased patterns. Results are cached
  /// permanently because a field name's verbatim status does not vary during a parse.
  fn is_verbatim(&mut self, field: &str) -> bool {
    if self.verbatim_fields.contains(field) {
      return true;
    }

    let matched = self.verbatim_patterns.iter().any(|pattern| wildflower::Pattern::new(pattern.clone()).matches(field));

    if matched {
      self.verbatim_fields.insert(field.to_string());
    }

    matched
  }

  /// Return up to 20 characters at the current position for an error message.
  fn remaining(&self) -> String {
    self.text(self.pos.min(self.chars.len()), (self.pos + 20).min(self.chars.len()))
  }

  /// Format the current position as a one-based line and Unicode scalar column.
  fn location(&self) -> String {
    let before = self.text(0, self.pos.min(self.chars.len()));
    let line = before.chars().filter(|ch| *ch == '\n').count() + 1;
    let column = before.rsplit('\n').next().unwrap_or_default().chars().count() + 1;
    format!("line {line}, column {column}")
  }

  /// Add the current location and, when known, directive name to an error message.
  fn error(&self, message: impl AsRef<str>) -> String {
    let mut error = format!("{} at {}", message.as_ref(), self.location());
    if !self.parsing.is_empty() {
      // Add directive context only after the directive name has been read.
      error.push_str(&format!(" in {:?}", self.parsing));
    }
    error
  }

  /// Skip BibTeX whitespace and percent-to-end-of-line comments.
  fn skip_whitespace(&mut self) {
    while let Some(ch) = self.chars.get(self.pos).copied() {
      if matches!(ch, ' ' | '\t' | '\n') {
        self.pos += 1;
      } else if ch == '%' {
        // A percent sign starts a comment only while parsing between tokens.
        while self.pos < self.chars.len() && self.chars[self.pos] != '\n' {
          self.pos += 1;
        }
      } else {
        break;
      }
    }
  }

  /// Consume a token after skipping inter-token whitespace.
  fn consume(&mut self, token: &str) -> bool {
    self.skip_whitespace();
    let token: Vec<char> = token.chars().collect();
    if self.chars.get(self.pos..self.pos + token.len()) == Some(token.as_slice()) {
      self.pos += token.len();
      true
    } else {
      false
    }
  }

  /// Consume a required token or return a location-aware mismatch error.
  fn expect(&mut self, token: &str) -> Result<(), String> {
    if self.consume(token) { Ok(()) } else { Err(self.error(format!("Token mismatch, expected {token:?}, found {:?}...", self.remaining()))) }
  }

  /// Check the next token without consuming it; entry parsing uses this for closing guards.
  fn next_is(&mut self, token: &str) -> bool {
    self.skip_whitespace();
    let token: Vec<char> = token.chars().collect();
    self.chars.get(self.pos..self.pos + token.len()) == Some(token.as_slice())
  }

  /// Read an identifier using BibTeX's letters, digits, and allowed syntax characters.
  ///
  /// Return an error if the input ends before the identifier reaches a delimiter.
  fn key(&mut self, allow: &str) -> Result<String, String> {
    let start = self.pos;
    loop {
      let Some(ch) = self.chars.get(self.pos).copied() else {
        return Err(self.error("Runaway key"));
      };
      if ch.is_alphabetic() || ch.is_ascii_digit() || matches!(ch, '+' | '\'' | '&' | ';' | '_' | ':' | '\\' | '.' | '/' | '-') || allow.contains(ch) {
        self.pos += 1;
      } else {
        break;
      }
    }
    Ok(self.text(start, self.pos))
  }

  /// Read a citation key up to whitespace or a reserved BibTeX character.
  ///
  /// Reaching end-of-input before a delimiter is a runaway key, as for other identifiers.
  fn citation_key(&mut self) -> Result<String, String> {
    let start = self.pos;
    loop {
      let Some(ch) = self.chars.get(self.pos).copied() else {
        return Err(self.error("Runaway key"));
      };
      if ch.is_whitespace() || matches!(ch, '\\' | '%' | '(' | ')' | ',' | '=' | '{' | '}') {
        break;
      }
      self.pos += 1;
    }
    Ok(self.text(start, self.pos))
  }

  /// Read `{` or `(` and return its matching closing character.
  ///
  /// Return an error if neither opening delimiter is present.
  fn guard(&mut self) -> Result<char, String> {
    // BibTeX permits either brace or parenthesis entry delimiters.
    if self.consume("{") {
      self.skip_whitespace();
      Ok('}')
    } else if self.consume("(") {
      self.skip_whitespace();
      Ok(')')
    } else {
      Err(self.error(format!("Token mismatch, expected '{{' or '(', found {:?}...", self.remaining())))
    }
  }

  // Literal control sequences must bypass both brace balancing and math-delimiter tracking.
  fn skip_verbatim_control_sequence(&mut self) -> bool {
    let verbatim_control_sequence = matches!(self.chars.get(self.pos..self.pos + 5), Some(['\\', 'v', 'e', 'r', 'b'] | ['\\', 'p', 'a', 't', 'h']));
    let terminated = self.chars.get(self.pos + 5).is_some_and(|ch| !ch.is_alphanumeric());
    if verbatim_control_sequence
      && terminated
      && let Some(range) = tex::verbatim_range(&self.chars, self.pos + 5)
    {
      self.pos = range.end + 1;
      true
    } else {
      false
    }
  }

  /// Read a braced value, balancing braces and tracking paired dollar signs.
  ///
  /// Escaped characters and literal TeX control sequences do not affect those boundaries.
  /// Return an error for an unclosed brace or math section.
  fn braced(&mut self) -> Result<String, String> {
    self.expect("{")?;
    let start = self.pos;
    let mut depth = 0usize;
    let mut math = false;
    while self.pos < self.chars.len() {
      if self.skip_verbatim_control_sequence() {
        continue;
      }

      match self.chars[self.pos] {
        // Skip the escaped character so it cannot affect brace or math depth.
        '\\' => self.pos += 1,
        '{' => depth += 1,
        '}' if depth == 0 => {
          let value = self.text(start, self.pos);
          self.pos += 1;
          return if math { Err(self.error("Unclosed math section")) } else { Ok(value) };
        }
        '}' => depth -= 1,
        // Track math independently of brace depth; an outer close rejects unmatched dollars.
        '$' => math = !math,
        _ => {}
      }
      self.pos += 1;
    }
    Err(self.error(format!("Unterminated brace-value {:?}", self.text(start, (start + 20).min(self.chars.len())))))
  }

  /// Read a quoted value; a quote inside a brace group does not end it.
  ///
  /// Escaped characters and literal TeX control sequences do not act as delimiters. Return an
  /// error if no closing quote is found.
  fn quoted(&mut self) -> Result<String, String> {
    self.expect("\"")?;
    let start = self.pos;
    let mut depth = 0isize;
    while self.pos < self.chars.len() {
      if self.skip_verbatim_control_sequence() {
        continue;
      }
      match self.chars[self.pos] {
        // Escaped quotes and braces are content, not syntax delimiters.
        '\\' => self.pos += 1,
        '{' => depth += 1,
        '}' => depth -= 1,
        '"' if depth <= 0 => {
          let value = self.text(start, self.pos);
          self.pos += 1;
          return Ok(value);
        }
        _ => {}
      }
      self.pos += 1;
    }
    Err(self.error(format!("Unterminated quote-value {:?}", self.text(start, (start + 20).min(self.chars.len())))))
  }

  /// Read and resolve a braced, quoted, numeric, or string-referenced value.
  ///
  /// Join values separated by `#`. Keep unresolved names in braces and report each name once.
  fn value(&mut self) -> Result<String, String> {
    // Braced and quoted values retain their contents; bare integers are literals and other bare
    // identifiers resolve through the declared or predefined string tables.
    let mut result = if self.consume("{") {
      self.pos -= 1;
      self.braced()?
    } else if self.consume("\"") {
      self.pos -= 1;
      self.quoted()?
    } else {
      let bare = self.key("")?;
      if !bare.is_empty() && bare.chars().all(|ch| ch.is_ascii_digit()) {
        bare
      } else {
        let upper = bare.to_uppercase();
        // Nonempty user declarations take precedence over built-in abbreviations.
        if let Some(value) = self.library.strings.get(&upper).filter(|value| !value.is_empty()).or_else(|| self.defaults.get(&upper)).filter(|value| !value.is_empty()) {
          value.clone()
        } else {
          // Preserve unresolved names in braces and record one error per distinct name.
          let message = format!("unresolved @string reference {bare:?}");
          if !self.library.errors.iter().any(|error| error.error == message) {
            self.library.errors.push(ParseError { error: message, input: String::new() });
          }
          format!("{{{{{bare}}}}}")
        }
      }
    };
    while self.consume("#") {
      result.push_str(&self.value()?);
    }
    Ok(result)
  }

  /// Read one key/value pair into a string declaration or the current entry.
  ///
  /// Lowercase entry field names. Keep duplicate fields under numbered suffixes.
  fn field(&mut self, key: Option<String>) -> Result<(), String> {
    let key = match key {
      Some(key) => key,
      None => self.key("")?,
    };
    if key.is_empty() {
      // A stray comma has no key/value pair and is tolerated for exporter compatibility.
      return Ok(());
    }
    if !self.consume("=") {
      return Err(self.error(format!("{key} = value expected, equals sign missing: {:?}...", self.remaining())));
    }

    // @string values extend the lookup table; entry-field values attach to the current record.
    if self.parsing == "string" {
      let value = self.value()?;
      let key = key.to_uppercase();
      self.library.strings.insert(key, value);
    } else if !self.library.entries.is_empty() {
      // Preserve duplicate fields by appending an incrementing duplicate suffix.
      let base = key.to_lowercase();
      let mut name = base.clone();
      let mut duplicate = 0;
      {
        let entry = self.library.entries.last().expect("checked nonempty entries");
        while entry.fields.contains_key(&name) {
          duplicate += 1;
          name = format!("{base}+duplicate-{duplicate}");
        }
      }

      // Verbatim fields keep delimited source text untouched when they start with a brace or
      // quote; other values still go through normal resolution and concatenation.
      if self.is_verbatim(&name) {
        if self.next_is("\"") || self.next_is("{") {
          if let Some(range) = verbatim_range(&self.chars, self.pos) {
            let value = self.chars[range.clone()].iter().collect();
            self.pos = range.end + 1;
            if let Some(entry) = self.library.entries.last_mut() {
              entry.fields.insert(name, value);
            }
            return Ok(());
          }
        } else {
          // Verbatim fields only accept braced or quoted values for now. Include the current entry key
          // (when known) and the field name so the recovery error identifies the offending field.
          let key_prefix = match self.library.entries.last().map(|entry| entry.key.as_str()).filter(|key| !key.is_empty()) {
            Some(key) => format!("@{key}: "),
            None => String::new(),
          };
          return Err(self.error(format!("{key_prefix}{name} = value expected, verbatim field must be braced or quoted: {:?}...", self.remaining())));
        }
      }

      let value = self.value()?;
      if let Some(entry) = self.library.entries.last_mut() {
        entry.fields.insert(name, value);
      }
    }
    Ok(())
  }

  /// Read an entry key and its fields, including keyless fields and a trailing comma.
  fn entry(&mut self, end: char) -> Result<(), String> {
    if self.next_is(&end.to_string()) {
      return Ok(());
    }
    // Detect keyless fields with the existing field-identifier rules before reading a citation key.
    let (key, keyless_field) = if self.consume(",") {
      (String::new(), false)
    } else {
      let start = self.pos;
      let candidate = self.key("[]*\"")?;
      if self.next_is("=") {
        (candidate, true)
      } else {
        self.pos = start;
        (self.citation_key()?, false)
      }
    };
    if keyless_field {
      self.field(Some(key))?;
    } else if let Some(entry) = self.library.entries.last_mut() {
      entry.key = key;
    }
    self.consume(",");
    if self.next_is(&end.to_string()) {
      return Ok(());
    }
    self.field(None)?;
    // Accept a comma immediately before the closing guard.
    while self.consume(",") {
      if self.next_is(&end.to_string()) {
        return Ok(());
      }
      self.field(None)?;
    }
    Ok(())
  }

  /// Read a braced comment or the rest of the line as an unbraced comment.
  fn comment(&mut self) -> Result<(), String> {
    while matches!(self.chars.get(self.pos), Some(' ' | '\t')) {
      self.pos += 1;
    }
    // Braced comments use balanced values; unbraced comments end at the newline.
    if self.chars.get(self.pos) == Some(&'{') {
      let comment = self.braced()?;
      self.library.comments.push(comment);
    } else {
      let start = self.pos;
      while self.pos < self.chars.len() && self.chars[self.pos] != '\n' {
        self.pos += 1;
      }
      self.library.comments.push(self.text(start, self.pos));
    }
    Ok(())
  }

  /// Find and read the next directive.
  ///
  /// If a directive is malformed, record its error and resume at the next `@` character.
  fn parse_next(&mut self) {
    self.skip_whitespace();
    while self.pos < self.chars.len() && self.chars[self.pos] != '@' {
      // skip @ in comment
      if self.chars[self.pos] == '%' {
        while self.pos < self.chars.len() && self.chars[self.pos] != '\n' {
          self.pos += 1;
        }
      } else {
        self.pos += 1;
      }
    }
    if self.pos == self.chars.len() {
      // Ignore trailing source text that contains no further directive.
      return;
    }
    let start = self.pos;
    let result = (|| {
      self.expect("@")?;
      self.skip_whitespace();
      self.parsing = self.key("")?.to_lowercase();
      // Comments have a different body grammar and do not create an entry record.
      if self.parsing == "comment" {
        return self.comment();
      }
      // Preambles contain values and do not have an entry key.
      if self.parsing == "preamble" {
        let preamble = self.value()?;
        self.library.preambles.push(preamble);
        return Ok(());
      }
      let end = self.guard()?;
      if self.parsing == "string" {
        self.field(None)?;
        return self.expect(&end.to_string());
      }
      self.library.entries.push(Entry {
        input: String::new(),
        entry: self.parsing.clone(),
        key: String::new(),
        fields: HashMap::new(),
      });
      self.entry(end)?;
      self.expect(&end.to_string())?;
      self.skip_whitespace();
      let input = self.text(start, self.pos).trim().to_string();
      if let Some(entry) = self.library.entries.last_mut() {
        entry.input = input;
      }
      Ok(())
    })();
    if let Err(error) = result {
      // Recovery is deliberately lexical, not brace-aware: even an unclosed value must
      // allow a later directive to be found. Any partially inserted entry is retained.
      // Resume at the next directive marker so a bad entry does not discard later records.
      self.pos = start + 1;
      while self.pos < self.chars.len() && self.chars[self.pos] != '@' {
        self.pos += 1;
      }
      if !self.library.errors.iter().any(|known| known.error == error) {
        self.library.errors.push(ParseError { error, input: self.text(start, self.pos) });
      }
    }
  }

  /// Read directives until the input ends or the entry limit is reached.
  pub(crate) fn parse(self) -> Library {
    futures_util::FutureExt::now_or_never(self.parse_with_yield(|| std::future::ready(()))).expect("synchronous parsing does not suspend")
  }

  /// Read directives and periodically yield to the caller.
  ///
  /// Yield every 1,000 parse attempts, including comments and failed directives. Do not yield
  /// while reading one directive.
  pub(crate) async fn parse_with_yield<F, Fut>(mut self, mut yield_now: F) -> Library
  where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = ()>,
  {
    let mut iterations = 0;
    while self.pos < self.chars.len() && (self.max_entries == 0 || self.library.entries.len() < self.max_entries) {
      let previous = self.pos;
      self.parse_next();
      iterations += 1;
      if iterations % 1000 == 0 {
        yield_now().await;
      }
      // Guard against a parser branch that reports success without advancing the cursor.
      if previous == self.pos {
        break;
      }
    }
    self.library
  }
}

#[cfg(test)]
mod parser_tests {
  use crate::{FieldValue, Options, parse};

  #[test]
  fn unpaired_dollar_in_a_verbatim_field_30() {
    let source = r#"@misc{a, title={T}, file={Generators of $.pdf}, keywords={k}}"#;
    let parsed = parse(&source, Options::default());
    assert!(parsed.errors.is_empty(), "{source}: {:?}", parsed.errors);
    assert_eq!(parsed.entries[0].fields["file"], FieldValue::Text("Generators of $.pdf".to_string()));
  }

  #[test]
  fn unescaped_percent_in_a_field_drops_the_rest_of_the_line_32() {
    let source = r#"@misc{a, title={{A 95% Interval}}, keywords={100% renewable, wind}, year={2000}}"#;
    let parsed = parse(&source, Options::default());
    assert!(parsed.errors.is_empty(), "{source}: {:?}", parsed.errors);
    // The unescaped `%` starts a TeX comment, so the rest of the line is dropped.
    assert_eq!(parsed.entries[0].fields["title"], FieldValue::Text("A 95% interval".to_string()));
    // Keywords are split on commas before rendering, so `wind` survives the comment.
    assert_eq!(parsed.entries[0].fields["keywords"], FieldValue::List(vec!["100% renewable".to_string(), "wind".to_string()]));
  }
}
