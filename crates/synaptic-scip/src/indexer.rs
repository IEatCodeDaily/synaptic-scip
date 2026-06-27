//! Indexer discovery and execution — detect languages, run SCIP indexers.
//!
//! Each language has a dedicated SCIP indexer binary maintained by Sourcegraph
//! or the community. This module discovers which indexers are available on
//! PATH, runs them against the repo, and collects the output `.scip` files.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::ScipError;
use crate::parser::ScipIndex;

/// Configuration for indexer execution.
#[derive(Debug, Clone)]
pub struct IndexerConfig {
    /// Repository root path.
    pub root: PathBuf,
    /// Directory to write `.scip` index files (typically `{root}/.scip/`).
    pub output_dir: PathBuf,
    /// If false, only use pre-existing `.scip` files without running indexers.
    pub run: bool,
}

impl Default for IndexerConfig {
    fn default() -> Self {
        Self {
            root: PathBuf::from("."),
            output_dir: PathBuf::from(".scip"),
            run: true,
        }
    }
}

/// Specification for a single SCIP indexer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexerSpec {
    /// The indexer binary name (e.g. `scip-python`).
    pub binary: &'static str,
    /// Languages this indexer handles.
    pub languages: &'static [&'static str],
    /// File extensions this indexer covers.
    pub extensions: &'static [&'static str],
}

/// All known SCIP indexers.
pub const KNOWN_INDEXERS: &[IndexerSpec] = &[
    IndexerSpec {
        binary: "scip-python",
        languages: &["python"],
        extensions: &["py"],
    },
    IndexerSpec {
        binary: "scip-typescript",
        languages: &["typescript", "javascript"],
        extensions: &["ts", "tsx", "js", "jsx", "mjs", "cjs"],
    },
    IndexerSpec {
        binary: "scip-go",
        languages: &["go"],
        extensions: &["go"],
    },
    IndexerSpec {
        binary: "scip-rust",
        languages: &["rust"],
        extensions: &["rs"],
    },
    IndexerSpec {
        binary: "scip-java",
        languages: &["java", "kotlin", "scala"],
        extensions: &["java", "kt", "kts", "scala"],
    },
    IndexerSpec {
        binary: "scip-clang",
        languages: &["c", "cpp"],
        extensions: &["c", "h", "cpp", "cc", "cxx", "hpp", "hh"],
    },
    IndexerSpec {
        binary: "scip-dotnet",
        languages: &["csharp"],
        extensions: &["cs"],
    },
    IndexerSpec {
        binary: "scip-ruby",
        languages: &["ruby"],
        extensions: &["rb"],
    },
    IndexerSpec {
        binary: "scip-php",
        languages: &["php"],
        extensions: &["php"],
    },
];

/// Detect which file extensions are present in a directory.
fn detect_extensions(root: &Path) -> std::collections::HashSet<String> {
    let mut exts = std::collections::HashSet::new();
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            if let Some(ext) = entry.path().extension().and_then(|e| e.to_str()) {
                exts.insert(ext.to_string());
            }
        }
    }
    // Also check one level deep.
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && !path.starts_with(".") {
                if let Ok(sub) = std::fs::read_dir(&path) {
                    for f in sub.flatten() {
                        if let Some(ext) = f.path().extension().and_then(|e| e.to_str()) {
                            exts.insert(ext.to_string());
                        }
                    }
                }
            }
        }
    }
    exts
}

/// Determine which SCIP indexers to run based on repo contents.
pub fn select_indexers(root: &Path) -> Vec<&'static IndexerSpec> {
    let exts = detect_extensions(root);
    KNOWN_INDEXERS
        .iter()
        .filter(|spec| spec.extensions.iter().any(|ext| exts.contains(*ext)))
        .collect()
}

/// Check if an indexer binary is available on PATH.
pub fn is_indexer_available(binary: &str) -> bool {
    which(binary).is_some()
}

/// Simple PATH lookup (no external dep).
fn which(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Run the appropriate SCIP indexers and parse their output.
///
/// Returns all parsed indexes concatenated. Errors for individual indexers
/// are logged to stderr and skipped (partial results are better than none).
pub fn run_indexers(config: &IndexerConfig) -> Result<Vec<ScipIndex>, ScipError> {
    let specs = select_indexers(&config.root);

    if specs.is_empty() {
        return Ok(Vec::new());
    }

    if !config.run {
        // Just read pre-existing .scip files.
        return read_existing_indexes(&config.output_dir);
    }

    let mut indexes = Vec::new();

    // Ensure output dir exists.
    let _ = std::fs::create_dir_all(&config.output_dir);

    for spec in &specs {
        if !is_indexer_available(spec.binary) {
            eprintln!(
                "note: SCIP indexer '{}' not found on PATH; skipping {}",
                spec.binary,
                spec.languages.join(", ")
            );
            continue;
        }

        let output_file = config.output_dir.join(format!("{}.scip", spec.binary));

        match run_single_indexer(spec, &config.root, &output_file) {
            Ok(()) => {
                if output_file.exists() {
                    match crate::parser::parse_scip_file(&output_file) {
                        Ok(idx) => indexes.push(idx),
                        Err(e) => {
                            eprintln!("note: failed to parse {}: {e}", output_file.display());
                        }
                    }
                }
            }
            Err(ScipError::IndexerNotFound(_)) => {
                // Already warned above; skip.
            }
            Err(e) => {
                eprintln!("note: {}: {e}", spec.binary);
            }
        }
    }

    // Also read any pre-existing .scip files that weren't regenerated.
    let existing = read_existing_indexes(&config.output_dir)?;
    for idx in existing {
        if !indexes
            .iter()
            .any(|i| i.documents.len() == idx.documents.len())
        {
            indexes.push(idx);
        }
    }

    Ok(indexes)
}

/// Read all `.scip` files from a directory.
fn read_existing_indexes(dir: &Path) -> Result<Vec<ScipIndex>, ScipError> {
    let mut indexes = Vec::new();
    if !dir.exists() {
        return Ok(indexes);
    }
    let entries = std::fs::read_dir(dir)?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("scip") {
            match crate::parser::parse_scip_file(&path) {
                Ok(idx) => indexes.push(idx),
                Err(e) => {
                    eprintln!("note: failed to parse {}: {e}", path.display());
                }
            }
        }
    }
    Ok(indexes)
}

/// Run a single SCIP indexer.
fn run_single_indexer(spec: &IndexerSpec, root: &Path, output: &Path) -> Result<(), ScipError> {
    let binary_path =
        which(spec.binary).ok_or_else(|| ScipError::IndexerNotFound(spec.binary.to_string()))?;

    let output_str = output.to_string_lossy().into_owned();
    let root_str = root.to_string_lossy().into_owned();

    // Most SCIP indexers follow a similar CLI pattern:
    //   scip-python index --project-root <root> --output <output>
    // But the exact flags differ. We build the command per-indexer.
    let mut cmd = Command::new(&binary_path);
    cmd.current_dir(root);

    match spec.binary {
        "scip-python" => {
            cmd.args([
                "index",
                "--project-root",
                &root_str,
                "--output",
                &output_str,
            ]);
        }
        "scip-typescript" => {
            cmd.args(["--project-root", &root_str, "--output", &output_str]);
        }
        "scip-go" => {
            cmd.args(["--project-root", &root_str, "--output", &output_str]);
        }
        "scip-rust" => {
            cmd.args(["--project-root", &root_str, "--output", &output_str]);
        }
        "scip-java" => {
            cmd.args(["index", "--output", &output_str]);
        }
        "scip-clang" => {
            cmd.args(["--path", &root_str, "--output", &output_str]);
        }
        "scip-dotnet" => {
            cmd.args(["--project-root", &root_str, "--output", &output_str]);
        }
        "scip-ruby" => {
            cmd.args(["--project-root", &root_str, "--output", &output_str]);
        }
        "scip-php" => {
            cmd.args(["--project-root", &root_str, "--output", &output_str]);
        }
        _ => {
            cmd.args(["--output", &output_str]);
        }
    }

    let result = cmd.output()?;

    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
        return Err(ScipError::IndexerFailed {
            indexer: spec.binary.into(),
            code: result.status.code().unwrap_or(-1),
            stderr,
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn known_indexers_non_empty() {
        assert!(!KNOWN_INDEXERS.is_empty());
        assert!(KNOWN_INDEXERS.iter().any(|s| s.binary == "scip-python"));
    }

    #[test]
    fn select_indexers_by_extension() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("main.py"), "print('hi')").unwrap();
        fs::write(tmp.path().join("app.ts"), "console.log('hi')").unwrap();

        let selected = select_indexers(tmp.path());
        let binaries: Vec<&str> = selected.iter().map(|s| s.binary).collect();
        assert!(binaries.contains(&"scip-python"));
        assert!(binaries.contains(&"scip-typescript"));
    }

    #[test]
    fn select_indexers_empty_dir() {
        let tmp = TempDir::new().unwrap();
        let selected = select_indexers(tmp.path());
        assert!(selected.is_empty());
    }

    #[test]
    fn is_indexer_available_returns_false_for_nonexistent() {
        assert!(!is_indexer_available("definitely-not-a-real-binary-xyz123"));
    }

    #[test]
    fn read_existing_indexes_empty_dir() {
        let tmp = TempDir::new().unwrap();
        let indexes = read_existing_indexes(tmp.path()).unwrap();
        assert!(indexes.is_empty());
    }

    #[test]
    fn read_existing_indexes_nonexistent_dir() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("nonexistent");
        let indexes = read_existing_indexes(&path).unwrap();
        assert!(indexes.is_empty());
    }

    #[test]
    fn config_default_values() {
        let config = IndexerConfig::default();
        assert!(config.run);
        assert_eq!(config.output_dir, PathBuf::from(".scip"));
    }

    #[test]
    fn run_indexers_skips_when_no_indexers_available() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("main.py"), "print('hi')").unwrap();

        let config = IndexerConfig {
            root: tmp.path().to_path_buf(),
            output_dir: tmp.path().join(".scip"),
            run: true,
        };

        // Should succeed (returning empty) even if indexers aren't installed.
        let result = run_indexers(&config).unwrap();
        assert!(result.is_empty());
    }
}
