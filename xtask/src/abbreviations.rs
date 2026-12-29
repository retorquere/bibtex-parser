//! Generate journal abbreviation and BibTeX `@string` data.
//!
//! Sources are the Netlib BibTeX string files fetched from `00dir.cmd` (cached with ETags in
//! `data/unabbreviate/` and combined into `data/unabbreviate/strings.bib`), the abbreviation
//! bases `data/unabbreviate/base.json` and `data/unabbreviate/fixups.json`, the cleaning rules
//! in this file, and the JabRef abbreviation CSV and JSON files from the
//! `submodules/abbrv.jabref.org` and `submodules/abbreviations` submodules. The combined Netlib
//! text is written back to `data/unabbreviate/strings.bib` so it participates in freshness checks.
//!
//! Outputs are written to `gen/unabbreviate/`: `strings.bib` holds the combined BibTeX string
//! definitions, `strings.json` holds the resolved string map parsed from it, and
//! `unabbreviate.json` holds the cleaned uppercase abbreviation-to-title map.

use bibtex_parser::{ConversionMode, Markup, Options as BibTeXOptions, Transform, TransformConfig, TransformOptions, parse as parse_bibtex};
use glob::glob;
use reqwest::header::{ETAG, IF_NONE_MATCH};
use serde_json::Value;
use std::{collections::HashMap, fs, io, path::Path};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Abbreviations {
  unabbr: HashMap<String, String>,
  strings: String,
  translator: Transform,
}

impl Abbreviations {
  /// Create an empty abbreviation map seeded with the base BibTeX strings.
  fn new() -> Self {
    Self {
      unabbr: HashMap::new(),
      strings: String::new(),
      // The BibLaTeX mode matches the mappings previously used to build string definitions.
      translator: Transform::new(TransformConfig {
        mode: ConversionMode::BibLaTeX,
        ..TransformConfig::default()
      })
      .expect("biblatex is a built-in translation mode"),
    }
  }

  /// Generate abbreviation data using sources and outputs rooted at the workspace.
  ///
  /// # Errors
  /// Returns an error if a source cannot be read or parsed, or generated output cannot be written.
  fn generate(&mut self) -> Result<()> {
    // CARGO_MANIFEST_DIR is xtask/, so its parent is the project root.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().ok_or_else(|| io::Error::other("xtask manifest has no workspace parent"))?;
    let gen_dir = root.join("gen/unabbreviate");
    fs::create_dir_all(&gen_dir)?;

    let base_json = root.join("data/unabbreviate/base.json");
    let strings_bib = root.join("data/unabbreviate/strings.bib");
    let abbreviations_rs = root.join("xtask/src/abbreviations.rs");
    let fixups_json = root.join("data/unabbreviate/fixups.json");

    let listing = fetch("00dir.cmd").unwrap_or_else(|err| panic!("failed to fetch BibTeX strings index: {err}"));
    for bib in listing.lines() {
      if !bib.ends_with(".bib") {
        continue;
      }
      // The directory listing prefixes download commands with `get `.
      let bib = bib.strip_prefix("get ").unwrap_or(bib);
      let strings = fetch(bib).unwrap_or_else(|err| panic!("failed to fetch {bib}: {err}"));
      self.strings += &format!("\n%%% --- {bib} ---\n{strings}\n\n");
    }
    // Persist the fetched Netlib strings before the freshness check so changed remote content
    // makes the source newer than existing targets, while unchanged content keeps them current.
    write_if_changed(&strings_bib, &self.strings)?;

    let csv_files: Vec<_> = glob(root.join("submodules/abbrv.jabref.org/journals/journal_abbreviations_*.csv").to_string_lossy().as_ref())?.collect::<std::result::Result<Vec<_>, _>>()?;
    let mut json_files: Vec<_> = glob(root.join("submodules/abbreviations/**/*.json").to_string_lossy().as_ref())?.collect::<std::result::Result<Vec<_>, _>>()?;
    json_files.retain(|path| !matches!(path.file_name().and_then(|name| name.to_str()), Some("header.json" | "footer.json")));

    let mut sources: Vec<&Path> = vec![base_json.as_path(), strings_bib.as_path(), abbreviations_rs.as_path(), fixups_json.as_path()];
    sources.extend(csv_files.iter().map(|path| path.as_path()));
    sources.extend(json_files.iter().map(|path| path.as_path()));
    if is_up_to_date(&gen_dir, &sources).unwrap_or(false) {
      return Ok(());
    }

    let base = load_json(&base_json)?;
    if let Some(map) = base.as_object() {
      for (abbr, full) in map {
        let full = full.as_str().unwrap_or("");
        let abbr = self.clean(abbr, full);
        if !abbr.is_empty() && !full.is_empty() {
          self.unabbr.insert(abbr, full.to_string());
        }
      }
    }

    for path in &csv_files {
      let mut reader = csv::ReaderBuilder::new().delimiter(b';').from_path(path)?;
      for row in reader.records() {
        let row = row?;
        if row.len() < 2 {
          continue;
        }
        let (full, abbr) = (&row[0], &row[1]);
        let abbr = self.clean(abbr, full);
        if accept(&abbr, full) {
          self.unabbr.insert(abbr, full.to_string());
        }
      }
    }

    for path in &json_files {
      let data = load_json(path)?;
      let Some(map) = data.get("default").and_then(|value| value.get("container-title")).and_then(Value::as_object) else {
        continue;
      };
      for (full, abbr) in map {
        let full = full.as_str();
        let abbr = self.clean(abbr.as_str().unwrap_or(""), full);
        if accept(&abbr, full) {
          merge_json_abbreviation(&mut self.unabbr, abbr, full);
        }
      }
    }

    // Uppercase keys for consistent lookup and normalize acronym casing in the full titles.
    self.unabbr = std::mem::take(&mut self.unabbr).into_iter().map(|(abbr, full)| (abbr.to_uppercase(), fix(&full))).collect();

    let fixups = load_json(&fixups_json)?;
    if let Some(map) = fixups.as_object() {
      for (abbr, full) in map {
        // Accept both dotted and dotless spellings, regardless of key capitalization.
        let dotless = abbr.replace('.', "");
        for key in [abbr.as_str(), dotless.as_str()] {
          let key = key.to_uppercase();
          if full.is_null() {
            // A null fixup removes the key because it is too generic to map.
            if self.unabbr.remove(&key).is_some() {
              println!("popping {key}");
            }
          } else {
            // Non-null fixups are curated values and take precedence over source data.
            self.unabbr.insert(key, full.as_str().unwrap_or("").to_string());
          }
        }
      }
    }

    // Very short abbreviations are too ambiguous to expand reliably; remove dotted and dotless forms together.
    self.unabbr.retain(|abbr, _| abbr.replace('.', "").len() > 2);

    // Save strings.bib amended with JabRef string definitions to strings.bib.
    write_if_changed(gen_dir.join("strings.bib"), &self.strings)?;

    // Parse the combined BibTeX source to resolve and serialize its string definitions.
    let parsed = parse_bibtex(&self.strings, BibTeXOptions::default());
    write_if_changed(gen_dir.join("strings.json"), serde_json::to_string(&parsed.strings)?)?;

    // Save the unabbreviate mapping.
    write_if_changed(gen_dir.join("unabbreviate.json"), serde_json::to_string(&self.unabbr)?)?;
    Ok(())
  }

  /// Normalize an abbreviation and add eligible JabRef string definitions.
  fn clean(&mut self, abbr: &str, full: &str) -> String {
    let mut abbr = abbr.trim().to_uppercase();
    if abbr.len() < 2 {
      return String::new();
    }
    // JabRef makes some "special" choices sometimes.
    if abbr.starts_with('#') && abbr.ends_with('#') {
      abbr = abbr[1..abbr.len() - 2].to_string();
      if !full.contains('"') && accept(&abbr, full) {
        let latex = self
          .translator
          .tolatex(
            full,
            TransformOptions {
              markup: Some(Markup::None),
              bracemath: false,
              ..TransformOptions::default()
            },
          )
          .expect("plain text conversion succeeds")
          .latex;
        self.strings += &format!("@string{{{} = \"{}\"}}\n", abbr, latex);
      }
    }
    abbr
  }
}

/// Run abbreviation generation for the workspace task.
pub(super) fn run() -> io::Result<()> {
  Abbreviations::new().generate().map_err(io::Error::other)
}

/// Read and parse one JSON file.
///
/// Missing files, unreadable files, and malformed JSON are returned to the caller.
fn load_json(path: &Path) -> Result<Value> {
  Ok(serde_json::from_str(&fs::read_to_string(path)?)?)
}

/// Merge an abbreviation from a JSON extension feed into the existing map.
///
/// Existing entries keep their spelling when the new title differs only by a leading article or
/// extends the existing title. Otherwise the longer title wins.
fn merge_json_abbreviation(unabbr: &mut HashMap<String, String>, abbr: String, full: &str) {
  let replacement = match unabbr.get(&abbr) {
    None => Some(full.to_string()),
    Some(existing) if existing == full => None,
    Some(existing) => {
      let existing_article = unarticle(existing);
      let full_article = unarticle(full);
      if existing_article.to_lowercase() == full_article.to_lowercase() {
        // A leading-article-only difference keeps the unarticled spelling.
        Some(full_article)
      } else {
        let existing_lower = existing.to_lowercase();
        let full_lower = full.to_lowercase();
        if existing_lower.starts_with(&full_lower) || full_lower.starts_with(&existing_lower) {
          // Preserve the established spelling when one title extends the other.
          None
        } else if existing.len() <= full.len() {
          // Prefer the longer title when neither is a clear extension of the other.
          Some(full.to_string())
        } else {
          None
        }
      }
    }
  };
  if let Some(full) = replacement {
    unabbr.insert(abbr, full);
  }
}

/// Remove whitespace and periods when comparing abbreviation and title lengths.
fn minimize(s: &str) -> String {
  s.chars().filter(|c| !c.is_whitespace() && *c != '.').collect()
}

/// Decide whether a full title is a useful, safe expansion for an abbreviation.
fn accept(abbr: &str, full: &str) -> bool {
  // Reject entries whose expansion is not clearly longer or is unsafe to emit as BibTeX.
  !abbr.is_empty() && minimize(full).len() > minimize(abbr).len() && !full.contains('$') && !full.contains('"') && !full.contains("...") && !just_journal(full) && !just_journal(abbr)
}

/// Remove supported leading articles when comparing or normalizing titles.
fn unarticle(j: &str) -> String {
  let mut j = j.to_string();
  for prefix in ["the ", "la "] {
    if j.to_lowercase().starts_with(prefix) {
      j = j[prefix.len()..].to_string();
    }
  }
  j
}

/// Check whether a title reduces to the uninformative generic word "journal".
fn just_journal(j: &str) -> bool {
  unarticle(j).to_lowercase() == "journal"
}

/// Restore conventional uppercase spelling for selected acronyms in a title.
fn fix(journal: &str) -> String {
  // Match acronyms case-insensitively at word boundaries so surrounding title text and punctuation are left as supplied.
  let mut journal = journal.to_string();
  for acronym in ["ipemc", "ces/ieee", "acm-ieee", "iccad-ieee", "'Leos '", "IEEE/leos", "ieee"] {
    journal = replace_acronym(&journal, acronym);
  }
  journal
}

/// Return whether a character belongs to the Unicode word-character set used for acronym bounds.
fn is_word_character(character: char) -> bool {
  use unicode_general_category::{GeneralCategory, get_general_category};
  character.is_alphanumeric() || matches!(get_general_category(character), GeneralCategory::NonspacingMark | GeneralCategory::SpacingMark | GeneralCategory::EnclosingMark | GeneralCategory::ConnectorPunctuation) || matches!(character, '\u{200c}' | '\u{200d}')
}

/// Uppercase each case-insensitive occurrence of `acronym` surrounded by word boundaries.
fn replace_acronym(source: &str, acronym: &str) -> String {
  let first = acronym.chars().next().expect("acronym is nonempty");
  let last = acronym.chars().next_back().expect("acronym is nonempty");
  let mut output = String::with_capacity(source.len());
  let mut cursor = 0;
  while cursor < source.len() {
    let remaining = &source[cursor..];
    let matched = remaining.get(..acronym.len()).filter(|candidate| candidate.eq_ignore_ascii_case(acronym));
    if let Some(matched) = matched {
      let end = cursor + matched.len();
      let previous_is_word = source[..cursor].chars().next_back().is_some_and(is_word_character);
      let next_is_word = source[end..].chars().next().is_some_and(is_word_character);
      if previous_is_word != is_word_character(first) && is_word_character(last) != next_is_word {
        output.push_str(&matched.to_ascii_uppercase());
        cursor = end;
        continue;
      }
    }
    let character = remaining.chars().next().expect("cursor is before the source end");
    output.push(character);
    cursor += character.len_utf8();
  }
  output
}

/// Check whether every target file is at least as new as every source file.
///
/// Return `false` when the target directory has no files or any source is newer.
fn is_up_to_date(target_dir: &Path, sources: &[&Path]) -> io::Result<bool> {
  let Ok(entries) = fs::read_dir(target_dir) else {
    return Ok(false);
  };
  let mut oldest_target: Option<std::time::SystemTime> = None;
  for entry in entries {
    let entry = entry?;
    if entry.path().is_file() {
      let mtime = entry.metadata()?.modified()?;
      oldest_target = Some(oldest_target.map_or(mtime, |previous| previous.min(mtime)));
    }
  }
  let Some(oldest_target) = oldest_target else {
    return Ok(false);
  };

  for source in sources.iter().filter(|source| source.is_file()) {
    if source.metadata()?.modified()? > oldest_target {
      return Ok(false);
    }
  }
  Ok(true)
}

/// Write a file only if its content has changed, avoiding unnecessary filesystem writes.
fn write_if_changed(path: impl AsRef<Path>, content: impl AsRef<[u8]>) -> io::Result<()> {
  let (path, new_content) = (path.as_ref(), content.as_ref());
  if !fs::read(path).is_ok_and(|existing| existing == new_content) {
    fs::write(path, new_content)?;
  }
  Ok(())
}

/// Fetch a Netlib string file, reusing cached contents while its ETag is unchanged.
///
/// The file and its `.etag` sidecar are stored in the workspace's `data/unabbreviate`
/// directory. Network, missing-ETag, and filesystem failures are returned to the caller.
fn fetch(name: &str) -> Result<String> {
  if Path::new(name).file_name().and_then(|filename| filename.to_str()) != Some(name) {
    return Err(io::Error::new(io::ErrorKind::InvalidInput, "expected a file name").into());
  }

  let url = format!("https://www.netlib.org/bibnet/tools/strings/{name}");
  let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().ok_or_else(|| io::Error::other("xtask manifest has no workspace parent"))?;
  let cache_dir = root.join("data/unabbreviate");
  let cache_path = cache_dir.join(name);
  let etag_path = cache_path.with_extension("etag");
  let client = reqwest::blocking::Client::new();

  let cache_exists = cache_path.try_exists()?;
  let saved_etag = if cache_exists {
    match fs::read_to_string(&etag_path) {
      Ok(etag) => Some(etag),
      Err(error) if error.kind() == io::ErrorKind::NotFound => None,
      Err(error) => return Err(error.into()),
    }
  } else {
    None
  };

  // Conditional GET avoids a separate HEAD request and lets the server confirm an unchanged cache.
  let mut request = client.get(&url);
  if let Some(etag) = saved_etag.as_deref() {
    request = request.header(IF_NONE_MATCH, etag);
  }
  let response = request.send()?;
  if response.status() == reqwest::StatusCode::NOT_MODIFIED {
    if cache_exists && saved_etag.is_some() {
      return Ok(fs::read_to_string(cache_path)?);
    }
    return Err(io::Error::new(io::ErrorKind::InvalidData, "server returned 304 without a cached file").into());
  }

  let response = response.error_for_status()?;
  let etag = response.headers().get(ETAG).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "download response did not include an ETag"))?.to_str()?.to_owned();
  let body = response.text()?;
  fs::create_dir_all(&cache_dir)?;
  fs::write(&cache_path, &body)?;
  fs::write(etag_path, etag)?;
  Ok(body)
}

#[cfg(test)]
mod tests {
  use super::{fix, replace_acronym};

  /// Capitalize known acronyms without matching embedded word fragments.
  #[test]
  fn fixes_acronyms_at_word_boundaries() {
    assert_eq!(fix("iPeMc, CES/ieee and ACM-ieee"), "IPEMC, CES/IEEE and ACM-IEEE");
    assert_eq!(fix("xipemc ipemc2 (ieee)"), "xipemc ipemc2 (IEEE)");
  }

  /// Preserve the punctuation-sensitive word boundaries in the Leos spelling.
  #[test]
  fn fixes_leos_only_between_word_characters() {
    assert_eq!(replace_acronym("x'leos y", "'Leos "), "x'LEOS y");
    assert_eq!(replace_acronym("'leos y", "'Leos "), "'leos y");
  }
}
