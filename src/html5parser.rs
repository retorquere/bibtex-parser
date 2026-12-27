//! Tokenize, parse, and serialize HTML fragments while keeping source positions.
//!
//! Byte offsets let callers slice the original UTF-8 input. Character offsets count Unicode
//! scalar values. This parser handles fragments and recovery; it does not build a browser DOM.
//!
//! Copyright (c) 2020 acrazing
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy
//! of this software and associated documentation files (the "Software"), to deal
//! in the Software without restriction, including without limitation the rights
//! to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
//! copies of the Software, and to permit persons to whom the Software is
//! furnished to do so, subject to the following conditions:
//!
//! The above copyright notice and this permission notice shall be included in all
//! copies or substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
//! IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
//! FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
//! AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
//! LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
//! OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
//! SOFTWARE.

use std::{error::Error, fmt};

/// Tag names that minimal HTML mode treats as markup, including casing markers.
pub(crate) const MINIMAL_MARKUP_TAGS: &[&str] = &["pre", "script", "span", "nc", "nocase", "sc", "x-smallcaps", "i", "em", "emphasis", "italic", "b", "strong", "sup", "sub", "x-case-protected", "x-case-pending"];

/// The role of one item in the flat token stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
  /// Text outside tag syntax.
  Literal,
  /// ASCII-lowercased opening tag name, excluding `<`.
  OpenTag,
  /// Opening tag terminator, excluding `>`.
  OpenTagEnd,
  /// ASCII-lowercased closing tag name, excluding `</` and `>`.
  CloseTag,
  /// Whitespace between attributes.
  Whitespace,
  /// An attribute assignment operator.
  AttrValueEq,
  /// An unquoted attribute token.
  AttrValueNq,
  /// A single-quoted attribute token, including quotes.
  AttrValueSq,
  /// A double-quoted attribute token, including quotes.
  AttrValueDq,
}

/// One token and its half-open source ranges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
  /// Start byte offset, inclusive.
  pub byte_start: usize,
  /// End byte offset, exclusive.
  pub byte_end: usize,
  /// Start offset in Unicode scalar values, inclusive.
  pub char_start: usize,
  /// End offset in Unicode scalar values, exclusive.
  pub char_end: usize,
  /// Token text; tag names are ASCII-lowercased.
  pub value: String,
  /// Token category.
  pub kind: TokenKind,
}

/// Options for fragment parsing and recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseOptions {
  /// Parse only the allowlisted tags; keep all other markup in text nodes.
  pub minimal_html: bool,
}

impl Default for ParseOptions {
  /// Use full fragment parsing, not minimal HTML mode.
  fn default() -> Self {
    Self { minimal_html: false }
  }
}

/// A parsing error with its location in the UTF-8 input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
  /// Byte offset where the unexpected token starts.
  pub offset: usize,
  /// What token the parser did not expect.
  pub message: String,
}

impl fmt::Display for ParseError {
  /// Format the message followed by its byte offset.
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "{} at byte offset {}", self.message, self.offset)
  }
}
impl Error for ParseError {}

/// Text copied from the input, with half-open source ranges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
  /// Start byte offset, inclusive.
  pub byte_start: usize,
  /// End byte offset, exclusive.
  pub byte_end: usize,
  /// Start offset in Unicode scalar values, inclusive.
  pub char_start: usize,
  /// End offset in Unicode scalar values, exclusive.
  pub char_end: usize,
  /// Text as it appears in the sanitized input.
  pub value: String,
}

/// An attribute value and its original quote style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeValue {
  /// Start byte offset, including the opening quote if present.
  pub byte_start: usize,
  /// End byte offset, exclusive and including the closing quote if present.
  pub byte_end: usize,
  /// Value without its enclosing quotes.
  pub value: String,
  /// Original quote character, or `None` for an unquoted value.
  pub quote: Option<char>,
}

/// One attribute, in the order it appeared in the opening tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribute {
  /// Start byte offset in the source.
  pub byte_start: usize,
  /// End byte offset, exclusive.
  pub byte_end: usize,
  /// Lowercase name and the byte and character ranges of its original spelling.
  pub name: Text,
  /// Value, if assigned.
  pub value: Option<AttributeValue>,
}

/// The possible states of an opening tag's body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
  /// The opening tag ended and accepts children.
  Children(Vec<Node>),
  /// The opening tag is self-closing or a void element.
  SelfClosing,
  /// The input ended before the opening tag was complete.
  Incomplete,
}

/// An HTML tag, comment, or declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
  /// Start byte offset, including `<`.
  pub byte_start: usize,
  /// End byte offset, exclusive.
  pub byte_end: usize,
  /// Opening tag and its source ranges, including `<` and `>` when present.
  pub open: Text,
  /// Lowercase tag name for comparisons.
  pub name: String,
  /// Tag name as it appeared in the source.
  pub raw_name: String,
  /// Attributes in source order.
  pub attributes: Vec<Attribute>,
  /// Children, self-closing state, or incomplete opening tag.
  pub body: Body,
  /// Closing tag and its half-open byte range, including delimiters, if it is complete.
  /// Void elements, unclosed elements and incomplete closing tags have no close.
  pub close: Option<Text>,
}

impl Tag {
  /// Return the children, or an empty slice if this tag has none.
  ///
  /// Void tags and unfinished opening tags have no children.
  pub fn children(&self) -> &[Node] {
    match &self.body {
      Body::Children(children) => children,
      Body::SelfClosing | Body::Incomplete => &[],
    }
  }
}

/// An HTML fragment node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
  /// Literal source text.
  Text(Text),
  /// A tag and its children.
  Tag(Tag),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
  Literal,
  BeforeOpenTag,
  OpeningTag,
  AfterOpenTag,
  InValueNq,
  InValueSq,
  InValueDq,
  ClosingOpenTag,
  OpeningSpecial,
  OpeningDoctype,
  OpeningNormalComment,
  InNormalComment,
  InShortComment,
  ClosingNormalComment,
  ClosingTag,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextMode {
  Data,
  RcData,
  RawText,
  ScriptData,
  PlainText,
}

/// Stateful tokenizer. Indices address UTF-8 source bytes.
struct Tokenizer {
  source: Vec<u8>,
  char_offsets: Vec<usize>,
  index: usize,
  byte_start: usize,
  state: State,
  mode: TextMode,
  end_tag: String,
  pending_mode: TextMode,
  pending_tag: String,
  minimal_html: bool,
  tokens: Vec<Token>,
}

/// Copy a byte range from `source`, clamping both ends to valid source positions.
///
/// The range must still start and end on UTF-8 character boundaries.
fn slice(source: &[u8], start: usize, end: usize) -> String {
  let start = start.min(source.len());
  let end = end.min(source.len()).max(start);
  std::str::from_utf8(&source[start..end]).expect("token boundaries must be valid UTF-8").to_owned()
}

/// Return whether `ch` is one of HTML's ASCII whitespace bytes.
fn whitespace(ch: u8) -> bool {
  matches!(ch, 9 | 10 | 12 | 13 | 32)
}

/// The result of scanning a possible tag, with a position in the caller's coordinate system.
enum TagBoundary {
  /// Unquoted closing angle bracket.
  End(usize),
  /// Unquoted nested opening angle bracket.
  Nested(usize),
  /// End of input, with the first opening angle bracket found inside quotes, if any.
  Unterminated(Option<usize>),
}

/// Scan until an unquoted `>` or `<`, or until input ends.
///
/// Positions are passed through unchanged. If input ends inside a quote, the result records the
/// first `<` seen inside that quote so the caller can recover at that point.
fn tag_boundary(chars: impl Iterator<Item = (usize, char)>) -> TagBoundary {
  let mut quote = None;
  let mut nested = None;
  for (position, character) in chars {
    match (quote, character) {
      (Some(delimiter), character) if delimiter == character => quote = None,
      // Remember a nested opener in a quote so malformed markup can recover there at EOF.
      (Some(_), '<') => {
        nested.get_or_insert(position);
      }
      (Some(_), _) => {}
      (None, '\'' | '"') => quote = Some(character),
      // Outside quotes, `>` completes this candidate while `<` starts the next one.
      (None, '>') => return TagBoundary::End(position),
      (None, '<') => return TagBoundary::Nested(position),
      _ => {}
    }
  }
  TagBoundary::Unterminated(nested)
}

impl Tokenizer {
  /// Create a tokenizer for `input` with the given options.
  ///
  /// The tokenizer owns its input bytes and tracks a byte-to-character offset map, so separate
  /// parses do not share state.
  fn new(input: &str, options: ParseOptions) -> Self {
    let mut char_offsets = vec![0; input.len() + 1];
    let mut count = 0;
    for (byte, _) in input.char_indices() {
      char_offsets[byte] = count;
      count += 1;
    }
    char_offsets[input.len()] = count;
    Self {
      source: input.as_bytes().to_vec(),
      char_offsets,
      index: 0,
      byte_start: 0,
      state: State::Literal,
      mode: TextMode::Data,
      end_tag: String::new(),
      pending_mode: TextMode::Data,
      pending_tag: String::new(),
      minimal_html: options.minimal_html,
      tokens: Vec::new(),
    }
  }

  /// Return whether the `<` at the current index starts an allowlisted tag.
  ///
  /// Name matching ignores ASCII case. A name must end at a tag delimiter; closing tags may have
  /// only whitespace before `>`. Missing input after a valid prefix is accepted for EOF recovery.
  fn minimal_tag(&self) -> bool {
    let mut start = self.index + 1;
    let closing = self.source.get(start) == Some(&b'/');
    if closing {
      start += 1;
    }
    let mut end = start;
    while self.source.get(end).is_some_and(|byte| !whitespace(*byte) && !matches!(*byte, b'/' | b'>' | b'<')) {
      end += 1;
    }
    // Compare the entire delimited name so allowlisted prefixes do not admit longer tags.
    if !MINIMAL_MARKUP_TAGS.iter().any(|name| self.source[start..end].eq_ignore_ascii_case(name.as_bytes())) {
      return false;
    }
    if self.source.get(end) == Some(&b'<') {
      return false;
    }
    // Closing tags only accept trailing whitespace; other suffixes are literal text.
    if closing {
      while self.source.get(end).is_some_and(|byte| whitespace(*byte)) {
        end += 1;
      }
      return self.source.get(end).is_none_or(|byte| *byte == b'>');
    }
    true
  }

  /// Advance over unsupported markup while leaving a later nested opener available to parse.
  ///
  /// Complete comments are skipped as one literal span. An unfinished quoted candidate may
  /// recover at an opening angle bracket found inside its quote.
  fn skip_minimal_literal(&mut self) {
    let start = self.index;
    // A complete comment is literal as a whole, including any apparent tags inside it.
    if self.source[start..].starts_with(b"<!--") {
      if let Some(end) = self.source[start + 4..].windows(3).position(|bytes| bytes == b"-->") {
        self.index = start + 4 + end + 2;
        return;
      }
    }
    let chars = self.source.iter().copied().enumerate().skip(start + 1).map(|(index, byte)| (index, char::from(byte)));
    self.index = match tag_boundary(chars) {
      TagBoundary::End(end) => end,
      TagBoundary::Nested(next) => next - 1,
      // An unterminated quote must not swallow a later valid opening tag.
      TagBoundary::Unterminated(nested) => nested.unwrap_or(self.source.len()) - 1,
    };
  }

  /// Return the text mode used inside an opening tag with this name.
  fn text_mode(&self, name: &str) -> TextMode {
    match name {
      "title" | "textarea" => TextMode::RcData,
      "style" | "xmp" | "iframe" | "noembed" | "noframes" => TextMode::RawText,
      "script" => TextMode::ScriptData,
      "plaintext" => TextMode::PlainText,
      _ => TextMode::Data,
    }
  }

  /// Add a token for the current byte range and update tokenizer state.
  ///
  /// `end` is exclusive. Tag names are lowercased in token values, but their source ranges still
  /// point to the original input. Tag endings also switch out of or into text modes.
  fn emit(&mut self, kind: TokenKind, state: State, end: usize) {
    let mut value = slice(&self.source, self.byte_start, end);
    if matches!(kind, TokenKind::OpenTag | TokenKind::CloseTag) {
      value.make_ascii_lowercase();
    }
    if kind == TokenKind::OpenTag {
      self.pending_mode = self.text_mode(&value);
      self.pending_tag.clone_from(&value);
    }
    if kind == TokenKind::CloseTag {
      // Leaving a text element restores normal markup interpretation.
      self.mode = TextMode::Data;
      self.end_tag.clear();
    }
    // Empty literal/whitespace fragments carry no source content and are not useful tokens.
    if !matches!(kind, TokenKind::Literal | TokenKind::Whitespace) || end != self.byte_start {
      self.tokens.push(Token {
        byte_start: self.byte_start,
        byte_end: end,
        char_start: self.char_offsets[self.byte_start],
        char_end: self.char_offsets[end],
        value: value.clone(),
        kind,
      });
    }
    if matches!(kind, TokenKind::OpenTagEnd | TokenKind::CloseTag) {
      self.byte_start = end + 1;
      self.state = State::Literal;
      if kind == TokenKind::OpenTagEnd {
        // A self-closing tag never switches the tokenizer into a text mode.
        if value != "/" && self.pending_mode != TextMode::Data {
          self.mode = self.pending_mode;
          self.end_tag.clone_from(&self.pending_tag);
          if self.pending_tag == "textarea" && self.source.get(self.byte_start) == Some(&10) {
            self.byte_start += 1;
            self.index += 1;
          }
        }
        self.pending_mode = TextMode::Data;
        self.pending_tag.clear();
      }
    } else {
      self.byte_start = end;
      self.state = state;
    }
  }

  /// Emit a token from `byte_start` up to, but not including, the current index.
  fn emit_here(&mut self, kind: TokenKind, state: State) {
    self.emit(kind, state, self.index);
  }

  /// Rewind a failed text-mode closing-tag candidate so it remains part of the text.
  fn reset_text_closing_tag(&mut self) {
    self.byte_start -= 2;
    self.state = State::Literal;
  }

  /// Process the byte at the current index, changing state or emitting tokens.
  ///
  /// Some transitions emit two adjacent token parts before the caller advances the index.
  fn step(&mut self) {
    use State::*;
    use TokenKind as K;
    let ch = self.source[self.index];
    match self.state {
      Literal => {
        if self.mode != TextMode::PlainText && ch == b'<' {
          // In minimal mode unsupported candidates stay in the literal run; only allowlisted tags enter tokenization.
          if self.minimal_html && self.mode == TextMode::Data && !self.minimal_tag() {
            self.skip_minimal_literal();
          } else {
            self.emit_here(K::Literal, BeforeOpenTag);
          }
        }
      }
      BeforeOpenTag => {
        if self.mode != TextMode::Data {
          // Raw-text modes recognize only a possible closing tag; all other `<` sequences remain text.
          if ch == b'/' {
            self.state = ClosingTag;
            self.byte_start = self.index + 1;
          } else {
            self.state = Literal;
          }
        } else if ch.is_ascii_alphabetic() {
          self.state = OpeningTag;
          self.byte_start = self.index;
        } else {
          // Special declarations and processing instructions have separate token shapes; malformed openers resume as text.
          match ch as u32 {
            47 => {
              if self.source.get(self.index + 1).is_some_and(u8::is_ascii_alphabetic) {
                self.state = ClosingTag;
                self.byte_start = self.index + 1;
              } else {
                // A slash without a tag name remains text and cannot swallow a later tag.
                self.state = Literal;
              }
            }
            60 => self.emit_here(K::Literal, Literal),
            33 => {
              self.state = OpeningSpecial;
              self.byte_start = self.index;
            }
            63 => {
              self.byte_start = self.index;
              self.emit_here(K::OpenTag, InShortComment);
            }
            _ => self.state = Literal,
          }
        }
      }
      OpeningTag => {
        if whitespace(ch) {
          self.emit_here(K::OpenTag, AfterOpenTag);
        } else if ch == 62 {
          // Emit the name and terminator separately so the parser can distinguish `<tag>` from an unfinished name.
          self.emit_here(K::OpenTag, OpeningTag);
          self.emit_here(K::OpenTagEnd, OpeningTag);
        } else if ch == 47 {
          self.emit_here(K::OpenTag, ClosingOpenTag);
        }
      }
      AfterOpenTag => self.after_open_tag(ch),
      InValueNq => {
        if ch == 62 {
          self.emit_here(K::AttrValueNq, InValueNq);
          self.emit_here(K::OpenTagEnd, InValueNq);
        } else if ch == 47 {
          // Treat `/` as the tag-ending marker only after ending the current unquoted value.
          self.emit_here(K::AttrValueNq, ClosingOpenTag);
        } else if ch == 61 {
          self.emit_here(K::AttrValueNq, InValueNq);
          self.emit(K::AttrValueEq, AfterOpenTag, self.index + 1);
        } else if whitespace(ch) {
          self.emit_here(K::AttrValueNq, AfterOpenTag);
        }
      }
      InValueSq | InValueDq => {
        // A quoted value ignores tag punctuation until its matching quote.
        if (self.state == InValueSq && ch == 39) || (self.state == InValueDq && ch == 34) {
          let kind = if self.state == InValueSq { K::AttrValueSq } else { K::AttrValueDq };
          self.emit(kind, AfterOpenTag, self.index + 1);
        }
      }
      ClosingOpenTag => {
        if ch == 62 {
          self.emit_here(K::OpenTagEnd, ClosingOpenTag);
        } else {
          self.emit_here(K::AttrValueNq, AfterOpenTag);
          self.after_open_tag(ch);
        }
      }
      OpeningSpecial => match ch {
        45 => self.state = OpeningNormalComment,
        100 | 68 => self.state = OpeningDoctype,
        _ => self.emit_here(K::OpenTag, InShortComment),
      },
      OpeningDoctype => {
        let offset = self.index - self.byte_start;
        let word = b"!doctype";
        // Accept a complete doctype without attributes; malformed suffixes are comments.
        if offset == word.len() {
          if whitespace(ch) {
            self.emit_here(K::OpenTag, AfterOpenTag);
          } else if ch == b'>' {
            self.emit_here(K::OpenTag, OpeningDoctype);
            self.emit_here(K::OpenTagEnd, OpeningDoctype);
          } else {
            self.emit(K::OpenTag, InShortComment, self.byte_start + 1);
          }
        } else if ch == 62 {
          self.emit(K::OpenTag, OpeningDoctype, self.byte_start + 1);
          self.emit_here(K::Literal, OpeningDoctype);
          self.emit_here(K::OpenTagEnd, OpeningDoctype);
        } else if ch.to_ascii_lowercase() != word[offset] {
          // Do not partially accept a misspelled declaration as a doctype.
          self.emit(K::OpenTag, InShortComment, self.byte_start + 1);
        }
      }
      OpeningNormalComment => {
        if ch == 45 {
          self.emit(K::OpenTag, InNormalComment, self.index + 1);
        } else {
          self.emit(K::OpenTag, InShortComment, self.byte_start + 1);
        }
      }
      InNormalComment => {
        if ch == 45 {
          self.emit_here(K::Literal, ClosingNormalComment);
        }
      }
      InShortComment => {
        if ch == 62 {
          self.emit_here(K::Literal, InShortComment);
          self.emit_here(K::OpenTagEnd, InShortComment);
        }
      }
      ClosingNormalComment => {
        let offset = self.index - self.byte_start;
        if offset == 2 {
          if ch == 62 {
            self.emit_here(K::OpenTagEnd, ClosingNormalComment);
          } else if ch == 45 {
            self.emit(K::Literal, ClosingNormalComment, self.byte_start + 1);
          } else {
            self.state = InNormalComment;
          }
        } else if ch != 45 {
          self.state = InNormalComment;
        }
      }
      ClosingTag => {
        if self.mode != TextMode::Data {
          let offset = self.index - self.byte_start;
          let name = self.end_tag.as_bytes();
          // A nonmatching candidate belongs to the surrounding raw-text literal.
          if ch == 60 {
            self.reset_text_closing_tag();
            self.emit_here(K::Literal, BeforeOpenTag);
          } else if offset < name.len() {
            if ch.to_ascii_lowercase() != name[offset] {
              // Resume from the candidate's `<` so a later valid end tag remains discoverable.
              self.reset_text_closing_tag();
            }
          } else if ch == 62 {
            self.emit_here(K::CloseTag, ClosingTag);
          } else if !whitespace(ch) {
            self.reset_text_closing_tag();
          }
        } else if ch == 62 {
          self.emit_here(K::CloseTag, ClosingTag);
        }
      }
    }
  }

  /// Process one byte after a tag name or attribute, including a slash boundary.
  ///
  /// This may emit whitespace or an equals sign, or enter a quoted or unquoted value.
  fn after_open_tag(&mut self, ch: u8) {
    use State::*;
    use TokenKind as K;
    match ch {
      62 => {
        self.emit_here(K::Whitespace, AfterOpenTag);
        self.emit_here(K::OpenTagEnd, AfterOpenTag);
      }
      47 => self.emit_here(K::Whitespace, ClosingOpenTag),
      61 => {
        self.emit_here(K::Whitespace, AfterOpenTag);
        self.emit(K::AttrValueEq, AfterOpenTag, self.index + 1);
      }
      39 => self.emit_here(K::Whitespace, InValueSq),
      34 => self.emit_here(K::Whitespace, InValueDq),
      _ if !whitespace(ch) => self.emit_here(K::Whitespace, InValueNq),
      _ => {}
    }
  }

  /// Tokenize the remaining input and apply the parser's EOF recovery rules.
  ///
  /// Incomplete attributes and tags remain typed tokens; no error is returned for unfinished
  /// input.
  fn run(mut self) -> Vec<Token> {
    while self.index < self.source.len() {
      self.step();
      self.index += 1;
    }
    use State::*;
    use TokenKind as K;
    match self.state {
      Literal | BeforeOpenTag | ClosingOpenTag | InNormalComment | InShortComment | ClosingNormalComment => self.emit_here(K::Literal, self.state),
      // Preserve the type of an unfinished attribute so its value is not mistaken for text.
      InValueNq => self.emit_here(K::AttrValueNq, self.state),
      InValueSq => self.emit_here(K::AttrValueSq, self.state),
      InValueDq => self.emit_here(K::AttrValueDq, self.state),
      OpeningTag => self.emit_here(K::OpenTag, self.state),
      OpeningSpecial => self.emit_here(K::OpenTag, InShortComment),
      OpeningDoctype => {
        if self.index - self.byte_start == 8 {
          self.emit_here(K::OpenTag, self.state);
        } else {
          self.emit(K::OpenTag, self.state, self.byte_start + 1);
          self.emit_here(K::Literal, self.state);
        }
      }
      OpeningNormalComment => {
        if self.index - self.byte_start == 2 {
          self.emit_here(K::OpenTag, self.state);
        } else {
          self.emit(K::OpenTag, self.state, self.byte_start + 1);
          self.emit_here(K::Literal, self.state);
        }
      }
      ClosingTag => self.emit_here(K::CloseTag, self.state),
      AfterOpenTag => {}
    }
    self.tokens
  }
}

/// Tokenize a sanitized fragment with the default parsing options.
///
/// Each token has byte and Unicode-scalar ranges into the sanitized input.
#[cfg(test)]
pub(crate) fn tokenize(input: &str) -> Vec<Token> {
  tokenize_with_options(input, ParseOptions::default())
}

/// Tokenize a fragment after removing carriage returns, using `options`.
///
/// The returned token ranges refer to the text after carriage returns are removed. This function
/// does not return an error; unfinished markup is represented by tokens at end of input.
pub(crate) fn tokenize_with_options(input: &str, options: ParseOptions) -> Vec<Token> {
  let input = crate::sanitize(input);
  Tokenizer::new(&input, options).run()
}

/// Return whether the parser treats `name` as a void element.
fn self_closing(name: &str) -> bool {
  matches!(
    name,
    "area" | "base" | "basefont" | "bgsound" | "br" | "col" | "command" | "embed" | "frame" | "hr" | "image" | "img" | "input" | "keygen" | "link" | "meta" | "param" | "source" | "track" | "wbr" | "!doctype" | "" | "!" | "!--"
  )
}

/// Return whether a directly nested tag of this name closes its same-name parent.
fn no_nesting(name: &str) -> bool {
  matches!(name, "li" | "option" | "select" | "textarea")
}

/// Copy a token's ranges and value into a text node.
fn text(token: &Token) -> Text {
  Text {
    byte_start: token.byte_start,
    byte_end: token.byte_end,
    char_start: token.char_start,
    char_end: token.char_end,
    value: token.value.clone(),
  }
}

/// Start an attribute from its first token, with no value yet.
fn attribute(token: &Token) -> Attribute {
  let mut name = text(token);
  name.value.make_ascii_lowercase();
  Attribute {
    byte_start: token.byte_start,
    byte_end: token.byte_end,
    name,
    value: None,
  }
}

/// Build an attribute value from its first value token.
///
/// Quoted tokens lose their surrounding quotes in `value`; an unfinished opening quote at EOF
/// has no closing quote to remove.
fn attribute_value(token: &Token) -> AttributeValue {
  let quote = match token.kind {
    TokenKind::AttrValueNq => None,
    TokenKind::AttrValueSq => Some('\''),
    _ => Some('"'),
  };
  let value = if let Some(quote) = quote {
    let value = &token.value[1..];
    // At EOF there may be an opening quote without its closing partner.
    value.strip_suffix(quote).unwrap_or(value).to_string()
  } else {
    token.value.clone()
  };
  AttributeValue {
    byte_start: token.byte_start,
    byte_end: token.byte_end,
    value,
    quote,
  }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AttributeState {
  Before,
  Name,
  AfterName,
  AfterEqual,
  Value,
}

/// A temporary tag holds child indices while the tree is being constructed.
struct ArenaTag {
  tag: Tag,
  children: Vec<usize>,
}

enum ArenaNode {
  Text(Text),
  Tag(ArenaTag),
}

/// Parser state uses an arena so closing an ancestor can update it without aliasing.
struct Parser {
  source: Vec<u8>,
  source_chars: usize,
  tokens: Vec<Token>,
  index: usize,
  nodes: Vec<ArenaNode>,
  roots: Vec<usize>,
  stack: Vec<usize>,
  current_text: Option<usize>,
}

impl Parser {
  /// Create a parser for `input` and its token stream.
  ///
  /// The input and tokens must describe the same sanitized text.
  fn new(input: &str, tokens: Vec<Token>) -> Self {
    Self {
      source: input.as_bytes().to_vec(),
      source_chars: input.chars().count(),
      tokens,
      index: 0,
      nodes: Vec::new(),
      roots: Vec::new(),
      stack: Vec::new(),
      current_text: None,
    }
  }

  /// Return the arena tag at `id`.
  ///
  /// The parser stack stores only tag ids, so a text node here indicates an internal bug.
  fn tag_mut(&mut self, id: usize) -> &mut ArenaTag {
    match &mut self.nodes[id] {
      ArenaNode::Tag(tag) => tag,
      ArenaNode::Text(_) => unreachable!("parser stack contains only tags"),
    }
  }

  /// Add a node to its parent or to the root list and return its arena id.
  ///
  /// For selected elements, a directly nested element with the same name closes its parent at the
  /// new element's start.
  fn push(&mut self, node: ArenaNode, end: usize) -> usize {
    if let (Some(&parent), ArenaNode::Tag(child)) = (self.stack.last(), &node) {
      if let ArenaNode::Tag(current) = &self.nodes[parent] {
        if child.tag.name == current.tag.name && no_nesting(&child.tag.name) {
          // The previous sibling ends where the new same-name element begins.
          let start = child.tag.byte_start;
          self.tag_mut(parent).tag.byte_end = start;
          self.stack.pop();
        }
      }
    }
    let id = self.nodes.len();
    self.nodes.push(node);
    if let Some(&parent) = self.stack.last() {
      let tag = self.tag_mut(parent);
      tag.tag.byte_end = tag.tag.byte_end.max(end);
      tag.children.push(id);
    } else {
      self.roots.push(id);
    }
    id
  }

  /// Append literal text to the current text node, or add a new text node.
  fn literal(&mut self, token: &Token) {
    if let Some(id) = self.current_text {
      if let ArenaNode::Text(node) = &mut self.nodes[id] {
        node.value.push_str(&token.value);
        node.byte_end = token.byte_end;
        node.char_end = token.char_end;
      }
    } else {
      let id = self.push(ArenaNode::Text(text(token)), token.byte_end);
      self.current_text = Some(id);
    }
  }

  /// Read an opening tag and its attributes from the remaining tokens.
  ///
  /// A complete opener becomes either a child-bearing or self-closing tag. If input ends first,
  /// keep the captured opening source and mark the tag incomplete.
  fn open_tag(&mut self, token: &Token) {
    self.current_text = None;
    let start = token.byte_start - 1;
    let tag = Tag {
      byte_start: start,
      byte_end: token.byte_end,
      open: Text {
        byte_start: start,
        byte_end: token.byte_end,
        char_start: token.char_start - 1,
        char_end: token.char_end,
        value: token.value.clone(),
      },
      name: token.value.clone(),
      raw_name: slice(&self.source, token.byte_start, token.byte_end),
      attributes: Vec::new(),
      body: Body::Incomplete,
      close: None,
    };
    let id = self.push(ArenaNode::Tag(ArenaTag { tag, children: Vec::new() }), token.byte_end);
    if matches!(token.value.as_str(), "" | "!" | "!--") {
      self.special_tag(id);
      return;
    }
    let mut state = AttributeState::Before;
    let mut completed = false;
    while self.index + 1 < self.tokens.len() {
      self.index += 1;
      let next = self.tokens[self.index].clone();
      if next.kind == TokenKind::OpenTagEnd {
        completed = true;
        let open = slice(&self.source, start, next.byte_end + 1);
        let tag = &mut self.tag_mut(id).tag;
        tag.byte_end = next.byte_end + 1;
        tag.open.byte_end = next.byte_end + 1;
        tag.open.char_end = next.char_end + 1;
        tag.open.value = open;
        // Only a non-void opener without a slash creates a child stack frame.
        if next.value.is_empty() && !self_closing(&tag.name) {
          tag.body = Body::Children(Vec::new());
          self.stack.push(id);
          self.current_text = None;
        } else {
          tag.body = Body::SelfClosing;
        }
        break;
      }
      let attributes = &mut self.tag_mut(id).tag.attributes;
      match state {
        AttributeState::Before => {
          // Ignore separators between attributes; the first nonseparator starts the next name.
          if next.kind != TokenKind::Whitespace {
            attributes.push(attribute(&next));
            state = AttributeState::Name;
          }
        }
        AttributeState::Name => {
          if next.kind == TokenKind::Whitespace {
            state = AttributeState::AfterName;
          } else if next.kind == TokenKind::AttrValueEq {
            attributes.last_mut().expect("attribute state requires an attribute").byte_end = next.byte_end;
            state = AttributeState::AfterEqual;
          } else if let Some(attr) = attributes.last_mut() {
            // Token fragments without a separator or `=` continue the same attribute name.
            attr.name.value.push_str(&next.value.to_ascii_lowercase());
            attr.name.byte_end = next.byte_end;
            attr.name.char_end = next.char_end;
            attr.byte_end = next.byte_end;
          }
        }
        AttributeState::AfterName => {
          // Whitespace after a name is ambiguous until `=` or another attribute resolves it.
          if next.kind != TokenKind::Whitespace {
            if next.kind == TokenKind::AttrValueEq {
              attributes.last_mut().expect("attribute state requires an attribute").byte_end = next.byte_end;
              state = AttributeState::AfterEqual;
            } else {
              attributes.push(attribute(&next));
              state = AttributeState::Name;
            }
          }
        }
        AttributeState::AfterEqual => {
          // Preserve an assigned-but-empty attribute if the tag ends or input ends before a value.
          if next.kind != TokenKind::Whitespace {
            let attr = attributes.last_mut().expect("attribute state requires an attribute");
            attr.value = Some(attribute_value(&next));
            attr.byte_end = next.byte_end;
            if next.kind == TokenKind::AttrValueNq {
              state = AttributeState::Value;
            } else {
              state = AttributeState::Before;
            }
          }
        }
        AttributeState::Value => {
          // Unquoted values can span adjacent tokenizer pieces until whitespace or the tag terminator.
          let attr = attributes.last_mut().expect("value state requires an attribute");
          let value = attr.value.as_mut().expect("value state requires a value");
          if next.kind == TokenKind::Whitespace {
            attr.byte_end = value.byte_end;
            state = AttributeState::Before;
          } else {
            value.value.push_str(&next.value);
            value.byte_end = next.byte_end;
            attr.byte_end = next.byte_end;
          }
        }
      }
    }
    if !completed {
      // An incomplete opening tag extends through EOF, including trailing whitespace.
      let end = self.source.len();
      let char_end = self.source_chars;
      let open = slice(&self.source, start, end);
      let tag = &mut self.tag_mut(id).tag;
      tag.byte_end = end;
      tag.open.byte_end = end;
      tag.open.char_end = char_end;
      tag.open.value = open;
      for index in 0..self.stack.len() {
        let parent = self.stack[index];
        self.tag_mut(parent).tag.byte_end = end;
      }
    }
  }

  /// Read a comment, declaration, or processing instruction into a special tag node.
  ///
  /// Keep an unfinished special tag incomplete, and record a closing range only when its
  /// terminator is present.
  fn special_tag(&mut self, id: usize) {
    self.tag_mut(id).tag.open.value.insert(0, '<');
    // EOF immediately after a declaration opener leaves an incomplete node.
    if self.index + 1 >= self.tokens.len() {
      return;
    }
    self.index += 1;
    let mut token = self.tokens[self.index].clone();
    if token.kind != TokenKind::OpenTagEnd {
      let child = self.nodes.len();
      self.nodes.push(ArenaNode::Text(text(&token)));
      self.tag_mut(id).children.push(child);
      self.tag_mut(id).tag.body = Body::Children(Vec::new());
      while self.index + 1 < self.tokens.len() {
        self.index += 1;
        token = self.tokens[self.index].clone();
        if token.kind == TokenKind::OpenTagEnd {
          break;
        }
        if let ArenaNode::Text(node) = &mut self.nodes[child] {
          node.value.push_str(&token.value);
          node.byte_end = token.byte_end;
          node.char_end = token.char_end;
        }
      }
    } else {
      // An empty comment or declaration is complete even without a text child.
      self.tag_mut(id).tag.body = Body::Children(Vec::new());
    }
    // EOF is not a closing delimiter, even if it ended the last comment token.
    if token.kind != TokenKind::OpenTagEnd {
      self.tag_mut(id).tag.byte_end = token.byte_end;
      return;
    }
    let end = token.byte_end + 1;
    let tag = &mut self.tag_mut(id).tag;
    tag.close = Some(Text {
      byte_start: token.byte_start,
      byte_end: end,
      char_start: token.char_start,
      char_end: token.char_end + 1,
      value: format!("{}>", token.value),
    });
    tag.byte_end = end;
  }

  /// Close the nearest open tag whose name matches this closing token.
  ///
  /// Intervening tags remain unclosed. An unmatched closing tag is ignored; a closing token that
  /// lacks `>` is kept as literal text instead.
  fn close_tag(&mut self, token: &Token) {
    // The tokenizer emits a closing-tag token at EOF even without the final `>`.
    // Keep it as literal text instead of closing an AST node or dropping its source.
    if self.source.get(token.byte_end) != Some(&b'>') {
      let start = token.byte_start - 2;
      self.literal(&Token {
        byte_start: start,
        byte_end: token.byte_end,
        char_start: token.char_start - 2,
        char_end: token.char_end,
        value: slice(&self.source, start, token.byte_end),
        kind: TokenKind::Literal,
      });
      return;
    }
    self.current_text = None;
    let target = self.stack.iter().rposition(|id| matches!(&self.nodes[*id], ArenaNode::Tag(tag) if tag.tag.name == token.value.trim()));
    // An unmatched close is ignored rather than implicitly closing unrelated open elements.
    if let Some(position) = target {
      let id = self.stack[position];
      let start = token.byte_start.saturating_sub(2);
      let end = token.byte_end + 1;
      let value = slice(&self.source, start, end);
      // Intervening unclosed elements end immediately before their ancestor's close.
      for index in position + 1..self.stack.len() {
        let child = self.stack[index];
        self.tag_mut(child).tag.byte_end = start;
      }
      let tag = &mut self.tag_mut(id).tag;
      tag.close = Some(Text {
        byte_start: start,
        byte_end: end,
        char_start: token.char_start - 2,
        char_end: token.char_end + 1,
        value,
      });
      tag.byte_end = end;
      self.stack.truncate(position);
    }
  }

  /// Copy the node at `id` and resolve its child ids into owned nodes.
  fn finish_node(&self, id: usize) -> Node {
    match &self.nodes[id] {
      ArenaNode::Text(node) => Node::Text(node.clone()),
      ArenaNode::Tag(node) => {
        let mut tag = node.tag.clone();
        if matches!(tag.body, Body::Children(_)) {
          tag.body = Body::Children(node.children.iter().map(|id| self.finish_node(*id)).collect());
        }
        Node::Tag(tag)
      }
    }
  }

  /// Read every token and return the source-spanned root nodes.
  ///
  /// Unexpected attribute-level tokens outside an opening tag return an error at that token's
  /// starting byte.
  fn run(mut self) -> Result<Vec<Node>, ParseError> {
    while self.index < self.tokens.len() {
      let token = self.tokens[self.index].clone();
      match token.kind {
        TokenKind::Literal => self.literal(&token),
        TokenKind::OpenTag => self.open_tag(&token),
        TokenKind::CloseTag => self.close_tag(&token),
        _ => {
          // Attribute-level tokens are consumed only while parsing an opening tag.
          return Err(ParseError {
            offset: token.byte_start,
            message: format!("Unexpected token {:?}", token.kind),
          });
        }
      }
      let consumed = &self.tokens[self.index];
      let end = consumed.byte_end + usize::from(matches!(consumed.kind, TokenKind::OpenTagEnd | TokenKind::CloseTag) && self.source.get(consumed.byte_end) == Some(&b'>'));
      // Open ancestors contain all consumed source, including ignored closing tags.
      for index in 0..self.stack.len() {
        let id = self.stack[index];
        let tag = &mut self.tag_mut(id).tag;
        tag.byte_end = tag.byte_end.max(end);
      }
      self.index += 1;
    }
    Ok(self.roots.iter().map(|id| self.finish_node(*id)).collect())
  }
}

/// Parse a fragment using the default options.
///
/// Returns source-spanned root nodes, or an error if the token stream contains an unexpected
/// token. The parser removes carriage returns before recording ranges.
pub fn parse(input: &str) -> Result<Vec<Node>, ParseError> {
  parse_with_options(input, ParseOptions::default())
}

/// Parse a fragment using `options`.
///
/// In minimal HTML mode, only allowlisted tags become tag nodes; other markup remains text.
/// Returns an error for an unexpected token. The parser removes carriage returns first, so ranges
/// refer to the resulting text.
pub fn parse_with_options(input: &str, options: ParseOptions) -> Result<Vec<Node>, ParseError> {
  let input = crate::sanitize(input);
  Parser::new(&input, tokenize_with_options(&input, options)).run()
}

/// Serialize nodes as HTML without escaping or sanitizing their values.
///
/// Complete tags are rebuilt from their names, attributes, and children. Incomplete opening tags
/// keep their captured source text.
pub fn stringify(nodes: &[Node]) -> String {
  let mut output = String::new();
  for node in nodes {
    match node {
      Node::Text(text) => output.push_str(&text.value),
      Node::Tag(tag) => stringify_tag(tag, &mut output),
    }
  }
  output
}

/// Serialize one tag, preserving source spelling where its ranges still map to the opener.
///
/// Incomplete openers are copied as-is. Other opening tags use normalized spacing between
/// attributes; child tags get a closing tag only if parsing found a complete close.
fn stringify_tag(tag: &Tag, output: &mut String) {
  if matches!(tag.body, Body::Incomplete) {
    // Re-emitting the captured opener preserves malformed source exactly.
    output.push_str(&tag.open.value);
    return;
  }
  if matches!(tag.name.as_str(), "!--" | "!" | "") {
    // Declarations use their text body as raw content, not as ordinary nested markup.
    output.push('<');
    output.push_str(&tag.raw_name);
    if let Body::Children(children) = &tag.body {
      output.push_str(&stringify(children));
    }
    if tag.close.is_some() {
      if tag.name == "!--" {
        output.push_str("--");
      }
      output.push('>');
    }
    return;
  }
  output.push('<');
  output.push_str(&tag.raw_name);
  for attr in &tag.attributes {
    output.push(' ');
    // The AST exposes normalized names, but serialization retains source spelling where ranges
    // still identify the corresponding bytes in the original opening-tag text.
    let raw_name = attr
      .name
      .byte_start
      .checked_sub(tag.open.byte_start)
      .zip(attr.name.byte_end.checked_sub(tag.open.byte_start))
      .and_then(|(start, end)| tag.open.value.get(start..end))
      // Fall back when the source range cannot be mapped into this opening tag.
      .unwrap_or(&attr.name.value);
    output.push_str(raw_name);
    if let Some(value) = &attr.value {
      output.push('=');
      if let Some(quote) = value.quote {
        output.push(quote);
      }
      output.push_str(&value.value);
      if let Some(quote) = value.quote {
        output.push(quote);
      }
    }
  }
  output.push('>');
  if let Body::Children(children) = &tag.body {
    output.push_str(&stringify(children));
    // Emit an end tag only when parsing recorded a complete closing delimiter.
    if tag.close.is_some() {
      output.push_str("</");
      output.push_str(&tag.raw_name);
      output.push('>');
    }
  }
}

/// Visit each node depth-first, calling `enter` before its children and `leave` after them.
///
/// Root nodes have no parent. Each callback receives the node's index in its parent's child list.
pub fn walk(nodes: &[Node], enter: &mut impl FnMut(&Node, Option<&Node>, usize), leave: &mut impl FnMut(&Node, Option<&Node>, usize)) {
  /// Visit one sibling list and pass its shared parent to each callback.
  fn visit(nodes: &[Node], parent: Option<&Node>, enter: &mut impl FnMut(&Node, Option<&Node>, usize), leave: &mut impl FnMut(&Node, Option<&Node>, usize)) {
    for (index, node) in nodes.iter().enumerate() {
      enter(node, parent, index);
      if let Node::Tag(Tag { body: Body::Children(children), .. }) = node {
        visit(children, Some(node), enter, leave);
      }
      leave(node, parent, index);
    }
  }
  visit(nodes, None, enter, leave);
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Ensure HTML parsing removes carriage returns before passing input to the tokenizer.
  #[test]
  fn parser_removes_carriage_returns_before_tokenizing() {
    let with_carriage_returns = "a\r<b>b</b>";
    let without_carriage_returns = "a<b>b</b>";
    assert_eq!(stringify(&parse(with_carriage_returns).unwrap()), stringify(&parse(without_carriage_returns).unwrap()));
  }

  /// Compare token kinds and values while also checking their source ranges.
  fn assert_tokens(input: &str, expected: &[(TokenKind, &str)]) {
    let tokens = tokenize(input);
    assert_eq!(tokens.len(), expected.len(), "{input:?}: {tokens:?}");
    for (token, (kind, value)) in tokens.iter().zip(expected) {
      assert_eq!((token.kind, token.value.as_str()), (*kind, *value), "{input:?}");
      let raw = &input[token.byte_start..token.byte_end];
      if matches!(kind, TokenKind::OpenTag | TokenKind::CloseTag) {
        assert_eq!(raw.to_ascii_lowercase(), *value, "{input:?}");
      } else {
        assert_eq!(raw, *value, "{input:?}");
      }
    }
  }

  /// Extract a tag from a node for the parser assertions.
  fn tag(node: &Node) -> &Tag {
    match node {
      Node::Tag(tag) => tag,
      _ => panic!("expected tag"),
    }
  }

  /// Extract a tag's children for the parser assertions.
  fn children(tag: &Tag) -> &[Node] {
    match &tag.body {
      Body::Children(children) => children,
      _ => panic!("expected children"),
    }
  }

  #[test]
  /// Verify byte ranges around multibyte text, names and quoted attributes.
  fn unicode_offsets_and_attributes() {
    let source = "\u{1f600}<DIV data='\u{00e9}\u{1f980}'>x</DIV>";
    let ast = parse(source).unwrap();
    let div = tag(&ast[1]);
    assert_eq!(&source[div.byte_start..div.open.byte_end], "<DIV data='\u{00e9}\u{1f980}'>");
    assert_eq!((div.open.byte_start, div.open.char_start), (4, 1));
    let close = div.close.as_ref().unwrap();
    assert_eq!(source[..close.byte_start].chars().count(), close.char_start);
    assert_eq!(source[..close.byte_end].chars().count(), close.char_end);
    let attr = &div.attributes[0];
    let value = attr.value.as_ref().unwrap();
    assert_eq!(&source[value.byte_start..value.byte_end], "'\u{00e9}\u{1f980}'");
    assert_eq!(value.value, "\u{00e9}\u{1f980}");
    assert_eq!(div.name, "div");
    assert_eq!(div.raw_name, "DIV");
    assert_eq!(stringify(&ast), source);
    for token in tokenize(source) {
      assert!(source.is_char_boundary(token.byte_start));
      assert!(source.is_char_boundary(token.byte_end));
      assert_eq!(source[..token.byte_start].chars().count(), token.char_start);
      assert_eq!(source[..token.byte_end].chars().count(), token.char_end);
    }
  }

  #[test]
  /// Opening and complete closing ranges include delimiters and slice the original UTF-8 input.
  fn tag_delimiter_ranges() {
    let source = "<nc>....</nc>";
    for options in [ParseOptions::default(), ParseOptions { minimal_html: true, ..Default::default() }] {
      let ast = parse_with_options(source, options).unwrap();
      let nc = tag(&ast[0]);
      assert_eq!((nc.open.byte_start, nc.open.byte_end), (0, 4));
      let close = nc.close.as_ref().unwrap();
      assert_eq!((close.byte_start, close.byte_end), (8, 13));
      assert_eq!(&source[nc.open.byte_start..nc.open.byte_end], "<nc>");
      assert_eq!(&source[close.byte_start..close.byte_end], "</nc>");
    }

    let source = "\u{1f600}<DiV a='\u{00e9}'><br>text</dIv >";
    let ast = parse(source).unwrap();
    let div = tag(&ast[1]);
    assert_eq!(&source[div.open.byte_start..div.open.byte_end], "<DiV a='\u{00e9}'>");
    let close = div.close.as_ref().unwrap();
    assert_eq!(&source[close.byte_start..close.byte_end], "</dIv >");
    let br = tag(&children(div)[0]);
    assert_eq!(&source[br.open.byte_start..br.open.byte_end], "<br>");
    assert!(br.close.is_none());

    let unclosed = parse("<a>text</a").unwrap();
    assert!(tag(&unclosed[0]).close.is_none());
    assert_eq!(stringify(&unclosed), "<a>text</a");
    let incomplete_comment = parse("<!-- unfinished").unwrap();
    assert!(tag(&incomplete_comment[0]).close.is_none());
    assert_eq!(stringify(&incomplete_comment), "<!-- unfinished");
  }

  #[test]
  /// Preserve incomplete closing-tag source as literal text at EOF.
  fn incomplete_closing_tags_remain_text() {
    let source = "\u{00e9} text</div";
    let ast = parse(source).unwrap();
    assert_eq!(stringify(&ast), source);
    assert_eq!(
      ast,
      vec![Node::Text(Text {
        byte_start: 0,
        byte_end: source.len(),
        char_start: 0,
        char_end: source.chars().count(),
        value: source.into(),
      })]
    );

    let source = "<div>text</div";
    let ast = parse(source).unwrap();
    let div = tag(&ast[0]);
    assert!(div.close.is_none());
    assert_eq!(stringify(&ast), source);
    assert_eq!(
      children(div),
      &[Node::Text(Text {
        byte_start: 5,
        byte_end: source.len(),
        char_start: 5,
        char_end: source.chars().count(),
        value: "text</div".into(),
      })]
    );
  }

  #[test]
  /// Preserve comments, doctype, void tags and attribute quoting during serialization.
  fn declarations_and_attributes() {
    let source = "<!doctype html><DIV a b=c d='e' f=\"g\"><span>Text</span><img src=x></DIV><!-- comment --><! short ><? pi ?>";
    let nodes = parse(source).unwrap();
    assert_eq!(stringify(&nodes), source);
    let div = tag(&nodes[1]);
    assert_eq!(div.attributes.len(), 4);
    assert_eq!(div.attributes[1].value.as_ref().unwrap().value, "c");
    assert_eq!(div.attributes[2].value.as_ref().unwrap().quote, Some('\''));
    assert!(matches!(tag(&children(div)[1]).body, Body::SelfClosing));
  }

  #[test]
  /// Check raw-text end-tag matching, textarea's leading newline, and ordinary noscript tags.
  fn text_modes() {
    let source = "<script></div></script</script >";
    let ast = parse(source).unwrap();
    assert_eq!(stringify(&ast), "<script></div></script</script>");
    assert_eq!(
      children(tag(&ast[0]))[0],
      Node::Text(Text {
        byte_start: 8,
        byte_end: 22,
        char_start: 8,
        char_end: 22,
        value: "</div></script".into()
      })
    );
    let textarea = parse("<textarea>\nhello</textarea>").unwrap();
    assert_eq!(
      children(tag(&textarea[0]))[0],
      Node::Text(Text {
        byte_start: 11,
        byte_end: 16,
        char_start: 11,
        char_end: 16,
        value: "hello".into()
      })
    );
    let noscript = "<noscript><b>x</b></noscript>";
    let ast = parse(noscript).unwrap();
    assert!(matches!(children(tag(&ast[0]))[0], Node::Tag(_)));
    let plaintext = parse("<plaintext><b>x</b></plaintext>").unwrap();
    assert_eq!(stringify(&plaintext), "<plaintext><b>x</b></plaintext>");
    assert!(tag(&plaintext[0]).close.is_none());
  }

  #[test]
  /// Recover from ancestor closes, repeated list items and incomplete input.
  fn recovery() {
    let ast = parse("<div><b>x</div>tail</unknown>").unwrap();
    assert_eq!(stringify(&ast), "<div><b>x</div>tail");
    assert!(tag(&children(tag(&ast[0]))[0]).close.is_none());
    let list = parse("<ul><li>a<li>b</ul>").unwrap();
    assert_eq!(children(tag(&list[0])).len(), 2);
    assert_eq!(stringify(&parse("<div").unwrap()), "<div");
    assert_eq!(parse("<!doctype>").unwrap().len(), 1);
    assert!(parse("<!--").is_ok());
  }

  #[test]
  /// Invalid opening and closing tag prefixes remain text before later valid tags.
  fn tag_names_must_start_with_ascii_letters() {
    for source in ["<1>text<b>bold</b>", r"</\broken><b>bold</b>", "</1><b>bold</b>", "</><b>bold</b>"] {
      let ast = parse(source).unwrap();
      assert!(matches!(&ast[0], Node::Text(_)), "{source}");
      assert_eq!(tag(&ast[1]).name, "b", "{source}");
      assert_eq!(stringify(&ast), source, "{source}");
    }
  }

  #[test]
  /// Attribute spans cover complete assigned values, including unfinished values at EOF.
  fn attribute_ranges_and_unfinished_values() {
    for (source, expected, value) in [
      ("<a x=123>", "x=123", Some("123")),
      ("<a x = '\u{00e9}'>", "x = '\u{00e9}'", Some("\u{00e9}")),
      ("<a x=", "x=", None),
      ("<a href=\"x", "href=\"x", Some("x")),
      ("<a href='\u{00e9}", "href='\u{00e9}", Some("\u{00e9}")),
      ("<a href=\u{00e9}", "href=\u{00e9}", Some("\u{00e9}")),
      ("<a href=\"", "href=\"", Some("")),
    ] {
      let ast = parse(source).unwrap();
      let a = tag(&ast[0]);
      let attr = &a.attributes[0];
      assert_eq!(&source[attr.byte_start..attr.byte_end], expected, "{source}");
      assert_eq!(attr.value.as_ref().map(|value| value.value.as_str()), value, "{source}");
      if matches!(a.body, Body::Incomplete) {
        assert_eq!(a.open.value, source);
        assert_eq!(a.open.byte_end, source.len());
        assert_eq!(a.open.char_end, source.chars().count());
      }
      assert_eq!(stringify(&ast), source.replace("x = ", "x="), "{source}");
    }
  }

  #[test]
  /// Unclosed tags include nested input up to EOF, an ancestor close, or an implicit sibling.
  fn unclosed_tag_ranges() {
    let source = "<a><b>\u{00e9}</b>";
    let ast = parse(source).unwrap();
    assert_eq!(tag(&ast[0]).byte_end, source.len());
    assert_eq!(tag(&children(tag(&ast[0]))[0]).byte_end, source.len());

    let source = "<a><b>\u{00e9}</a>tail";
    let ast = parse(source).unwrap();
    let a = tag(&ast[0]);
    let b = tag(&children(a)[0]);
    assert_eq!(&source[b.byte_start..b.byte_end], "<b>\u{00e9}");
    assert_eq!(&source[a.byte_start..a.byte_end], "<a><b>\u{00e9}</a>");

    let source = "<ul><li>a<li>b</ul>";
    let ast = parse(source).unwrap();
    let items = children(tag(&ast[0]));
    assert_eq!(&source[tag(&items[0]).byte_start..tag(&items[0]).byte_end], "<li>a");
    assert_eq!(&source[tag(&items[1]).byte_start..tag(&items[1]).byte_end], "<li>b");

    for source in ["<a>text</unknown>", "<a><b  ", "<a><!-- unfinished"] {
      let ast = parse(source).unwrap();
      assert_eq!(tag(&ast[0]).byte_end, source.len(), "{source}");
    }
  }

  #[test]
  /// Preserve empty and incomplete special tags during serialization.
  fn empty_and_incomplete_special_tags() {
    for source in ["<!---->", "<!>", "<?>", "<!--", "<!-- unfinished"] {
      let ast = parse(source).unwrap();
      assert_eq!(stringify(&ast), source, "{source}");
      assert_eq!(tag(&ast[0]).byte_end, source.len(), "{source}");
    }
  }

  #[test]
  /// Visit parents and children in depth-first entry and exit order.
  fn traversal() {
    use std::cell::RefCell;
    let ast = parse("<b>x<i>y</i></b>").unwrap();
    let events = RefCell::new(Vec::new());
    walk(
      &ast,
      &mut |node, parent, index| {
        events.borrow_mut().push((true, matches!(node, Node::Tag(_)), parent.is_some(), index));
      },
      &mut |node, parent, index| {
        events.borrow_mut().push((false, matches!(node, Node::Tag(_)), parent.is_some(), index));
      },
    );
    assert_eq!(
      events.into_inner(),
      vec![
        (true, true, false, 0),
        (true, false, true, 0),
        (false, false, true, 0),
        (true, true, true, 1),
        (true, false, true, 0),
        (false, false, true, 0),
        (false, true, true, 1),
        (false, true, false, 0),
      ]
    );
  }

  #[test]
  /// Check token output for text, tags, declarations, and comments.
  fn tokenizer_spec_basic_cases() {
    use TokenKind::*;
    for (input, expected) in [
      ("hello", vec![(Literal, "hello")]),
      ("hello<", vec![(Literal, "hello"), (Literal, "<")]),
      ("hello< world", vec![(Literal, "hello"), (Literal, "< world")]),
      ("<div", vec![(OpenTag, "div")]),
      ("<!doctype html>", vec![(OpenTag, "!doctype"), (Whitespace, " "), (AttrValueNq, "html"), (OpenTagEnd, "")]),
      ("<!doctype", vec![(OpenTag, "!doctype")]),
      ("<!doctyp", vec![(OpenTag, "!"), (Literal, "doctyp")]),
      ("<!-- hello world -->", vec![(OpenTag, "!--"), (Literal, " hello world "), (OpenTagEnd, "--")]),
      ("<? hello world ?><!- hello world ->", vec![(OpenTag, ""), (Literal, "? hello world ?"), (OpenTagEnd, ""), (OpenTag, "!"), (Literal, "- hello world -"), (OpenTagEnd, "")]),
      ("</div></ div >", vec![(CloseTag, "div"), (Literal, "</ div >")]),
      ("<!---- - -- ---->", vec![(OpenTag, "!--"), (Literal, "-- "), (Literal, "- "), (Literal, "-- "), (Literal, "-"), (Literal, "-"), (OpenTagEnd, "--")]),
      ("<Test></Test>", vec![(OpenTag, "test"), (OpenTagEnd, ""), (CloseTag, "test")]),
    ] {
      assert_tokens(input, &expected);
    }
  }

  #[test]
  /// Port the upstream tokenizer cases for unusual attribute and slash boundaries.
  fn tokenizer_spec_attributes() {
    use TokenKind::*;
    assert_tokens(
      "<div a1 'b2' \"c3\" 'd4'e5 'f6\"' \"g7'\"></div>",
      &[
        (OpenTag, "div"),
        (Whitespace, " "),
        (AttrValueNq, "a1"),
        (Whitespace, " "),
        (AttrValueSq, "'b2'"),
        (Whitespace, " "),
        (AttrValueDq, "\"c3\""),
        (Whitespace, " "),
        (AttrValueSq, "'d4'"),
        (AttrValueNq, "e5"),
        (Whitespace, " "),
        (AttrValueSq, "'f6\"'"),
        (Whitespace, " "),
        (AttrValueDq, "\"g7'\""),
        (OpenTagEnd, ""),
        (CloseTag, "div"),
      ],
    );
    assert_tokens(
      "<div a b= c=1 d e = f = g 'h'=i \"j\"k=lmn o='pq' r=\"st\"u>M</div>",
      &[
        (OpenTag, "div"),
        (Whitespace, " "),
        (AttrValueNq, "a"),
        (Whitespace, " "),
        (AttrValueNq, "b"),
        (AttrValueEq, "="),
        (Whitespace, " "),
        (AttrValueNq, "c"),
        (AttrValueEq, "="),
        (AttrValueNq, "1"),
        (Whitespace, " "),
        (AttrValueNq, "d"),
        (Whitespace, " "),
        (AttrValueNq, "e"),
        (Whitespace, " "),
        (AttrValueEq, "="),
        (Whitespace, " "),
        (AttrValueNq, "f"),
        (Whitespace, " "),
        (AttrValueEq, "="),
        (Whitespace, " "),
        (AttrValueNq, "g"),
        (Whitespace, " "),
        (AttrValueSq, "'h'"),
        (AttrValueEq, "="),
        (AttrValueNq, "i"),
        (Whitespace, " "),
        (AttrValueDq, "\"j\""),
        (AttrValueNq, "k"),
        (AttrValueEq, "="),
        (AttrValueNq, "lmn"),
        (Whitespace, " "),
        (AttrValueNq, "o"),
        (AttrValueEq, "="),
        (AttrValueSq, "'pq'"),
        (Whitespace, " "),
        (AttrValueNq, "r"),
        (AttrValueEq, "="),
        (AttrValueDq, "\"st\""),
        (AttrValueNq, "u"),
        (OpenTagEnd, ""),
        (Literal, "M"),
        (CloseTag, "div"),
      ],
    );
    assert_tokens(
      "<a1><b2/><c3 /><d4  /   ><e5    f6/><g7     /h8><i9      /j10/><k11//>",
      &[
        (OpenTag, "a1"),
        (OpenTagEnd, ""),
        (OpenTag, "b2"),
        (OpenTagEnd, "/"),
        (OpenTag, "c3"),
        (Whitespace, " "),
        (OpenTagEnd, "/"),
        (OpenTag, "d4"),
        (Whitespace, "  "),
        (AttrValueNq, "/"),
        (Whitespace, "   "),
        (OpenTagEnd, ""),
        (OpenTag, "e5"),
        (Whitespace, "    "),
        (AttrValueNq, "f6"),
        (OpenTagEnd, "/"),
        (OpenTag, "g7"),
        (Whitespace, "     "),
        (AttrValueNq, "/"),
        (AttrValueNq, "h8"),
        (OpenTagEnd, ""),
        (OpenTag, "i9"),
        (Whitespace, "      "),
        (AttrValueNq, "/"),
        (AttrValueNq, "j10"),
        (OpenTagEnd, "/"),
        (OpenTag, "k11"),
        (AttrValueNq, "/"),
        (OpenTagEnd, "/"),
      ],
    );
  }

  #[test]
  /// Check how text modes treat apparent tags inside their content.
  fn tokenizer_spec_text_elements() {
    use TokenKind::*;
    for name in ["title", "textarea", "style", "xmp", "iframe", "noembed", "noframes", "script"] {
      let input = format!("<{name}><span>text</span></{name}>");
      assert_tokens(&input, &[(OpenTag, name), (OpenTagEnd, ""), (Literal, "<span>text"), (Literal, "</span>"), (CloseTag, name)]);
    }
    for (input, name) in [("<script></div></script</script >", "script"), ("<style></div></style</style >", "style")] {
      let unfinished = format!("</{name}");
      let closing = format!("{name} ");
      assert_tokens(input, &[(OpenTag, name), (OpenTagEnd, ""), (Literal, "</div>"), (Literal, &unfinished), (CloseTag, &closing)]);
    }
    assert_tokens("<textarea>\n<span>text</span></textarea>", &[(OpenTag, "textarea"), (OpenTagEnd, ""), (Literal, "<span>text"), (Literal, "</span>"), (CloseTag, "textarea")]);
    assert_tokens("<plaintext><span>text</span></plaintext><p>after</p>", &[(OpenTag, "plaintext"), (OpenTagEnd, ""), (Literal, "<span>text</span></plaintext><p>after</p>")]);
    let noscript = tokenize("<noscript><span>text</span></noscript>");
    assert_eq!(noscript.iter().map(|t| t.kind).collect::<Vec<_>>(), vec![OpenTag, OpenTagEnd, OpenTag, OpenTagEnd, Literal, CloseTag, CloseTag,]);
  }

  #[test]
  /// Check attribute parsing, comment handling, and void elements.
  fn parser_spec_scenarios() {
    let ast = parse("<div a1 b2=c3 d4 = e5 f6='g7' h8=\"i9\" />").unwrap();
    let div = tag(&ast[0]);
    assert!(matches!(div.body, Body::SelfClosing));
    assert_eq!(
      div.attributes.iter().map(|a| (a.name.value.as_str(), a.value.as_ref().map(|v| v.value.as_str()))).collect::<Vec<_>>(),
      vec![("a1", None), ("b2", Some("c3")), ("d4", Some("e5")), ("f6", Some("g7")), ("h8", Some("i9"))]
    );
    let comments = "<!-- normal comment --><!- short comment -><! short-2 comment ><? qm comment ?><![CDATA[ cdata ]]>";
    let ast = parse(comments).unwrap();
    assert_eq!(stringify(&ast), comments);
    assert_eq!(ast.iter().map(|node| tag(node).name.as_str()).collect::<Vec<_>>(), vec!["!--", "!", "!", "", "!"]);
    assert_eq!(stringify(&parse("<!---- - -- ---->").unwrap()), "<!---- - -- ---->");
    assert_eq!(stringify(&parse("<!-- it is comment -->\n-\n").unwrap()), "<!-- it is comment -->\n-\n");
    for name in ["basefont", "bgsound", "command", "frame", "image", "keygen"] {
      let ast = parse(&format!("<{name}>text")).unwrap();
      assert!(matches!(tag(&ast[0]).body, Body::SelfClosing));
      assert!(matches!(&ast[1], Node::Text(text) if text.value == "text"));
    }
  }

  #[test]
  /// Normalize attribute names for consumers while retaining exact source spelling in serialization.
  fn parser_normalizes_attribute_names() {
    let source = "<A HREF='x' DATA-X=Y>body</A>";
    let ast = parse(source).unwrap();
    let anchor = tag(&ast[0]);
    assert_eq!(anchor.name, "a");
    assert_eq!(anchor.raw_name, "A");
    assert_eq!(anchor.attributes.iter().map(|attribute| attribute.name.value.as_str()).collect::<Vec<_>>(), ["href", "data-x"]);
    assert_eq!(&source[anchor.attributes[0].name.byte_start..anchor.attributes[0].name.byte_end], "HREF");
    assert_eq!(stringify(&ast), source);
  }

  #[test]
  /// Check nested tags, source spelling, and exact source ranges.
  fn parser_spec_nested_positions() {
    let source = "<DIV id=\"1\">hello<h1>head</h1><img src=x><div>nested</div></DIV>";
    let ast = parse(source).unwrap();
    let div = tag(&ast[0]);
    assert_eq!((div.byte_start, div.byte_end, div.name.as_str(), div.raw_name.as_str()), (0, source.len(), "div", "DIV"));
    assert_eq!((div.open.byte_start, div.open.byte_end, div.open.value.as_str()), (0, 12, "<DIV id=\"1\">"));
    assert_eq!(div.close.as_ref().map(|close| (close.byte_start, close.byte_end, close.value.as_str())), Some((58, 64, "</DIV>")));
    assert_eq!(div.attributes[0].name.value, "id");
    let nodes = children(div);
    assert_eq!(
      nodes[0],
      Node::Text(Text {
        byte_start: 12,
        byte_end: 17,
        char_start: 12,
        char_end: 17,
        value: "hello".into()
      })
    );
    let heading = tag(&nodes[1]);
    assert_eq!((heading.open.byte_start, heading.open.byte_end), (17, 21));
    assert_eq!(heading.close.as_ref().map(|close| (close.byte_start, close.byte_end)), Some((25, 30)));
    let image = tag(&nodes[2]);
    assert_eq!((image.open.byte_start, image.open.byte_end), (30, 41));
    assert!(matches!(image.body, Body::SelfClosing));
    let nested = tag(&nodes[3]);
    assert_eq!((nested.open.byte_start, nested.open.byte_end), (41, 46));
    assert_eq!(nested.close.as_ref().map(|close| (close.byte_start, close.byte_end)), Some((52, 58)));
    assert_eq!(stringify(&ast), source);
  }

  #[test]
  /// Minimal mode keeps unsupported tags as text while parsing allowed nested tags and byte ranges.
  fn minimal_html_preserves_other_markup() {
    let source = "\u{1f600}<widget title=\"a > b\"><I class='x'>word</I></widget>&amp;";
    let options = ParseOptions { minimal_html: true, ..Default::default() };
    let ast = parse_with_options(source, options).unwrap();
    assert_eq!(ast.len(), 3);
    let Node::Text(before) = &ast[0] else { panic!("expected literal opening tag") };
    assert_eq!(before.value, "\u{1f600}<widget title=\"a > b\">");
    assert_eq!(&source[before.byte_start..before.byte_end], before.value);
    let italic = tag(&ast[1]);
    assert_eq!(italic.name, "i");
    assert_eq!(&source[italic.open.byte_start..italic.open.byte_end], "<I class='x'>");
    let close = italic.close.as_ref().unwrap();
    assert_eq!(&source[close.byte_start..close.byte_end], "</I>");
    let Node::Text(after) = &ast[2] else { panic!("expected literal closing tag") };
    assert_eq!(after.value, "</widget>&amp;");
    assert_eq!(&source[after.byte_start..after.byte_end], after.value);
    assert_eq!(stringify(&ast), source);
    assert!(matches!(parse(source).unwrap()[1], Node::Tag(_)));
  }

  #[test]
  /// Recognize every converter allowlist name case-insensitively without recognizing prefixes.
  fn minimal_html_allowlist() {
    let options = ParseOptions { minimal_html: true, ..Default::default() };
    for name in MINIMAL_MARKUP_TAGS {
      let upper = name.to_ascii_uppercase();
      let source = format!("<{upper}>x</{upper}>");
      let ast = parse_with_options(&source, options).unwrap();
      assert_eq!(tag(&ast[0]).name, *name, "{source}");
      assert_eq!(stringify(&ast), source);
    }
    let source = "<em>x</em><strong>x</strong><input><iframe><i>x</i></iframe>";
    let ast = parse_with_options(source, options).unwrap();
    assert_eq!(stringify(&ast), source);
    assert_eq!(tag(&ast[0]).name, "em");
    assert_eq!(tag(&ast[1]).name, "strong");
    assert!(matches!(&ast[2], Node::Text(text) if text.value == "<input><iframe>"));
    assert_eq!(tag(&ast[3]).name, "i");
    assert!(matches!(&ast[4], Node::Text(text) if text.value == "</iframe>"));
  }

  /// Parse renderer-internal casing tags as minimal markup rather than literal text.
  #[test]
  fn minimal_html_accepts_casing_markers() {
    let source = "<x-case-pending><x-case-protected><x-smallcaps>x</x-smallcaps></x-case-protected><nocase>y</nocase></x-case-pending>";
    let ast = parse_with_options(source, ParseOptions { minimal_html: true }).unwrap();
    let protection = tag(&ast[0]);
    assert_eq!(protection.name, "x-case-pending");
    let nocase = tag(&protection.children()[0]);
    assert_eq!(nocase.name, "x-case-protected");
    assert_eq!(tag(&nocase.children()[0]).name, "x-smallcaps");
    assert_eq!(tag(&protection.children()[1]).name, "nocase");
    assert_eq!(stringify(&ast), source);
    let literal = "<case-protection><smallcaps>x</smallcaps></case-protection>";
    let ast = parse_with_options(literal, ParseOptions { minimal_html: true }).unwrap();
    assert!(matches!(&ast[..], [Node::Text(text)] if text.value == literal));
  }

  #[test]
  /// Preserve declarations and quoted unsupported tags, and recover before later allowed tags.
  fn minimal_html_literal_boundaries() {
    let options = ParseOptions { minimal_html: true, ..Default::default() };
    for source in [
      "<!DOCTYPE html><!-- <i>comment</i> --><x title=\"<b>quoted</b>\">text</x>",
      "before <broken <i>valid</i> after",
      "before <broken attr=\"unfinished <i>valid</i> after",
      "<i<sup>x</sup>",
      "<i>x</i extra>",
      "unfinished <unknown",
    ] {
      let ast = parse_with_options(source, options).unwrap();
      assert_eq!(stringify(&ast), source, "{source}");
    }
    let ast = parse_with_options("before <broken <i>valid</i>", options).unwrap();
    assert!(matches!(&ast[0], Node::Text(text) if text.value == "before <broken "));
    assert_eq!(tag(&ast[1]).name, "i");
    let tokens = tokenize_with_options("<strong>x</strong><b>y</b>", options);
    assert_eq!(tokens[0].kind, TokenKind::OpenTag);
    assert_eq!(tokens[0].value, "strong");
    assert_eq!(tokens[1].kind, TokenKind::OpenTagEnd);
  }

  #[test]
  /// Preserve quote handling and source coordinates when recovering unsupported markup.
  fn tag_boundary_coordinates_and_recovery() {
    let source = "<x title='\u{00e9}>z'<i>tail";
    let bytes = || source.bytes().enumerate().skip(1).map(|(index, byte)| (index, char::from(byte)));
    let chars = || source.chars().enumerate().skip(1);
    assert!(matches!(tag_boundary(bytes()), TagBoundary::Nested(index) if index == source.find("<i>").unwrap()));
    assert!(matches!(tag_boundary(chars()), TagBoundary::Nested(index) if index == source[..source.find("<i>").unwrap()].chars().count()));
    let source = "<x title='\u{00e9} <i>";
    let bytes = source.bytes().enumerate().skip(1).map(|(index, byte)| (index, char::from(byte)));
    assert!(matches!(tag_boundary(bytes), TagBoundary::Unterminated(Some(index)) if index == source.find("<i>").unwrap()));
  }

  #[test]
  /// Keep script raw text intact and parse allowed tags inside unsupported wrappers.
  fn minimal_html_raw_text_and_nesting() {
    let options = ParseOptions { minimal_html: true, ..Default::default() };
    let source = "<b><widget>word<i>inside</i></widget><script><strong>x</strong></script></b>";
    let ast = parse_with_options(source, options).unwrap();
    let nodes = children(tag(&ast[0]));
    assert!(matches!(&nodes[0], Node::Text(text) if text.value == "<widget>word"));
    assert_eq!(tag(&nodes[1]).name, "i");
    assert!(matches!(&nodes[2], Node::Text(text) if text.value == "</widget>"));
    assert!(matches!(&children(tag(&nodes[3]))[0], Node::Text(text) if text.value == "<strong>x</strong>"));
    assert_eq!(stringify(&ast), source);
  }
}
