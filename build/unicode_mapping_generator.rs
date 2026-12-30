use std::{
  collections::{BTreeMap, BTreeSet},
  error::Error,
  fs,
  path::Path,
};

use rusqlite::{Connection, params};

use crate::canonical_order::ordered_nfd;
use crate::combining_mode::Mode;
use crate::tex_mapping_key::normalize_tex_mapping_key;
use crate::unicode_tables::{CharacterTableData, CombiningRecipe, CombiningTables, MappingModes, Stopgap, StopgapMapping, TeX, UnicodeMapping, UnicodeTablesBlob};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Number of character/text/math entry groups rendered per row in the generated
/// Unicode-to-LaTeX Markdown tables. Lower values keep wide package tables
/// inside narrower documentation columns.
const UNICODE_TABLE_ENTRIES_PER_ROW: usize = 3;

/// Generate Unicode tables and tell Cargo which inputs should trigger a rebuild.
///
/// Reads `data/unicode2latex.ssv` from `repository`, writes one compressed
/// Postcard payload to `output`, and returns the generated tables. Any input
/// or file error is returned.
pub fn load(repository: &Path, output: &Path) -> Result<UnicodeTablesBlob> {
  let config_path = repository.join("data/unicode2latex.ssv");
  let generator_path = repository.join("build/unicode_mapping_generator.rs");
  println!("cargo:rerun-if-changed={}", config_path.display());
  println!("cargo:rerun-if-changed={}", generator_path.display());
  generate_to(repository, output)
}

/// Generate one compressed Unicode table payload from the repository.
///
/// Unlike [`load`], this function does not print Cargo rebuild directives.
/// Invalid UTF-8, configuration data, or file operations return an error.
fn generate_to(repository: &Path, output: &Path) -> Result<UnicodeTablesBlob> {
  let config_path = repository.join("data/unicode2latex.ssv");
  let config = fs::read(&config_path)?;
  let blob = generate(std::str::from_utf8(&config)?)?;
  write_blob(output, &blob)?;
  Ok(blob)
}

/// Parse an optional SSV mode value into its typed representation.
///
/// An empty mode applies to both modes; any other value outside `text` and
/// `math` is rejected because the SSV loader stores modes as strings first.
fn parse_optional_mode(mode: &str) -> Result<Option<Mode>> {
  match mode {
    // An unqualified row applies to both text and math.
    "" => Ok(None),
    // An explicit text-mode row.
    "text" => Ok(Some(Mode::Text)),
    // An explicit math-mode row.
    "math" => Ok(Some(Mode::Math)),
    // Reject modes outside the database constraint instead of guessing.
    _ => Err(format!("invalid mode: {mode:?}").into()),
  }
}

/// Return whether two character entries agree on every field except minimal membership.
///
/// Canonically equivalent keys can differ only in whether one source row was flagged
/// minimal; minimal membership is merged instead of treated as a conflict.
fn same_except_minimal(previous: &TeX, tex: &TeX) -> bool {
  previous.text == tex.text && previous.math == tex.math && previous.textcontrolsequencespacer == tex.textcontrolsequencespacer && previous.mathcontrolsequencespacer == tex.mathcontrolsequencespacer && previous.stopgap == tex.stopgap && previous.combining == tex.combining && previous.alt == tex.alt
}

/// Parse a combining recipe mode, which must explicitly be `text` or `math`.
///
/// Combining recipes never apply to both modes at once, so an empty or unknown
/// mode is an input error.
fn parse_recipe_mode(mode: &str) -> Result<Mode> {
  match mode {
    // A text-mode combining recipe.
    "text" => Ok(Mode::Text),
    // A math-mode combining recipe.
    "math" => Ok(Mode::Math),
    // Combining rows must declare exactly one supported mode.
    _ => Err(format!("invalid combining mode: {mode:?}").into()),
  }
}

/// Parse UTF-8 configuration text and build the unified Unicode tables.
///
/// Returns an error for invalid records, unsupported combining sequences,
/// normalization conflicts, or database and table-generation failures. This
/// function does not write files.
fn generate(config: &str) -> Result<UnicodeTablesBlob> {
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

  // ---------------- Combining ----------------
  // Build lookup data for characters that combine with neighboring characters.
  // BTreeSet keeps names unique and sorted without a separate sort pass.
  let mut control_words = BTreeSet::new();
  let mut raw_recipes: BTreeMap<String, CombiningRecipe> = BTreeMap::new();
  let mut combining_tounicode = BTreeMap::new();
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
        combining_tounicode.insert(control_sequence.clone(), unicode.clone());
      }
      if matches!(conversion.as_str(), "u2t" | "=") {
        // Register the Unicode-to-control sequence conversion;
        // repeated rows for one Unicode key keep the last recipe.
        raw_recipes.insert(unicode, CombiningRecipe { mode: parse_recipe_mode(&mode)?, control_sequence });
      }
    }
  }
  if !single.is_empty() {
    // Add all single-character mappings as one final regex alternative.
    multi.push(format!("[{single}]"));
  }
  // Normalize recipe keys with ordered NFD and reject canonically equivalent
  // keys that carry different recipes instead of depending on iteration order.
  let mut recipes: BTreeMap<String, CombiningRecipe> = BTreeMap::new();
  for (unicode, recipe) in raw_recipes {
    let chr = ordered_nfd(&unicode);
    if let Some(previous) = recipes.get(&chr) {
      if previous != &recipe {
        return Err(format!("conflicting combining recipes after deterministic ordering for {chr:?}").into());
      }
    } else {
      recipes.insert(chr, recipe);
    }
  }
  let combining = CombiningTables {
    recipes: recipes.into_iter().collect(),
    control_words: control_words.into_iter().collect(),
    regex: multi.join("|"),
  };

  // ---------------- U2T ----------------
  // Build the single Unicode-to-TeX table. BibTeX brace safety is applied by
  // the runtime, and minimal membership is carried on each TeX entry, so no
  // separate style-specific tables are embedded.
  let mut base: BTreeMap<String, TeX> = BTreeMap::new();
  let mut packages: BTreeMap<String, BTreeMap<String, TeX>> = BTreeMap::new();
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
    let (unicode, tex, mode, package, combining, minimal, alt) = row?;
    if minimal && !package.is_empty() {
      // Minimal mode cannot contain package-specific mappings.
      return Err(format!("package-specific minimal mapping: {tex}").into());
    }
    let mode = parse_optional_mode(&mode)?;
    // Create a package bucket when this is its first mapping.
    let character = if package.is_empty() {
      base.entry(unicode.clone()).or_default()
    } else {
      packages.entry(package.clone()).or_default().entry(unicode.clone()).or_default()
    };
    let both_modes = [Mode::Text, Mode::Math];
    let selected_modes: &[Mode] = match mode {
      // Unqualified rows update both modes in text-then-math order.
      None => &both_modes,
      // Explicit rows update only their declared mode.
      Some(Mode::Text) => &both_modes[..1],
      Some(Mode::Math) => &both_modes[1..],
    };
    for &mode_name in selected_modes {
      match mode_name {
        // Store the text form.
        Mode::Text => character.text = Some(tex.clone()),
        // Store the math form.
        Mode::Math => character.math = Some(tex.clone()),
      }
      if mode_name == Mode::Text && combining {
        // Preserve the combining marker on text mappings.
        character.combining = true;
      }
    }
    if minimal {
      // Carry minimal-mode membership with the single table entry.
      character.minimal = true;
    }
    if package.is_empty() {
      if let Some(alt) = alt.filter(|alt| !alt.is_empty()) {
        // Keep alternate package names available to BibTeX-style consumers.
        character.alt = Some(alt.split(',').collect::<BTreeSet<_>>().into_iter().map(str::to_owned).collect());
      }
    }
  }
  // Normalize character-map keys and reject equivalent keys with different values.
  let mut normalized_base: BTreeMap<String, TeX> = BTreeMap::new();
  for (unicode, tex) in base {
    let chr = ordered_nfd(&unicode);
    if let Some(previous) = normalized_base.get_mut(&chr) {
      if !same_except_minimal(previous, &tex) {
        return Err(format!("conflicting Unicode mappings after deterministic ordering for {chr:?}").into());
      }
      previous.minimal |= tex.minimal;
    } else {
      normalized_base.insert(chr, tex);
    }
  }
  // Normalize package override key maps the same way.
  let mut normalized_packages: BTreeMap<String, BTreeMap<String, TeX>> = BTreeMap::new();
  for (package, raw_map) in packages {
    let mut map: BTreeMap<String, TeX> = BTreeMap::new();
    for (unicode, tex) in raw_map {
      let chr = ordered_nfd(&unicode);
      if let Some(previous) = map.get_mut(&chr) {
        if !same_except_minimal(previous, &tex) {
          return Err(format!("conflicting Unicode mappings after deterministic ordering for {chr:?}").into());
        }
        previous.minimal |= tex.minimal;
      } else {
        map.insert(chr, tex);
      }
    }
    normalized_packages.insert(package, map);
  }
  let unicode2latex = CharacterTableData {
    base: normalized_base.into_iter().collect(),
    package: normalized_packages.into_iter().map(|(package, map)| (package, map.into_iter().collect())).collect(),
  };

  // ---------------- Stopgaps ----------------
  // Keep stopgap provenance separate from the public mapping tables. Reverse-only
  // mappings cannot replace a fallback during Unicode-to-TeX conversion, and
  // another stopgap is not an improvement. The left join retains stopgaps for
  // which no package alternative is known.
  let mut raw_stopgaps: BTreeMap<String, Stopgap> = BTreeMap::new();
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
    let mapping = StopgapMapping {
      tex,
      packages: packages.into_iter().map(str::to_owned).collect(),
    };
    let mode = parse_optional_mode(&mode)?;
    let entry = raw_stopgaps.entry(unicode).or_default();
    let both_modes = [Mode::Text, Mode::Math];
    let selected_modes: &[Mode] = match mode {
      // Unqualified rows apply to both modes; explicit rows use only one.
      None => &both_modes,
      Some(Mode::Text) => &both_modes[..1],
      Some(Mode::Math) => &both_modes[1..],
    };
    for &mode_name in selected_modes {
      match mode_name {
        // Store the text fallback.
        Mode::Text => entry.text = Some(mapping.clone()),
        // Store the math fallback.
        Mode::Math => entry.math = Some(mapping.clone()),
      }
    }
  }
  // Canonically equivalent stopgap keys must not silently disagree.
  let mut stopgaps: BTreeMap<String, Stopgap> = BTreeMap::new();
  for (unicode, stopgap) in raw_stopgaps {
    let chr = ordered_nfd(&unicode);
    if let Some(previous) = stopgaps.get(&chr) {
      if previous != &stopgap {
        return Err(format!("conflicting stopgaps after deterministic ordering for {chr:?}").into());
      }
    } else {
      stopgaps.insert(chr, stopgap);
    }
  }

  // ---------------- T2U ----------------
  // Build the TeX-to-Unicode mapping, preserving text and math variants.
  #[derive(Default)]
  struct ReverseModes {
    text: Option<String>,
    math: Option<String>,
  }
  let mut reverse_raw: BTreeMap<String, ReverseModes> = BTreeMap::new();
  // Reverse source order gives newer explicit-mode mappings the first chance to fill a mode.
  for row in db
    .prepare("SELECT unicode, tex, mode FROM texmap WHERE conversion IN ('t2u', '=') ORDER BY line DESC")?
    .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)))?
  {
    let (unicode, tex, mode) = row?;
    let mode = parse_optional_mode(&mode)?;
    // Create a TeX record when this control sequence is first encountered.
    let character = reverse_raw.entry(tex.clone()).or_default();
    match mode {
      // An unqualified mapping applies identically in both modes.
      // This replaces both values, even if a newer row already supplied them.
      None => {
        character.text = Some(unicode.clone());
        character.math = Some(unicode);
      }
      Some(Mode::Text) => {
        if character.text.as_deref().is_none_or(str::is_empty) {
          // Keep the first mapping for the current mode because rows are prioritized.
          character.text = Some(unicode);
        }
        if character.math.as_deref().is_none_or(str::is_empty) && !tex.starts_with(['_', '^']) && !tex.contains('\\') {
          // Reuse plain-text control sequences in the opposite mode when no explicit mapping exists.
          character.math = Some(tex.clone());
        }
      }
      Some(Mode::Math) => {
        if character.math.as_deref().is_none_or(str::is_empty) {
          // Keep the first mapping for the current mode because rows are prioritized.
          character.math = Some(unicode);
        }
        if character.text.as_deref().is_none_or(str::is_empty) && !tex.starts_with(['_', '^']) && !tex.contains('\\') {
          // Reuse plain-text control sequences in the opposite mode when no explicit mapping exists.
          character.text = Some(tex.clone());
        }
      }
    }
  }
  let mut mappings: BTreeMap<String, UnicodeMapping> = BTreeMap::new();
  for (tex, character) in reverse_raw {
    // Collapse identical mode values to one shared string, and single-mode
    // values to a shared mapping, matching the previous scalar export behavior.
    let modes = match (character.text, character.math) {
      (Some(text), Some(math)) if text == math => MappingModes::Shared(text),
      (Some(text), Some(math)) => MappingModes::Split { text: Some(text), math: Some(math) },
      (Some(text), None) => MappingModes::Shared(text),
      (None, Some(math)) => MappingModes::Shared(math),
      (None, None) => MappingModes::None,
    };
    let normalized = normalize_tex_mapping_key(&tex).into_owned();
    if let Some(existing) = mappings.get(&normalized) {
      if existing.text() != modes.text() || existing.math() != modes.math() {
        return Err(format!("conflicting Unicode mappings for normalized key {normalized:?}: {tex:?}").into());
      }
    } else {
      mappings.insert(normalized, UnicodeMapping { modes, combining: None });
    }
  }
  // Combining accents supplement existing mode mappings; accent-only control
  // sequences get absent mode values.
  for (name, mark) in combining_tounicode {
    let key = format!("\\{name}");
    mappings.entry(key).or_default().combining = Some(mark);
  }
  if mappings.is_empty() {
    return Err("Unicode mapping table must not be empty".into());
  }
  let latex2unicode: Vec<(String, UnicodeMapping)> = mappings.into_iter().collect();

  Ok(UnicodeTablesBlob {
    unicode2latex,
    combining,
    stopgaps: stopgaps.into_iter().collect(),
    latex2unicode,
  })
}

/// Serialize the unified table payload as one compressed Postcard artifact.
///
/// Creates `output`, encodes every table in declaration order, and writes the
/// raw DEFLATE stream expected by the runtime. File and serialization errors
/// are returned to the caller.
fn write_blob(output: &Path, blob: &UnicodeTablesBlob) -> Result<()> {
  fs::create_dir_all(output)?;
  let encoded = postcard::to_allocvec(blob)?;
  let compressed = miniz_oxide::deflate::compress_to_vec(&encoded, 9);
  fs::write(output.join("unicode_tables.deflate"), compressed)?;
  Ok(())
}

/// Render the package-specific Unicode-to-TeX mappings as a Markdown page.
///
/// The page lists package overrides in package-name order. Each package gets
/// one table with up to `UNICODE_TABLE_ENTRIES_PER_ROW` character/text/math
/// groups per row. Empty cells represent modes with no replacement, and
/// entries without a package are intentionally omitted because the historical
/// page only listed package overrides.
pub fn render_markdown(blob: &UnicodeTablesBlob) -> String {
  let mut page = String::from(
    "# Unicode to LaTeX mappings\n\nThe parser converts Unicode characters to LaTeX using the mappings in `data/unicode2latex.ssv`. The tables below list the mappings that require optional LaTeX packages, grouped by package. Each entry shows the Unicode character and its replacement in text and math mode; empty cells mean the mode has no mapping.\n\nThis page is generated by `build.rs`; do not edit it directly.",
  );
  for (package, mappings) in &blob.unicode2latex.package {
    page.push_str(&render_package_table(package, mappings));
  }
  page
}

/// Render one package's character table with `UNICODE_TABLE_ENTRIES_PER_ROW`
/// entries per row.
///
/// A single-row table uses only as many character/text/math groups as it has
/// entries, so unused header groups are not emitted. Multi-row tables pad short
/// final rows with the historical placeholder ` | | ` so every row has the same
/// column count as the header.
fn render_package_table(package: &str, mappings: &indexmap::IndexMap<String, TeX>) -> String {
  const FILLER: &str = " | | ";
  if mappings.is_empty() {
    return String::new();
  }
  // A single-row table only needs the groups it actually contains; multiple
  // rows must share the configured width so their columns line up.
  let columns = if mappings.len() <= UNICODE_TABLE_ENTRIES_PER_ROW { mappings.len() } else { UNICODE_TABLE_ENTRIES_PER_ROW };
  let mut table = format!("\n\n### {package}\n\n");
  table.push('|');
  for _ in 0..columns {
    table.push_str(" **character** | **text** | **math** |");
  }
  table.push_str("\n|");
  for _ in 0..columns {
    table.push_str("---------------|----------|----------|");
  }
  table.push('\n');
  let cells: Vec<String> = mappings.iter().map(|(unicode, tex)| format!(" {unicode} | {} | {}", tex.text.as_deref().unwrap_or(""), tex.math.as_deref().unwrap_or(""))).collect();
  for chunk in cells.chunks(columns) {
    table.push_str("| ");
    for (index, cell) in chunk.iter().enumerate() {
      if index > 0 {
        table.push_str(" | ");
      }
      table.push_str(cell);
    }
    // Pad a short final row to the header width so every row has the same
    // number of character/text/math groups.
    for _ in chunk.len()..columns {
      table.push_str(" | ");
      table.push_str(FILLER);
    }
    table.push_str(" |\n");
  }
  table
}

/// Write the rendered Unicode-to-TeX Markdown page when its content changes.
///
/// Creates the parent directory when missing and leaves an identical existing
/// page untouched so repeated builds do not rewrite the file.
pub fn write_markdown(path: &Path, blob: &UnicodeTablesBlob) -> Result<()> {
  let content = render_markdown(blob);
  if fs::read_to_string(path).is_ok_and(|existing| existing == content) {
    return Ok(());
  }
  if let Some(parent) = path.parent() {
    fs::create_dir_all(parent)?;
  }
  fs::write(path, content)?;
  Ok(())
}
