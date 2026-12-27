//! Turn HTML fragments into a lossless concrete syntax tree.
//!
//! Every byte of the input belongs to the tree. Text, opening tags, closing tags, comments and
//! stray closing tags each carry a half-open range in bytes and in Unicode scalar values. Join
//! the node slices in document order and you get the exact input back, even when the markup is
//! malformed.
//!
//! Byte offsets let callers slice the original UTF-8 input. Character offsets count Unicode
//! scalar values.
//!
//! The parser reads fragments and recovers from errors. It does not build a browser DOM. It works
//! in one pass with an explicit stack, so nesting depth is limited only by memory.
//!
//! Sanitize the input before you call [`parse`]; see [`crate::sanitize`]. All ranges point into
//! the sanitized input.

/// Names that minimal HTML mode accepts as tags.
///
/// The list holds the simple markup names plus the casing markers the renderer emits.
const MINIMAL_MARKUP_TAGS: &[&str] = &["pre", "script", "span", "nc", "nocase", "sc", "x-smallcaps", "i", "em", "emphasis", "italic", "b", "strong", "sup", "sub", "x-case-protected", "x-case-pending"];

/// Options that control how [`parse`] recognizes tags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ParseOptions {
  /// When `true`, only tags listed in [`MINIMAL_MARKUP_TAGS`] count as markup.
  ///
  /// Every other tag stays in text nodes. When `false`, every well-formed tag counts as markup.
  pub minimal_html: bool,
}

/// The start and end of one source fragment.
///
/// Both ranges are half-open: they include the start and exclude the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SourceRange {
  /// First byte of the fragment, included.
  pub byte_start: usize,
  /// Byte just past the fragment, excluded.
  pub byte_end: usize,
  /// First Unicode scalar value of the fragment, included.
  pub char_start: usize,
  /// Scalar value just past the fragment, excluded.
  pub char_end: usize,
}

impl SourceRange {
  /// Return the source text inside this range.
  ///
  /// `source` is the input that [`parse`] received.
  pub fn slice<'a>(&self, source: &'a str) -> &'a str {
    &source[self.byte_start..self.byte_end]
  }
}

/// One literal text run from the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Text {
  /// Where the text sits in the input.
  pub range: SourceRange,
}

impl Text {
  /// Return the text exactly as it appears in `source`.
  pub fn slice<'a>(&self, source: &'a str) -> &'a str {
    self.range.slice(source)
  }
}

/// One attribute value and the quote around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AttributeValue {
  /// Where the value sits in the input, including its quotes when quoted.
  pub range: SourceRange,
  /// The value text without its quotes. Entities and escapes stay as written.
  pub value: String,
  /// The quote character around the value. `None` means the value was not quoted.
  pub quote: Option<char>,
}

/// One attribute of an opening tag, in source order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Attribute {
  /// Where the attribute sits in the input, from its name through its value if any.
  pub range: SourceRange,
  /// The attribute name in ASCII lowercase.
  pub name: String,
  /// The assigned value. `None` means the tag has no `=` after the name, or the input ended
  /// before a value appeared.
  pub value: Option<AttributeValue>,
}

/// What follows the opening tag of an element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Body {
  /// The opening tag ended with `>` and its child nodes follow.
  Children(Vec<Node>),
  /// The opening tag ended with `/>`, or the name is a void element such as `br`.
  SelfClosing,
  /// The input ended before the opening tag was complete.
  Incomplete,
}

/// One element: an opening tag, its attributes, and its children.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tag {
  /// The whole element, from `<` through its own closing tag.
  ///
  /// An unclosed element ends at the start of the closing tag that closed an enclosing element,
  /// or at the end of the input.
  pub range: SourceRange,
  /// The opening tag, including `<`, its attributes, and `>` when present. It never includes
  /// the body.
  pub open: SourceRange,
  /// The tag name in ASCII lowercase.
  pub name: String,
  /// The attributes in source order.
  pub attributes: Vec<Attribute>,
  /// The children, or why the element has none.
  pub body: Body,
  /// The element's own closing tag, including `</` and `>`. It never includes the body.
  ///
  /// The value is `None` when the element has no closing tag of its own: a void or self-closing
  /// tag, an incomplete opening tag, an element left open at end of input, or an element closed
  /// by an enclosing element's closing tag.
  pub close: Option<SourceRange>,
}

impl Tag {
  /// Return the child nodes, or an empty slice when the tag has none.
  ///
  /// A self-closing tag, a void element, and an incomplete opening tag have no children.
  pub fn children(&self) -> &[Node] {
    match &self.body {
      Body::Children(children) => children,
      Body::SelfClosing | Body::Incomplete => &[],
    }
  }
}

impl Drop for Tag {
  /// Free nested children without recursion.
  ///
  /// This runs only when the tree is dropped, after parsing. It never changes what the tree
  /// contains. Default drop would recurse once per nesting level, and deeply nested input could
  /// then overflow the stack.
  ///
  /// The method moves each child list onto a work stack before that list drops. Each nested tag
  /// then drops with an empty `body`, so every destructor returns at once and the loop handles
  /// the next level.
  fn drop(&mut self) {
    let mut pending = Vec::new();
    // Take this tag's children first so this destructor itself does not recurse.
    if let Body::Children(children) = std::mem::replace(&mut self.body, Body::SelfClosing) {
      pending.push(children);
    }
    while let Some(children) = pending.pop() {
      for mut node in children {
        // Move any nested child list out before `node` drops, so its destructor cannot recurse.
        if let Node::Tag(tag) = &mut node
          && let Body::Children(inner) = std::mem::replace(&mut tag.body, Body::SelfClosing)
        {
          pending.push(inner);
        }
      }
    }
  }
}

/// One node of the fragment tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Node {
  /// Literal source text.
  Text(Text),
  /// An element and its children.
  Tag(Tag),
  /// A complete closing tag that matches no open element.
  ///
  /// The node stays in the tree at the closing tag's source position, in document order.
  UnmatchedClose(SourceRange),
  /// A comment, declaration, processing instruction, or doctype, kept as written.
  ///
  /// The range covers the whole construct, through `-->` or `>`. If the construct is unfinished,
  /// the range ends at the end of the input.
  Comment(SourceRange),
}

/// Parse one HTML fragment into a lossless tree.
///
/// `source` must already be sanitized with [`crate::sanitize`]. Every range in the result points
/// into `source`.
///
/// # Arguments
/// - `source`: The sanitized HTML fragment to parse.
/// - `options`: Which tags to recognize as markup.
///
/// # Returns
/// The root nodes in document order.
///
/// This function never fails. Malformed input becomes text, an [`Node::UnmatchedClose`], or a
/// [`Body::Incomplete`] tag, so no source text is lost.
pub(crate) fn parse(source: &str, options: ParseOptions) -> Vec<Node> {
  let mut parser = Parser {
    source,
    bytes: source.as_bytes(),
    char_offsets: char_offsets(source),
    minimal_html: options.minimal_html,
    pos: 0,
    stack: Vec::new(),
    roots: Vec::new(),
  };
  parser.run();
  parser.roots
}

/// Build a table that maps byte offsets to Unicode scalar positions.
///
/// `offsets[byte]` gives the scalar index for every byte that starts a character.
/// `offsets[source.len()]` gives the total character count.
///
/// Entries for bytes inside a character stay zero. Nothing reads them, because every range starts
/// and ends on a character boundary.
///
/// # Arguments
/// - `source`: The input text to index.
///
/// # Returns
/// A table with one entry per byte offset, plus the final entry for the end of input.
fn char_offsets(source: &str) -> Vec<usize> {
  let mut offsets = vec![0; source.len() + 1];
  let mut count = 0;
  for (byte, _) in source.char_indices() {
    offsets[byte] = count;
    count += 1;
  }
  offsets[source.len()] = count;
  offsets
}

/// Return whether `name` is a void element.
///
/// A void element has no children and no closing tag. `name` must be lowercase, as returned by
/// [`Parser::start_tag`] and [`Parser::closing_tag`].
///
/// # Arguments
/// - `name`: A lowercase element name.
///
/// # Returns
/// `true` when HTML gives this element no content.
fn void_element(name: &str) -> bool {
  matches!(
    name,
    "area" | "base" | "basefont" | "bgsound" | "br" | "col" | "command" | "embed" | "frame" | "hr" | "image" | "img" | "input" | "keygen" | "link" | "meta" | "param" | "source" | "track" | "wbr"
  )
}

/// How the parser reads the content of an element.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ContentMode {
  /// Read markup and collect child nodes.
  Markup,
  /// Keep the content in one text node up to a matching end tag. Do not read tags inside it.
  Text,
  /// Keep the rest of the input in one text node. There is no end tag.
  PlainText,
}

/// Return the content mode for the lowercase element name `name`.
///
/// HTML treats `title` and `textarea` as RCDATA and `style`, `xmp`, `iframe`, `noembed`,
/// `noframes` and `script` as raw text. The tree does not need to tell these apart. Both kinds
/// keep their content as text until a matching end tag.
///
/// # Arguments
/// - `name`: A lowercase element name.
///
/// # Returns
/// The mode that tells the parser how to read this element's content.
fn content_mode(name: &str) -> ContentMode {
  match name {
    // In HTML, `plaintext` has no end tag. Everything after it is text.
    "plaintext" => ContentMode::PlainText,
    "title" | "textarea" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "script" => ContentMode::Text,
    _ => ContentMode::Markup,
  }
}

/// The fields read from one opening tag.
struct StartTag {
  /// The tag name in ASCII lowercase.
  name: String,
  /// The attributes in source order.
  attributes: Vec<Attribute>,
  /// The offset just past the tag, or the end of input when the tag is incomplete.
  end: usize,
  /// `true` when the scan found `>` or `/>`; `false` when the input ended first.
  complete: bool,
  /// `true` when the tag ended with `/>`.
  self_closing: bool,
}

/// An element with a complete opening tag whose children are still being read.
///
/// The parser pushes this frame onto [`Parser::stack`] and adds children to it until its own
/// closing tag, an enclosing element's closing tag, or the end of input arrives.
struct Open {
  /// The element name in ASCII lowercase.
  name: String,
  /// Byte offset of the element's `<`, used to build the final range.
  start: usize,
  /// The opening tag's range, including its attributes and `>`.
  open: SourceRange,
  /// The attributes in source order.
  attributes: Vec<Attribute>,
  /// The children collected so far.
  children: Vec<Node>,
}

/// State for one call to [`parse`].
///
/// `pos` and every byte offset derived from it stay on UTF-8 character boundaries.
struct Parser<'a> {
  /// The sanitized input.
  source: &'a str,
  /// The input as bytes. All delimiter scans look only for ASCII bytes.
  bytes: &'a [u8],
  /// The byte-to-character map, built once per parse.
  char_offsets: Vec<usize>,
  /// When `true`, only [`MINIMAL_MARKUP_TAGS`] count as markup.
  minimal_html: bool,
  /// The next byte offset to read.
  pos: usize,
  /// Open elements whose children are still being read, outermost first.
  stack: Vec<Open>,
  /// Finished root nodes, in document order.
  roots: Vec<Node>,
}

impl<'a> Parser<'a> {
  /// Build a range from two byte offsets.
  ///
  /// `start` and `end` must lie on character boundaries. The result holds both byte and
  /// character offsets.
  fn range(&self, start: usize, end: usize) -> SourceRange {
    SourceRange {
      byte_start: start,
      byte_end: end,
      char_start: self.char_offsets[start],
      char_end: self.char_offsets[end],
    }
  }

  /// Add `node` to the current parent.
  ///
  /// The current parent is the innermost open element. When no element is open, the parent is
  /// the root list. Adjacent text nodes merge; see [`push_node`].
  fn append(&mut self, node: Node) {
    let nodes = match self.stack.last_mut() {
      Some(open) => &mut open.children,
      None => &mut self.roots,
    };
    push_node(nodes, node);
  }

  /// Read the whole input and fill `roots`.
  ///
  /// Each loop step consumes exactly one of these items: a text run, a literal run in minimal
  /// mode, a comment, a declaration, a processing instruction, a closing tag, an opening tag, or
  /// a single `<` that cannot start markup.
  ///
  /// The checks run in this order because a later check relies on an earlier one:
  /// 1. A byte other than `<` starts a text run up to the next `<` or the end of input.
  /// 2. In minimal mode, a `<` that starts no allowed tag becomes a literal run.
  /// 3. `</` starts a closing tag.
  /// 4. `<!` starts a comment or declaration.
  /// 5. `<?` starts a processing instruction.
  /// 6. `<` followed by an ASCII letter starts an opening tag.
  /// 7. Any other `<` becomes one literal text node.
  fn run(&mut self) {
    let len = self.bytes.len();
    while self.pos < len {
      if self.bytes[self.pos] != b'<' {
        // Text runs stop before `<`. UTF-8 continuation bytes are never `<`.
        let start = self.pos;
        while self.pos < len && self.bytes[self.pos] != b'<' {
          self.pos += 1;
        }
        let range = self.range(start, self.pos);
        self.append(Node::Text(Text { range }));
        continue;
      }
      // In minimal mode, unsupported tags stay text. The literal scan stops before the next `<`,
      // so a later allowed tag can still be read.
      if self.minimal_html && !self.minimal_tag() {
        let start = self.pos;
        let end = self.skip_minimal_literal();
        let range = self.range(start, end);
        self.append(Node::Text(Text { range }));
        self.pos = end;
        continue;
      }
      match self.bytes.get(self.pos + 1).copied() {
        Some(b'/') => self.closing(),
        Some(b'!') => {
          let start = self.pos;
          // A comment ends at the first `-->`. Any other declaration ends at the first `>`.
          // An unfinished one runs to the end of input, so no source is lost.
          let end = if self.bytes[start..].starts_with(b"<!--") {
            self.bytes[start + 4..].windows(3).position(|window| window == b"-->").map_or(len, |offset| start + 4 + offset + 3)
          } else {
            self.bytes[start..].iter().position(|&byte| byte == b'>').map_or(len, |offset| start + offset + 1)
          };
          let range = self.range(start, end);
          self.append(Node::Comment(range));
          self.pos = end;
        }
        Some(b'?') => {
          let start = self.pos;
          // A processing instruction ends at the first `>`, like a short declaration.
          let end = self.bytes[start..].iter().position(|&byte| byte == b'>').map_or(len, |offset| start + offset + 1);
          let range = self.range(start, end);
          self.append(Node::Comment(range));
          self.pos = end;
        }
        Some(byte) if byte.is_ascii_alphabetic() => self.opening(),
        _ => {
          // This `<` cannot start markup. Examples: a `<` at the end of input, `<1>`, `</>`, and
          // `</` followed by a non-letter. Keep the `<` as text alone, so the next bytes can
          // still form text or a later tag.
          let start = self.pos;
          self.pos += 1;
          let range = self.range(start, self.pos);
          self.append(Node::Text(Text { range }));
        }
      }
    }
    // Elements still open at the end of input end at the last byte and have no closing tag.
    while !self.stack.is_empty() {
      self.pop(len, None);
    }
  }

  /// Close the innermost open element and add it to its parent.
  ///
  /// # Arguments
  /// - `end`: End offset for the element's range. For a matching closing tag this is the offset
  ///   after `>`. For an end of input this is `source.len()`. For an enclosing element's closing
  ///   tag this is that tag's `<`.
  /// - `close`: The element's own closing tag range, or `None` when the element has no closing
  ///   tag of its own.
  ///
  /// When no element is open, the method returns without adding a node.
  fn pop(&mut self, end: usize, close: Option<SourceRange>) {
    let Some(open) = self.stack.pop() else {
      return;
    };
    let range = self.range(open.start, end);
    let node = Node::Tag(Tag {
      range,
      open: open.open,
      name: open.name,
      attributes: open.attributes,
      body: Body::Children(open.children),
      close,
    });
    self.append(node);
  }

  /// Handle a closing tag candidate at the current `<`.
  ///
  /// The flow has three outcomes:
  /// - When [`Parser::closing_tag`] fails, the tag is malformed or unfinished. Only the `<`
  ///   becomes literal text, so `</1>` and `</>` cannot swallow a later tag.
  /// - When the name matches an open element, every element inside the match closes first.
  ///   Those inner elements end at the closing tag's `<` and keep no closing tag of their own.
  ///   The matching element then closes and records the closing tag range.
  /// - When no open element has the name, the closing tag becomes an [`Node::UnmatchedClose`]
  ///   node at its source position. No element closes.
  ///
  /// In the last two outcomes, `pos` moves past the closing tag.
  fn closing(&mut self) {
    let start = self.pos;
    let Some((name, end)) = self.closing_tag(start) else {
      // Keep the `<` as text and let the loop read the rest as text or as a later tag.
      self.pos += 1;
      let range = self.range(start, self.pos);
      self.append(Node::Text(Text { range }));
      return;
    };
    let close = self.range(start, end);
    match self.stack.iter().rposition(|open| open.name == name) {
      Some(index) => {
        // Close the elements nested inside the matched element before the matched element.
        while self.stack.len() > index + 1 {
          self.pop(start, None);
        }
        self.pop(end, Some(close));
      }
      None => {
        // No open element matches. Keep the tag in tree order without closing anything.
        self.append(Node::UnmatchedClose(close));
      }
    }
    self.pos = end;
  }

  /// Handle an opening tag at the current `<`.
  ///
  /// First, [`Parser::start_tag`] reads the tag. Then the flow picks one of these outcomes:
  /// - If the tag is incomplete, it runs to the end of input. Its `range` and `open` are equal,
  ///   its body is [`Body::Incomplete`], and it has no closing tag.
  /// - If the tag is self-closing or a void element, its body is [`Body::SelfClosing`] and it
  ///   has no closing tag.
  /// - Otherwise the element's content mode decides what happens next:
  ///   - `PlainText`: the rest of the input becomes one text node. There is no closing tag.
  ///   - `Text`: the content becomes one text node up to a matching end tag. Any leading newline
  ///     stays in the text, so the source is recovered exactly.
  ///   - `Markup`: the element goes onto `stack`. Later loop steps add children to it until a
  ///     closing tag or the end of input arrives.
  ///
  /// Every outcome advances `pos` past the source it consumed.
  fn opening(&mut self) {
    let start = self.pos;
    let len = self.bytes.len();
    let StartTag { name, attributes, end, complete, self_closing } = self.start_tag(start);
    let open = self.range(start, end);
    if !complete {
      // The input ended before the tag closed. Take the rest of the input into this node.
      self.pos = len;
      self.append(Node::Tag(Tag {
        range: open,
        open,
        name,
        attributes,
        body: Body::Incomplete,
        close: None,
      }));
      return;
    }
    if self_closing || void_element(&name) {
      // The tag has no children and no closing tag.
      self.pos = end;
      self.append(Node::Tag(Tag {
        range: open,
        open,
        name,
        attributes,
        body: Body::SelfClosing,
        close: None,
      }));
      return;
    }
    match content_mode(&name) {
      ContentMode::PlainText => {
        // `plaintext` has no end tag. Take the rest of the input as one text child.
        let children = if end < len { vec![Node::Text(Text { range: self.range(end, len) })] } else { Vec::new() };
        let range = self.range(start, len);
        self.pos = len;
        self.append(Node::Tag(Tag {
          range,
          open,
          name,
          attributes,
          body: Body::Children(children),
          close: None,
        }));
      }
      ContentMode::Text => {
        // Keep the content verbatim in one text node, including any leading newline, so the
        // source is recovered exactly. Only a matching end tag is recognized.
        let (content_end, close_end, close) = self.scan_text_end(end, &name);
        let children = if content_end > end { vec![Node::Text(Text { range: self.range(end, content_end) })] } else { Vec::new() };
        let range = self.range(start, close_end);
        self.pos = close_end;
        self.append(Node::Tag(Tag {
          range,
          open,
          name,
          attributes,
          body: Body::Children(children),
          close,
        }));
      }
      ContentMode::Markup => {
        // Push a frame. Later loop steps add children to this frame's child list.
        self.pos = end;
        self.stack.push(Open { name, start, open, attributes, children: Vec::new() });
      }
    }
  }

  /// Read a complete closing tag that starts at `start`.
  ///
  /// Text after the tag name is skipped up to `>`. This ignores trailing spaces and
  /// attribute-like text. A `<` before `>` cancels the candidate, so a malformed tag cannot
  /// swallow a later opener.
  ///
  /// # Arguments
  /// - `start`: Byte offset of the closing tag's `<`.
  ///
  /// # Returns
  /// The tag name in ASCII lowercase and the offset just past `>`. Returns `None` when the tag
  /// is malformed or unfinished; the caller then keeps the `<` as literal text.
  fn closing_tag(&self, start: usize) -> Option<(String, usize)> {
    let len = self.bytes.len();
    let mut i = start + 2;
    // A closing tag name must start with an ASCII letter. Anything else, such as `</1>` or
    // `</>`, is text.
    if !self.bytes.get(i).is_some_and(u8::is_ascii_alphabetic) {
      return None;
    }
    let name_start = i;
    while i < len && !self.bytes[i].is_ascii_whitespace() && !matches!(self.bytes[i], b'>' | b'/' | b'<') {
      i += 1;
    }
    let name_end = i;
    let name = self.source[name_start..name_end].to_ascii_lowercase();
    while i < len && self.bytes[i].is_ascii_whitespace() {
      i += 1;
    }
    if i < len && self.bytes[i] == b'>' {
      return Some((name, i + 1));
    }
    if i >= len || self.bytes[i] == b'<' {
      // Unfinished closing tags, and candidates followed by another opener, stay text.
      return None;
    }
    // Skip trailing attribute-like text up to `>`. A `<` cancels the candidate.
    while i < len && !matches!(self.bytes[i], b'>' | b'<') {
      i += 1;
    }
    if i < len && self.bytes[i] == b'>' { Some((name, i + 1)) } else { None }
  }

  /// Read an opening tag that starts at `start`.
  ///
  /// The caller ensures `start` points at a `<` followed by an ASCII letter. The scan reads the
  /// name and the attributes up to `>` or `/>`, or up to the end of input when the tag is
  /// incomplete.
  ///
  /// A quoted attribute value may contain `>` and `<`. An unquoted value ends at ASCII
  /// whitespace, at `>`, or at a `/` directly before `>`, so `<a href=x/>` is a self-closing
  /// tag.
  ///
  /// # Arguments
  /// - `start`: Byte offset of the opening tag's `<`.
  ///
  /// # Returns
  /// The tag fields and the offset where the scan stopped.
  fn start_tag(&self, start: usize) -> StartTag {
    let len = self.bytes.len();
    let mut i = start + 1;
    let name_start = i;
    // Tag names end at ASCII whitespace, `/`, or `>`. Any other byte, including `<`, stays in the
    // name. This matches HTML name reading and keeps the source intact.
    while i < len && !self.bytes[i].is_ascii_whitespace() && !matches!(self.bytes[i], b'/' | b'>') {
      i += 1;
    }
    let name = self.source[name_start..i].to_ascii_lowercase();
    let mut attributes = Vec::new();
    let mut self_closing = false;
    let mut complete = false;
    loop {
      while i < len && self.bytes[i].is_ascii_whitespace() {
        i += 1;
      }
      if i >= len {
        // The input ended inside the tag. The tag stays incomplete.
        break;
      }
      match self.bytes[i] {
        b'>' => {
          i += 1;
          complete = true;
          break;
        }
        b'/' if i + 1 < len && self.bytes[i + 1] == b'>' => {
          i += 2;
          complete = true;
          self_closing = true;
          break;
        }
        // A slash that is not part of `/>` is a stray delimiter between attributes. Skip it.
        b'/' => i += 1,
        _ => {
          let attr_start = i;
          // Attribute names end at ASCII whitespace, `=`, `/`, or `>`.
          while i < len && !self.bytes[i].is_ascii_whitespace() && !matches!(self.bytes[i], b'=' | b'/' | b'>') {
            i += 1;
          }
          if i == attr_start {
            // A leading `=` has no name. Skip it so the scan always moves forward.
            i += 1;
            continue;
          }
          let attr_name_end = i;
          while i < len && self.bytes[i].is_ascii_whitespace() {
            i += 1;
          }
          let mut value = None;
          if i < len && self.bytes[i] == b'=' {
            i += 1;
            while i < len && self.bytes[i].is_ascii_whitespace() {
              i += 1;
            }
            if i < len {
              let quote = self.bytes[i];
              if quote == b'"' || quote == b'\'' {
                let value_start = i;
                i += 1;
                let content_start = i;
                while i < len && self.bytes[i] != quote {
                  i += 1;
                }
                let content_end = i;
                // An unfinished quoted value runs to the end of input. Its range keeps the
                // opening quote and has no closing quote.
                if i < len {
                  i += 1;
                }
                value = Some(AttributeValue {
                  range: self.range(value_start, i),
                  value: self.source[content_start..content_end].to_string(),
                  quote: Some(char::from(quote)),
                });
              } else {
                let value_start = i;
                // An unquoted value stops at whitespace, at `>`, or at a `/` before `>`.
                while i < len && !self.bytes[i].is_ascii_whitespace() && self.bytes[i] != b'>' && !(self.bytes[i] == b'/' && self.bytes.get(i + 1) == Some(&b'>')) {
                  i += 1;
                }
                value = Some(AttributeValue {
                  range: self.range(value_start, i),
                  value: self.source[value_start..i].to_string(),
                  quote: None,
                });
              }
            }
            // When the input ends right after `=`, the attribute keeps `value: None`.
          }
          attributes.push(Attribute {
            range: self.range(attr_start, i),
            name: self.source[attr_start..attr_name_end].to_ascii_lowercase(),
            value,
          });
        }
      }
    }
    StartTag { name, attributes, end: i, complete, self_closing }
  }

  /// Find the end tag for a text-mode element.
  ///
  /// The scan looks for `</`, then `name` in ASCII case-insensitive form, then optional ASCII
  /// whitespace, then `>`. When that matches, the end tag is found. When no match reaches `>`,
  /// the content runs to the end of input.
  ///
  /// The scan tries every `<` in turn. A candidate that does not finish with `>` therefore stays
  /// text, and a later valid end tag can still match. For example, `</script</script >` closes at
  /// the second tag.
  ///
  /// # Arguments
  /// - `content_start`: Byte offset just past the opening tag.
  /// - `name`: The element name in ASCII lowercase.
  ///
  /// # Returns
  /// The offset where the content ends, the offset past the end tag (or the end of input), and
  /// the end tag's range when one was found.
  fn scan_text_end(&self, content_start: usize, name: &str) -> (usize, usize, Option<SourceRange>) {
    let len = self.bytes.len();
    let name = name.as_bytes();
    let mut i = content_start;
    while i + 2 <= len {
      if self.bytes[i] == b'<' && self.bytes[i + 1] == b'/' {
        let mut j = i + 2;
        if j + name.len() <= len && self.bytes[j..j + name.len()].eq_ignore_ascii_case(name) {
          j += name.len();
          let mut k = j;
          while k < len && self.bytes[k].is_ascii_whitespace() {
            k += 1;
          }
          if k < len && self.bytes[k] == b'>' {
            return (i, k + 1, Some(self.range(i, k + 1)));
          }
        }
      }
      i += 1;
    }
    (len, len, None)
  }

  /// Return whether the `<` at `pos` starts a tag that minimal HTML mode accepts.
  ///
  /// The name match ignores ASCII case. The whole delimited name must match a list entry, so an
  /// allowlisted prefix such as `i` never accepts a longer tag such as `input`.
  ///
  /// # Returns
  /// `true` when the tag is allowed and can be read as markup; `false` when it must stay text.
  fn minimal_tag(&self) -> bool {
    let len = self.bytes.len();
    // A `<` at the very end of input cannot start a tag.
    if self.pos + 1 >= len {
      return false;
    }
    let mut start = self.pos + 1;
    let closing = self.bytes.get(start) == Some(&b'/');
    if closing {
      start += 1;
    }
    let mut end = start;
    // Names end at whitespace, `/`, `>` or `<`.
    while self.bytes.get(end).is_some_and(|byte| !byte.is_ascii_whitespace() && !matches!(*byte, b'/' | b'>' | b'<')) {
      end += 1;
    }
    // Compare the full delimited name. An allowlisted prefix must not admit a longer tag.
    if !MINIMAL_MARKUP_TAGS.iter().any(|name| self.bytes[start..end].eq_ignore_ascii_case(name.as_bytes())) {
      return false;
    }
    // A name followed directly by `<` is text. This keeps `<i<sup>` from eating the later `<sup>`.
    if self.bytes.get(end) == Some(&b'<') {
      return false;
    }
    if closing {
      let mut end = end;
      while self.bytes.get(end).is_some_and(|byte| byte.is_ascii_whitespace()) {
        end += 1;
      }
      // Closing tags accept only trailing whitespace before `>` or the end of input. Any other
      // suffix, such as `</i extra>`, stays text.
      return self.bytes.get(end).is_none_or(|byte| *byte == b'>');
    }
    true
  }

  /// Advance over unsupported markup while leaving a later nested opener visible.
  ///
  /// The caller ensures `pos` points at a `<` that [`Parser::minimal_tag`] rejected. The result
  /// is the offset where the literal run ends, exclusive.
  ///
  /// A complete comment is always skipped as one literal span, even if it looks like it holds
  /// tags. For anything else, the scan tracks quotes. An unquoted `>` ends the candidate and
  /// belongs to the literal run. An unquoted `<` ends the literal run before itself, so a later
  /// allowed tag can still parse. When input ends inside a quote, an opening angle bracket seen
  /// inside that quote ends the run instead, so an unfinished quote cannot hide a later tag.
  ///
  /// # Returns
  /// The byte offset where the literal run ends, exclusive.
  fn skip_minimal_literal(&self) -> usize {
    let len = self.bytes.len();
    let start = self.pos;
    // A complete comment is literal as a whole, including any apparent tags inside it.
    if self.bytes[start..].starts_with(b"<!--") {
      if let Some(offset) = self.bytes[start + 4..].windows(3).position(|window| window == b"-->") {
        return start + 4 + offset + 3;
      }
    }
    let mut quote = None;
    let mut nested = None;
    let mut i = start + 1;
    while i < len {
      let byte = self.bytes[i];
      match (quote, byte) {
        (Some(delimiter), byte) if delimiter == byte => quote = None,
        // Remember the first opener inside a quote so malformed markup can recover there.
        (Some(_), b'<') => {
          nested.get_or_insert(i);
        }
        (Some(_), _) => {}
        (None, b'\'' | b'"') => quote = Some(byte),
        // Outside quotes, `>` finishes this candidate while `<` starts the next one.
        (None, b'>') => return i + 1,
        (None, b'<') => return i,
        _ => {}
      }
      i += 1;
    }
    // An unfinished quote must not swallow a later valid opening tag.
    nested.unwrap_or(len)
  }
}

/// Add `node` to the end of `nodes`.
///
/// When `node` is text and the last node is text that ends where `node` starts, the last node
/// grows to cover `node`. One text run that the parser built in pieces therefore stays one text
/// node. The joined range still covers exactly the same source, so recovery stays lossless.
fn push_node(nodes: &mut Vec<Node>, node: Node) {
  if let Node::Text(text) = &node
    && let Some(Node::Text(previous)) = nodes.last_mut()
    && previous.range.byte_end == text.range.byte_start
  {
    previous.range.byte_end = text.range.byte_end;
    previous.range.char_end = text.range.char_end;
    return;
  }
  nodes.push(node);
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Join the source slice of every leaf in document order.
  ///
  /// The walk uses an explicit stack, so the helper works on deep trees without recursion.
  fn leaves(nodes: &[Node], source: &str) -> String {
    /// One pending step of the walk.
    enum Step<'a> {
      /// Visit a node, then its children.
      Node(&'a Node),
      /// Emit a closing tag after the element's children.
      Close(&'a SourceRange),
    }
    let mut output = String::new();
    let mut pending: Vec<Step> = nodes.iter().rev().map(Step::Node).collect();
    while let Some(step) = pending.pop() {
      match step {
        Step::Close(close) => output.push_str(close.slice(source)),
        Step::Node(Node::Text(text)) => output.push_str(text.slice(source)),
        Step::Node(Node::Tag(tag)) => {
          output.push_str(tag.open.slice(source));
          // Push the closing step before the children so it runs after they are emitted.
          if let Some(close) = &tag.close {
            pending.push(Step::Close(close));
          }
          if let Body::Children(children) = &tag.body {
            pending.extend(children.iter().rev().map(Step::Node));
          }
        }
        Step::Node(Node::UnmatchedClose(range) | Node::Comment(range)) => output.push_str(range.slice(source)),
      }
    }
    output
  }

  /// Return the first root as a tag, or fail the test when it is not a tag.
  fn root_tag(nodes: &[Node]) -> &Tag {
    match &nodes[0] {
      Node::Tag(tag) => tag,
      other => panic!("expected tag, got {other:?}"),
    }
  }

  /// Check that parsing gives the source back for well-formed and malformed fragments.
  ///
  /// Each sample runs in full and minimal mode. The leaves must rebuild the input exactly.
  #[test]
  fn round_trips_source() {
    for source in [
      "",
      "plain text",
      "\u{00e9}<",
      "<b>x</b>",
      "<b>x",
      "<div><b>x</div>tail</unknown>",
      "<a>text</a",
      "</div>",
      "<1>x</1>",
      "</>",
      r"<\\broken><b>bold</b>",
      "<b>x",
      "<b title='>'>One</b> </nc> <i",
      "<!-- comment -->",
      "<!-- unfinished",
      "<!---->",
      "<!-->",
      "<!doctype html>",
      "<!>",
      "<?pi?>",
      "<widget title=\"a > b\"><I class='x'>word</I></widget>&amp;",
      "before <broken <i>valid</i> after",
      "before <broken attr=\"unfinished <i>valid</i> after",
      "<i<sup>x</sup>",
      "<i>x</i extra>",
      "unfinished <unknown",
      "<script>a</not-script>b</script><b>word</b>",
      "<script>x</script",
      "<script>x</script ",
      "<textarea>\nhello</textarea>",
      "<plaintext><b>x</b></plaintext><p>after</p>",
      "<ul><li>a<li>b</ul>",
      "<a href=\"x",
      "<a x=",
      "<div a1 b2=c3 d4 = e5 f6='g7' h8=\"i9\" />",
      "<p>\u{65e5}\u{672c}\u{8a9e}<br></br><img></img></p>",
      "<DIV data='\u{00e9}\u{1f980}'>x</DIV>",
      "<a><b  ",
      "<a><!-- unfinished",
      "<<>>",
      "<b/>x",
      "<a href=x/>y",
    ] {
      for minimal_html in [false, true] {
        let nodes = parse(source, ParseOptions { minimal_html });
        assert_eq!(leaves(&nodes, source), source, "{source:?} minimal={minimal_html}");
      }
    }
  }

  /// Check that deep nesting neither recurses nor truncates the tree.
  ///
  /// The sample nests 10,000 tags. The leaves must rebuild the source, and the innermost element
  /// must sit at the full depth.
  #[test]
  fn deep_nesting_round_trips() {
    let depth = 10_000;
    let source = format!("{}x{}", "<b>".repeat(depth), "</b>".repeat(depth));
    let nodes = parse(&source, ParseOptions::default());
    assert_eq!(leaves(&nodes, &source), source);
    // Walk down to the innermost element to prove the tree kept the full depth.
    let mut nested = root_tag(&nodes);
    for _ in 1..depth {
      nested = match &nested.children()[0] {
        Node::Tag(tag) => tag,
        other => panic!("expected nested tag, got {other:?}"),
      };
    }
    assert_eq!(
      nested.children()[0],
      Node::Text(Text {
        range: SourceRange {
          byte_start: 3 * depth as usize,
          byte_end: 3 * depth as usize + 1,
          char_start: 3 * depth as usize,
          char_end: 3 * depth as usize + 1
        }
      })
    );
  }

  /// Check that unmatched closing tags stay at their source position.
  ///
  /// A closing tag for an ancestor closes the elements inside it first. Those inner elements end
  /// before the closing tag and keep no closing tag. A closing tag that matches nothing becomes
  /// an [`Node::UnmatchedClose`] sibling at the point where it appears.
  #[test]
  fn unmatched_closings_are_positioned() {
    let source = "<div><b>x</div>tail</unknown>";
    let nodes = parse(source, ParseOptions::default());
    assert_eq!(nodes.len(), 3);
    let div = root_tag(&nodes);
    assert_eq!(div.close.map(|close| close.slice(source).to_string()), Some("</div>".into()));
    let Body::Children(children) = &div.body else { panic!("expected children") };
    assert_eq!(children.len(), 1);
    let bold = match &children[0] {
      Node::Tag(tag) => tag,
      other => panic!("expected b tag, got {other:?}"),
    };
    // The intervening `<b>` ends before the ancestor's closing tag and stays unclosed.
    assert!(bold.close.is_none());
    assert_eq!(bold.range.slice(source), "<b>x");
    assert_eq!(bold.open.slice(source), "<b>");
    assert!(matches!(&nodes[1], Node::Text(text) if text.slice(source) == "tail"));
    assert!(matches!(&nodes[2], Node::UnmatchedClose(range) if range.slice(source) == "</unknown>"));
  }

  /// Check how a stray closing tag and an unfinished closing tag appear in the tree.
  ///
  /// A complete stray closing tag becomes an [`Node::UnmatchedClose`] node inside the enclosing
  /// element. A closing tag without `>` stays literal text, merged into the text before it.
  #[test]
  fn stray_and_incomplete_closings() {
    let nodes = parse("<b>x</nc>y", ParseOptions::default());
    let Body::Children(children) = &root_tag(&nodes).body else { panic!("expected children") };
    assert!(matches!(&children[1], Node::UnmatchedClose(range) if range.slice("<b>x</nc>y") == "</nc>"));
    assert!(matches!(&children[2], Node::Text(text) if text.slice("<b>x</nc>y") == "y"));

    let source = "<div>text</div";
    let nodes = parse(source, ParseOptions::default());
    let div = root_tag(&nodes);
    assert!(div.close.is_none());
    let Body::Children(children) = &div.body else { panic!("expected children") };
    assert!(matches!(&children[0], Node::Text(text) if text.slice(source) == "text</div"));
  }

  /// Check the open and close tag ranges in bytes and in characters around multibyte text.
  ///
  /// Each range covers the tag delimiters and the attributes, and leaves out the body. Attribute
  /// names are lowercase, and quoted values exclude their quotes. An unclosed element ends at the
  /// end of input and has no close range.
  #[test]
  fn open_and_close_ranges_in_bytes_and_chars() {
    let source = "\u{1f980}<DiV a='\u{00e9}'><br>text</dIv >";
    let nodes = parse(source, ParseOptions::default());
    let div = match &nodes[1] {
      Node::Tag(tag) => tag,
      other => panic!("expected tag, got {other:?}"),
    };
    for (range, text) in [(div.open, "<DiV a='\u{00e9}'>"), (div.close.expect("expected close"), "</dIv >")] {
      assert_eq!(range.slice(source), text);
      let start = source.find(text).expect("tag text in source");
      assert_eq!((range.byte_start, range.byte_end), (start, start + text.len()));
      assert_eq!((range.char_start, range.char_end), (source[..start].chars().count(), source[..start + text.len()].chars().count()));
    }
    let attribute = &div.attributes[0];
    assert_eq!((attribute.name.as_str(), attribute.value.as_ref().map(|value| value.value.as_str())), ("a", Some("\u{00e9}")));
    assert_eq!(attribute.value.as_ref().unwrap().quote, Some('\''));
    let unclosed = parse("<a>text</a", ParseOptions::default());
    assert!(root_tag(&unclosed).close.is_none());
  }

  /// Check that minimal mode keeps unsupported tags as text and still reads allowed nested tags.
  ///
  /// The same sample in full mode reads the unsupported wrapper as a tag.
  #[test]
  fn minimal_mode_preserves_other_markup() {
    let source = "\u{1f600}<widget title=\"a > b\"><I class='x'>word</I></widget>&amp;";
    let ast = parse(source, ParseOptions { minimal_html: true });
    assert_eq!(ast.len(), 3);
    let Node::Text(before) = &ast[0] else { panic!("expected literal opening tag") };
    assert_eq!(before.slice(source), "\u{1f600}<widget title=\"a > b\">");
    let italic = root_tag(&ast[1..]);
    assert_eq!(italic.name, "i");
    assert_eq!(italic.open.slice(source), "<I class='x'>");
    assert_eq!(italic.close.unwrap().slice(source), "</I>");
    let Node::Text(after) = &ast[2] else { panic!("expected literal closing tag") };
    assert_eq!(after.slice(source), "</widget>&amp;");
    assert!(matches!(parse(source, ParseOptions::default())[1], Node::Tag(_)));
  }

  /// Check that text-mode elements keep their content verbatim in one text node.
  ///
  /// A fake end tag stays text. An unfinished end tag stays text too. A leading newline after
  /// `<textarea>` stays in the content, so the source is recovered exactly.
  #[test]
  fn raw_text_content() {
    let source = "<script>a</not-script>b</script><b>word</b>";
    let ast = parse(source, ParseOptions::default());
    let script = root_tag(&ast);
    let Body::Children(children) = &script.body else { panic!("expected children") };
    assert!(matches!(&children[0], Node::Text(text) if text.slice(source) == "a</not-script>b"));
    assert_eq!(script.close.unwrap().slice(source), "</script>");
    let source = "<textarea>\nhello</textarea>";
    let ast = parse(source, ParseOptions::default());
    let Body::Children(children) = &root_tag(&ast).body else { panic!("expected children") };
    assert!(matches!(&children[0], Node::Text(text) if text.slice(source) == "\nhello"));
  }
}
