//! Convert HTML or pseudo-HTML into LaTeX.
//!
//! The converter replaces configured quote pairs, parses the input, builds text and formatting
//! fragments, then renders them. It applies title casing to eligible text before rendering.
//! Raw script and LaTeX-pre content bypass text conversion. The result also lists packages used.

#[cfg(test)]
use crate::MapOptions;
use crate::TransformConfig;
use crate::html5parser::{self, Node, ParseOptions, Tag};
use crate::unicode_to_latex::{Markup, Transform as UnicodeTransform, TranslateOptions, Translation, expand_compatibility_ligatures, replace_control_sequence_spacers};
#[cfg(any(test, target_arch = "wasm32"))]
use crate::{ConversionMode, Transform};
use indexmap::IndexSet;
use regex::{Captures, Regex};
use std::sync::LazyLock;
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

static LEADING_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r##"^(\p{Lu}[\p{Ll}\p{Lt}\p{Lm}\p{Lo}\p{Mn}\p{Mc}\p{Nd}\p{Nl}]*)[ \t\n\u{00a0}.\-\u{2000}-\u{206f}\u{2e00}-\u{2e7f}\\'!"#$%&()*+,/:;<=>?@\[\]^_`{|}~]"##).unwrap());
/// Match mixed-case words.
static MIXED_CASE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\p{Ll}\p{Lt}\p{Lm}\p{Lo}\p{Mn}\p{Mc}\p{Nd}\p{Nl}]*\p{Lu}[\p{L}\p{Mn}\p{Mc}\p{Nd}\p{Nl}]*(?:[- \t\n\u{00a0}][\p{Ll}\p{Lt}\p{Lm}\p{Lo}\p{Mn}\p{Mc}\p{Nd}\p{Nl}]*\p{Lu}[\p{L}\p{Mn}\p{Mc}\p{Nd}\p{Nl}]*|-\d+)*").unwrap());
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{L}+").unwrap());
static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:https?://|mailto:)[^\s]+").unwrap());
static PARAGRAPHS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:\\par[\s~]+)+").unwrap());
static LINE_BREAKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:\\\\)+\n\n").unwrap());
static NEWLINES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").unwrap());
static TRAILING_PAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n*\\par\n*$").unwrap());
static LEADING_PAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\n*\\par\n*").unwrap());
static HEADING_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^h([0-9]*)$").unwrap());
static CONTROL_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\\[a-z]+\{$").unwrap());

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
  let parse_options = ParseOptions { minimal_html: !options.html, ..ParseOptions::default() };
  let dom = html5parser::parse_with_options(source, parse_options).map_err(|error| format!("HTML parsing failed: {error}"))?;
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
  let latex = LINE_BREAKS.replace_all(&latex, "\n\n");
  let latex = NEWLINES.replace_all(&latex, "\n\n");
  let latex = PARAGRAPHS.replace_all(&latex, "\\par\n");
  let latex = TRAILING_PAR.replace_all(&latex, "");
  let latex = LEADING_PAR.replace_all(&latex, "").into_owned();
  Ok(LatexOutput {
    latex,
    packages: renderer.translation.packages.into_iter().collect(),
  })
}

/// Replace configured pairs of quote characters with quotation markup.
///
/// `quotes` contains opening and closing characters in pairs, in the order to try them.
/// An unmatched final character is ignored. Returns the source unchanged when there are no pairs,
/// or an error if the generated matching pattern is invalid.
pub(crate) fn replace_quotes(source: &str, quotes: &str) -> Result<String, String> {
  // Quote pairs are literal delimiters, not regular expressions.
  let pairs: Vec<_> = quotes.chars().collect::<Vec<_>>().chunks_exact(2).map(|pair| (pair[0], pair[1])).collect();
  if pairs.is_empty() {
    return Ok(source.to_string());
  }
  let patterns: Vec<_> = pairs.iter().map(|(open, close)| format!(r"{}\s*([^\x{{{:x}}}]*?)\s*{}", regex::escape(&open.to_string()), *close as u32, regex::escape(&close.to_string()))).collect();
  let pattern = Regex::new(&patterns.join("|")).map_err(|error| format!("invalid quote pattern: {error}"))?;
  Ok(
    pattern
      .replace_all(source, |captures: &Captures<'_>| {
        let content = (1..captures.len()).find_map(|index| captures.get(index)).map_or("", |capture| capture.as_str());
        format!("<span class=\"enquote\">{content}</span>")
      })
      .into_owned(),
  )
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
          let text = if self.options.html { decode_entities(&text.value, false) } else { text.value.clone() };
          output.push_str(&htmlize::escape_text(&text).replace('\u{a0}', "&nbsp;"));
        }
        Node::Tag(child) if child.name == "!--" && child.close.is_some() => {
          let close = child.close.as_ref().expect("complete comment has a closing delimiter");
          output.push_str(&self.source[child.open.byte_start..close.byte_end]);
        }
        Node::Tag(child) => {
          output.push_str(&self.source[child.open.byte_start..child.open.byte_end]);
          output.push_str(&self.raw_children(child));
          if let Some(close) = &child.close {
            output.push_str(&self.source[close.byte_start..close.byte_end]);
          }
        }
      }
    }
    output
  }

  /// Create fragments for a parsed node, tracking protection and title-case context.
  fn fragment(&mut self, node: &Node, protected: bool, title_case: bool) -> Vec<Fragment> {
    match node {
      Node::Tag(tag) if matches!(tag.name.as_str(), "!" | "!--" | "" | "!doctype") => Vec::new(),
      Node::Tag(tag) => self.element(tag, protected, title_case),

      Node::Text(text) => {
        let mut children = Vec::new();
        let text = if self.options.html { decode_entities(&text.value, false) } else { text.value.clone() };
        self.text(&mut children, &text, protected, title_case);
        children
      }
    }
  }

  /// Return a tag attribute's value, treating an absent or valueless attribute as empty.
  fn attribute(&self, tag: &Tag, name: &str) -> String {
    let value = tag.attributes.iter().find(|attr| attr.name.value.eq_ignore_ascii_case(name)).and_then(|attr| attr.value.as_ref()).map_or("", |value| value.value.as_str());
    if self.options.html { decode_entities(value, true) } else { value.to_string() }
  }

  /// Construct a formatting element and split it where protection must surround its control sequence.
  fn element(&mut self, tag: &Tag, protected: bool, title_case: bool) -> Vec<Fragment> {
    let name = &tag.name;
    let heading = HEADING_TAG.captures(&name);
    let class = self.attribute(tag, "class");
    let classes: IndexSet<_> = class.split_whitespace().collect();
    // Raw LaTeX bypasses text conversion and title casing.
    // Pseudo-HTML pre and HTML pre.latex are raw; other HTML pre is monospaced.
    if name == "script" || (name == "pre" && (!self.options.html || classes.contains("latex"))) {
      let value = if name == "script" && matches!(tag.body, html5parser::Body::SelfClosing | html5parser::Body::Incomplete) {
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
    let heading_level = heading.as_ref().and_then(|captures| captures.get(1)).and_then(|digits| digits.as_str().chars().next());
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
        let padded = format!("{text} ");
        if let Some(found) = LEADING_WORD.captures(&padded).and_then(|captures| captures.get(1)).map(|capture| capture.as_str().to_string()) {
          self.title_start = false;
          self.plain(children, &found, title_case);
          text = &text[found.len()..];
          continue;
        }
      }
      self.title_start = false;
      // Protect mixed-case text when enabled, and URLs regardless of that preference.
      let matched = if self.config.brace_protection { MIXED_CASE.find(text) } else { None }.or_else(|| URL.find(text));
      if let Some(found) = matched {
        let value = found.as_str().to_string();
        let offset = self.title.chars().count();
        self.title.push_str(&value);
        children.push(Fragment::Element(Element {
          protect: true,
          children: vec![Fragment::Text { value, offset, title_case: false }],
          ..Element::default()
        }));
        text = &text[found.end()..];
      } else {
        // Consume unprotected words together, or a single remaining character.
        let len = WORD.find(text).map_or(first.len_utf8(), |found| found.end());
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
          let control_word = CONTROL_WORD.is_match(&prefix) && suffix == "}";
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
