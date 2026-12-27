//! Convert HTML or pseudo-HTML into LaTeX.
//!
//! The converter replaces configured quote pairs, parses the input, builds text and formatting
//! fragments, then renders them. It applies title casing to eligible text before rendering.
//! Raw script and LaTeX-pre content bypass text conversion. The result also lists packages used.

#[cfg(test)]
use crate::MapOptions;
use crate::TransformConfig;
use crate::htmlparser::{self, Node, ParseOptions, Tag};
use crate::unicode_to_latex::{Markup, Transform as UnicodeTransform, TranslateOptions, Translation, expand_compatibility_ligatures, replace_control_sequence_spacers};
#[cfg(any(test, target_arch = "wasm32"))]
use crate::{ConversionMode, Transform};
use indexmap::IndexSet;
use unicode_general_category::{GeneralCategory as Category, get_general_category};
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::prelude::*;

/// Settings for one text or markup conversion.
#[derive(Clone, Debug)]
pub struct TransformOptions {
  /// Parse input as HTML instead of the smaller pseudo-HTML format.
  pub html: bool,
  /// Select the markup format. `None` uses the `html` setting.
  pub markup: Option<Markup>,
  /// Put braces around math output.
  pub bracemath: bool,
  /// Package names to include in the output, without duplicates.
  pub packages: Vec<String>,
  /// Infer which text needs case protection and protect formatting commands.
  pub case_protection: bool,
  /// Apply title casing to eligible text.
  pub title_case: bool,
  /// Use creator grouping and keep names in their original case.
  pub creator: bool,
  /// Keep control-sequence boundary markers for resolution after text is joined.
  pub control_sequence_spacers: bool,
}

impl Default for TransformOptions {
  /// Disable optional transformations except title casing, which is enabled by default.
  fn default() -> Self {
    Self {
      html: false,
      markup: None,
      bracemath: true,
      packages: Vec::new(),
      case_protection: false,
      title_case: true,
      creator: false,
      control_sequence_spacers: false,
    }
  }
}

/// Converted LaTeX and the packages or alternatives it uses.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize))]
pub struct LatexOutput {
  /// Converted LaTeX.
  pub latex: String,
  /// Package requirements and alternatives for used stopgaps, without duplicates.
  /// Alternatives are suggestions; the output does not require them.
  pub packages: Vec<String>,
}

/// JavaScript interface for Unicode and markup conversion.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
pub struct JsTransform(Transform);

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
impl JsTransform {
  /// Create a converter from JavaScript settings and custom mappings.
  ///
  /// Returns an error for an unknown mode, invalid mappings, or invalid configuration.
  /// Math spans use math mappings; `math_alpha_num` also enables them for non-creator text.
  #[wasm_bindgen(constructor)]
  pub fn new(mode: &str, bibtex: bool, brace_protection: bool, math_alpha_num: bool, quotes: &str, mappings: JsValue) -> Result<JsTransform, JsError> {
    let mode = match mode {
      "bibtex-minimal" => ConversionMode::BibTeXMinimal,
      "biblatex-minimal" => ConversionMode::BibLaTeXMinimal,
      "bibtex" => ConversionMode::BibTeX,
      "bibtex-creator" => ConversionMode::BibTeXCreator,
      "biblatex" => ConversionMode::BibLaTeX,
      _ => return Err(JsError::new(&format!("unknown transform mode: {mode}"))),
    };
    let mappings = serde_wasm_bindgen::from_value(mappings).map_err(|error| JsError::new(&error.to_string()))?;
    let config = TransformConfig {
      mode,
      bibtex,
      brace_protection,
      math_alpha_num,
      quotes: quotes.to_owned(),
      mappings,
    };
    Ok(Self(Transform::new(config).map_err(|error| JsError::new(&error))?))
  }

  /// Convert one fragment and return its LaTeX and package information.
  ///
  /// Returns an error if the markup setting is unknown, conversion fails, or the result
  /// cannot be passed back to JavaScript.
  pub fn translate(&self, source: &str, html: bool, markup: Option<String>, bracemath: bool, case_protection: bool, title_case: bool, creator: bool, control_sequence_spacers: bool) -> Result<JsValue, JsValue> {
    let markup = match markup.as_deref() {
      None => None,
      Some("none") => Some(Markup::None),
      Some("minimal") => Some(Markup::Minimal),
      Some("full") => Some(Markup::Full),
      Some(mode) => return Err(JsValue::from_str(&format!("unknown markup mode: {mode}"))),
    };
    let options = TransformOptions {
      html,
      markup,
      bracemath,
      case_protection,
      title_case,
      creator,
      control_sequence_spacers,
      ..TransformOptions::default()
    };
    let output = self.0.tolatex(source, options).map_err(|error| JsValue::from_str(&error))?;
    serde_wasm_bindgen::to_value(&output).map_err(|error| JsValue::from_str(&error.to_string()))
  }
}

/// A formatting wrapper and its children in the intermediate fragment tree.
#[derive(Clone, Default)]
struct Element {
  prefix: String,
  suffix: String,
  protect: bool,
  discard: bool,
  line_break: bool,
  smallcaps: bool,
  relax: bool,
  enquote: bool,
  math: bool,
  children: Vec<Fragment>,
}

/// Keep structured LaTeX output pieces separate until title casing and protection hoisting are complete.
///
/// Text offsets are Unicode scalar indices in the collected title.
#[derive(Clone)]
enum Fragment {
  Element(Element),
  Text { value: String, offset: usize, title_case: bool },
  Raw(String),
}

/// Mutable state belonging to one conversion, not shared between calls.
struct Builder<'a> {
  config: &'a TransformConfig,
  options: &'a TransformOptions,
  transform: &'a UnicodeTransform,
  source: &'a str,
  // Title-case the text as a whole; each fragment's offset locates its cased text.
  title: String,
  title_start: bool,
}

/// State required while rendering the intermediate tree.
struct Renderer<'a, 'b> {
  builder: &'a Builder<'a>,
  translation: Translation<'b>,
  title: Vec<char>,
  latex: String,
  embraced: bool,
}

/// Return the byte length of the initial run satisfying `predicate`.
fn initial_run(text: &str, predicate: impl Fn(char) -> bool) -> usize {
  text.char_indices().find(|&(_, character)| !predicate(character)).map_or(text.len(), |(offset, _)| offset)
}

/// Identify Unicode letter categories, rather than the broader alphabetic property.
fn is_letter(character: char) -> bool {
  matches!(get_general_category(character), Category::UppercaseLetter | Category::LowercaseLetter | Category::TitlecaseLetter | Category::ModifierLetter | Category::OtherLetter)
}

/// Identify characters admitted in a word besides uppercase letters.
fn is_non_upper_word(character: char) -> bool {
  matches!(
    get_general_category(character),
    Category::LowercaseLetter | Category::TitlecaseLetter | Category::ModifierLetter | Category::OtherLetter | Category::NonspacingMark | Category::SpacingMark | Category::DecimalNumber | Category::LetterNumber
  )
}

/// Identify characters admitted anywhere in a protected word.
fn is_word(character: char) -> bool {
  is_non_upper_word(character) || get_general_category(character) == Category::UppercaseLetter
}

/// Return the byte length of a title-initial capitalized word followed by an accepted delimiter.
fn leading_word(text: &str) -> Option<usize> {
  let first = text.chars().next()?;
  if get_general_category(first) != Category::UppercaseLetter {
    return None;
  }
  let end = first.len_utf8() + initial_run(&text[first.len_utf8()..], is_non_upper_word);
  // The caller formerly appended a space, so end-of-input is also a valid delimiter.
  let delimiter = text[end..].chars().next().unwrap_or(' ');
  if matches!(delimiter, ' ' | '\t' | '\n' | '\u{a0}' | '.' | '-' | '\u{2000}'..='\u{206f}' | '\u{2e00}'..='\u{2e7f}' | '\\' | '\'' | '!' | '"' | '#' | '$' | '%' | '&' | '(' | ')' | '*' | '+' | ',' | '/' | ':' | ';' | '<' | '=' | '>' | '?' | '@' | '[' | ']' | '^' | '_' | '`' | '{' | '|' | '}' | '~')
  {
    Some(end)
  } else {
    None
  }
}

/// Return the byte length of a word containing uppercase letters and its eligible continuations.
fn mixed_case(text: &str) -> Option<usize> {
  let mut end = initial_run(text, is_non_upper_word);
  let uppercase = text[end..].chars().next()?;
  if get_general_category(uppercase) != Category::UppercaseLetter {
    return None;
  }
  end += uppercase.len_utf8();
  end += initial_run(&text[end..], is_word);
  loop {
    let Some(separator) = text[end..].chars().next() else { break };
    if !matches!(separator, '-' | ' ' | '\t' | '\n' | '\u{a0}') {
      break;
    }
    let start = end + separator.len_utf8();
    let after_lower = start + initial_run(&text[start..], is_non_upper_word);
    if let Some(uppercase) = text[after_lower..].chars().next().filter(|&c| get_general_category(c) == Category::UppercaseLetter) {
      end = after_lower + uppercase.len_utf8();
      end += initial_run(&text[end..], is_word);
    } else if separator == '-' {
      // The numeric fallback is attempted only if the uppercase continuation failed.
      let digits = initial_run(&text[start..], |c| get_general_category(c) == Category::DecimalNumber);
      if digits == 0 {
        break;
      }
      end = start + digits;
    } else {
      break;
    }
  }
  Some(end)
}

/// Return the byte length of an anchored supported URL with a nonempty address.
fn url(text: &str) -> Option<usize> {
  let prefix = ["https://", "http://", "mailto:"].into_iter().find(|prefix| text.starts_with(prefix))?;
  let end = prefix.len() + initial_run(&text[prefix.len()..], |c| !c.is_whitespace());
  (end > prefix.len()).then_some(end)
}

/// Collapse joined line and paragraph separators, preserving the original pass order.
fn normalize_paragraphs(text: &str) -> String {
  let mut lines = String::new();
  let mut rest = text;
  while !rest.is_empty() {
    if rest.starts_with("\\\\") {
      let slashes = rest.bytes().take_while(|&b| b == b'\\').count();
      let paired = slashes / 2 * 2;
      // An odd leading slash remains outside the matched pairs.
      if paired > 0 && rest[slashes..].starts_with("\n\n") {
        if slashes % 2 == 1 {
          lines.push('\\');
        }
        lines.push_str("\n\n");
        rest = &rest[slashes + 2..];
        continue;
      }
    }
    let c = rest.chars().next().unwrap();
    lines.push(c);
    rest = &rest[c.len_utf8()..];
  }
  let mut newlines = String::new();
  rest = &lines;
  while !rest.is_empty() {
    let c = rest.chars().next().unwrap();
    if c == '\n' {
      let count = rest.bytes().take_while(|&b| b == b'\n').count();
      newlines.push_str(if count >= 3 { "\n\n" } else { &rest[..count] });
      rest = &rest[count..];
    } else {
      newlines.push(c);
      rest = &rest[c.len_utf8()..];
    }
  }
  let mut paragraphs = String::new();
  rest = &newlines;
  while !rest.is_empty() {
    if let Some(after) = rest.strip_prefix("\\par") {
      let whitespace = initial_run(after, |c| c.is_whitespace() || c == '~');
      if whitespace > 0 {
        paragraphs.push_str("\\par\n");
        rest = &after[whitespace..];
        // Adjacent paragraph commands separated by whitespace collapse as one match.
        while let Some(after) = rest.strip_prefix("\\par") {
          let whitespace = initial_run(after, |c| c.is_whitespace() || c == '~');
          if whitespace == 0 {
            break;
          }
          rest = &after[whitespace..];
        }
        continue;
      }
    }
    let c = rest.chars().next().unwrap();
    paragraphs.push(c);
    rest = &rest[c.len_utf8()..];
  }
  // Remove at most one terminal and one initial paragraph, in that order.
  let trailing = paragraphs.trim_end_matches('\n');
  let text = if let Some(before) = trailing.strip_suffix("\\par") { before.trim_end_matches('\n') } else { &paragraphs };
  let leading = text.trim_start_matches('\n');
  if let Some(after) = leading.strip_prefix("\\par") { after.trim_start_matches('\n').to_owned() } else { text.to_owned() }
}

/// Recognize a heading name and return its ASCII digit suffix, including an empty suffix.
fn heading_digits(name: &str) -> Option<&str> {
  let digits = name.strip_prefix('h')?;
  digits.bytes().all(|b| b.is_ascii_digit()).then_some(digits)
}

/// Recognize a complete ASCII lowercase control word opening a braced argument.
fn is_control_word(prefix: &str) -> bool {
  prefix.strip_prefix('\\').and_then(|s| s.strip_suffix('{')).is_some_and(|word| !word.is_empty() && word.bytes().all(|b| b.is_ascii_lowercase()))
}

/// Convert markup with an existing Unicode transform.
///
/// Reusing the transform keeps its mappings. Returns an error if parsing fails.
pub(crate) fn translate_markup(source: &str, transform: &UnicodeTransform, markup: Markup, bracemath: bool, control_sequence_spacers: bool) -> Result<LatexOutput, String> {
  let config = TransformConfig {
    mode: transform.conversion_mode(),
    bibtex: transform.bibtex_markup(),
    ..TransformConfig::default()
  };
  let options = TransformOptions {
    html: markup == Markup::Full,
    bracemath,
    title_case: false,
    control_sequence_spacers,
    ..TransformOptions::default()
  };
  convert(source, &config, &options, transform)
}

/// Parse, render, and normalize markup with the selected settings.
///
/// Returns an error if the input cannot be parsed. The result includes LaTeX and the packages
/// collected while rendering.
pub(crate) fn convert(source: &str, config: &TransformConfig, options: &TransformOptions, transform: &UnicodeTransform) -> Result<LatexOutput, String> {
  let parse_options = ParseOptions { minimal_html: !options.html };
  let dom = htmlparser::parse(source, parse_options);
  let mut builder = Builder {
    config,
    options,
    transform,
    source,
    title: String::new(),
    title_start: true,
  };
  // Adapt the parsed HTML tree for rendering: collect text for title casing and mark case-protection boundaries before emitting LaTeX.
  let mut root = Element { discard: true, ..Element::default() };
  for node in &dom {
    root.children.extend(builder.fragment(node, false, true));
  }
  let title = if options.title_case { crate::to_title_case(&builder.title) } else { String::new() };
  let translation = transform.with_options(TranslateOptions {
    bracemath: options.bracemath,
    preservecontrolsequencespacers: true,
    ..TranslateOptions::default()
  });
  let mut renderer = Renderer {
    builder: &builder,
    translation,
    title: title.chars().collect(),
    latex: String::new(),
    embraced: false,
  };
  renderer.walk(&Fragment::Element(root), false, false);
  // Resolve boundary markers only after adjacent fragments have been joined.
  let latex = if options.control_sequence_spacers { renderer.latex } else { replace_control_sequence_spacers(&renderer.latex) };
  // Normalize redundant line and paragraph breaks after all fragments have been joined.
  let latex = normalize_paragraphs(&latex);
  Ok(LatexOutput {
    latex,
    packages: renderer.translation.packages.into_iter().collect(),
  })
}

/// Replace configured pairs of quote characters with quotation markup.
///
/// `quotes` contains opening and closing characters in pairs, in the order to try them.
/// An unmatched final character is ignored. Returns the source unchanged when there are no pairs.
/// The result remains fallible for compatibility with callers.
pub(crate) fn replace_quotes(source: &str, quotes: &str) -> Result<String, String> {
  let pairs: Vec<_> = quotes.chars().collect::<Vec<_>>().chunks_exact(2).map(|pair| (pair[0], pair[1])).collect();
  let mut output = String::new();
  let mut rest = source;
  while let Some(open) = rest.chars().next() {
    let after_open = &rest[open.len_utf8()..];
    let found = pairs.iter().filter(|&&(candidate, _)| candidate == open).find_map(|&(_, close)| {
      let start = initial_run(after_open, char::is_whitespace);
      if let Some(position) = after_open[start..].find(close) {
        let close_pos = start + position;
        // Whitespace around the lazy capture is greedy, including whitespace delimiters.
        let content = after_open[start..close_pos].trim_end_matches(char::is_whitespace);
        let end = if close.is_whitespace() {
          let run_start = start + content.len();
          let run_end = run_start + initial_run(&after_open[run_start..], char::is_whitespace);
          after_open[run_start..run_end].rfind(close).unwrap() + run_start + close.len_utf8()
        } else {
          close_pos + close.len_utf8()
        };
        Some((content, end))
      } else if close.is_whitespace() {
        // The leading whitespace can backtrack to leave a closing delimiter.
        after_open[..start].rfind(close).map(|position| ("", position + close.len_utf8()))
      } else {
        None
      }
    });
    if let Some((content, end)) = found {
      output.push_str("<span class=\"enquote\">");
      output.push_str(content);
      output.push_str("</span>");
      rest = &after_open[end..];
    } else {
      output.push(open);
      rest = after_open;
    }
  }
  Ok(output)
}

/// Decode character references in text or an attribute.
///
/// `attribute` selects HTML's attribute-specific rules. The returned string contains decoded
/// characters where the HTML rules allow them.
fn decode_entities(text: &str, attribute: bool) -> String {
  if attribute { htmlize::unescape_attribute(text).into_owned() } else { htmlize::unescape(text).into_owned() }
}

impl Builder<'_> {
  /// Serialize a raw preformatted element's children as HTML, preserving nested tags.
  fn raw_children(&self, tag: &Tag) -> String {
    let mut output = String::new();
    for node in tag.children() {
      match node {
        Node::Text(text) => {
          let raw = text.slice(self.source);
          let text = if self.options.html { decode_entities(raw, false) } else { raw.to_string() };
          output.push_str(&htmlize::escape_text(&text).replace('\u{a0}', "&nbsp;"));
        }
        // Comments, declarations and doctypes are emitted verbatim.
        Node::Comment(range) => output.push_str(range.slice(self.source)),
        // Stray closing tags are dropped from rendered output.
        Node::UnmatchedClose(_) => {}
        Node::Tag(child) => {
          output.push_str(&child.open.slice(self.source));
          output.push_str(&self.raw_children(child));
          if let Some(close) = &child.close {
            output.push_str(&close.slice(self.source));
          }
        }
      }
    }
    output
  }

  /// Create fragments for a parsed node, tracking protection and title-case context.
  fn fragment(&mut self, node: &Node, protected: bool, title_case: bool) -> Vec<Fragment> {
    match node {
      Node::Tag(tag) => self.element(tag, protected, title_case),
      // Comments, declarations and doctypes do not contribute rendered text.
      Node::Comment(_) => Vec::new(),
      // Stray closing tags are dropped from rendered output.
      Node::UnmatchedClose(_) => Vec::new(),
      Node::Text(text) => {
        let raw = text.slice(self.source);
        let mut children = Vec::new();
        let text = if self.options.html { decode_entities(raw, false) } else { raw.to_string() };
        self.text(&mut children, &text, protected, title_case);
        children
      }
    }
  }

  /// Return a tag attribute's value, treating an absent or valueless attribute as empty.
  fn attribute(&self, tag: &Tag, name: &str) -> String {
    let value = tag.attributes.iter().find(|attr| attr.name == name).and_then(|attr| attr.value.as_ref()).map_or("", |value| value.value.as_str());
    if self.options.html { decode_entities(value, true) } else { value.to_string() }
  }

  /// Construct a formatting element and split it where protection must surround its control sequence.
  fn element(&mut self, tag: &Tag, protected: bool, title_case: bool) -> Vec<Fragment> {
    let name = &tag.name;
    let heading = heading_digits(name);
    let class = self.attribute(tag, "class");
    let classes: IndexSet<_> = class.split_whitespace().collect();
    // Raw LaTeX bypasses text conversion and title casing.
    // Pseudo-HTML pre and HTML pre.latex are raw; other HTML pre is monospaced.
    if name == "script" || (name == "pre" && (!self.options.html || classes.contains("latex"))) {
      let value = if name == "script" && matches!(tag.body, htmlparser::Body::SelfClosing | htmlparser::Body::Incomplete) {
        String::new()
      } else if name == "script" {
        let end = tag.close.as_ref().map_or(self.source.len(), |close| close.byte_start);
        let raw = &self.source[tag.open.byte_end..end];
        if self.options.html { raw.to_string() } else { raw.replace('&', "&amp;") }
      } else {
        self.raw_children(tag)
      };
      // Use lowercase placeholder text so TeX syntax does not affect title-case word detection.
      // Its length keeps later text offsets aligned; the raw fragment is still emitted unchanged.
      self.title.push_str(&"latex".chars().cycle().take(value.chars().count()).collect::<String>());
      return vec![Fragment::Raw(value)];
    }
    let mut element = Element::default();
    let mut apply_title_case_to_children = title_case;
    let (prefix, suffix) = match name.as_str() {
      // BibLaTeX uses its bibliography-aware emphasis control sequence.
      "i" | "em" | "italic" | "emphasis" => (if self.config.bibtex { "\\emph{" } else { "\\mkbibemph{" }, "}"),
      "b" | "strong" => ("\\textbf{", "}"),
      "tt" | "code" | "pre" => ("\\texttt{", "}"),
      "sup" => {
        apply_title_case_to_children = false;
        ("\\textsuperscript{", "}")
      }
      "sub" => {
        apply_title_case_to_children = false;
        ("\\textsubscript{", "}")
      }
      "br" => {
        element.line_break = true;
        ("\n", "")
      }
      "p" | "table" | "tr" => ("\n\\par\n", "\n\\par\n"),
      "div" => {
        element.discard = tag.attributes.is_empty();
        ("\n\\par\n", "\n\\par\n")
      }
      "ol" => ("\n\n\\begin{enumerate}\n", "\n\n\\end{enumerate}\n"),
      "ul" => ("\n\n\\begin{itemize}\n", "\n\n\\end{itemize}\n"),
      "li" => ("\n\\item ", ""),
      "td" | "th" => (" ", " "),
      "blockquote" => ("\n\n\\begin{quotation}\n", "\n\n\\end{quotation}\n"),
      "span" => {
        element.discard = tag.attributes.is_empty();
        ("", "")
      }
      "a" | "img" | "nc" | "nocase" | "x-case-protected" | "x-case-pending" | "sc" | "x-smallcaps" | "address" | "header" | "section" | "tbody" | "html" | "head" | "body" => ("", ""),
      _ if heading.is_some() => ("", ""),
      _ => {
        eprintln!("unexpected tag '{name}'");
        ("", "")
      }
    };
    element.prefix = prefix.to_string();
    element.suffix = suffix.to_string();
    if name == "a" {
      // zotero://open-pdf/0_5P2KA4XM/7 is a reference, not a local file path.
      // Escape TeX-special characters because the URL is inserted directly into a control-sequence argument.
      let href = self.attribute(tag, "href").replace(['{', '}'], "").replace('\\', "\\\\").replace('%', "\\%").replace('#', "\\#");
      if !href.is_empty() {
        element.prefix = format!("\\href{{{href}}}{{");
        element.suffix = "}".into();
      }
    }
    if name == "img" {
      // latex does not support remote images
      // if (attr.src) latex = `\\includegraphics{${attr.src}}`
      element.suffix = self.attribute(tag, "title");
    }
    // Numbered heading tags map to section levels by nesting additional `sub` commands.
    let heading_level = heading.and_then(|digits| digits.chars().next());
    if let Some(level) = heading_level.and_then(|digit| digit.to_digit(10)).filter(|level| *level > 0) {
      element.prefix = format!("\n\n\\{}section{{", "sub".repeat((level - 1) as usize));
      element.suffix = "}\n\n".into();
    }
    // Explicit attributes, classes and CSS can carry formatting flags.
    element.protect = !protected && (matches!(name.as_str(), "nc" | "nocase" | "x-case-protected" | "x-case-pending") || classes.contains("nocase") || !self.attribute(tag, "nocase").is_empty());
    element.smallcaps = matches!(name.as_str(), "sc" | "x-smallcaps") || classes.contains("smallcaps") || !self.attribute(tag, "smallcaps").is_empty() || self.attribute(tag, "style").to_ascii_lowercase().contains("small-caps");
    element.relax = classes.contains("relax") || !self.attribute(tag, "relax").is_empty();
    element.enquote = classes.contains("enquote") || !self.attribute(tag, "enquote").is_empty();
    element.math = name == "span" && classes.contains("math");
    // Superscripts, subscripts and protected text contribute to title-case
    // context but must not themselves be title-cased.
    if element.protect {
      apply_title_case_to_children = false;
    }
    for child in tag.children() {
      element.children.extend(self.fragment(child, protected || element.protect, apply_title_case_to_children));
    }
    // Move protected children outside this wrapper, splitting the wrapper
    // around its siblings so case protection surrounds formatting control sequences.
    if self.options.case_protection && !element.protect && element.children.iter().any(|child| matches!(child, Fragment::Element(child) if child.protect)) {
      return element
        .children
        .clone()
        .into_iter()
        .map(|child| {
          let mut wrapper = element.clone();
          match child {
            Fragment::Element(mut protected) if protected.protect => {
              wrapper.children = protected.children;
              protected.children = vec![Fragment::Element(wrapper)];
              Fragment::Element(protected)
            }
            other => {
              wrapper.children = vec![other];
              Fragment::Element(wrapper)
            }
          }
        })
        .collect();
    }
    vec![Fragment::Element(element)]
  }

  /// Group consecutive Unicode scripts before inferring case protection or title casing.
  fn text(&mut self, children: &mut Vec<Fragment>, text: &str, protected: bool, title_case: bool) {
    let mut characters = text.char_indices().peekable();
    let mut start = 0;
    while let Some((offset, character)) = characters.next() {
      let Some((prefix, argument)) = self.transform.script_mapping(character) else { continue };
      let mut value = argument.to_string();
      let mut end = offset + character.len_utf8();
      let mut count = 1;
      while let Some(&(offset, character)) = characters.peek() {
        let Some((next_prefix, argument)) = self.transform.script_mapping(character) else { break };
        // Switching between subscript and superscript starts a separate argument.
        if next_prefix != prefix {
          break;
        }
        value.push_str(argument);
        end = offset + character.len_utf8();
        count += 1;
        characters.next();
      }
      // Isolated scripts keep their existing character mapping and output mode.
      if count == 1 {
        continue;
      }
      self.normal_text(children, &text[start..offset], protected, title_case);
      let mut script = Element {
        prefix: prefix.into(),
        suffix: "}".into(),
        ..Element::default()
      };
      self.plain(&mut script.children, &value, false);
      children.push(Fragment::Element(script));
      start = end;
    }
    self.normal_text(children, &text[start..], protected, title_case);
  }

  /// Append non-script text, inferring protected words and accumulating whole-title context.
  fn normal_text(&mut self, children: &mut Vec<Fragment>, mut text: &str, protected: bool, title_case: bool) {
    // Do not infer more case-protected words when protection is disabled or
    // an ancestor already protects this text.
    if !self.options.case_protection || protected {
      self.plain(children, text, title_case);
      return;
    }
    while !text.is_empty() {
      let first = text.chars().next().unwrap();
      // Leading whitespace, colons and question marks do not consume title-start state.
      if matches!(first, ' ' | '\t' | '\n' | '\u{a0}' | ':' | '?') {
        self.plain(children, &text[..first.len_utf8()], title_case);
        text = &text[first.len_utf8()..];
        continue;
      }
      // Do not infer case protection from the first word's initial capital.
      // If it is formatted, `embrace` may add braces around its LaTeX command;
      // for a command at the start of the field, those braces allow recasing.
      if self.title_start {
        if let Some(end) = leading_word(text) {
          self.title_start = false;
          self.plain(children, &text[..end], title_case);
          text = &text[end..];
          continue;
        }
      }
      self.title_start = false;
      // Protect mixed-case text when enabled, and URLs regardless of that preference.
      let matched = if self.config.brace_protection { mixed_case(text) } else { None }.or_else(|| url(text));
      if let Some(end) = matched {
        let value = text[..end].to_string();
        let offset = self.title.chars().count();
        self.title.push_str(&value);
        children.push(Fragment::Element(Element {
          protect: true,
          children: vec![Fragment::Text { value, offset, title_case: false }],
          ..Element::default()
        }));
        text = &text[end..];
      } else {
        // Consume unprotected words together, or a single remaining character.
        let len = initial_run(text, is_letter).max(first.len_utf8());
        self.plain(children, &text[..len], title_case);
        text = &text[len..];
      }
    }
  }

  /// Append text with its title offset, expanding ligatures before title casing in full modes.
  fn plain(&mut self, children: &mut Vec<Fragment>, text: &str, title_case: bool) {
    // Minimal modes apply their flagged ligature mappings during conversion instead.
    let text = if self.transform.conversion_mode().is_minimal() { text.to_owned() } else { expand_compatibility_ligatures(text) };
    let offset = self.title.chars().count();
    self.title.push_str(&text);
    if let Some(Fragment::Text { value, .. }) = children.last_mut() {
      value.push_str(&text);
    } else {
      children.push(Fragment::Text { value: text, offset, title_case });
    }
  }
}

impl Renderer<'_, '_> {
  /// Render fragments with inherited case protection and math-span context.
  fn walk(&mut self, fragment: &Fragment, protected: bool, math: bool) {
    match fragment {
      Fragment::Raw(value) => self.latex.push_str(value),
      Fragment::Text { value, offset, title_case } => {
        let selected = if *title_case && !self.title.is_empty() { self.title.iter().skip(*offset).take(value.chars().count()).collect::<String>() } else { value.clone() };
        // The extra full-HTML entity decode in the TypeScript renderer is disabled;
        // text has already been decoded when building these fragments.
        // Math braces are redundant inside a case-protected fragment.
        let mut translation = self.translation.transform.with_options(TranslateOptions {
          bracemath: self.builder.options.bracemath && !protected,
          preservecontrolsequencespacers: true,
          ..TranslateOptions::default()
        });
        translation.math_alpha_num = math;
        self.latex.push_str(&translation.tolatex(&selected));
        self.translation.packages.extend(translation.packages);
      }
      Fragment::Element(element) => {
        // Suppress redundant protection inside an already protected ancestor.
        let protect = element.protect && !(self.builder.options.case_protection && protected);
        // Discard redundant structural wrappers rather than emitting extra LaTeX
        // around their only child. Derived flags are not checked here.
        let discard = element.discard && !protect && element.children.len() == 1;
        let (mut prefix, mut suffix) = if discard { (String::new(), String::new()) } else { (element.prefix.clone(), element.suffix.clone()) };
        if !discard {
          // Line breaks on an empty line make LaTeX unhappy.
          if element.line_break && !self.latex.is_empty() && !self.latex.ends_with('\n') {
            prefix.insert_str(0, "\\\\");
          }
          // Eligibility: a \command{...} wrapper with an ASCII-lowercase command name.
          let control_word = is_control_word(&prefix) && suffix == "}";
          if !prefix.is_empty() || !suffix.is_empty() {
            self.embrace(&mut prefix, &mut suffix, control_word);
          }
          if element.smallcaps {
            prefix = format!("\\textsc{{{prefix}");
            suffix.push('}');
            // This wrapper is added after the general eligibility check above.
            self.embrace(&mut prefix, &mut suffix, true);
          }
          if protect {
            // This is the separate case-protection layer, applied outside any
            // command braces added above. Protected elements use double braces.
            prefix = format!("{{{{{prefix}");
            suffix.push_str("}}");
          }
          if element.relax {
            prefix = format!("{{\\relax {prefix}");
            suffix.push('}');
          }
          if element.enquote {
            // BibLaTeX provides its own bibliography-aware quotation control sequence.
            prefix = format!("\\{}{{{prefix}", if self.builder.config.bibtex { "enquote" } else { "mkbibquote" });
            suffix.push('}');
          }
          self.latex.push_str(&prefix);
        }
        for child in &element.children {
          self.walk(child, protected || protect, math || element.math);
        }
        self.latex.push_str(&suffix);
      }
    }
  }

  /// When case protection is enabled, surround eligible LaTeX commands with braces.
  ///
  /// For a command at the very start of a title, Bib(La)TeX treats these forms
  /// differently: `\emph{Blah}` preserves `Blah`'s casing, `{\emph{Blah}}`
  /// allows recasing, and `{{\emph{Blah}}}` preserves the casing again. Thus,
  /// the braces added here do not themselves protect a leading command's text.
  /// If the text must retain its casing, `Renderer::walk` adds a separate
  /// case-protection wrapper outside the command.
  fn embrace(&mut self, prefix: &mut String, suffix: &mut String, control_word: bool) {
    /* holy mother of %^$#^%$@ the bib(la)tex case conversion rules are insane */
    /* https://github.com/retorquere/zotero-better-bibtex/issues/541 */
    if !self.embraced {
      self.embraced = self.builder.options.case_protection;
    }
    if self.embraced && control_word {
      prefix.insert(0, '{');
      suffix.push('}');
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use unicode_normalization::UnicodeNormalization;

  /// Convert text using BibTeX control sequences and default per-call options.
  fn bibtex(source: &str, options: TransformOptions) -> LatexOutput {
    Transform::new(TransformConfig {
      mode: ConversionMode::BibTeX,
      bibtex: true,
      ..TransformConfig::default()
    })
    .unwrap()
    .tolatex(source, options)
    .unwrap()
  }

  /// Check math braces and package collection in every markup mode.
  #[test]
  fn math_and_packages_in_all_markup_modes() {
    let charmap = [(
      "\u{2603}".into(),
      crate::TeX {
        math: Some("\\snow".into()),
        alt: Some(vec!["snow-package".into()]),
        ..crate::TeX::default()
      },
    )]
    .into_iter()
    .collect();
    let converter = Transform::new(TransformConfig {
      mode: ConversionMode::BibLaTeXMinimal,
      mappings: MapOptions { charmap: Some(charmap), ..MapOptions::default() },
      ..TransformConfig::default()
    })
    .unwrap();
    for markup in [Markup::None, Markup::Minimal, Markup::Full] {
      for (bracemath, expected) in [(true, "{$\\snow$}"), (false, "$\\snow$")] {
        let output = converter
          .tolatex(
            "\u{2603}",
            TransformOptions {
              markup: Some(markup),
              bracemath,
              packages: vec!["existing".into()],
              ..TransformOptions::default()
            },
          )
          .unwrap();
        assert_eq!(output.latex, expected);
        assert_eq!(output.packages, ["existing", "snow-package"]);
      }
    }
  }

  /// Check that all markup modes report the same package suggestions.
  #[test]
  fn stopgap_packages_in_all_markup_modes() {
    let converter = Transform::new(TransformConfig::default()).unwrap();
    for (markup, source) in [(Markup::None, "\u{0391}\u{2501}\u{0391}"), (Markup::Minimal, "<i>\u{0391}</i>\u{2501}\u{0391}"), (Markup::Full, "<i>\u{0391}</i>\u{2501}\u{0391}")] {
      let output = converter
        .tolatex(
          source,
          TransformOptions {
            markup: Some(markup),
            title_case: false,
            packages: vec!["existing".into()],
            ..TransformOptions::default()
          },
        )
        .unwrap();
      assert_eq!(output.packages, ["existing", "unicode-math", "pmboxdraw"]);
    }
  }

  /// Check that an explicit markup choice overrides the HTML compatibility setting.
  #[test]
  fn explicit_markup_selects_parser_and_renderer() {
    let converter = Transform::new(TransformConfig::default()).unwrap();
    let full = TransformOptions {
      markup: Some(Markup::Full),
      title_case: false,
      ..TransformOptions::default()
    };
    assert_eq!(converter.tolatex("<strong>x</strong> &amp;", full).unwrap().latex, "\\textbf{x} \\&");
    let minimal = TransformOptions {
      html: true,
      markup: Some(Markup::Minimal),
      title_case: false,
      ..TransformOptions::default()
    };
    assert_eq!(converter.tolatex("<i>x</i> &amp;", minimal).unwrap().latex, "\\mkbibemph{x} \\&amp;");
  }

  /// Check that extended casing tags match their minimal-markup aliases.
  #[test]
  fn minimal_casing_markers_use_existing_formatting() {
    let converter = Transform::new(TransformConfig::default()).unwrap();
    let options = TransformOptions {
      markup: Some(Markup::Minimal),
      title_case: false,
      ..TransformOptions::default()
    };
    for (alias, canonical) in [
      ("<x-case-protected>Mixed</x-case-protected>", "<nc>Mixed</nc>"),
      ("<x-case-pending>Mixed</x-case-pending>", "<nc>Mixed</nc>"),
      ("<x-smallcaps>Mixed</x-smallcaps>", "<sc>Mixed</sc>"),
    ] {
      assert_eq!(converter.tolatex(alias, options.clone()).unwrap().latex, converter.tolatex(canonical, options.clone()).unwrap().latex, "{alias}");
    }
  }

  /// Check that ligatures expand before custom and built-in mappings run.
  #[test]
  fn expands_ligatures_before_mapping() {
    let converter = Transform::new(TransformConfig {
      mode: ConversionMode::BibLaTeXMinimal,
      ..TransformConfig::default()
    })
    .unwrap();
    assert_eq!(
      converter
        .tolatex("\u{01f3} \u{fb00} \u{fb01} \u{fb02} \u{fb03} \u{fb04} \u{fb06} \u{0133} \u{01c9} \u{01cc}", TransformOptions { title_case: false, ..TransformOptions::default() })
        .unwrap()
        .latex,
      "dz ff fi fl ffi ffl st ij lj nj"
    );
  }

  /// Check that HTML and pseudo-HTML use their respective parsing rules.
  #[test]
  fn pseudo_html_and_html() {
    let converter = Transform::new(TransformConfig::default()).unwrap();
    let pseudo = converter.tolatex("<i>word</i> &amp; <strong>text</strong>", TransformOptions { title_case: false, ..TransformOptions::default() }).unwrap();
    assert_eq!(pseudo.latex, "\\mkbibemph{word} \\&amp; \\textbf{text}");
    let html = converter
      .tolatex(
        "<I>word</I> &amp; <strong>text</strong>",
        TransformOptions {
          html: true,
          title_case: false,
          ..TransformOptions::default()
        },
      )
      .unwrap();
    assert_eq!(html.latex, "\\mkbibemph{word} \\& \\textbf{text}");
  }

  /// Check that numbered heading tags map to the matching section level.
  #[test]
  fn numbered_heading_tags() {
    let converter = Transform::new(TransformConfig::default()).unwrap();
    let options = TransformOptions {
      html: true,
      title_case: false,
      ..TransformOptions::default()
    };
    assert_eq!(converter.tolatex("<h1>Intro</h1><h2>Methods</h2><h0>Zero</h0><h>Plain</h>", options).unwrap().latex, "\n\n\\section{Intro}\n\n\\subsection{Methods}\n\nZeroPlain");
  }

  /// Check formatting tags, raw content, and formatting attributes.
  #[test]
  fn formatting_and_raw_content() {
    assert_eq!(bibtex("<script>\\alpha</script> <pre>$x$</pre> <sc>word</sc>", TransformOptions { title_case: false, ..TransformOptions::default() }).latex, "\\alpha $x$ \\textsc{word}");
    assert_eq!(bibtex("<pre>a & b</pre>", TransformOptions { title_case: false, ..TransformOptions::default() }).latex, "a &amp; b");
    assert_eq!(bibtex("<script>a & b</script>", TransformOptions { title_case: false, ..TransformOptions::default() }).latex, "a &amp; b");
    let options = TransformOptions {
      html: true,
      title_case: false,
      ..TransformOptions::default()
    };
    assert_eq!(bibtex("<pre>x</pre><span class=\"relax enquote smallcaps\">test</span>", options.clone()).latex, "\\texttt{x}\\enquote{{\\relax \\textsc{test}}}");
    assert_eq!(bibtex("<pre class=math>x</pre>", options.clone()).latex, "\\texttt{x}");
    assert_eq!(bibtex("<pre class=latex>$x$</pre>", options.clone()).latex, "$x$");
    assert_eq!(bibtex("<SPAN CLASS=\"smallcaps\">word</SPAN>", options).latex, "\\textsc{word}");
  }

  /// Check that raw HTML ranges stop at the right closing tags.
  #[test]
  fn raw_html_source_ranges() {
    let html = TransformOptions {
      html: true,
      title_case: false,
      ..TransformOptions::default()
    };
    assert_eq!(bibtex("<script data-x='>'>a</not-script>b</script><b>word</b>", html.clone()).latex, "a</not-script>b\\textbf{word}");
    assert_eq!(bibtex("<script/>after", html.clone()).latex, "after");
    assert_eq!(bibtex("<pre class=latex><b>x</b><!-- a & b --></pre>", html).latex, "<b>x</b><!-- a & b -->");
    assert_eq!(bibtex("<script>a & b</script><b>word</b>", TransformOptions { title_case: false, ..TransformOptions::default() }).latex, "a &amp; b\\textbf{word}");
  }

  /// Check that only full HTML mode decodes entity references.
  #[test]
  fn parser_modes_preserve_entities() {
    let pseudo = TransformOptions { title_case: false, ..TransformOptions::default() };
    let html = TransformOptions {
      html: true,
      title_case: false,
      ..TransformOptions::default()
    };
    assert_eq!(bibtex("<span class='no&#99;ase'>x</span> &amp;", pseudo).latex, "x \\&amp;");
    assert_eq!(bibtex("<span class='no&#99;ase'>x</span> &amp;", html).latex, "{{x}} \\&");
  }

  /// Check explicit protection, inferred protection, and title casing.
  #[test]
  fn case_protection_and_title_case() {
    let converter = Transform::new(TransformConfig {
      mode: ConversionMode::BibTeX,
      bibtex: true,
      brace_protection: true,
      ..TransformConfig::default()
    })
    .unwrap();
    let options = TransformOptions {
      case_protection: true,
      title_case: false,
      ..TransformOptions::default()
    };
    assert_eq!(converter.tolatex("a <i>NASA</i> word", options.clone()).unwrap().latex, "a {{{\\emph{NASA}}}} word");
    assert_eq!(converter.tolatex("a <nc>nASA</nc> word", options).unwrap().latex, "a {{nASA}} word");
    let options = TransformOptions {
      case_protection: true,
      title_case: false,
      ..TransformOptions::default()
    };
    assert_eq!(converter.tolatex("a <nocase>nASA</nocase> word", options).unwrap().latex, "a {{nASA}} word");
    let options = TransformOptions { case_protection: true, ..TransformOptions::default() };
    assert_eq!(converter.tolatex("the lord of the rings", options).unwrap().latex, "The Lord of the Rings");
    let options = TransformOptions { case_protection: true, ..TransformOptions::default() };
    assert_eq!(converter.tolatex("growth on r-Plane sapphire", options.clone()).unwrap().latex, "Growth on R-{{Plane}} Sapphire");
    assert_eq!(converter.tolatex("growth on e-Commerce sites", options).unwrap().latex, "Growth on E-{{Commerce}} Sites");
  }

  /// Check that title casing preserves the case of mailto addresses.
  #[test]
  fn mailto_uri_case_protection() {
    let options = TransformOptions { case_protection: true, ..TransformOptions::default() };
    assert_eq!(bibtex("mailto:lowercase.person@example.org", options).latex, "{{mailto:lowercase.person@example.org}}");
  }

  /// Check that title casing can be disabled without changing protection settings.
  #[test]
  fn title_case_without_case_protection() {
    let converter = Transform::new(TransformConfig::default()).unwrap();
    assert_eq!(converter.tolatex("the lord of the rings", TransformOptions::default()).unwrap().latex, "The Lord of the Rings");
    assert_eq!(converter.tolatex("the lord of the rings", TransformOptions { title_case: false, ..TransformOptions::default() },).unwrap().latex, "the lord of the rings");
  }

  /// Check the brace form used for an opening BibLaTeX formatting command.
  #[test]
  fn biblatex_embraces_leading_control_sequence() {
    let converter = Transform::new(TransformConfig {
      mode: ConversionMode::BibLaTeX,
      brace_protection: true,
      ..TransformConfig::default()
    })
    .unwrap();
    assert_eq!(
      converter
        .tolatex(
          "<i>Erratum:</i> title",
          TransformOptions {
            case_protection: true,
            title_case: false,
            ..TransformOptions::default()
          },
        )
        .unwrap()
        .latex,
      "{\\mkbibemph{Erratum:}} title"
    );
  }

  /// Check that Greek letters remain intact while surrounding title text is cased.
  #[test]
  fn title_case_preserves_greek_symbols() {
    let title = "Implementation of the kier & hall \u{03c7} descriptors";
    let options = TransformOptions { case_protection: true, ..TransformOptions::default() };
    for (mode, expected) in [
      (ConversionMode::BibLaTeXMinimal, "Implementation of the Kier \\& Hall \u{03c7} Descriptors"),
      (ConversionMode::BibTeX, "Implementation of the Kier \\& Hall {$\\chi$} Descriptors"),
      (ConversionMode::BibLaTeX, "Implementation of the Kier \\& Hall {$\\chi$} Descriptors"),
    ] {
      let converter = Transform::new(TransformConfig { mode, ..TransformConfig::default() }).unwrap();
      assert_eq!(converter.tolatex(title, options.clone()).unwrap().latex, expected);
    }
    let converter = Transform::new(TransformConfig {
      mode: ConversionMode::BibLaTeXMinimal,
      ..TransformConfig::default()
    })
    .unwrap();
    assert_eq!(converter.tolatex("\u{03b1} particles: \u{03b2} rays", options).unwrap().latex, "\u{03b1} Particles: \u{03b2} Rays");
  }

  /// Check literal less-than signs next to case-protected markup.
  #[test]
  fn literal_less_than_before_protected_markup() {
    let options = TransformOptions { case_protection: true, ..TransformOptions::default() };
    assert_eq!(bibtex("1< <span class=\"nocase\">i</span>> Z", options.clone()).latex, "1{$<$} {{i}}{$>$} Z");
    assert_eq!(bibtex("<nc>i</nc> < tail <", options).latex, "{{i}} {$<$} Tail {$<$}");
  }

  /// Check that adjacent Unicode subscript and superscript characters form one script command.
  #[test]
  fn consecutive_unicode_scripts() {
    let options = TransformOptions { case_protection: true, ..TransformOptions::default() };
    let converter = Transform::new(TransformConfig {
      mode: ConversionMode::BibTeX,
      bibtex: true,
      brace_protection: true,
      ..TransformConfig::default()
    })
    .unwrap();
    assert_eq!(converter.tolatex("O\u{2087}\u{208b}\u{2093} test", options.clone()).unwrap().latex, "O{\\textsubscript{7-x}} Test");
    assert_eq!(converter.tolatex("O\u{2077}\u{207b}\u{2071} test", options.clone()).unwrap().latex, "O{\\textsuperscript{7-i}} Test");
    assert_eq!(converter.tolatex("O<sub><i>abc</i></sub> <sup>def</sup> test", options).unwrap().latex, "O{\\textsubscript{{\\emph{abc}}}} {\\textsuperscript{def}} Test");
  }

  /// Check when ASCII text joins math and how creator conversion overrides that setting.
  #[test]
  fn math_alpha_num_configuration() {
    for mode in [ConversionMode::BibTeX, ConversionMode::BibLaTeX, ConversionMode::BibTeXCreator] {
      for math_alpha_num in [false, true] {
        let converter = Transform::new(TransformConfig { mode, math_alpha_num, ..TransformConfig::default() }).unwrap();
        for markup in [Markup::None, Markup::Minimal, Markup::Full] {
          for creator in [false, true] {
            for (input, disabled, enabled) in [
              ("k\u{22c5}p", "k{$\\cdot$}p", "k{$\\cdot p$}"),
              ("\u{27e8}001\u{0305}\u{27e9}", "{$\\langle$}00{$\\overline 1\\rangle$}", "{$\\langle 00\\overline 1\\rangle$}"),
              ("\u{27e8}a\u{0315}\u{27e9}", "{$\\langle$}a \u{0315}{$\\rangle$}", "{$\\langle a$} \u{0315}{$\\rangle$}"),
              ("\u{27e8}a b\u{27e9}", "{$\\langle$}a b{$\\rangle$}", "{$\\langle a$} b{$\\rangle$}"),
            ] {
              let options = TransformOptions {
                markup: Some(markup),
                creator,
                title_case: false,
                ..TransformOptions::default()
              };
              // Both creator entry points override the opt-in, regardless of the markup path.
              let expected = if math_alpha_num && !creator && mode != ConversionMode::BibTeXCreator { enabled } else { disabled };
              assert_eq!(converter.tolatex(input, options).unwrap().latex, expected, "{input} {math_alpha_num} {markup:?} {creator}");
            }
          }
        }
      }
    }
  }

  /// Check that math spans use math mappings without changing adjacent text.
  #[test]
  fn math_spans_inherit_math_preference() {
    let charmap: crate::CharMap = [(
      "x".into(),
      crate::TeX {
        text: Some("T".into()),
        math: Some("M".into()),
        ..crate::TeX::default()
      },
    )]
    .into_iter()
    .collect();
    for mode in [ConversionMode::BibTeX, ConversionMode::BibTeXCreator, ConversionMode::BibLaTeX] {
      let converter = Transform::new(TransformConfig {
        mode,
        bibtex: true,
        mappings: MapOptions {
          charmap: Some(charmap.clone()),
          ..MapOptions::default()
        },
        ..TransformConfig::default()
      })
      .unwrap();
      for markup in [Markup::Minimal, Markup::Full] {
        for creator in [false, true] {
          let options = TransformOptions {
            markup: Some(markup),
            creator,
            title_case: false,
            ..TransformOptions::default()
          };
          assert_eq!(converter.tolatex("x<span class='other math'>x<i>y1</i>2</span>x", options.clone()).unwrap().latex, "T{$M$}\\emph{{$y1$}}{$2$}T");
          assert_eq!(converter.tolatex("<span class='math'>x!x</span>", options.clone()).unwrap().latex, "{$M$}!{$M$}");
          assert_eq!(converter.tolatex("<span class='math'>a\u{0315} \u{e000}\u{0315}</span>", options.clone()).unwrap().latex, "{$a$} \u{0315} \u{e000} \u{0315}");
          assert_eq!(converter.tolatex("<span class='other'>x</span>", options).unwrap().latex, "T");
        }
      }
    }
  }

  /// Check creator grouping, preserved name case, and protected math output.
  #[test]
  fn creator_and_protected_math() {
    let map = [("x".into(), crate::TeX { math: Some("X".into()), ..crate::TeX::default() })].into_iter().collect();
    let converter = Transform::new(TransformConfig {
      mode: ConversionMode::BibTeX,
      bibtex: true,
      math_alpha_num: true,
      mappings: MapOptions { charmap: Some(map), ..MapOptions::default() },
      ..TransformConfig::default()
    })
    .unwrap();
    assert_eq!(converter.tolatex("x <nc>x</nc>", TransformOptions { title_case: false, ..TransformOptions::default() }).unwrap().latex, "{$X$} {{$X$}}");
    assert_eq!(
      converter.tolatex("<span class=\"nocase\">k\u{22c5}p</span> method for strained wurtzite semiconductors", TransformOptions::default()).unwrap().latex,
      "{{k$\\cdot p$}} Method for Strained Wurtzite Semiconductors"
    );
    let creator = TransformOptions { creator: true, ..TransformOptions::default() };
    assert_eq!(converter.tolatex("de Silva", creator).unwrap().latex, "de Silva");
  }

  /// Check quote conversion and optional control-sequence boundary markers.
  #[test]
  fn quotation_and_spacers() {
    let converter = Transform::new(TransformConfig {
      mode: ConversionMode::BibTeX,
      bibtex: true,
      quotes: "\u{201c}\u{201d}".into(),
      ..TransformConfig::default()
    })
    .unwrap();
    assert_eq!(converter.tolatex("\u{201c} test \u{201d}", TransformOptions { title_case: false, ..TransformOptions::default() }).unwrap().latex, "\\enquote{test}");
    let options = TransformOptions {
      control_sequence_spacers: true,
      title_case: false,
      ..TransformOptions::default()
    };
    assert!(converter.tolatex("\u{00a3}a", options).unwrap().latex.contains('\0'));
  }

  /// Check quote-pair precedence, whitespace delimiters, and unmatched or overlapping pairs.
  #[test]
  fn quote_scanner_boundaries() {
    for (source, pairs, expected) in [
      ("“ \u{a0}one \n” and “two”", "“”", "<span class=\"enquote\">one</span> and <span class=\"enquote\">two</span>"),
      ("[a]b}", "[]{}", "<span class=\"enquote\">a</span>b}"),
      ("[a}b]", "[}[ ]", "<span class=\"enquote\">a</span>b]"),
      ("x[unclosed “ok”", "[]“”", "x[unclosed <span class=\"enquote\">ok</span>"),
      ("a  x \t y", "a ", "<span class=\"enquote\">x</span>y"),
      ("a  x", "a ", "<span class=\"enquote\"></span>x"),
      ("'one' 'two'", "''x", "<span class=\"enquote\">one</span> <span class=\"enquote\">two</span>"),
      ("unchanged", "x", "unchanged"),
    ] {
      assert_eq!(replace_quotes(source, pairs).unwrap(), expected, "{source:?} {pairs:?}");
    }
  }

  /// Check Unicode category boundaries, separators, and byte offsets in protection scanners.
  #[test]
  fn word_and_url_scanner_boundaries() {
    for (text, expected) in [("Éclair.", Some("Éclair")), ("Éclair", Some("Éclair")), ("NASA ", None), ("Ab\r", None), ("A\u{301}\u{2160}—tail", Some("A\u{301}\u{2160}"))] {
      assert_eq!(leading_word(text).map(|end| &text[..end]), expected, "{text:?}");
    }
    for (text, expected) in [("αBeta-١٢foo", Some("αBeta-١٢")), ("αBeta-١٢fooΓ rest", Some("αBeta-١٢fooΓ")), ("NASA Test", Some("NASA Test")), ("lower-12", None), ("A-12-βC", Some("A-12-βC")), ("ǅ", None)] {
      assert_eq!(mixed_case(text).map(|end| &text[..end]), expected, "{text:?}");
    }
    for (text, expected) in [("https://a\u{a0}b", Some("https://a")), ("mailto:", None), ("HTTP://a", None), ("http://x.", Some("http://x."))] {
      assert_eq!(url(text).map(|end| &text[..end]), expected, "{text:?}");
    }
  }

  /// Check normalization pass ordering and paragraph markers at internal and terminal boundaries.
  #[test]
  fn paragraph_normalization_boundaries() {
    for (source, expected) in [
      ("a\n\\\\\n\nb", "a\n\nb"),
      ("a\\\\\\\n\nb", "a\\\n\nb"),
      ("a\\\\\n\n\nb", "a\n\nb"),
      ("a\\par ~\u{a0}\\par \nb", "a\\par\nb"),
      ("\n\\par\nbody\n\\par\n", "body"),
      ("\\paragraph", "agraph"),
      ("a\\par", "a"),
      ("a\\parx", "a\\parx"),
    ] {
      assert_eq!(normalize_paragraphs(source), expected, "{source:?}");
    }
  }

  /// Check heading and control-word syntax, including empty and non-ASCII names.
  #[test]
  fn heading_and_control_word_boundaries() {
    for (name, expected) in [("h", Some("")), ("h123", Some("123")), ("h１", None), ("h1x", None), ("H1", None)] {
      assert_eq!(heading_digits(name), expected);
    }
    for (prefix, expected) in [("\\emph{", true), ("\\{", false), ("\\Emph{", false), ("\\é{", false), ("\\emph{x", false)] {
      assert_eq!(is_control_word(prefix), expected);
    }
  }

  /// Check HTML character-reference decoding and attribute ambiguity rules.
  #[test]
  fn html_character_references() {
    let converter = Transform::new(TransformConfig {
      mode: ConversionMode::BibLaTeXMinimal,
      ..TransformConfig::default()
    })
    .unwrap();
    let options = TransformOptions {
      html: true,
      title_case: false,
      ..TransformOptions::default()
    };
    assert_eq!(converter.tolatex("&copy; &notin; &#x1f600; &amp", options.clone()).unwrap().latex.nfc().collect::<String>(), "\u{00a9} \u{2209} \u{1f600} \\&".nfc().collect::<String>());
    assert_eq!(converter.tolatex("&#0; &#128; &notit; &ampx;", options).unwrap().latex.nfc().collect::<String>(), "\u{fffd} \u{20ac} \u{00ac}it; \\&x;".nfc().collect::<String>());
    assert_eq!(decode_entities("&NotEqualTilde; &ampx &amp=", true).nfc().collect::<String>(), "\u{2242}\u{338} &ampx &amp=".nfc().collect::<String>());
  }

  /// Check custom character mappings and their package requirements.
  #[test]
  fn custom_mapping_and_packages() {
    let map = [(
      "f".into(),
      crate::TeX {
        text: Some("\\foo".into()),
        alt: Some(vec!["package-a".into()]),
        ..crate::TeX::default()
      },
    )]
    .into_iter()
    .collect();
    let converter = Transform::new(TransformConfig {
      mode: ConversionMode::BibTeX,
      bibtex: true,
      mappings: MapOptions { charmap: Some(map), ..MapOptions::default() },
      ..TransformConfig::default()
    })
    .unwrap();
    let output = converter.tolatex("\u{fb01}", TransformOptions { title_case: false, ..TransformOptions::default() }).unwrap();
    assert_eq!(output.latex, "\\foo i");
    assert_eq!(output.packages, ["package-a"]);
  }
}
