//! Parse field fragments into a source-spanned TeX AST, then render them according to field mode.
//! Parsing owns groups, environments, control sequence arguments, and literal control sequence boundaries. Rendering
//! owns Unicode conversion, supported markup, and unsupported-control sequence policy. Title casing runs
//! afterward, using temporary root-group markers to restore author-supplied case protection.

use crate::tokenizer::{TitleToken, TokenKind, TokenSubtype, hyphenated_run, is_case_whitespace, tokenize_title, token_text};
use regex::Regex;
use std::{
  collections::{HashMap, HashSet},
  sync::LazyLock,
};

/// Locate the literal contents of `\verb` or `\path` starting at a backslash.
///
/// The character immediately after the name must be non-alphanumeric. It closes its own
/// literal, except that braces nest in `\path{...}` and a backslash protects the following
/// character from affecting that nesting. For other delimiters, the first closing delimiter wins;
/// backslashes do not escape delimiters, and `*` is a delimiter.
/// The returned character-index range excludes both delimiters; `range.end + 1` is the
/// first character after the control sequence. Missing delimiters return `None` without consuming input.
///
/// Both BibTeX value scanning and TeX AST construction use this rule so literal braces,
/// quotes, dollars, and comments cannot be interpreted before the TeX parser sees them.
pub(crate) fn verbatim_range(chars: &[char], start: usize) -> Option<std::ops::Range<usize>> {
  let source = chars.get(start..)?;
  let path = source.starts_with(&['\\', 'p', 'a', 't', 'h']);
  if !path && !source.starts_with(&['\\', 'v', 'e', 'r', 'b']) {
    return None;
  }
  let delimiter_position = start + 5;
  let delimiter = *chars.get(delimiter_position)?;
  if delimiter.is_alphanumeric() {
    return None;
  }
  let content_start = delimiter_position + 1;
  let content_end = if path && delimiter == '{' {
    let mut depth = 1usize;
    let mut position = content_start;
    while let Some(character) = chars.get(position) {
      match character {
        '{' => depth += 1,
        '}' => {
          depth -= 1;
          if depth == 0 {
            break;
          }
        }
        '\\' => position += 1,
        _ => {}
      }
      position += 1;
    }
    (depth == 0).then_some(position)?
  }
  else {
    content_start + chars[content_start..].iter().position(|character| *character == delimiter)?
  };
  Some(content_start..content_end)
}

/// A source position with a UTF-16 offset and 1-based line and column coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SourcePosition {
  /// UTF-16 code-unit offset from the beginning of the source.
  pub(crate) offset: usize,
  /// 1-based source line.
  pub(crate) line: usize,
  /// 1-based UTF-16 column within the source line.
  pub(crate) column: usize,
}

/// The half-open source range occupied by a TeX AST node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SourceSpan {
  /// Inclusive start position.
  pub(crate) start: SourcePosition,
  /// Exclusive end position.
  pub(crate) end: SourcePosition,
}

/// A TeX parse result whose span covers the complete source fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ast {
  /// Top-level source nodes in input order.
  pub(crate) content: Vec<Node>,
  /// Full source range, including whitespace and comments.
  pub(crate) span: SourceSpan,
}

/// A structural node in the TeX fragment parser's syntax tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Node {
  /// Ordinary source characters kept together until a syntax boundary.
  String(String, SourceSpan),
  /// A run of inter-token spacing, preserving separators that are not syntax.
  Whitespace(String, SourceSpan),
  /// A paragraph break or blank-line separator between TeX segments.
  Parbreak(SourceSpan),
  /// A TeX comment and its parser metadata; its span may include leading space or one line ending.
  Comment {
    /// Text after `%`, excluding the line ending.
    content: String,
    /// Source range, possibly including leading whitespace or one line ending.
    span: SourceSpan,
    /// Whether the comment follows content on the same line.
    sameline: bool,
    /// Whether horizontal whitespace precedes `%` on the same line.
    leading_whitespace: bool,
    /// Whether a separate paragraph-break node follows the comment.
    suffix_parbreak: bool,
  },
  /// A braced group whose delimiters are retained until rendering.
  Group(Vec<Node>, SourceSpan),
  /// A custom control sequence replacement visited as an argument subtree, not as field-root nodes.
  Expansion(Vec<Node>, SourceSpan),
  /// A math fragment whose control sequences use math-mode mappings and arity rules.
  InlineMath(Vec<Node>, SourceSpan),
  /// A matched environment's name and recursively parsed body.
  Environment { name: String, content: Vec<Node>, span: SourceSpan },
  /// Literal contents delimited by the TeX `\verb` or `\path` control sequence.
  Verb(String, SourceSpan),
  /// A control word or control symbol with its name, arguments, and source span.
  ///
  /// Math script prefixes also use this node, under synthetic names `math_` and `math^`.
  ControlSequence { name: String, arguments: Vec<Vec<Node>>, span: SourceSpan },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MathDelimiter {
  Dollar,
  Parenthesis,
  Bracket,
}

#[path = "../shared/tex_mapping_key.rs"]
mod tex_mapping_key;

include!("../shared/unicode_mapping.rs");
const UNICODE_TABLES_COMPRESSED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/unicode_tables.deflate"));
static DECODED_UNICODE_MAPPINGS: LazyLock<HashMap<String, UnicodeMapping>> = LazyLock::new(decode_unicode_mappings);

/// Recursive-descent parser state for one TeX fragment.
struct Parser {
  chars: Vec<char>,
  positions: Vec<SourcePosition>,
  position: usize,
  /// Active environment names; inner parsers return parent terminators without consuming them.
  environment_ends: Vec<String>,
  control_sequence_definitions: HashMap<String, Vec<Node>>,
}

impl Parser {
  /// Create a character-indexed parser over a field value.
  fn new(source: &str) -> Self {
    Self::new_with_control_sequence_definitions(source, HashMap::new())
  }

  /// Initialize a scalar-indexed parser with reusable control sequences and UTF-16 source-boundary metadata.
  /// Offsets start at zero; lines and columns start at one, and columns count UTF-16 code units.
  fn new_with_control_sequence_definitions(source: &str, control_sequence_definitions: HashMap<String, Vec<Node>>) -> Self {
    let chars: Vec<char> = source.chars().collect();
    let mut positions = Vec::with_capacity(chars.len() + 1);
    let (mut offset, mut line, mut column) = (0, 1, 1);
    positions.push(SourcePosition { offset, line, column });
    // map position for each character in the source string
    for ch in &chars {
      offset += ch.len_utf16();
      if *ch == '\n' {
        line += 1;
        column = 1;
      }
      else {
        column += ch.len_utf16();
      }
      positions.push(SourcePosition { offset, line, column });
    }
    Self {
      chars,
      positions,
      position: 0,
      environment_ends: Vec::new(),
      control_sequence_definitions,
    }
  }

  /// Convert character-indexed parser bounds into a UTF-16 source range.
  fn span(&self, start: usize, end: usize) -> SourceSpan {
    SourceSpan { start: self.positions[start], end: self.positions[end] }
  }

  /// Translate a UTF-16 source offset back to the parser's character index.
  /// Panics if the offset is not one of the recorded scalar boundaries.
  fn char_index(&self, offset: usize) -> usize {
    self.positions.binary_search_by_key(&offset, |position| position.offset).expect("source positions are recorded at every character boundary")
  }

  /// Return a node's span when comment metadata needs to inspect its predecessor.
  fn node_span(&self, node: &Node) -> SourceSpan {
    match node {
      Node::String(_, span) | Node::Whitespace(_, span) | Node::Parbreak(span) | Node::Group(_, span) | Node::Expansion(_, span) | Node::InlineMath(_, span) | Node::Verb(_, span) => *span,
      Node::Comment { span, .. } | Node::Environment { span, .. } | Node::ControlSequence { span, .. } => *span,
    }
  }

  /// Parse nodes until EOF or a terminator owned by this recursive context is reached.
  /// Group and math closes consume their delimiters; environment recovery can hand an outer
  /// terminator back to its owner. The boolean reports a matched close, not merely EOF.
  fn sequence(&mut self, grouped: bool, math: Option<MathDelimiter>, environment_end: Option<&str>) -> (Vec<Node>, bool) {
    let mut nodes = Vec::new();
    let mut text = String::new();
    let mut text_start = None;
    let mut closed = false;
    while self.position < self.chars.len() {
      match self.chars[self.position] {
        // A closing brace ends only a nested sequence; at top level it remains text.
        '}' if grouped => {
          self.flush_text(&mut nodes, &mut text, &mut text_start);
          self.position += 1;
          closed = true;
          break;
        }
        '$' if math == Some(MathDelimiter::Dollar) => {
          self.flush_text(&mut nodes, &mut text, &mut text_start);
          self.position += 1;
          closed = true;
          break;
        }
        '$' if math.is_none() => {
          self.flush_text(&mut nodes, &mut text, &mut text_start);
          let start = self.position;
          self.position += 1;
          let (content, _) = self.sequence(false, Some(MathDelimiter::Dollar), environment_end);
          nodes.push(Node::InlineMath(content, self.span(start, self.position)));
        }
        '\\' if math == Some(MathDelimiter::Parenthesis) && self.chars.get(self.position + 1) == Some(&')') => {
          self.flush_text(&mut nodes, &mut text, &mut text_start);
          self.position += 2;
          closed = true;
          break;
        }
        '\\' if math == Some(MathDelimiter::Bracket) && self.chars.get(self.position + 1) == Some(&']') => {
          self.flush_text(&mut nodes, &mut text, &mut text_start);
          self.position += 2;
          closed = true;
          break;
        }
        '\\' if math.is_none() && self.chars.get(self.position + 1) == Some(&'(') => {
          self.flush_text(&mut nodes, &mut text, &mut text_start);
          let start = self.position;
          self.position += 2;
          let (content, _) = self.sequence(false, Some(MathDelimiter::Parenthesis), environment_end);
          nodes.push(Node::InlineMath(content, self.span(start, self.position)));
        }
        '\\' if math.is_none() && self.chars.get(self.position + 1) == Some(&'[') => {
          self.flush_text(&mut nodes, &mut text, &mut text_start);
          let start = self.position;
          self.position += 2;
          let (content, _) = self.sequence(false, Some(MathDelimiter::Bracket), environment_end);
          nodes.push(Node::InlineMath(content, self.span(start, self.position)));
        }
        '_' | '^' if math.is_some() => {
          self.flush_text(&mut nodes, &mut text, &mut text_start);
          let start = self.position;
          let name = if self.chars[self.position] == '_' { "math_" } else { "math^" };
          self.position += 1;
          self.skip_argument_space();
          let arguments = if self.position < self.chars.len() { vec![self.argument(math, environment_end)] } else { Vec::new() };
          nodes.push(Node::ControlSequence {
            name: name.to_string(),
            arguments,
            span: self.span(start, self.position.min(start + 1)),
          });
        }
        '{' => {
          // Retain group structure so rendering and later case-protection passes can inspect it.
          self.flush_text(&mut nodes, &mut text, &mut text_start);
          let start = self.position;
          self.position += 1;
          let (content, matched) = self.sequence(true, math, environment_end);
          if matched {
            nodes.push(Node::Group(content, self.span(start, self.position)));
          }
          else {
            // A missing close must not hide the opener or discard the content parsed so far.
            nodes.push(Node::String("{".to_string(), self.span(start, start + 1)));
            nodes.extend(content);
          }
        }
        '\\' => {
          // A backslash introduces a control sequence name, then parsing attaches its arguments.
          self.flush_text(&mut nodes, &mut text, &mut text_start);
          let start = self.position;
          match self.parse_control_sequence(math, environment_end) {
            Node::Expansion(children, _) if children.is_empty() => {}
            Node::ControlSequence { name, arguments, span } if name == "begin" => {
              let environment = arguments.first().map(|argument| serialize_argument(argument)).unwrap_or_default().trim().to_string();
              if environment.is_empty() {
                nodes.push(Node::ControlSequence { name, arguments, span });
              }
              else {
                // A nested parser may return a parent's end token for its owner to consume.
                self.environment_ends.push(environment.clone());
                let (content, matched) = self.sequence(false, math, Some(&environment));
                self.environment_ends.pop();
                if matched {
                  nodes.push(Node::Environment {
                    name: environment,
                    content,
                    span: self.span(start, self.position),
                  });
                }
                else {
                  // An unclosed environment falls back to its opening control sequence and body,
                  // rather than inventing a closing delimiter or losing source content.
                  nodes.push(Node::ControlSequence { name, arguments, span });
                  nodes.extend(content);
                }
              }
            }
            Node::ControlSequence { name, arguments, span: _ } if name == "end" && environment_end.is_some_and(|expected| arguments.first().is_some_and(|argument| serialize_argument(argument).trim() == expected)) => {
              // This end control sequence was consumed by parse_control_sequence; only its owning sequence closes.
              return (nodes, true);
            }
            Node::ControlSequence { name, arguments, .. }
              if name == "end"
                && arguments.first().is_some_and(|argument| {
                  let end_name = serialize_argument(argument).trim().to_string();
                  self.environment_ends.iter().rev().skip(1).any(|parent| parent == &end_name)
                }) =>
            {
              // Leave a parent terminator untouched so its enclosing sequence can close.
              self.position = start;
              return (nodes, false);
            }
            Node::ControlSequence { name, .. } if name == "ifdefined" => {
              // Conditional execution is unsupported; skip both branches as one nested block.
              self.skip_ifdefined();
            }
            Node::ControlSequence { name, .. } if name == "else" || name == "fi" => {}
            Node::ControlSequence { name, arguments, span } if name == "newcommand" || name == "ProvideTextCommandDefault" => {
              if !self.register_control_sequence(&arguments) {
                // Keep malformed definitions visible to the renderer's unsupported policy.
                nodes.push(Node::ControlSequence { name, arguments, span });
              }
            }
            Node::ControlSequence { name, arguments, span } if self.control_sequence_definitions.contains_key(&name) => {
              nodes.push(Node::Expansion(self.expand_control_sequence(&name, 0, &arguments, span), span));
            }
            control_sequence_node => nodes.push(control_sequence_node),
          }
        }
        '%' => {
          // Keep comments as distinct AST nodes so later visitors can ignore them without
          // collapsing adjacent text and whitespace boundaries together.
          self.flush_text(&mut nodes, &mut text, &mut text_start);
          let marker = self.position;
          let line = self.positions[marker].line;
          let mut comment_start = marker;
          let mut leading_whitespace = false;
          let mut sameline = nodes.last().is_some_and(|node| !matches!(node, Node::Parbreak(_)) && self.node_span(node).end.line == line);
          if let Some(Node::Whitespace(content, span)) = nodes.last() {
            let whitespace_has_line_break = content.contains(['\n', '\r']);
            comment_start = self.char_index(span.start.offset);
            leading_whitespace = !whitespace_has_line_break;
            sameline &= !whitespace_has_line_break;
            nodes.pop();
          }
          let content_start = self.position + 1;
          while self.position < self.chars.len() && self.chars[self.position] != '\n' && self.chars[self.position] != '\r' {
            self.position += 1;
          }
          let comment = self.chars[content_start..self.position].iter().collect();
          let content_end = self.position;
          let mut line_breaks = 0;
          let mut line_ending_end = content_end;
          let mut lookahead = content_end;
          while lookahead < self.chars.len() {
            match self.chars[lookahead] {
              '\n' => {
                line_breaks += 1;
                lookahead += 1;
                line_ending_end = lookahead;
              }
              '\r' => {
                line_breaks += 1;
                lookahead += 1;
                if self.chars.get(lookahead) == Some(&'\n') {
                  lookahead += 1;
                }
                line_ending_end = lookahead;
              }
              _ => break,
            }
            while lookahead < self.chars.len() && !matches!(self.chars[lookahead], '\n' | '\r') && self.chars[lookahead].is_whitespace() {
              lookahead += 1;
            }
          }
          let suffix_parbreak = line_breaks > 1;
          if line_breaks > 0 {
            self.position = lookahead;
          }
          nodes.push(Node::Comment {
            content: comment,
            span: self.span(comment_start, if line_breaks == 0 || suffix_parbreak { content_end } else { lookahead }),
            sameline,
            leading_whitespace,
            suffix_parbreak,
          });
          if suffix_parbreak {
            nodes.push(Node::Parbreak(self.span(content_end, line_ending_end)));
          }
        }
        // Keep non-ASCII spacing characters as text so rendering preserves their width.
        ch if ch.is_ascii_whitespace() && !matches!(ch, '\n' | '\r') => {
          self.flush_text(&mut nodes, &mut text, &mut text_start);
          let start = self.position;
          let mut whitespace = String::new();
          while self.position < self.chars.len() && self.chars[self.position].is_ascii_whitespace() && !matches!(self.chars[self.position], '\n' | '\r') {
            whitespace.push(self.chars[self.position]);
            self.position += 1;
          }
          Self::push_whitespace(&mut nodes, whitespace, self.span(start, self.position));
        }
        '\n' | '\r' => {
          self.flush_text(&mut nodes, &mut text, &mut text_start);
          let start = self.position;
          let mut line_breaks = 0;
          while self.position < self.chars.len() {
            match self.chars[self.position] {
              '\n' => {
                line_breaks += 1;
                self.position += 1;
              }
              '\r' => {
                line_breaks += 1;
                self.position += 1;
                if self.chars.get(self.position) == Some(&'\n') {
                  // Count CR and LF separately, so a CRLF pair forms a paragraph break.
                  line_breaks += 1;
                  self.position += 1;
                }
              }
              _ => break,
            }
            while self.position < self.chars.len() && !matches!(self.chars[self.position], '\n' | '\r') && self.chars[self.position].is_whitespace() {
              self.position += 1;
            }
          }
          if line_breaks > 1 {
            let mut parbreak_start = start;
            if let Some(Node::Whitespace(_, span)) = nodes.last()
              && span.end.offset == self.positions[start].offset
            {
              parbreak_start = self.char_index(span.start.offset);
              nodes.pop();
            }
            nodes.push(Node::Parbreak(self.span(parbreak_start, self.position)));
          }
          else {
            Self::push_whitespace(&mut nodes, self.chars[start..self.position].iter().collect(), self.span(start, self.position));
          }
        }
        ch => {
          if text.is_empty() {
            text_start = Some(self.position);
          }
          text.push(ch);
          self.position += 1;
        }
      }
    }
    self.flush_text(&mut nodes, &mut text, &mut text_start);
    (nodes, closed)
  }

  /// Move buffered literal text into the syntax tree before a structural node.
  fn flush_text(&self, nodes: &mut Vec<Node>, text: &mut String, start: &mut Option<usize>) {
    if !text.is_empty() {
      let start = start.take().unwrap_or(self.position);
      nodes.push(Node::String(std::mem::take(text), self.span(start, self.position)));
    }
  }

  /// Merge adjacent whitespace only when source spans touch; gaps must retain distinct nodes.
  fn push_whitespace(nodes: &mut Vec<Node>, content: String, span: SourceSpan) {
    if let Some(Node::Whitespace(previous, previous_span)) = nodes.last_mut() && previous_span.end.offset == span.start.offset {
      previous.push_str(&content);
      previous_span.end = span.end;
    }
    else {
      nodes.push(Node::Whitespace(content, span));
    }
  }

  /// Parse a control sequence name and consume its arguments, handling aliases and custom definitions.
  ///
  /// Unlisted custom control sequences do not consume following groups. Zero-argument control words
  /// discard one trailing delimiter whitespace node, while math-mode `_` and `^` take one
  /// argument. `\a` is a `tabbing` control word which requires an immediately adjacent accent character; a bare
  /// `\a` is probably an accidental use of \a outside `tabbing` so we just discard it. `url` and `href` replace
  /// their first parsed argument with its raw printed text.
  fn parse_control_sequence(&mut self, math: Option<MathDelimiter>, environment_end: Option<&str>) -> Node {
    let control_sequence_start = self.position;
    self.position += 1;
    if self.position == self.chars.len() {
      // Preserve a final unmatched backslash rather than dropping source text.
      return Node::String("\\".to_string(), self.span(control_sequence_start, self.position));
    }

    let start = self.position;
    // Control words consume a run of letters; control symbols consume one nonletter.
    let control_word = self.chars[self.position].is_alphabetic();
    if control_word {
      while self.position < self.chars.len() && self.chars[self.position].is_alphabetic() {
        self.position += 1;
      }
    }
    else {
      self.position += 1;
    }
    let mut name: String = self.chars[start..self.position].iter().collect();
    if name == "a" {
      // see tabbing explanation above
      match self.chars.get(self.position).copied() {
        Some(accent @ ('=' | '\'' | '`')) => {
          self.position += 1;
          name = accent.to_string();
        }
        _ => return Node::Expansion(Vec::new(), self.span(control_sequence_start, self.position)),
      }
    }
    let control_sequence_span = self.span(control_sequence_start, self.position);
    // Literal control sequences bypass arity lookup and recursive argument parsing entirely.
    if matches!(name.as_str(), "verb" | "path") {
      return self.verbatim(control_sequence_start);
    }

    let mut arguments = Vec::new();
    if matches!(name.as_str(), "newcommand" | "ProvideTextCommandDefault") {
      // Definition arity/default brackets are syntax; the visitor stores the replacement body.
      self.skip_argument_space();
      arguments.push(self.argument(math, environment_end));
      self.skip_argument_space();
      if self.skip_optional_bracket_argument() {
        self.skip_argument_space();
        self.skip_optional_bracket_argument();
      }
      self.skip_argument_space();
      if self.position < self.chars.len() && self.chars[self.position] != '}' {
        arguments.push(self.argument(math, environment_end));
      }
      return Node::ControlSequence { name, arguments, span: control_sequence_span };
    }

    let arity = narguments(&name, math.is_some());
    for _ in 0..arity {
      // Whitespace separates the control sequence name from either a group or one unbraced token.
      self.skip_argument_space();
      if self.position == self.chars.len() || self.chars[self.position] == '}' {
        break;
      }
      arguments.push(self.argument(math, environment_end));
    }
    if matches!(name.as_str(), "url" | "href")
      && let Some(argument) = arguments.first()
    {
      // Serialize the destination as source text so embedded control sequences remain literal.
      let nodes = match argument.as_slice() {
        [Node::Group(children, _)] => children.as_slice(),
        _ => argument.as_slice(),
      };
      let span = nodes.first().map(|node| self.node_span(node)).unwrap_or(control_sequence_span);
      arguments[0] = vec![Node::String(serialize_print_raw_nodes(nodes), span)];
    }
    if control_word && arity == 0 && self.position < self.chars.len() && self.chars[self.position].is_ascii_whitespace() {
      // The delimiter after a zero-argument control word is syntax, not rendered text.
      self.skip_argument_space();
    }
    Node::ControlSequence { name, arguments, span: control_sequence_span }
  }

  /// Consume one optional square-bracket argument, respecting braces and escaped delimiters.
  ///
  /// `\newcommand` arity and default arguments are syntax around the replacement body. Skip those
  /// bracketed sections so they are not included in rendered field text.
  fn skip_optional_bracket_argument(&mut self) -> bool {
    if self.chars.get(self.position) != Some(&'[') {
      return false;
    }
    self.position += 1;
    let (mut depth, mut escaped) = (0usize, false);
    while self.position < self.chars.len() {
      let character = self.chars[self.position];
      self.position += 1;
      if escaped {
        escaped = false;
        continue;
      }
      match character {
        '\\' => escaped = true,
        '{' => depth += 1,
        '}' => depth = depth.saturating_sub(1),
        ']' if depth == 0 => return true,
        _ => {}
      }
    }
    false
  }

  /// Skip horizontal space or one line ending and its indentation before a control sequence argument.
  /// A second consecutive line ending is left in place as paragraph structure.
  fn skip_argument_space(&mut self) {
    if self.position >= self.chars.len() {
      return;
    }
    if matches!(self.chars[self.position], ' ' | '\t') {
      while self.position < self.chars.len() && matches!(self.chars[self.position], ' ' | '\t') {
        self.position += 1;
      }
      return;
    }
    if !matches!(self.chars[self.position], '\n' | '\r') {
      return;
    }

    let start = self.position;
    if self.chars[self.position] == '\r' {
      self.position += 1;
      if self.chars.get(self.position) == Some(&'\n') {
        self.position += 1;
      }
    }
    else {
      self.position += 1;
    }
    while self.position < self.chars.len() && matches!(self.chars[self.position], ' ' | '\t') {
      self.position += 1;
    }
    if self.chars.get(self.position) == Some(&'\n') || self.chars.get(self.position) == Some(&'\r') {
      // Rewind the first line ending too, so argument parsing cannot swallow a paragraph boundary.
      self.position = start;
    }
  }

  /// Parse a braced control sequence argument, nested control sequence, or single-token argument.
  ///
  /// Braced arguments remain `Group` nodes so rendering can preserve their structure and use
  /// root groups for title case protection. Malformed groups retain a literal opening brace
  /// followed by the content parsed so far; ignored empty control sequences contribute no argument node.
  fn argument(&mut self, math: Option<MathDelimiter>, environment_end: Option<&str>) -> Vec<Node> {
    // Keep balanced braces as a Group; the source delimiters are structural, not field text.
    if self.chars[self.position] == '{' {
      let start = self.position;
      self.position += 1;
      let (mut content, matched) = self.sequence(true, math, environment_end);
      if !matched {
        content.insert(0, Node::String("{".to_string(), self.span(start, start + 1)));
        content
      }
      else {
        vec![Node::Group(content, self.span(start, self.position))]
      }
    // An unbraced argument may itself be a control sequence; otherwise it consumes one character.
    }
    else if self.chars[self.position] == '\\' {
      let node = self.parse_control_sequence(math, environment_end);
      if matches!(&node, Node::Expansion(children, _) if children.is_empty()) { Vec::new() } else { vec![node] }
    }
    else {
      let start = self.position;
      let ch = self.chars[self.position];
      self.position += 1;
      vec![Node::String(ch.to_string(), self.span(start, self.position))]
    }
  }

  /// Parse a delimited literal token and retain its source range including delimiters.
  /// Matched control sequences share the BibTeX scanner's delimiter rules. If that lookup fails,
  /// retain the permissive TeX-only fallback: consume through the delimiter or EOF.
  fn verbatim(&mut self, start: usize) -> Node {
    if let Some(range) = verbatim_range(&self.chars, start) {
      let contents = self.chars[range.clone()].iter().collect();
      self.position = range.end + 1;
      return Node::Verb(contents, self.span(start, self.position));
    }
    let Some(delimiter) = self.chars.get(self.position).copied() else {
      return Node::Verb(String::new(), self.span(start, self.position));
    };
    self.position += 1;
    let content_start = self.position;
    while self.position < self.chars.len() && self.chars[self.position] != delimiter {
      self.position += 1;
    }
    let contents = self.chars[content_start..self.position].iter().collect();
    if self.position < self.chars.len() {
      self.position += 1;
    }
    Node::Verb(contents, self.span(start, self.position))
  }

  /// Store the replacement body parsed after custom-control sequence declaration syntax.
  ///
  /// The first argument must name a control sequence, and the second argument supplies its replacement
  /// body. Arity and default-value brackets have already been removed by argument parsing.
  fn register_control_sequence(&mut self, arguments: &[Vec<Node>]) -> bool {
    // Accept a single control sequence node, optionally enclosed in one group, as the definition name.
    let name_node = arguments.first().and_then(|argument| match argument.as_slice() {
      [Node::Group(children, _)] => children.first(),
      [node] => Some(node),
      _ => None,
    });
    let Some(Node::ControlSequence { name, .. }) = name_node else {
      return false;
    };

    let Some(replacement) = arguments.get(1).cloned() else {
      return false;
    };

    let name = name.clone();
    self.control_sequence_definitions.insert(name, replacement);
    true
  }

  /// Expand nested custom control sequences with a recursion limit for self-referential definitions.
  ///
  /// Invocation arguments and `#1`-style placeholders are not substituted; the stored body is
  /// expanded recursively as written.
  fn expand_control_sequence(&self, name: &str, depth: usize, arguments: &[Vec<Node>], span: SourceSpan) -> Vec<Node> {
    if depth >= 32 {
      // Preserve the recursive call instead of overflowing on a self-referential definition.
      return vec![Node::ControlSequence {
        name: name.to_string(),
        arguments: arguments.to_vec(),
        span,
      }];
    }
    let _ = arguments;
    self.control_sequence_definitions.get(name).map(|body| self.expand_nodes(body, depth + 1)).unwrap_or_default()
  }

  /// Recursively expand custom control sequences in a stored replacement body.
  fn expand_nodes(&self, nodes: &[Node], depth: usize) -> Vec<Node> {
    nodes
      .iter()
      .flat_map(|node| match node {
        // Expand only names that were registered; built-ins remain for the renderer.
        Node::ControlSequence { name, arguments, span } if self.control_sequence_definitions.contains_key(name) => self.expand_control_sequence(name, depth, arguments, *span),
        Node::Group(children, span) => {
          vec![Node::Group(self.expand_nodes(children, depth), *span)]
        }
        Node::InlineMath(children, span) => {
          vec![Node::InlineMath(self.expand_nodes(children, depth), *span)]
        }
        Node::Environment { name, content, span } => vec![Node::Environment {
          name: name.clone(),
          content: self.expand_nodes(content, depth),
          span: *span,
        }],
        other => vec![other.clone()],
      })
      .collect()
  }

  /// Discard a nested `ifdefined` block through its matching `fi`, including both branches.
  fn skip_ifdefined(&mut self) {
    let mut depth = 1usize;
    while self.position < self.chars.len() {
      if self.chars[self.position] == '%' {
        // Conditional markers inside TeX comments are inert.
        while self.position < self.chars.len() && self.chars[self.position] != '\n' {
          self.position += 1;
        }
        continue;
      }
      if self.chars[self.position] != '\\' {
        // Ignore ordinary body characters until another control sequence name begins.
        self.position += 1;
        continue;
      }

      self.position += 1;
      let start = self.position;
      while self.position < self.chars.len() && self.chars[self.position].is_alphabetic() {
        self.position += 1;
      }
      let control_sequence_name: String = self.chars[start..self.position].iter().collect();
      match control_sequence_name.as_str() {
        "ifdefined" => depth += 1,
        "fi" => {
          depth -= 1;
          if depth == 0 {
            // Discard both conditional branches when the matching terminator is found.
            return;
          }
        }
        _ => {}
      }
      if start == self.position && self.position < self.chars.len() {
        self.position += 1;
      }
    }
  }
}

/// Return the argument arity for markup control sequences and combining control sequences.
fn narguments(name: &str, in_math: bool) -> usize {
  // Accent arity comes from the generated combining table rather than a second accent list.
  if unicode_mapping(&format!("\\{name}")).is_some_and(|mapping| mapping.combining.is_some()) {
    return 1;
  }
  // Underscore and caret take arguments only while parsing math.
  match name {
    "frac" | "href" => 2,
    "discretionary" => 3,
    "advance" | "allcaps" | "bar" | "begin" | "bibcyr" | "bibstring" | "chsf" | "cite" | "citeauthor" | "cyrchar" | "ding" | "ElsevierGlyph" | "emph" | "end" | "enquote" | "hbox" | "hskip" | "hspace" | "ht" | "mbox" | "mkbibbold" | "mkbibemph" | "mkbibitalic" | "mkbibquote" | "noopsort"
    | "ocirc" | "overline" | "rlap" | "sb" | "section" | "sp" | "subsection" | "subsubsection" | "subsubsubsection" | "symbol" | "t" | "textbf" | "mathbf" | "textcite" | "textit" | "mathit" | "textrm" | "mathrm" | "textsc" | "mathsc" | "textsf" | "mathsf" | "textsl" | "mathsl" | "texttt"
    | "mathtt" | "textup" | "url" | "vphantom" | "vspace" | "wd" | "textsubscript" | "textsuperscript" => 1,
    "_" | "^" if in_math => 1,
    // Unlisted control sequences stay intact and do not consume following groups as arguments.
    _ => 0,
  }
}

/// Build a TeX syntax tree from a field fragment without loading or parsing Unicode JSON at runtime.
pub(crate) fn parse(source: &str) -> Ast {
  let mut parser = Parser::new(source);
  let span = parser.span(0, parser.chars.len());
  let (content, _) = parser.sequence(false, None, None);
  Ast { content, span }
}

/// Print parsed TeX nodes, reducing layout whitespace and paragraph breaks to single spaces.
pub(crate) fn print_raw(source: &str) -> String {
  serialize_print_raw_nodes(&parse(source).content)
}

/// Shared renderer configuration and accumulated results for one library normalization.
///
/// The renderer carries URL and unsupported-control sequence policies, shares control sequence definitions across
/// values, deduplicates diagnostics across fields, and applies its configured case policy wherever
/// the field context enables title protection.
#[derive(Default)]
pub(crate) struct LibraryRenderer {
  /// First error for each unsupported construct, in the order it was encountered.
  pub(crate) errors: Vec<super::ParseError>,
  /// Stable kind/name identifiers used to suppress duplicate control sequence and environment errors.
  unhandled: HashSet<String>,
  /// Output policy for unsupported nodes.
  pub(crate) unsupported: Option<super::UnsupportedHandler>,
  /// Whether URL control sequences return case-protected destinations instead of links.
  pub(crate) plain_urls: bool,
  /// Configured policy for title content; recursive visits never modify it.
  case_protection: CaseProtection,
  /// Control sequence definitions shared across preambles, strings, and fields in one library parse.
  control_sequence_definitions: HashMap<String, Vec<Node>>,
}

impl LibraryRenderer {
  /// Create a library-scoped renderer with its output and case-protection policies.
  pub(crate) fn new(unsupported: Option<super::UnsupportedHandler>, plain_urls: bool, case_protection: CaseProtection) -> Self {
    Self {
      unsupported,
      plain_urls,
      case_protection,
      ..Self::default()
    }
  }

  /// Parse and render one field using the renderer's configured case-protection policy.
  pub(crate) fn render(&mut self, source: &str, context: RenderContext) -> String {
    let mut parser = Parser::new_with_control_sequence_definitions(source, std::mem::take(&mut self.control_sequence_definitions));
    let (content, _) = parser.sequence(false, None, None);
    self.control_sequence_definitions = parser.control_sequence_definitions;
    self.render_nodes(&content, context)
  }

  /// Choose fallback output independently of diagnostic collection in `report`.
  /// No policy preserves reconstructed source; explicit policies emit a script wrapper,
  /// a bare control sequence name, or nothing. `Throw` uses the same rendering branch as `TeX` here.
  fn render_unsupported(&self, control_sequence: &str, source: &str) -> String {
    match self.unsupported {
      Some(super::UnsupportedHandler::TeX | super::UnsupportedHandler::Throw) => {
        format!("<script>{control_sequence}</script>")
      }
      Some(super::UnsupportedHandler::Text) => control_sequence.strip_prefix('\\').unwrap_or(control_sequence).to_string(),
      Some(super::UnsupportedHandler::Ignore) => String::new(),
      None => source.to_string(),
    }
  }

  /// Record an unsupported construct once while preserving its reconstructed TeX source.
  ///
  /// `kind` selects the diagnostic format, `name` forms the deduplication key, and
  /// `source` is retained as the error input. Control sequence and environment errors are deduplicated;
  /// callers currently report only those two construct kinds.
  fn report(&mut self, kind: &str, name: &str, source: String) {
    let id = format!("{kind}.{name}");
    if self.unhandled.insert(id) {
      let error = if kind == "control sequence" { format!("unhandled control sequence {source}") } else { format!("unhandled environment {name} ({source})") };
      self.errors.push(super::ParseError { error, input: source });
    }
  }
}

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
  fn enabled(self) -> bool {
    !matches!(self, Self::Off)
  }
}

/// Select text, rich-text, or math behavior while rendering a TeX fragment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RenderMode {
  /// Render ordinary scalar text and TeX markup.
  Text,
  /// Preserve paragraph and list structure as HTML.
  RichText,
  /// Use math mappings and math-specific spacing and scripts.
  Math,
}

impl RenderMode {
  /// Map a library field mode to its TeX rendering behavior; other field modes render as text.
  pub(crate) fn from_field_mode(mode: &str) -> Self {
    match mode {
      "richtext" => Self::RichText,
      _ => Self::Text,
    }
  }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Rendering inputs inherited by one field and adjusted for nested nodes.
pub(crate) struct RenderContext {
  /// text, rich-text, or math behavior.
  mode: RenderMode,
  /// Enables title-specific case protection independently of the render mode.
  title_case_protection: bool,
  /// Whether eligible title groups should be marked for the later sentence-case pass.
  mark_case_groups: bool,
  /// Prevents nested nodes from receiving duplicate case-protection wrappers.
  protected_ancestor: bool,
  /// Allows root title-group handling in the field or a root environment body.
  root_scope: bool,
  /// Preserves literal source characters instead of converting text ligatures.
  verbatim: bool,
}

impl RenderContext {
  /// Create a field-root context with explicit rendering and title-protection behavior.
  ///
  /// Markers are only emitted for title content when `mark_case_groups` is true; recursive
  /// rendering adjusts scope, mode, and verbatim handling as it enters nested nodes.
  pub(crate) fn field(mode: RenderMode, title_case_protection: bool, mark_case_groups: bool) -> Self {
    Self {
      mode,
      title_case_protection,
      mark_case_groups,
      protected_ancestor: false,
      root_scope: true,
      verbatim: false,
    }
  }
}

/// Parse, visit, and trim a TeX fragment using its field rendering mode.
///
/// This test-only convenience function discards unsupported-construct diagnostics; production
/// normalization retains the renderer so errors reach `ParsedLibrary.errors`.
/// `source` is the raw field value and `mode` is a field mode such as `title` or `richtext`.
#[cfg(test)]
pub(crate) fn render(source: &str, mode: &str) -> String {
  let mut renderer = LibraryRenderer::default();
  finalize_markup(&renderer.render_with_case_protection(source, mode, CaseProtection::default()), true)
}

impl LibraryRenderer {
  /// Render one field to internal markup with an explicit case-protection mode.
  ///
  /// `AsNeeded` is the default; callers can disable protection or require it for every marked group
  /// without changing the rest of the render pipeline. HTML conversion is deferred to delivery.
  #[cfg(test)]
  pub(crate) fn render_with_case_protection(&mut self, source: &str, mode: &str, case_protection: CaseProtection) -> String {
    self.case_protection = case_protection;
    self.render(source, RenderContext::field(RenderMode::from_field_mode(mode), mode == "title", false)).trim().to_string()
  }
}

impl LibraryRenderer {
  /// Render a sibling sequence using inherited context and this library's shared renderer data.
  ///
  /// `nodes` is one AST child list. The context carries rendering and title-protection behavior;
  /// the renderer accumulates diagnostics and supplies shared policies and control sequence definitions.
  /// Declaration-style markup persists only across siblings in this sequence; recursive groups
  /// start with fresh markup state.
  fn render_nodes(&mut self, nodes: &[Node], context: RenderContext) -> String {
    let mode = context.mode;
    let mut output = String::new();
    let mut paragraph_boundary = false;
    let mut markup = Markup::default();
    for (index, node) in nodes.iter().enumerate() {
      // These declaration control sequences change formatting for later siblings and render no text.
      if mode != RenderMode::Math
        && let Node::ControlSequence { name, .. } = node
        && markup.activate(name)
      {
        continue;
      }
      let is_parbreak = matches!(node, Node::Parbreak(_)) || matches!(node, Node::ControlSequence { name, .. } if name == "par");
      if mode == RenderMode::RichText {
        let next_non_layout = nodes[index + 1..].iter().find(|next| !matches!(next, Node::Whitespace(_, _) | Node::Comment { .. }));
        let tie_between_paragraphs = matches!(node, Node::String(text, _) if text == "~" || text == "\u{00a0}") && next_non_layout.is_some_and(|next| matches!(next, Node::Parbreak(_)) || matches!(next, Node::ControlSequence { name, .. } if name == "par"));
        // Collapse repeated paragraph boundaries, their layout whitespace, and ties between them.
        if is_parbreak && paragraph_boundary {
          continue;
        }
        if paragraph_boundary && tie_between_paragraphs {
          continue;
        }
        if paragraph_boundary && matches!(node, Node::Whitespace(_, _)) {
          continue;
        }
      }

      // Root braces express author case intent; a leading control sequence instead denotes formatting.
      // Already-protected ancestors suppress duplicate protection on nested content.
      let protect_group = context.title_case_protection && context.root_scope && !context.protected_ancestor && matches!(node, Node::Group(children, _) if !children.is_empty() && !matches!(children[0], Node::ControlSequence { .. }));
      let rendered = self.render_node(
        node,
        RenderContext {
          protected_ancestor: context.protected_ancestor || protect_group,
          ..context
        },
      );

      if mode == RenderMode::RichText && is_parbreak {
        paragraph_boundary = true;
      }
      else if !matches!(node, Node::Comment { .. }) && !rendered.is_empty() {
        paragraph_boundary = false;
      }

      let mut rendered = markup.wrap(rendered);
      if context.mark_case_groups && protect_group {
        rendered = format!("<case-protection>{rendered}</case-protection>");
      }
      else if protect_group && self.case_protection.enabled() && needs_case_protection(&rendered) {
        rendered = format!("<nocase>{rendered}</nocase>");
      }

      output.push_str(&rendered);
    }
    output
  }
}

/// Merge adjacent equal formatting and case-protection spans until the result is stable.
/// Whitespace between equal wrappers is retained inside the merged span.
pub(crate) fn collapse_markup(text: &str) -> String {
  let mut output = text.to_string();
  // Merging protection can expose adjacent formatting, and vice versa, so repeat all wrappers.
  loop {
    let collapsed = MARKUP_WRAPPERS.iter().zip(MARKUP_PAIR_PATTERNS.iter()).fold(output.clone(), |text, (_, pattern)| collapse_markup_pairs(&text, pattern));
    if collapsed == output {
      break;
    }
    output = collapsed;
  }
  output
}

/// Optionally collapse internal markup, then emit HTML spans at the delivery boundary.
/// Distinct closing tags must survive normalization so different span kinds cannot merge.
pub(crate) fn finalize_markup(text: &str, collapse: bool) -> String {
  let output = if collapse { collapse_markup(text) } else { text.to_string() };
  output
    .replace("<nocase>", "<span class=\"nocase\">")
    .replace("</nocase>", "</span>")
    .replace("<smallcaps>", "<span style=\"font-variant:small-caps;\">")
    .replace("</smallcaps>", "</span>")
}

const MARKUP_WRAPPERS: [(&str, &str); 5] = [("<i>", "</i>"), ("<b>", "</b>"), ("<code>", "</code>"), ("<smallcaps>", "</smallcaps>"), ("<nocase>", "</nocase>")];
static MARKUP_PAIR_PATTERNS: LazyLock<[Regex; 5]> = LazyLock::new(|| MARKUP_WRAPPERS.map(|(open, close)| Regex::new(&format!("{}(\\s*){}", regex::escape(close), regex::escape(open))).expect("markup pair pattern is valid")));
/// Remove matching close/open tag pairs separated only by whitespace, preserving that whitespace.
/// Repeat to a fixed point because each replacement can expose another matching pair.
fn collapse_markup_pairs(text: &str, pattern: &Regex) -> String {
  let mut current = text.to_string();
  loop {
    let collapsed = pattern.replace_all(&current, "$1").into_owned();
    if collapsed == current {
      return current;
    }
    current = collapsed;
  }
}

#[cfg(test)]
mod markup_collapse_tests {
  use super::collapse_markup;

  /// Preserve all Unicode whitespace while merging matching wrappers.
  #[test]
  fn collapses_matching_wrappers_and_retains_whitespace() {
    assert_eq!(collapse_markup("<i>one</i> \n\u{00a0}<i>two</i>"), "<i>one \n\u{00a0}two</i>");
    assert_eq!(collapse_markup("<i>one</i>  <b>two</b>"), "<i>one</i>  <b>two</b>");
    assert_eq!(collapse_markup("<i>one</i> x <i>two</i>"), "<i>one</i> x <i>two</i>");
  }

  /// Repeat wrapper passes when collapsing one kind exposes another merge opportunity.
  #[test]
  fn repeats_until_markup_is_stable() {
    assert_eq!(collapse_markup("<b><i>a</i></b><b><i>b</i></b>"), "<b><i>ab</i></b>");
  }
}

/// Formatting state activated by TeX declaration control sequences for later siblings in one node list.
#[derive(Default)]
struct Markup {
  /// Whether subsequent siblings render inside italic markup.
  emph: bool,
  /// Whether subsequent siblings render inside bold markup.
  bold: bool,
  /// Whether subsequent siblings render inside small-caps markup.
  small_caps: bool,
  /// Whether subsequent siblings render inside code markup.
  code: bool,
}

impl Markup {
  /// Activate a supported declaration control sequence and report whether it should be omitted.
  ///
  /// `name` is the parsed control sequence name. In text modes, `em`/`it`/`sl`, `bf`, `sc`, and `tt`
  /// enable formatting for later siblings; other control sequences continue to normal dispatch.
  fn activate(&mut self, name: &str) -> bool {
    let flag = match name {
      "em" | "it" | "sl" => &mut self.emph,
      "bf" => &mut self.bold,
      "sc" => &mut self.small_caps,
      "tt" => &mut self.code,
      _ => return false,
    };
    *flag = true;
    true
  }

  /// Wrap one rendered sibling in active markup, from emphasis through code.
  ///
  /// Empty output stays empty so comments and formatting declarations do not create empty tags.
  fn wrap(&self, mut text: String) -> String {
    if text.is_empty() {
      return text;
    }
    if self.emph {
      text = format!("<i>{text}</i>");
    }
    if self.bold {
      text = format!("<b>{text}</b>");
    }
    if self.small_caps {
      text = format!("<smallcaps>{text}</smallcaps>");
    }
    if self.code {
      text = format!("<code>{text}</code>");
    }
    text
  }
}

/// Detect lowercase-shaped words that need case protection in rendered title text.
/// Mask tags with word joiners so formatting cannot introduce artificial word boundaries.
fn needs_case_protection(text: &str) -> bool {
  let mut characters: Vec<char> = text.chars().collect();
  for tag in strip_markup(text).markup {
    let end = tag.source_start + tag.text.chars().count();
    characters[tag.source_start..end].fill('\u{2060}');
  }
  let tokens = tokenize_title(&characters, false);
  let mut index = 0;
  while index < tokens.len() {
    let run = hyphenated_run(&tokens, &characters, index).unwrap_or(index..index + 1);
    let shape = tokens[run.clone()].iter().map(|token| if token.kind == TokenKind::Other { token_text(token, &characters) } else { token.shape.clone() }).collect::<String>();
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

/// Extract complete markup ranges from the HTML tokenizer as Unicode-scalar offsets.
fn markup_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
  use crate::html5parser::TokenKind;

  let mut ranges = Vec::new();
  let mut opening = None;
  for token in crate::html5parser::tokenize(text) {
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

/// Map source-character boundaries through a token replacement, including expanding case maps.
///
/// Exact characters align first, then per-character lowercase expansions. The fallback keeps the
/// map monotone for other transformations; interior boundaries of a multi-unit character stay at
/// its start so restored markup cannot split a Unicode scalar value.
fn replacement_boundaries(source: &[char], replacement: &str) -> Vec<usize> {
  let replacement: Vec<char> = replacement.chars().collect();
  let mut boundaries = vec![0; source.len() + 1];
  let mut output = 0;
  for (index, character) in source.iter().enumerate() {
    let lowercase: Vec<char> = character.to_lowercase().collect();
    let output_length = if replacement[output..].starts_with(std::slice::from_ref(character)) {
      1
    }
    else if replacement[output..].starts_with(&lowercase) {
      lowercase.len()
    }
    else {
      // Sentence-case replacements normally preserve or lowercase characters; keep unusual
      // whole-token rewrites positionable by assigning the next output scalar to this input.
      usize::from(output < replacement.len())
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
      break;
    }
    // For example, lowercasing `İ<tag>X` expands `İ` to `i` plus a combining dot, so the tag
    // moves after both output characters. The boundary map records that exact position; the
    // token's total length change alone only gives the shift for tags after the whole token.
    if position <= edit.end {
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
/// 3. Tokenize the continuous visible text; make casing edits to whole words, skipping protected
///    ranges and treating hyphenated runs as one unit.
/// 4. Apply edits and record how each old character boundary maps through its replacement.
/// 5. Reinsert each tag at its translated position. Protected and quoted text was never edited, so
///    it passes through with its original casing.
///
/// Tokenizer and sentence-case tests cover casing, markup placement, and protected ranges.
#[cfg(any(test, target_arch = "wasm32"))]
pub(crate) fn sentence_case_with_options(text: &str, guess: bool, preserve_quoted: bool) -> String {
  sentence_case_with_options_inner(text, guess, preserve_quoted, false)
}

/// Sentence-case rendered text while honoring root-group markers produced by the TeX renderer.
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
          if token.kind == TokenKind::Word {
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
    if token.kind == TokenKind::Word || token.kind == TokenKind::Domain {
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
/// including small words.
/// Recognized articles, conjunctions, and prepositions otherwise remain lowercase except at the
/// beginning or end of the title. Other words are capitalized, with recognized dotted acronyms and
/// existing mixed-case words and Greek letters preserved. A standalone lowercase `v` remains
/// lowercase as a likely abbreviation for versus. Tags are restored through the same token edit
/// maps used by other casing operations. Handles and tags count as title boundaries but are never cased.
pub(crate) fn title_case(text: &str) -> String {
  let view = strip_markup(text);
  let tokens = tokenize_title(&view.characters, false);
  let cased_words: Vec<_> = tokens.iter().filter(|token| token.kind == TokenKind::Word && token.subtype != TokenSubtype::Preposition).collect();
  let all_caps = !cased_words.is_empty() && cased_words.iter().all(|token| !token.shape.contains('x'));
  let word_token_indices: Vec<_> = tokens
    .iter()
    .enumerate()
    .filter(|(_, token)| matches!(token.kind, TokenKind::Word | TokenKind::Domain | TokenKind::Handle | TokenKind::Tag))
    .map(|(index, _)| index)
    .collect();
  let first_word_index = word_token_indices.first().copied();
  let last_word_index = word_token_indices.last().copied();
  let preserved: Vec<_> = nocase_ranges(text, false).into_iter().map(|range| view.source_to_visible[range.start]..view.source_to_visible[range.end]).collect();
  let mut edits = Vec::new();

  for (index, token) in tokens.iter().enumerate() {
    if token.kind != TokenKind::Word {
      continue;
    }
    let start = first_word_index == Some(index);
    let end = last_word_index == Some(index);
    let original = token.text(&view.characters);
    let rendered = title_case_word(token, &original, start, end, token.segment_start, all_caps);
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
/// Off mode emits no markers.
pub(crate) fn sentence_case_title(text: &str, guess: bool, preserve_quoted: bool, case_protection: CaseProtection) -> String {
  let cased = sentence_case_with_options_inner(text, guess, preserve_quoted, true);
  let open = "<case-protection>";
  let close = "</case-protection>";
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
        output.push_str("<nocase>");
        output.push_str(original);
        output.push_str("</nocase>");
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
    if token.kind != TokenKind::Word || text_length <= 1 || matches!(token.subtype, TokenSubtype::Preposition | TokenSubtype::Acronym | TokenSubtype::Ordinal) || (index != 0 && tokens[index - 1].kind != TokenKind::Whitespace) {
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
  if token.kind == TokenKind::Domain {
    return text.chars().flat_map(char::to_lowercase).collect();
  }
  // Punctuation, websites, and other non-word token types are left untouched; URLs may be case-sensitive.
  if token.kind != TokenKind::Word {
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
  // Segment starts retain their first word; in all-caps titles, normalize it to title case.
  if token.segment_start {
    return if all_caps { lowercase_after_first(&text) } else { lower_connected_inner_words(&text) };
  }
  // Prepositions are normally already lowercase, but normalize them defensively.
  if token.subtype == TokenSubtype::Preposition {
    return text.chars().flat_map(char::to_lowercase).collect();
  }
  // Acronyms keep the spelling supplied by the source.
  if token.subtype == TokenSubtype::Acronym {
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
/// `end` mark the first and last word, domain, handle, or tag in the title. `segment_start`
/// marks the first word of a segment. `all_caps` is true when the title has at least one
/// non-preposition word and none of those words have a lowercase shape marker.
fn title_case_word(token: &TitleToken, text: &str, start: bool, end: bool, segment_start: bool, all_caps: bool) -> String {
  if token.subtype == TokenSubtype::Acronym {
    return text.to_string();
  }
  // Keep the ordinal suffix lowercase
  if token.subtype == TokenSubtype::Ordinal {
    return text.to_string();
  }
  if token.subtype == TokenSubtype::Preposition {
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
/// word, domain, handle, or tag in the title. `segment_start` marks the first word of a segment;
/// it takes precedence over title-boundary casing for the first component.
fn title_case_preposition(text: &str, start: bool, end: bool, segment_start: bool) -> String {
  static COMPONENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\x20\t\n\r\u{00a0}]+").expect("preposition component pattern is valid"));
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
  let dom = crate::html5parser::parse(text).expect("invalid HTML while locating protected title text");
  let mut ranges = Vec::new();
  let mut pending: Vec<_> = dom.iter().collect();
  while let Some(node) = pending.pop() {
    let crate::html5parser::Node::Tag(tag) = node else { continue };
    pending.extend(tag.children());
    let nocase = tag.name == "nc"
      || (internal_case_protection && tag.name == "case-protection")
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
  use super::{nocase_ranges, strip_markup};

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
      while end < characters.len() && characters[end] != closing && characters[end] != '\n' && characters[end] != '\r' {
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

impl LibraryRenderer {
  /// Render one AST node using its context and library renderer.
  ///
  /// The context controls text/math/rich-text behavior, verbatim conversion, and title protection;
  /// the renderer receives unsupported-control sequence diagnostics and supplies their fallback policy.
  fn render_node(&mut self, node: &Node, context: RenderContext) -> String {
    let mode = context.mode;
    match node {
      Node::String(text, _) => {
        // Delegate mode-specific conversion and verbatim/math preservation to `render_text`.
        render_text(text, mode, context.verbatim)
      }
      Node::Whitespace(_text, _) => {
        // TeX layout spaces are insignificant inside math but become one text space elsewhere.
        if mode == RenderMode::Math { String::new() } else { " ".to_string() }
      }
      Node::Parbreak(_) => {
        // A paragraph boundary is structural HTML only for rich-text fields.
        if mode == RenderMode::RichText { "<p>".to_string() } else { " ".to_string() }
      }
      // Comments affect TeX source layout but never contribute rendered field text.
      Node::Comment { .. } => String::new(),
      // Verbatim contents bypass normal TeX rendering, preserving their literal text unchanged.
      Node::Verb(contents, _) => contents.clone(),
      // Group delimiters protect structure but are omitted from rendered field text.
      Node::Group(nodes, _) => self.render_nodes(nodes, RenderContext { root_scope: false, ..context }),
      Node::Expansion(nodes, _) => self.render_nodes(
        nodes,
        // Expanded replacement text is nested content, not a source-level root group.
        RenderContext { root_scope: false, ..context },
      ),
      Node::InlineMath(nodes, _) => {
        // Math children use math mappings; title protection is applied to the rendered result.
        let rendered = self.render_nodes(
          nodes,
          RenderContext {
            mode: RenderMode::Math,
            root_scope: false,
            verbatim: false,
            ..context
          },
        );
        // The marker pass defers protection choice until sentence casing can compare original
        // and transformed text; ordinary rendering emits no-case markup only when needed.
        if context.mark_case_groups && context.title_case_protection && !context.protected_ancestor {
          format!("<case-protection>{rendered}</case-protection>")
        }
        else if context.title_case_protection && !context.protected_ancestor && self.case_protection.enabled() && needs_case_protection(&rendered) {
          format!("<nocase>{rendered}</nocase>")
        }
        else {
          rendered
        }
      }
      // Preserve root scope through environments so their body groups can retain title protection.
      Node::Environment { name, content, .. } => self.render_environment(name, content, context),
      Node::ControlSequence { name, arguments, .. } => {
        let rendered = self.render_control_sequence(name, arguments, context);
        let combining_control_sequence = unicode_mapping(&format!("\\{name}")).is_some_and(|mapping| mapping.combining.is_some());
        // Control sequence parsing consumes arguments before this pass, so inspect retained groups here
        // to preserve title case protection on eligible root arguments. Destinations, spacing,
        // accents, all-caps, and quote control sequences have separate semantics and must not make their
        // grouped arguments look like author-protected title text.
        let protect_argument = context.title_case_protection
          && context.root_scope
          && !combining_control_sequence
          && name != "href"
          && name != "allcaps"
          && !matches!(name.as_str(), "hspace" | "hskip")
          && !matches!(name.as_str(), "enquote" | "mkbibquote")
          && arguments
            .iter()
            .enumerate()
            .any(|(index, argument)| !(matches!(name.as_str(), "url" | "href") && index == 0) && matches!(argument.as_slice(), [Node::Group(children, _)] if !children.is_empty() && !matches!(children[0], Node::ControlSequence { .. })));
        if context.mark_case_groups && protect_argument {
          format!("<case-protection>{rendered}</case-protection>")
        }
        else if protect_argument && self.case_protection.enabled() && needs_case_protection(&rendered) {
          format!("<nocase>{rendered}</nocase>")
        }
        else {
          rendered
        }
      }
    }
  }
}

/// Convert plain-text ligatures with the generated Unicode-to-LaTeX text map.
///
/// `text` is one parsed string node. `Math` mode and `verbatim == true` preserve its bytes;
/// otherwise the longest matching mapping of up to three Unicode characters is emitted first.
/// The lookup checks at most three adjacent Unicode characters before copying one unchanged.
fn render_text(text: &str, mode: RenderMode, verbatim: bool) -> String {
  if verbatim || mode == RenderMode::Math {
    return text.to_string();
  }

  let characters: Vec<char> = text.chars().collect();
  let mut output = String::new();
  let mut position = 0;
  while position < characters.len() {
    let mut replacement = None;
    for width in (1..=3).rev() {
      let end = (position + width).min(characters.len());
      let key: String = characters[position..end].iter().collect();
      if let Some(mapping) = unicode_mapping(&key)
        && let Some(mapped) = mapping.text.as_deref()
      {
        replacement = Some((end, mapped));
        break;
      }
    }
    if let Some((end, mapped)) = replacement {
      output.push_str(mapped);
      position = end;
    }
    else {
      output.push(characters[position]);
      position += 1;
    }
  }
  output
}

impl LibraryRenderer {
  /// Render one parsed control sequence argument, returning empty text when it is absent.
  ///
  /// `arguments` and `index` select the argument; the renderer and context are forwarded to its
  /// child renderer. Title-protection policy is inherited, but arguments are not root scope; the
  /// owning control sequence inspects retained groups when applying root-level protection.
  fn render_argument(&mut self, arguments: &[Vec<Node>], index: usize, context: RenderContext) -> String {
    arguments
      .get(index)
      .map(|argument| {
        self.render_nodes(
          argument,
          RenderContext {
            protected_ancestor: false,
            root_scope: false,
            ..context
          },
        )
      })
      .unwrap_or_default()
  }
}

/// Reconstruct a URL argument as raw TeX, unwrapping one argument group.
///
/// Control sequences and formatting inside the destination remain literal instead of being rendered.
fn serialize_verbatim_argument(arguments: &[Vec<Node>], index: usize) -> String {
  let Some(argument) = arguments.get(index) else {
    return String::new();
  };
  if let [Node::Group(children, _)] = argument.as_slice() { serialize_nodes(children) } else { serialize_nodes(argument) }
}

impl LibraryRenderer {
  /// Render a control sequence using structural cases before exact generated Unicode mappings.
  ///
  /// `name` is the TeX control sequence without its escape token; `arguments` are parser-consumed child
  /// lists. The context selects text/math/rich-text behavior, and the renderer collects unsupported
  /// control sequences. Explicit visitor cases handle layout and markup; remaining control sequences use exact mode
  /// mappings, combining marks, then the configured unsupported fallback.
  fn render_control_sequence(&mut self, name: &str, arguments: &[Vec<Node>], context: RenderContext) -> String {
    let mode = context.mode;
    let case_protection = self.case_protection;
    match name {
      "discretionary" => {
        // Bibliographic text has no line wrapping, so use TeX's unbroken (third) alternative.
        return self.render_argument(arguments, 2, context);
      }
      "allcaps" => {
        let content = self.render_argument(arguments, 0, context);
        // All-caps markup is explicit author intent, so title casing must preserve its contents.
        return if context.title_case_protection && context.mark_case_groups {
          format!("<case-protection>{content}</case-protection>")
        }
        else if context.title_case_protection && case_protection.enabled() {
          format!("<nocase>{content}</nocase>")
        }
        else {
          content
        };
      }
      " " => return " ".to_string(),
      // Line breaks are HTML breaks in rich text and ordinary spaces in scalar fields.
      "\\" => {
        return if mode == RenderMode::RichText { "<br>" } else { " " }.to_string();
      }
      "url" | "href" => {
        // The first href argument is the destination; only the label receives normal rendering.
        let url = serialize_verbatim_argument(arguments, 0);
        if self.plain_urls {
          return format!("<nocase>{url}</nocase>");
        }
        let label = if name == "url" { url.clone() } else { self.render_argument(arguments, 1, context) };
        return format!("<a href=\"{url}\">{label}</a>");
      }
      "textbf" | "mathbf" | "mkbibbold" => {
        // Render the argument inside a bold wrapper.
        let content = self.render_argument(arguments, 0, context);
        return if content.is_empty() { String::new() } else { format!("<b>{content}</b>") };
      }
      "textsf" | "mathsf" => {
        return self.render_argument(arguments, 0, context);
      }
      "textit" | "mathit" | "textsl" | "mathsl" | "emph" | "mkbibemph" => {
        // Render the argument inside an emphasis wrapper.
        let content = self.render_argument(arguments, 0, context);
        return if content.is_empty() { String::new() } else { format!("<i>{content}</i>") };
      }
      "textsc" | "mathsc" => {
        // Render the argument inside a small-caps wrapper.
        let content = self.render_argument(arguments, 0, context);
        return if content.is_empty() { String::new() } else { format!("<smallcaps>{content}</smallcaps>") };
      }
      "texttt" | "mathtt" => {
        // Render the argument inside a code wrapper.
        let content = self.render_argument(arguments, 0, context);
        return if content.is_empty() { String::new() } else { format!("<code>{content}</code>") };
      }
      "textrm" | "mathrm" | "textup" | "mbox" | "hbox" | "rlap" => {
        // These control sequences affect TeX layout, not the resulting characters.
        return self.render_argument(arguments, 0, context);
      }
      // TeX controls too complex to interpret are intentionally omitted from field text.
      "vphantom" | "noopsort" | "left" | "right" | "ensuremath" | "wd" | "ht" | "raise" | "accent" | "def" | "hss" | "ifmmode" | "makeatletter" | "makeatother" | "scriptscriptstyle" | "setbox" | "dimen" | "advance" | "relax" | "aftergroup" | "ignorespaces" | "undefined" | "rm" | "if" | "ifx"
      | "else" => return String::new(),
      // Small-caps declarations update sibling markup in `render_nodes`; they emit no text.
      "sc" => return String::new(),
      "hspace" | "hskip" => {
        // Empty and zero-valued dimensions add no space; other dimensions add one space.
        let amount = arguments.first().map(|argument| serialize_nodes(argument)).unwrap_or_default();
        let amount = amount.trim_matches(['{', '}']);
        return if amount.is_empty() || (amount.starts_with('0') && amount[1..].chars().all(char::is_alphabetic)) { String::new() } else { " ".to_string() };
      }
      "bar" | "overline" => {
        // Append a combining macron to ASCII letters and digits only.
        let value = self.render_argument(arguments, 0, context);
        return value.chars().map(|character| if character.is_ascii_alphanumeric() { format!("{character}\u{0305}") } else { character.to_string() }).collect();
      }
      "symbol" => {
        let code = arguments.first().map(|argument| serialize_argument(argument)).unwrap_or_default();
        // Invalid integers and non-scalar code points fall through to the unsupported handler.
        if let Ok(code) = code.trim().parse::<u32>() {
          if let Some(character) = char::from_u32(code) {
            return character.to_string();
          }
        }
      }
      "enquote" | "mkbibquote" => {
        // Render quoted content with curly quotation marks.
        let mut content = self.render_argument(arguments, 0, context);
        let protected_root_argument = context.title_case_protection && context.root_scope && !context.protected_ancestor && matches!(arguments.first().map(Vec::as_slice), Some([Node::Group(children, _)]) if !children.is_empty() && !matches!(children[0], Node::ControlSequence { .. }));
        if protected_root_argument && context.mark_case_groups {
          content = format!("<case-protection>{content}</case-protection>");
        }
        else if protected_root_argument && self.case_protection.enabled() && needs_case_protection(&content) {
          content = format!("<nocase>{content}</nocase>");
        }
        return if content.is_empty() { String::new() } else { format!("“{content}”") };
      }
      "section" | "subsection" | "subsubsection" | "subsubsubsection" => {
        // Heading depth is the control sequence name's number of `sub` components.
        let level = name.split("sub").count();
        let content = self.render_argument(arguments, 0, context);
        return if content.is_empty() { String::new() } else { format!("<h{level}>{content}</h{level}>") };
      }
      "chsf" | "bibstring" | "cite" | "textcite" | "citeauthor" => {
        // These control sequences contribute their argument text without additional markup.
        return self.render_argument(arguments, 0, context);
      }
      "LaTeX" => {
        let superscript = script_text("A", "^").unwrap_or_else(|| "<sup>A</sup>".to_string());
        let subscript = script_text("E", "_").unwrap_or_else(|| "<sub>E</sub>".to_string());
        return format!("L{superscript}T{subscript}X");
      }
      "sp" | "textsuperscript" => {
        return self.render_script_argument(arguments, 0, "^", context);
      }
      "sb" | "textsubscript" => {
        return self.render_script_argument(arguments, 0, "_", context);
      }
      "math^" | "math_" => {
        let script = if name == "math^" { "^" } else { "_" };
        return self.render_script_argument(arguments, 0, script, context);
      }
      "^" | "_" if mode == RenderMode::Math => {
        return self.render_script_argument(arguments, 0, name, context);
      }
      "frac" if mode == RenderMode::Math => {
        // Prefer an exact fraction mapping; otherwise compose mapped numerator and denominator scripts.
        let latex = serialize_control_sequence(name, arguments);
        if let Some(mapping) = unicode_mapping(&latex)
          && let Some(text) = mapping.math.as_deref().or(mapping.text.as_deref())
        {
          return text.to_string();
        }
        let numerator = self.render_argument(arguments, 0, context);
        let denominator = self.render_argument(arguments, 1, context);
        return match (script_text(&numerator, "^"), script_text(&denominator, "_")) {
          (Some(numerator), Some(denominator)) => {
            format!("{numerator}\u{2044}{denominator}")
          }
          _ => latex,
        };
      }
      // Rich text retains paragraph/list structure; scalar fields flatten both markers to spaces.
      "par" => {
        return if mode == RenderMode::RichText { "<p>" } else { " " }.to_string();
      }
      "item" => {
        return if mode == RenderMode::RichText { "<li>" } else { " " }.to_string();
      }
      // Preserve bare `_`; a bare `\^` is an empty accent and falls through to its combining mark.
      "_" if arguments.is_empty() => return name.to_string(),
      _ => {}
    }

    // Control sequence-only table entries identify combining accents; composed mappings include arguments.
    let control_sequence = format!("\\{name}");
    if let Some(mapping) = unicode_mapping(&control_sequence)
      && let Some(mark) = mapping.combining.as_deref()
    {
      if let Some(value) = combining_argument(arguments, mark, mode) {
        return value;
      }
    }

    // The lookup normalizes both the generated keys and reconstructed arguments.
    let latex = serialize_control_sequence(name, arguments);
    if let Some(mapping) = unicode_mapping(&latex) {
      // Use only a mapping defined for the active text or math mode.
      let mapped_text = if mode == RenderMode::Math { mapping.math.as_deref() } else { mapping.text.as_deref() };
      if let Some(text) = mapped_text {
        return text.to_string();
      }
    }

    self.report("control sequence", name, latex.clone());
    self.render_unsupported(&control_sequence, &latex)
  }
}

/// Apply a combining accent when its argument has a supported single-node shape.
///
/// Some legacy input represents the base as an unknown one-letter control word. Its letter is
/// accepted only here, after checking for a Unicode mapping; unsupported control sequences elsewhere continue
/// through the normal unsupported handler.
fn combining_argument(arguments: &[Vec<Node>], mark: &str, mode: RenderMode) -> Option<String> {
  // Missing or empty arguments produce a spacing accent; ambiguous multi-node arguments are
  // rejected rather than flattened into guessed text.
  let Some(argument) = arguments.first() else {
    return Some(format!(" {mark}"));
  };
  if arguments.len() != 1 || argument.is_empty() {
    return Some(format!(" {mark}"));
  }
  if argument.len() != 1 {
    return None;
  }
  let node = match &argument[0] {
    Node::Group(children, _) => match children.as_slice() {
      [] => return Some(format!(" {mark}")),
      [Node::Expansion(children, _)] if children.is_empty() => {
        return Some(format!(" {mark}"));
      }
      [node] => node,
      _ => return None,
    },
    Node::Expansion(children, _) if children.is_empty() => {
      return Some(format!(" {mark}"));
    }
    node => node,
  };
  let value = match node {
    Node::String(value, _) | Node::Verb(value, _) => value.clone(),
    Node::ControlSequence { name, arguments, .. } => {
      let latex = serialize_control_sequence(name, arguments);
      if let Some(mapping) = unicode_mapping(&latex) {
        if mode == RenderMode::Math { mapping.math.as_deref().or(mapping.text.as_deref())?.to_string() } else { mapping.text.as_deref()?.to_string() }
      // Legacy one-letter base control words are accepted only in this accent-argument position.
      }
      else if arguments.is_empty() && name.len() == 1 && name.as_bytes()[0].is_ascii_alphabetic() {
        name.clone()
      }
      else {
        return None;
      }
    }
    _ => return None,
  };
  Some(format!("{value}{mark}"))
}

impl LibraryRenderer {
  /// Render supported environment nodes or report unsupported ones without visiting their bodies.
  ///
  /// `name` and `content` identify the parsed environment; context mode controls rich-text wrappers;
  /// the renderer collects unsupported environments. Title flags are forwarded to supported
  /// descendants. Leading/trailing whitespace, paragraph breaks, and `\\par` are trimmed before
  /// known content is rendered. Unknown environments are reported as one construct and preserved as
  /// TeX, so nested body control sequences do not create extra state. At field root, a supported
  /// environment's body retains root scope for title case protection.
  fn render_environment(&mut self, name: &str, content: &[Node], context: RenderContext) -> String {
    let mode = context.mode;
    let trims_environment_edge = |node: &Node| match node {
      Node::Whitespace(_, _) | Node::Parbreak(_) => true,
      Node::ControlSequence { name, .. } => name == "par",
      _ => false,
    };
    let mut start = 0;
    let mut end = content.len();
    // Discard layout-only nodes at both environment edges.
    while start < end && trims_environment_edge(&content[start]) {
      start += 1;
    }
    while end > start && trims_environment_edge(&content[end - 1]) {
      end -= 1;
    }
    let mut markup = Markup::default();
    match name {
      // Formatting environments share declaration semantics, but end their state at the close.
      _ if markup.activate(name) => {
        let body = self.render_nodes(&content[start..end], RenderContext { verbatim: false, ..context });
        markup.wrap(body.trim().to_string())
      }
      "quotation" | "itemize" => {
        let body = self.render_nodes(&content[start..end], RenderContext { verbatim: false, ..context }).trim().to_string();
        if mode != RenderMode::RichText {
          return body;
        }
        match name {
          "quotation" => format!("<blockquote>{body}</blockquote>"),
          "itemize" => format!("<ul>{body}</ul>"),
          // The enclosing arm admits only these two environment names.
          _ => unreachable!("expected quotation or itemize environment"),
        }
      }
      // Do not recurse into unknown environments: their complete source is one unsupported node.
      _ => {
        let source = format!("\\begin{{{name}}}{}\\end{{{name}}}", serialize_nodes(&content[start..end]));
        self.report("environment", name, source.clone());
        self.render_unsupported(&source, &source)
      }
    }
  }
}

impl LibraryRenderer {
  /// Render a superscript or subscript argument as Unicode when every character has a mapping.
  ///
  /// `arguments` and `index` select the parsed value; `script_prefix` is `^` or `_`; context is
  /// carried into child rendering and the renderer collects unsupported control sequences. If a character
  /// has no script mapping, the whole argument falls back to an HTML `sup`/`sub` wrapper.
  fn render_script_argument(&mut self, arguments: &[Vec<Node>], index: usize, script_prefix: &str, context: RenderContext) -> String {
    let value = self.render_argument(arguments, index, context);
    if let Some(script) = script_text(&value, script_prefix) {
      script
    }
    else {
      let tag = if script_prefix == "^" { "sup" } else { "sub" };
      format!("<{tag}>{value}</{tag}>")
    }
  }
}

/// Convert a string to Unicode script characters, returning `None` on the first unmapped character.
///
/// `value` is rendered argument text and `script_prefix` selects the generated `^{x}` or `_{x}` key.
fn script_text(value: &str, script_prefix: &str) -> Option<String> {
  value
    .chars()
    .map(|character| {
      let key = format!("{script_prefix}{{{character}}}");
      unicode_mapping(&key).and_then(|mapping| mapping.math.as_deref().or(mapping.text.as_deref())).map(str::to_owned)
    })
    .collect()
}

/// Deserialize a mapping list and construct its lookup map.
///
/// Invalid, truncated, or trailing data returns an error rather than a partial lookup table.
fn deserialize_unicode_mappings(encoded: &[u8]) -> Result<HashMap<String, UnicodeMapping>, &'static str> {
  let (entries, trailing): (Vec<(String, UnicodeMapping)>, _) = postcard::take_from_bytes(encoded).map_err(|_| "invalid Postcard Unicode table")?;
  if !trailing.is_empty() {
    return Err("trailing bytes in Unicode table");
  }
  let mut mappings = HashMap::with_capacity(entries.len());
  for (key, value) in entries {
    // A corrupted table must not silently replace an earlier mapping.
    if mappings.insert(key, value).is_some() {
      return Err("duplicate Unicode mapping key");
    }
  }
  Ok(mappings)
}

/// Decompress and validate the embedded map once; invalid build artifacts are fatal.
fn decode_unicode_mappings() -> HashMap<String, UnicodeMapping> {
  let encoded = miniz_oxide::inflate::decompress_to_vec(UNICODE_TABLES_COMPRESSED).expect("embedded Unicode table decompresses");
  deserialize_unicode_mappings(&encoded).expect("embedded Unicode table contains valid mappings")
}

/// Normalize a TeX spelling and look it up in the build-generated Unicode map.
fn unicode_mapping(latex: &str) -> Option<&'static UnicodeMapping> {
  let key = tex_mapping_key::normalize_tex_mapping_key(latex);
  DECODED_UNICODE_MAPPINGS.get(key.as_ref())
}

#[cfg(test)]
mod unicode_table_tests {
  use super::{DECODED_UNICODE_MAPPINGS, UnicodeMapping, deserialize_unicode_mappings, tex_mapping_key::normalize_tex_mapping_key, unicode_mapping};

  /// Verify every source spelling resolves to its generated mapping after key normalization.
  #[test]
  fn embedded_rows_match_all_source_mappings() {
    let latex: serde_json::Value = serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/latex2unicode.json"))).unwrap();
    let combining: serde_json::Value = serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/combining.json"))).unwrap();
    let mut keys: std::collections::BTreeSet<String> = latex.as_object().unwrap().keys().map(|key| normalize_tex_mapping_key(key).into_owned()).collect();
    keys.extend(combining["tounicode"].as_object().unwrap().keys().map(|name| format!("\\{name}")));
    assert_eq!(DECODED_UNICODE_MAPPINGS.len(), keys.len());
    for key in DECODED_UNICODE_MAPPINGS.keys() {
      assert!(keys.remove(key));
    }
    for (key, value) in latex.as_object().unwrap() {
      let normalized = normalize_tex_mapping_key(key);
      assert_eq!(normalize_tex_mapping_key(&normalized), normalized, "{key}: normalization is not idempotent");
      let mapping = unicode_mapping(key).unwrap_or_else(|| panic!("missing mapping for {key}"));
      for (mode, actual) in [("text", mapping.text.as_deref()), ("math", mapping.math.as_deref())] {
        // A scalar supplies both modes; objects may deliberately omit either mode.
        let expected = value.as_str().or_else(|| value.get(mode).and_then(serde_json::Value::as_str));
        assert_eq!(actual, expected, "{key}: {mode}");
      }
    }
    for (name, mark) in combining["tounicode"].as_object().unwrap() {
      let key = format!("\\{name}");
      assert_eq!(unicode_mapping(&key).and_then(|mapping| mapping.combining.as_deref()), mark.as_str(), "{key}: combining");
    }
    assert!(keys.is_empty());
  }

  /// Normalize equivalent control-token arguments without losing required group boundaries.
  #[test]
  fn unicode_mapping_keys_normalize_control_arguments() {
    for (input, expected) in [
      (r"\mathbb{\Gamma}", r"\mathbb\Gamma"),
      (r"\cyrchar{\'{\CYRG}}", r"\cyrchar{\'\CYRG}"),
      (r"\example{\word}next", r"\example\word next"),
      (r"\example{\word} next", r"\example{\word} next"),
      (r"\example{\first}{\second}", r"\example\first\second"),
      (r"\example{\word other}", r"\example{\word other}"),
      (r"\example{ab}", r"\example{ab}"),
    ] {
      let normalized = normalize_tex_mapping_key(input);
      assert_eq!(normalized, expected, "{input}");
      assert_eq!(normalize_tex_mapping_key(&normalized), expected, "{input}");
    }
    assert_eq!(unicode_mapping(r"\mathbb{\Gamma}").and_then(|mapping| mapping.math.as_deref()), Some("ℾ"));
    assert_eq!(unicode_mapping(r"\mathbb\Gamma").and_then(|mapping| mapping.math.as_deref()), Some("ℾ"));
  }

  /// Reject keys absent from the bundled map.
  #[test]
  fn unicode_map_rejects_unknown_keys() {
    for key in [r"\not_a_unicode_mapping", "", "a mapping that does not exist"] {
      assert!(unicode_mapping(key).is_none(), "{key:?}");
    }
  }

  /// Preserve empty values and reject malformed serialized maps instead of accepting partial data.
  #[test]
  fn unicode_map_validates_serialized_entries() {
    let entries = vec![("key", UnicodeMapping { text: Some(String::new()), math: None, combining: None })];
    let encoded = postcard::to_allocvec(&entries).unwrap();
    let decoded = deserialize_unicode_mappings(&encoded).unwrap();
    let entry = decoded.get("key").unwrap();
    assert_eq!(entry.text.as_deref(), Some(""));
    assert_eq!(entry.math.as_deref(), None);
    assert!(decoded.get("other").is_none());
    assert!(deserialize_unicode_mappings(&encoded[..encoded.len() - 1]).is_err());
    let mut trailing = encoded;
    trailing.push(0);
    assert!(deserialize_unicode_mappings(&trailing).is_err());
    let duplicates = vec![
      ("key", UnicodeMapping { text: None, math: None, combining: None }),
      ("key", UnicodeMapping { text: None, math: None, combining: None }),
    ];
    assert!(deserialize_unicode_mappings(&postcard::to_allocvec(&duplicates).unwrap()).is_err());
  }
}

/// Reconstruct a control sequence and its braced arguments for exact Unicode-table lookup.
fn serialize_control_sequence(name: &str, arguments: &[Vec<Node>]) -> String {
  serialize_control_sequence_with_mode(name, arguments, false)
}

/// Reconstruct a control sequence, converting internal math-script names back to their TeX operators.
/// Lookup mode braces ungrouped arguments; raw-print mode leaves them bare and normalizes layout.
fn serialize_control_sequence_with_mode(name: &str, arguments: &[Vec<Node>], print_raw: bool) -> String {
  let mut source = match name {
    "math^" => "^".to_string(),
    "math_" => "_".to_string(),
    _ => format!("\\{name}"),
  };
  for argument in arguments {
    // Reuse retained source groups; adding another wrapper would change exact mapping keys.
    if matches!(argument.as_slice(), [Node::Group(_, _)]) {
      source.push_str(&serialize_nodes_with_mode(argument, print_raw));
    }
    else if print_raw {
      source.push_str(&serialize_nodes_with_mode(argument, true));
    }
    else {
      source.push('{');
      source.push_str(&serialize_nodes_with_mode(argument, print_raw));
      source.push('}');
    }
  }
  source
}

/// Serialize argument contents, stripping exactly one enclosing AST group when it is the sole node.
fn serialize_argument(argument: &[Node]) -> String {
  match argument {
    [Node::Group(children, _)] => serialize_nodes(children),
    _ => serialize_nodes(argument),
  }
}

/// Reconstruct source from a node sequence, preserving group and control sequence boundaries.
fn serialize_nodes(nodes: &[Node]) -> String {
  serialize_nodes_with_mode(nodes, false)
}

/// Reconstruct TeX with each whitespace or paragraph node normalized to a single space.
fn serialize_print_raw_nodes(nodes: &[Node]) -> String {
  serialize_nodes_with_mode(nodes, true)
}

/// Reconstruct canonical TeX, optionally normalizing layout nodes to spaces for raw field output.
/// This is not lossless source recovery: expansions use their bodies and math delimiters become `$`.
fn serialize_nodes_with_mode(nodes: &[Node], print_raw: bool) -> String {
  nodes
    .iter()
    .map(|node| match node {
      Node::String(text, _) => text.clone(),
      Node::Whitespace(text, _) => {
        if print_raw {
          " ".to_string()
        }
        else {
          text.clone()
        }
      }
      Node::Parbreak(_) => {
        if print_raw {
          " ".to_string()
        }
        else {
          "\n\n".to_string()
        }
      }
      Node::Comment { content, .. } => format!("%{content}"),
      Node::Verb(contents, _) => contents.clone(),
      Node::Group(children, _) => {
        format!("{{{}}}", serialize_nodes_with_mode(children, print_raw))
      }
      Node::Expansion(children, _) => serialize_nodes_with_mode(children, print_raw),
      Node::InlineMath(children, _) => {
        // The AST deliberately unifies dollar, parenthesis, and bracket math delimiters.
        format!("${}$", serialize_nodes_with_mode(children, print_raw))
      }
      Node::Environment { name, content, .. } => {
        format!("\\begin{{{name}}}{}\\end{{{name}}}", serialize_nodes_with_mode(content, print_raw))
      }
      Node::ControlSequence { name, arguments, .. } => serialize_control_sequence_with_mode(name, arguments, print_raw),
    })
    .collect()
}
