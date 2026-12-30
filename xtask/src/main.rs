use serde_json::{Value, json};
use std::{
  env, fs, io,
  path::{Path, PathBuf},
  process::Command,
};
mod abbreviations;

const PARSER_FILES: &[&str] = &["bibtex_parser_bg.wasm", "bibtex_parser.js", "bibtex_parser.d.ts", "bibtex_parser_bg.wasm.d.ts", "index.js", "index.d.ts", "snippets"];
const DATA_PACKAGE_FILES: &[&str] = &["bibtex_data_bg.wasm", "bibtex_data.js", "bibtex_data.d.ts", "bibtex_data_bg.wasm.d.ts", "data.js", "data.d.ts"];
const ABBREVIATION_FILES: &[&str] = &["strings.bib", "strings.json", "unabbreviate.json"];
/// Subdirectory of the generated documentation site that holds the rustdoc tree.
const RUSTDOC_SITE: &str = "docs/rust";
/// Directory name rustdoc emits for the parser library crate.
const RUSTDOC_CRATE: &str = "bibtex_parser";
/// HTML fragment injected into every rustdoc page head to style the API banner.
const RUSTDOC_HEAD: &str = "docs-src/rustdoc-head.html";
/// HTML fragment injected before every rustdoc page's content to identify the Rust API.
const RUSTDOC_BANNER: &str = "docs-src/rustdoc-banner.html";

/// Run a command with inherited output and report both launch and exit failures.
fn run(command: &mut Command) -> io::Result<()> {
  let description = format!("{command:?}");
  let status = command.status().map_err(|error| io::Error::new(error.kind(), format!("failed to run {description}: {error}")))?;
  if !status.success() {
    return Err(io::Error::other(format!("{description} exited with {status}")));
  }
  Ok(())
}

/// Remove a generated file if present, surfacing failures other than absence.
fn remove_file(path: &Path) -> io::Result<()> {
  match fs::remove_file(path) {
    Ok(()) => Ok(()),
    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
    Err(error) => Err(error),
  }
}

/// Remove a specific generated directory if present.
fn remove_directory(path: &Path) -> io::Result<()> {
  match fs::remove_dir_all(path) {
    Ok(()) => Ok(()),
    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
    Err(error) => Err(error),
  }
}

/// Copy a generated file or directory tree, preserving its relative structure.
fn copy(source: &Path, destination: &Path) -> io::Result<()> {
  if source.is_dir() {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
      let entry = entry?;
      copy(&entry.path(), &destination.join(entry.file_name()))?;
    }
  } else {
    fs::copy(source, destination)?;
  }
  Ok(())
}

/// Write the entry page that forwards `docs/rust/` to the crate documentation.
///
/// Cargo does not emit a root `index.html` when documenting a single crate, so the
/// published rustdoc tree needs one. The target is relative so the redirect keeps
/// working under any GitHub Pages base path.
fn write_rustdoc_index(site: &Path) -> io::Result<()> {
  let target = format!("{RUSTDOC_CRATE}/index.html");
  let html = format!(
    "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta http-equiv=\"refresh\" content=\"0; url={target}\">\n<title>bbt-bibtex-parser Rust API documentation</title>\n</head>\n<body>\n<p><a href=\"{target}\">bibtex_parser Rust API documentation</a> | <a href=\"https://github.com/retorquere/bibtex-parser\">GitHub repository</a></p>\n</body>\n</html>\n"
  );
  fs::write(site.join("index.html"), html)
}

/// Run an action with a temporary copied file and remove it even when the action fails.
fn with_temporary_copy(source: &Path, destination: &Path, action: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
  let mut input = fs::File::open(source)?;
  let mut output = fs::OpenOptions::new().write(true).create_new(true).open(destination)?;
  let copied = io::copy(&mut input, &mut output).map(|_| ());
  drop(output);
  let result = copied.and_then(|()| action());
  let cleanup = fs::remove_file(destination);
  match (result, cleanup) {
    (Ok(()), Ok(())) => Ok(()),
    (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
    // Both failures matter: otherwise a compiler error could hide an unremoved temporary file.
    (Err(error), Err(cleanup)) => Err(io::Error::other(format!("{error}; failed to remove {}: {cleanup}", destination.display()))),
  }
}

/// Configure the generated parser package without discarding unrelated wasm-pack metadata.
fn configure_manifest(manifest: &mut Value) -> io::Result<()> {
  let manifest = manifest.as_object_mut().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "wasm-pack package.json is not an object"))?;
  manifest.insert("main".into(), json!("index.js"));
  manifest.insert("module".into(), json!("index.js"));
  manifest.insert("types".into(), json!("index.d.ts"));
  manifest.insert("files".into(), json!(PARSER_FILES));
  manifest.insert("exports".into(), json!({ ".": { "types": "./index.d.ts", "import": "./index.js", "default": "./index.js" } }));
  Ok(())
}

/// Project paths and commands for the parser build and its shared Unicode mappings.
struct Tasks {
  root: PathBuf,
}

impl Tasks {
  /// Resolve paths relative to this private workspace tool, regardless of the caller's directory.
  fn new() -> io::Result<Self> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().ok_or_else(|| io::Error::other("xtask has no workspace parent"))?.to_path_buf();
    Ok(Self { root })
  }

  /// Create a Cargo command rooted at the workspace.
  fn cargo(&self) -> Command {
    let mut command = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    command.current_dir(&self.root);
    command
  }

  /// Ensure the build script has generated the embedded Unicode table.
  fn ensure_unicode_mappings(&self) -> io::Result<()> {
    run(self.cargo().args(["build", "--lib"]))
  }

  /// Run TypeScript with the package's existing NodeNext and declaration settings.
  fn typescript(&self, source: &Path, output: Option<(&Path, &Path)>, json_modules: bool) -> io::Result<()> {
    let mut command = Command::new(self.root.join("node_modules/.bin/tsc"));
    command.current_dir(&self.root).args(["--target", "ES2022", "--module", "NodeNext", "--moduleResolution", "NodeNext"]);
    if let Some((root, out)) = output {
      command.arg("--rootDir").arg(root).arg("--outDir").arg(out);
    }
    if json_modules {
      command.arg("--resolveJsonModule");
    }
    run(command.args(["--declaration", "--skipLibCheck", "--strictNullChecks"]).arg(source))
  }

  /// Build the parser crate, including its tokenizer and Unicode-to-LaTeX APIs, as WASM.
  fn wasm_pack(&self, directory: &Path, input: &Path, output: &Path, name: &str) -> io::Result<()> {
    run(Command::new("wasm-pack").current_dir(directory).arg("build").arg(input).args(["--target", "web", "--out-dir"]).arg(output).arg("--out-name").arg(name))
  }

  /// Generate shared mappings and build the parser and data WASM packages.
  fn build(&self) -> io::Result<()> {
    let dist = self.root.join("dist");
    let pkg = self.root.join("pkg");
    let data_pkg = self.root.join("pkg-data");
    remove_directory(&dist)?;
    fs::create_dir_all(dist.join("data"))?;

    self.build_parser_package(&pkg, &dist)?;
    self.copy_package_data(&pkg, &dist)?;
    self.build_data_package(&data_pkg, &dist)?;
    self.copy_abbreviation_data(&dist)
  }

  /// Build the WASM parser and its TypeScript adapter, then copy package artifacts to the distribution.
  fn build_parser_package(&self, pkg: &Path, dist: &Path) -> io::Result<()> {
    // wasm-pack can leave obsolete generated snippets in its output directory.
    remove_directory(&pkg.join("snippets"))?;
    self.wasm_pack(&self.root, &self.root, Path::new("pkg"), "bibtex_parser")?;
    remove_file(&pkg.join("jabref.js"))?;
    remove_file(&pkg.join("jabref.d.ts"))?;

    // wasm-pack creates the package directory but not its data subdirectory.
    fs::create_dir_all(pkg.join("data"))?;
    fs::copy(self.root.join("data/english.json"), pkg.join("data/english.json"))?;
    let source = pkg.join("index.ts");
    remove_file(&source)?;
    with_temporary_copy(&self.root.join("index.ts"), &source, || self.typescript(&source, None, true))?;

    let manifest_path = pkg.join("package.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path)?)?;
    configure_manifest(&mut manifest)?;
    fs::write(manifest_path, format!("{}\n", serde_json::to_string(&manifest)?))?;
    for file in PARSER_FILES {
      copy(&pkg.join(file), &dist.join(file))?;
    }
    Ok(())
  }

  /// Build the abbreviation data WASM module and adapter, then copy its artifacts to the distribution.
  fn build_data_package(&self, pkg: &Path, dist: &Path) -> io::Result<()> {
    self.wasm_pack(&self.root, &self.root.join("data"), pkg, "bibtex_data")?;
    let source = pkg.join("data.ts");
    remove_file(&source)?;
    with_temporary_copy(&self.root.join("data.ts"), &source, || self.typescript(&source, None, false))?;
    for file in DATA_PACKAGE_FILES {
      copy(&pkg.join(file), &dist.join(file))?;
    }
    Ok(())
  }

  /// Copy top-level package data files into the distribution without copying subdirectories.
  fn copy_package_data(&self, pkg: &Path, dist: &Path) -> io::Result<()> {
    fs::create_dir_all(dist.join("data"))?;
    if pkg.join("data").is_dir() {
      for entry in fs::read_dir(pkg.join("data"))? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file() {
          fs::copy(&path, dist.join("data").join(entry.file_name()))?;
        }
      }
    }
    Ok(())
  }

  /// Copy the release-generated abbreviation files, failing if any artifact is missing.
  fn copy_abbreviation_data(&self, dist: &Path) -> io::Result<()> {
    let gen_abbr = self.root.join("gen/unabbreviate");
    let dist_abbr = dist.join("data/unabbreviate");
    remove_directory(&dist_abbr)?;
    fs::create_dir_all(&dist_abbr)?;
    for file in ABBREVIATION_FILES {
      fs::copy(gen_abbr.join(file), dist_abbr.join(file))?;
    }
    Ok(())
  }

  /// Generate the rustdoc site for the parser crate into `docs/rust`.
  ///
  /// Replaces any existing rustdoc tree. Cargo writes documentation to `target/doc`;
  /// removing that directory first keeps documentation for other workspace crates out
  /// of the published site. The injected banner and styles label this tree as the Rust
  /// API and link to the TypeDoc site so the two documentation sets stay distinct.
  fn docs_rust(&self) -> io::Result<()> {
    let cargo_doc = self.root.join("target/doc");
    remove_directory(&cargo_doc)?;
    let head = self.root.join(RUSTDOC_HEAD);
    let banner = self.root.join(RUSTDOC_BANNER);
    // `cargo rustdoc` passes the trailing flags directly to rustdoc, avoiding the
    // whitespace quoting rules of RUSTDOCFLAGS for absolute asset paths.
    run(self.cargo().args(["rustdoc", "--package", "bbt-bibtex-parser", "--locked", "--", "--html-in-header"]).arg(head).arg("--html-before-content").arg(banner))?;

    let site = self.root.join(RUSTDOC_SITE);
    remove_directory(&site)?;
    copy(&cargo_doc, &site)?;
    // Cargo locks the documentation directory while building; the lock file is not site content.
    remove_file(&site.join(".lock"))?;
    write_rustdoc_index(&site)
  }

  /// Run workspace tests; Cargo generates shared Unicode mappings as needed.
  fn test_rust(&self) -> io::Result<()> {
    run(self.cargo().args(["test", "--workspace"]))
  }

  /// Run the specified Node test files from the workspace against the existing build.
  fn test_node(&self, files: &[&str]) -> io::Result<()> {
    run(Command::new("node").current_dir(&self.root).arg("--test").args(files))
  }

  /// Run native and JavaScript tests, including Unicode-to-LaTeX fixtures, against an existing build.
  fn test_release(&self) -> io::Result<()> {
    self.test_rust()?;
    self.test_node(&["test/run.js"])?;
    self.test_node(&["test/unicode2latex.js", "test/unicode2latex-api.js", "test/unicode2latex-fixtures.js", "test/snap-script.js"])
  }

  /// Build and run all release tests.
  fn test(&self) -> io::Result<()> {
    self.build()?;
    self.test_release()
  }
}

/// Dispatch project build and test tasks; unknown or extra arguments fail explicitly.
fn main() -> io::Result<()> {
  let mut args = env::args();
  args.next();
  let task = args.next().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "expected an xtask command"))?;
  if args.next().is_some() {
    return Err(io::Error::new(io::ErrorKind::InvalidInput, "xtask commands do not accept extra arguments"));
  }
  let tasks = Tasks::new()?;
  match task.as_str() {
    "build" => tasks.build(),
    "unicode-mappings" => tasks.ensure_unicode_mappings(),
    "wasm" => {
      tasks.ensure_unicode_mappings()?;
      tasks.wasm_pack(&tasks.root, &tasks.root, Path::new("pkg"), "bibtex_parser")
    }
    "test-rust" => tasks.test_rust(),
    "docs-rust" => tasks.docs_rust(),
    "test-release" => tasks.test_release(),
    "start" => tasks.build(),
    "test" => tasks.test(),
    "bench" => {
      tasks.build()?;
      run(Command::new("node").current_dir(&tasks.root).arg("test/tokenizer-benchmark.mjs"))
    }
    "publish-check" => {
      tasks.build()?;
      tasks.test_release()
    }
    "preversion" => {
      tasks.build()?;
      abbreviations::run()?;
      tasks.copy_abbreviation_data(&tasks.root.join("dist"))?;
      tasks.test_release()
    }
    _ => Err(io::Error::new(io::ErrorKind::InvalidInput, format!("unknown xtask command: {task}"))),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Never overwrite an existing file, and clean up temporary files after a failed action.
  #[test]
  fn temporary_copy_is_cleaned_and_does_not_replace_existing_files() {
    let directory = env::temp_dir().join(format!("bbt-xtask-test-{}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let source = directory.join("source");
    let destination = directory.join("temporary");
    fs::write(&source, "source").unwrap();

    let error = with_temporary_copy(&source, &destination, || Err(io::Error::other("expected failure"))).unwrap_err();
    assert_eq!(error.to_string(), "expected failure");
    assert!(!destination.exists());

    fs::write(&destination, "keep").unwrap();
    assert_eq!(with_temporary_copy(&source, &destination, || Ok(())).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read_to_string(&destination).unwrap(), "keep");
    fs::remove_file(source).unwrap();
    fs::remove_file(destination).unwrap();
    fs::remove_dir(directory).unwrap();
  }

  /// The rustdoc root page forwards to the crate index with a relative link.
  #[test]
  fn rustdoc_index_redirects_to_crate_documentation() {
    let directory = env::temp_dir().join(format!("bbt-xtask-rustdoc-test-{}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    write_rustdoc_index(&directory).unwrap();
    let html = fs::read_to_string(directory.join("index.html")).unwrap();
    assert!(html.contains(&format!("url={RUSTDOC_CRATE}/index.html")));
    assert!(html.contains(&format!("href=\"{RUSTDOC_CRATE}/index.html\"")));
    assert!(html.contains("Rust API documentation"));
    assert!(html.contains("https://github.com/retorquere/bibtex-parser"));
    fs::remove_file(directory.join("index.html")).unwrap();
    fs::remove_dir(directory).unwrap();
  }

  /// The rustdoc banner labels the Rust API and links back to the TypeDoc site.
  #[test]
  fn rustdoc_banner_identifies_rust_api() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let banner = fs::read_to_string(root.join(RUSTDOC_BANNER)).unwrap();
    assert!(banner.contains("rustdoc documentation"));
    assert!(banner.contains("Rust API reference"));
    assert!(banner.contains("https://retorquere.github.io/bibtex-parser/"));
    let head = fs::read_to_string(root.join(RUSTDOC_HEAD)).unwrap();
    assert!(head.contains(".api-site-banner--rust"));
  }

  /// Preserve unrelated wasm-pack metadata while exposing the parser adapter and artifacts.
  #[test]
  fn parser_manifest_exposes_adapter() {
    let mut manifest = json!({ "name": "parser", "version": "1.2.3" });
    configure_manifest(&mut manifest).unwrap();
    assert_eq!(manifest["name"], "parser");
    assert_eq!(manifest["main"], "index.js");
    assert_eq!(manifest["exports"]["."]["types"], "./index.d.ts");
    assert!(manifest["files"].as_array().unwrap().iter().any(|file| file == "bibtex_parser_bg.wasm"));
    assert!(configure_manifest(&mut json!([])).is_err());
  }

  /// Require every release-generated abbreviation artifact in the distribution.
  #[test]
  fn abbreviation_artifacts_are_required_and_copied() {
    let root = env::temp_dir().join(format!("bbt-xtask-abbreviations-test-{}", std::process::id()));
    let source = root.join("gen/unabbreviate");
    let dist = root.join("dist");
    fs::create_dir_all(&source).unwrap();
    let tasks = Tasks { root: root.clone() };
    assert_eq!(tasks.copy_abbreviation_data(&dist).unwrap_err().kind(), io::ErrorKind::NotFound);
    for file in ABBREVIATION_FILES {
      fs::write(source.join(file), file).unwrap();
    }
    tasks.copy_abbreviation_data(&dist).unwrap();
    for file in ABBREVIATION_FILES {
      assert_eq!(fs::read_to_string(dist.join("data/unabbreviate").join(file)).unwrap(), *file);
    }
    fs::remove_dir_all(root).unwrap();
  }
}
