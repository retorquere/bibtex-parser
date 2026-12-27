use std::{collections::BTreeSet, error::Error, fs, path::Path};

use rusqlite::{Connection, params};
use serde_json::{Map, Value, json};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Generate Unicode tables and tell Cargo which inputs should trigger a rebuild.
///
/// Reads `data/unicode2latex.ssv` from `repository`, writes JSON tables to
/// `output`, and returns those tables. Invalid input or file errors are returned.
pub fn load(repository: &Path, output: &Path) -> Result<Vec<(&'static str, Value)>> {
  let config_path = repository.join("data/unicode2latex.ssv");
  let generator_path = repository.join("build/unicode_mapping_generator.rs");
  println!("cargo:rerun-if-changed={}", config_path.display());
  println!("cargo:rerun-if-changed={}", generator_path.display());
  generate_to(repository, output)
}

/// Generate Unicode tables from the repository and write them to `output`.
///
/// Unlike [`load`], this function does not print Cargo rebuild directives.
/// Invalid UTF-8, configuration data, or file operations return an error.
pub fn generate_to(repository: &Path, output: &Path) -> Result<Vec<(&'static str, Value)>> {
  let config_path = repository.join("data/unicode2latex.ssv");
  let config = fs::read(&config_path)?;
  let tables = generate(std::str::from_utf8(&config)?)?;
  write_tables(output, &tables)?;
  Ok(tables)
}

/// Parse UTF-8 configuration text and build all Unicode mapping tables in memory.
///
/// Returns an error for invalid records, unsupported combining sequences, or
/// database and table-generation failures. This function does not write files.
fn generate(config: &str) -> Result<Vec<(&'static str, Value)>> {
  // ---------------- Setup DB ----------------
  // Open the requested SQLite database connection.
  // Empty mode applies to both text and math; empty package selects the base table.
  let db = Connection::open_in_memory()?;
  db.execute_batch(
    "CREATE TABLE texmap (
        line INT NOT NULL,
        unicode TEXT NOT NULL,
        conversion TEXT CHECK(conversion IN ('=', 't2u', 'u2t')),
        tex TEXT NOT NULL,
        mode TEXT CHECK(mode IN ('', 'math', 'text')),
        package TEXT NOT NULL,
        minimal INT NOT NULL CHECK(minimal IN (0, 1)),
        combining INT NOT NULL CHECK(combining IN (0, 1)),
        stopgap INT NOT NULL CHECK(stopgap IN (0, 1))
    )",
  )?;
  // ---------------- Load SSV ----------------
  let mut errors = Vec::new();
  // Parse each configuration record into one database mapping.
  for (index, record) in csv::ReaderBuilder::new().delimiter(b' ').flexible(true).has_headers(false).from_reader(config.as_bytes()).records().enumerate() {
    let record = record?;
    let line = i64::try_from(index + 1)?;
    // Ignore blank lines and configuration comments.
    if record.iter().all(str::is_empty) || record.get(0).is_some_and(|field| field.starts_with("//") || field.starts_with("##")) {
      continue;
    }
    // Report incomplete records alongside other recoverable validation errors.
    if record.len() < 3 {
      errors.push(format!("record {line}: expected Unicode, direction, and TeX"));
      continue;
    }
    // Decode JSON escapes in the Unicode field.
    let unicode: String = serde_json::from_str(&format!("\"{}\"", &record[0]))?;
    let conversion = match &record[1] {
      "<" => "t2u",
      ">" => "u2t",
      "=" => "=",
      direction => {
        errors.push(format!("record {line}: unexpected direction {direction}"));
        continue;
      }
    };
    let tex = &record[2];
    let mut mode = "";
    let mut package = "";
    let mut combining = false;
    let mut stopgap = false;
    let mut minimal = false;
    // Consume optional flags until the record has no fields left.
    // Stop parsing when the next optional field is empty.
    for flag in record.iter().skip(3).take_while(|flag| !flag.is_empty()) {
      match flag {
        // Apply a mode-only flag to the mapping.
        "math" | "text" => mode = flag,
        // Mark a character that combines with adjacent characters.
        "combining" => combining = true,
        // Include this mapping in the minimal Unicode-to-TeX table.
        "minimal" => minimal = true,
        // Mark a fallback conversion that is intentionally less precise.
        "stopgap" => stopgap = true,
        // Ignore the spacing marker because it has no database column.
        "space" => {}
        _ => {
          // Apply a mode and package from a combined flag.
          // Apply a package-only flag.
          // A package-only flag leaves any previously selected mode unchanged.
          if let Some((prefix, name)) = flag.split_once('.') {
            if matches!(prefix, "" | "math" | "text") && !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphabetic() || byte == b'-') {
              if !prefix.is_empty() {
                mode = prefix;
              }
              package = name;
              continue;
            }
          }
          // Record unknown flags as build errors while continuing to inspect input.
          errors.push(format!("record {line}: unexpected flag {flag}"));
        }
      }
    }
    if stopgap && conversion == "=" {
      // A bidirectional fallback mapping is suspicious and must fail the build.
      errors.push(format!("record {line}: suspect stopgap conversion for {unicode} = {tex}"));
    }
    if mode == "text" && unicode.len() == 1 && unicode.as_bytes()[0].is_ascii_alphanumeric() {
      // Plain ASCII characters should not be replaced by a null text mapping.
      errors.push(format!("record {line}: null mapping for {unicode}"));
    }
    if stopgap && conversion != "t2u" && tex.contains("\\\\") {
      // Stopgap mappings must not claim a TeX control sequence as their fallback text.
      errors.push(format!("record {line}: faulty stopgap {tex}"));
    }
    db.execute("INSERT INTO texmap VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)", params![line, unicode, conversion, tex, mode, package, minimal, combining, stopgap])?;
  }
  if !errors.is_empty() {
    // Stop before writing tables when any input or sanity check failed.
    return Err(errors.join("\n").into());
  }
  println!("generating Unicode mappings");
  // Build every table before clearing output, so generation errors preserve existing files.
  let mut tables = Vec::new();
  // ---------------- Combining ----------------
  // Build lookup data for characters that combine with neighboring characters.
  // BTreeSet keeps names unique and sorted without a separate sort pass.
  let mut control_words = BTreeSet::new();
  let mut tolatex = Map::new();
  let mut tounicode = Map::new();
  let mut single = String::new();
  let mut multi = Vec::new();
  for row in db
    .prepare("SELECT unicode, conversion, tex, mode FROM texmap WHERE combining = 1 ORDER BY mode, line")?
    .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?)))?
  {
    let (unicode, conversion, tex, mode) = row?;
    match unicode.chars().collect::<Vec<_>>().as_slice() {
      // Collect single-character mappings for a compact character class.
      [character] => single.push(*character),
      // Expand multi-character mappings into all valid input orderings.
      [first, second] => multi.push(format!("({first}{second}|{second}{first})")),
      [] => multi.push("()".into()),
      // Reject combining mappings whose input exceeds the supported length.
      _ => return Err(format!("unsupported combining sequence: {unicode:?}").into()),
    }
    if let Some(control_sequence) = tex.strip_prefix('\\') {
      // Record bare TeX control words used by combining mappings.
      if !control_sequence.is_empty() && control_sequence.bytes().all(|byte| byte.is_ascii_lowercase()) {
        control_words.insert(control_sequence.to_owned());
      }
      // Add control sequence conversions only when the source direction supports them.
      let control_sequence = control_sequence.replacen("{}", "", 1);
      if matches!(conversion.as_str(), "t2u" | "=") {
        // Register the control sequence-to-Unicode conversion.
        tounicode.insert(control_sequence.clone(), json!(unicode));
      }
      if matches!(conversion.as_str(), "u2t" | "=") {
        // Register the Unicode-to-control sequence conversion.
        tolatex.insert(unicode, json!({ "mode": mode, "control_sequence": control_sequence }));
      }
    }
  }
  if !single.is_empty() {
    // Add all single-character mappings as one final regex alternative.
    multi.push(format!("[{single}]"));
  }
  tables.push((
    "combining",
    json!({
        "control_words": control_words, "tolatex": tolatex, "tounicode": tounicode, "regex": multi.join("|")
    }),
  ));

  // ---------------- U2T ----------------
  // Generate each supported Unicode-to-TeX table.
  for table in ["minimal", "biblatex", "bibtex"] {
    // Build the Unicode-to-TeX mapping for one output mode.
    let mut mapping = Map::new();
    mapping.insert(String::new(), json!({}));
    // Later rows overwrite earlier values for each mode. Stopgaps are applied last;
    // within each stopgap group, mode-specific rows follow rows with an empty mode.
    for row in db
      .prepare(
        "SELECT tex.unicode, tex.tex, tex.mode, tex.package, tex.combining, tex.minimal, (
                SELECT GROUP_CONCAT(package) FROM texmap alt
                WHERE tex.package = '' AND alt.package <> '' AND tex.unicode = alt.unicode
                    AND alt.conversion IN ('u2t', '=')
            ) AS alt
            FROM texmap tex WHERE tex.conversion IN ('u2t', '=')
            ORDER BY tex.stopgap, tex.mode, tex.line",
      )?
      .query_map([], |row| {
        Ok((
          row.get::<_, String>(0)?,
          row.get::<_, String>(1)?,
          row.get::<_, String>(2)?,
          row.get::<_, String>(3)?,
          row.get::<_, bool>(4)?,
          row.get::<_, bool>(5)?,
          row.get::<_, Option<String>>(6)?,
        ))
      })?
    {
      let (unicode, mut tex, mode, package, combining, minimal, alt) = row?;
      if table == "minimal" && !minimal {
        // Only explicitly flagged mappings belong in the minimal table.
        continue;
      }
      if table == "minimal" && !package.is_empty() {
        // Minimal mode cannot contain package-specific mappings.
        return Err(format!("package-specific minimal mapping: {tex}").into());
      }
      // Create a package bucket when this is its first mapping.
      // Create a character record when this is its first mode.
      let character = mapping.entry(package.clone()).or_insert_with(|| json!({})).as_object_mut().unwrap().entry(unicode.clone()).or_insert_with(|| json!({}));
      for mode in if mode.is_empty() { vec!["text", "math"] } else { vec![mode.as_str()] } {
        if table == "bibtex" && mode == "text" {
          // Use BibTeX-safe names for braces in text mode.
          // http://tex.stackexchange.com/questions/230750/open-brace-in-bibtex-fields/230754#comment545453_230754
          match unicode.as_str() {
            // Replace an opening brace with its text control sequence.
            "{" => tex = "\\textbraceleft".into(),
            // Replace a closing brace with its text control sequence.
            "}" => tex = "\\textbraceright".into(),
            _ => {}
          }
        }
        character[mode] = json!(tex);
        if mode == "text" && combining {
          // Preserve the combining marker on text mappings.
          character["combining"] = json!(true);
        }
      }
      if package.is_empty() && table != "minimal" {
        if let Some(alt) = alt.filter(|alt| !alt.is_empty()) {
          // Keep alternate package names available to BibTeX-style consumers.
          character["alt"] = json!(alt.split(',').collect::<BTreeSet<_>>());
        }
      }
    }
    // Keep package-free mappings separate from mappings requiring optional packages.
    tables.push((table, json!({ "base": mapping.remove("").unwrap(), "package": mapping })));
  }

  // Keep stopgap provenance separate from the public mapping tables. Reverse-only
  // mappings cannot replace a fallback during Unicode-to-TeX conversion, and
  // another stopgap is not an improvement. The left join retains stopgaps for
  // which no package alternative is known.
  let mut stopgaps = Map::new();
  for row in db
    .prepare(
      "SELECT base.unicode, base.tex, base.mode, GROUP_CONCAT(DISTINCT alt.package)
       FROM texmap base LEFT JOIN texmap alt
         ON base.unicode = alt.unicode AND alt.package <> ''
         AND alt.stopgap = 0 AND alt.conversion IN ('u2t', '=')
       WHERE base.package = '' AND base.stopgap = 1 AND base.conversion IN ('u2t', '=')
       GROUP BY base.line ORDER BY base.mode, base.line",
    )?
    .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, Option<String>>(3)?)))?
  {
    let (unicode, tex, mode, packages) = row?;
    // Deduplicate and sort candidates independently of SQLite's aggregation order.
    let packages: BTreeSet<_> = packages.as_deref().unwrap_or("").split(',').filter(|package| !package.is_empty()).collect();
    let entry = stopgaps.entry(unicode).or_insert_with(|| json!({}));
    // Unqualified rows apply to both modes; explicit modes take precedence.
    for mode in if mode.is_empty() { vec!["text", "math"] } else { vec![mode.as_str()] } {
      entry[mode] = json!({ "tex": tex, "packages": packages });
    }
  }
  tables.push(("stopgaps", Value::Object(stopgaps)));

  // ---------------- T2U ----------------
  // Build the TeX-to-Unicode mapping, preserving text and math variants.
  let mut mapping = Map::new();
  // Reverse source order gives newer explicit-mode mappings the first chance to fill a mode.
  for row in db
    .prepare("SELECT unicode, tex, mode FROM texmap WHERE conversion IN ('t2u', '=') ORDER BY line DESC")?
    .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)))?
  {
    let (unicode, tex, mode) = row?;
    // Create a TeX record when this control sequence is first encountered.
    let character = mapping.entry(tex.clone()).or_insert_with(|| json!({}));
    if mode.is_empty() {
      // An unqualified mapping applies identically in both modes.
      // This replaces both values, even if a newer row already supplied them.
      *character = json!({ "text": unicode, "math": unicode });
    } else {
      // Empty strings count as missing here, matching the JavaScript truthiness check.
      if character.get(&mode).and_then(Value::as_str).is_none_or(str::is_empty) {
        // Keep the first mapping for the current mode because rows are prioritized.
        character[&mode] = json!(unicode);
      }
      let other = if mode == "text" { "math" } else { "text" };
      if character.get(other).and_then(Value::as_str).is_none_or(str::is_empty) && !tex.starts_with(['_', '^']) && !tex.contains('\\') {
        // Reuse plain-text control sequences in the opposite mode when no explicit mapping exists.
        character[other] = json!(tex);
      }
    }
  }
  for character in mapping.values_mut() {
    let modes = character.as_object().unwrap();
    // Collapse identical mode mappings to a scalar value.
    // Collapse a mapping that only has one mode.
    if modes.len() == 1 || modes.get("text") == modes.get("math") {
      *character = modes.values().next().unwrap().clone();
    }
  }
  tables.push(("latex2unicode", Value::Object(mapping)));

  Ok(tables)
}

/// Serialize each generated table as JSON in `root`.
///
/// Unchanged files are left untouched. Directory creation, serialization, and
/// write failures are returned to the caller.
pub fn write_tables(root: &Path, tables: &[(&str, Value)]) -> Result<()> {
  fs::create_dir_all(&root)?;
  for (name, table) in tables {
    let path = root.join(format!("{name}.json"));
    let new_content = serde_json::to_string(table)?;
    // Only write if content changed to avoid unnecessary rebuilds from Cargo watching
    if let Ok(existing) = fs::read_to_string(&path) {
      if existing == new_content {
        continue;
      }
    }
    fs::write(path, new_content)?;
  }
  Ok(())
}
