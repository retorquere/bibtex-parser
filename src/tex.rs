//! Parse field fragments into a source-spanned TeX AST, then render them according to field mode.
//! Parsing owns groups, environments, control sequence arguments, and literal control sequence boundaries. Rendering
//! owns Unicode conversion, supported markup, and unsupported-control sequence policy. The casing module
//! runs afterward, using temporary root-group markers to restore author-supplied case protection.

use crate::casing::{CaseProtection, needs_case_protection};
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
#[cfg(test)]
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
          let arguments = self.argument(math, environment_end).map(|argument| vec![argument]).unwrap_or_default();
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
            let whitespace_has_line_break = content.contains('\n');
            comment_start = self.char_index(span.start.offset);
            leading_whitespace = !whitespace_has_line_break;
            sameline &= !whitespace_has_line_break;
            nodes.pop();
          }
          let content_start = self.position + 1;
          while self.position < self.chars.len() && self.chars[self.position] != '\n' {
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
              _ => break,
            }
            while lookahead < self.chars.len() && !matches!(self.chars[lookahead], '\n') && self.chars[lookahead].is_whitespace() {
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
        ch if ch.is_ascii_whitespace() && !matches!(ch, '\n') => {
          self.flush_text(&mut nodes, &mut text, &mut text_start);
          let start = self.position;
          let mut whitespace = String::new();
          while self.position < self.chars.len() && self.chars[self.position].is_ascii_whitespace() && !matches!(self.chars[self.position], '\n') {
            whitespace.push(self.chars[self.position]);
            self.position += 1;
          }
          Self::push_whitespace(&mut nodes, whitespace, self.span(start, self.position));
        }
        '\n' => {
          self.flush_text(&mut nodes, &mut text, &mut text_start);
          let start = self.position;
          let mut line_breaks = 0;
          while self.position < self.chars.len() {
            match self.chars[self.position] {
              '\n' => {
                line_breaks += 1;
                self.position += 1;
              }
              _ => break,
            }
            while self.position < self.chars.len() && !matches!(self.chars[self.position], '\n') && self.chars[self.position].is_whitespace() {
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
      if let Some(argument) = self.argument(math, environment_end) {
        arguments.push(argument);
      }
      self.skip_argument_space();
      if self.skip_optional_bracket_argument() {
        self.skip_argument_space();
        self.skip_optional_bracket_argument();
      }
      self.skip_argument_space();
      if let Some(argument) = self.argument(math, environment_end) {
        arguments.push(argument);
      }
      return Node::ControlSequence { name, arguments, span: control_sequence_span };
    }

    let arity = narguments(&name, math.is_some());
    for _ in 0..arity {
      // Whitespace separates the control sequence name from either a group or one unbraced token.
      self.skip_argument_space();
      let Some(argument) = self.argument(math, environment_end) else {
        break;
      };
      arguments.push(argument);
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
    if self.chars[self.position] != '\n' {
      return;
    }

    let start = self.position;
    self.position += 1;
    while self.position < self.chars.len() && matches!(self.chars[self.position], ' ' | '\t') {
      self.position += 1;
    }
    if self.chars.get(self.position) == Some(&'\n') {
      // Rewind the first line ending too, so argument parsing cannot swallow a paragraph boundary.
      self.position = start;
    }
  }

  /// Parse a braced control sequence argument, nested control sequence, or single-token argument.
  ///
  /// Braced arguments remain `Group` nodes so rendering can preserve their structure and use
  /// root groups for title case protection. Malformed groups retain a literal opening brace
  /// followed by the content parsed so far; ignored empty control sequences contribute no argument node.
  /// Return `None` when EOF or the current group's closing brace means no argument token is present.
  fn argument(&mut self, math: Option<MathDelimiter>, environment_end: Option<&str>) -> Option<Vec<Node>> {
    if self.position >= self.chars.len() || self.chars[self.position] == '}' {
      // The enclosing sequence owns a closing brace; leave it unconsumed for group recovery.
      return None;
    }

    // Keep balanced braces as a Group; the source delimiters are structural, not field text.
    if self.chars[self.position] == '{' {
      let start = self.position;
      self.position += 1;
      let (mut content, matched) = self.sequence(true, math, environment_end);
      if !matched {
        content.insert(0, Node::String("{".to_string(), self.span(start, start + 1)));
        Some(content)
      }
      else {
        Some(vec![Node::Group(content, self.span(start, self.position))])
      }
    // An unbraced argument may itself be a control sequence; otherwise it consumes one character.
    }
    else if self.chars[self.position] == '\\' {
      let node = self.parse_control_sequence(math, environment_end);
      Some(if matches!(&node, Node::Expansion(children, _) if children.is_empty()) { Vec::new() } else { vec![node] })
    }
    else {
      let start = self.position;
      let ch = self.chars[self.position];
      self.position += 1;
      Some(vec![Node::String(ch.to_string(), self.span(start, self.position))])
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
#[cfg(test)]
pub(crate) fn parse(source: &str) -> Ast {
  let mut parser = Parser::new_with_control_sequence_definitions(source, HashMap::new());
  let span = parser.span(0, parser.chars.len());
  let (content, _) = parser.sequence(false, None, None);
  Ast { content, span }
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
        rendered = format!("<x-case-pending>{rendered}</x-case-pending>");
      }
      else if protect_group && self.case_protection.enabled() && needs_case_protection(&rendered) {
        rendered = format!("<x-case-protected>{rendered}</x-case-protected>");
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
    .replace("<x-case-protected>", "<span class=\"nocase\">")
    .replace("</x-case-protected>", "</span>")
    .replace("<x-smallcaps>", "<span style=\"font-variant:small-caps;\">")
    .replace("</x-smallcaps>", "</span>")
}

const MARKUP_WRAPPERS: [(&str, &str); 5] = [("<i>", "</i>"), ("<b>", "</b>"), ("<code>", "</code>"), ("<x-smallcaps>", "</x-smallcaps>"), ("<x-case-protected>", "</x-case-protected>")];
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
      text = format!("<x-smallcaps>{text}</x-smallcaps>");
    }
    if self.code {
      text = format!("<code>{text}</code>");
    }
    text
  }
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
          format!("<x-case-pending>{rendered}</x-case-pending>")
        }
        else if context.title_case_protection && !context.protected_ancestor && self.case_protection.enabled() && needs_case_protection(&rendered) {
          format!("<x-case-protected>{rendered}</x-case-protected>")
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
          format!("<x-case-pending>{rendered}</x-case-pending>")
        }
        else if protect_argument && self.case_protection.enabled() && needs_case_protection(&rendered) {
          format!("<x-case-protected>{rendered}</x-case-protected>")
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
          format!("<x-case-pending>{content}</x-case-pending>")
        }
        else if context.title_case_protection && case_protection.enabled() {
          format!("<x-case-protected>{content}</x-case-protected>")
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
          return format!("<x-case-protected>{url}</x-case-protected>");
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
        return if content.is_empty() { String::new() } else { format!("<x-smallcaps>{content}</x-smallcaps>") };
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
          content = format!("<x-case-pending>{content}</x-case-pending>");
        }
        else if protected_root_argument && self.case_protection.enabled() && needs_case_protection(&content) {
          content = format!("<x-case-protected>{content}</x-case-protected>");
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
