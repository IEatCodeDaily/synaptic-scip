//! SCIP index parsing — read `.scip` protobuf files into typed Rust structures.
//!
//! The `scip` crate uses rust-protobuf (not prost). SCIP index files are a
//! single `Index` protobuf message containing metadata and documents.

use std::path::Path;

use protobuf::Message;
use scip::types::{Document, Occurrence, SymbolInformation};

use crate::error::ScipError;

/// A parsed SCIP index containing one or more documents.
#[derive(Debug, Clone, Default)]
pub struct ScipIndex {
    pub documents: Vec<ScipDocument>,
}

/// A single SCIP document (typically one source file's index data).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScipDocument {
    /// Relative path of the source file (e.g. `src/auth.py`).
    pub relative_path: String,
    /// Language detected by the SCIP indexer.
    pub language: String,
    /// All symbol information extracted from this document.
    pub symbols: Vec<ScipSymbolInfo>,
    /// All occurrences (definitions and references) in this document.
    pub occurrences: Vec<ScipOccurrence>,
}

/// Information about a symbol defined or referenced in a SCIP document.
#[derive(Debug, Clone, PartialEq)]
pub struct ScipSymbolInfo {
    /// The SCIP symbol identifier (opaque string).
    pub symbol: String,
    /// Human-readable display name (e.g. `login`).
    pub display_name: String,
    /// Relationships to other symbols.
    pub relationships: Vec<ScipRelation>,
}

/// A SCIP relationship — a link between two symbols.
#[derive(Debug, Clone, PartialEq)]
pub struct ScipRelation {
    /// The symbol this relationship points to.
    pub symbol: String,
    /// Whether this is a reference (call/read).
    pub is_reference: bool,
    /// Whether this is an implementation.
    pub is_implementation: bool,
    /// Whether this is a type definition relationship.
    pub is_type_definition: bool,
}

/// A SCIP occurrence — a place where a symbol appears in source code.
#[derive(Debug, Clone, PartialEq)]
pub struct ScipOccurrence {
    /// The SCIP symbol identifier at this occurrence.
    pub symbol: String,
    /// The range (line/col) of this occurrence.
    pub range: ScipRange,
    /// What role this occurrence plays.
    pub role: ScipSymbolRole,
}

/// A line/column range in source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScipRange {
    pub start_line: i32,
    pub start_col: i32,
    pub end_line: i32,
    pub end_col: i32,
}

/// The role a symbol occurrence plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScipSymbolRole {
    /// The symbol is defined here.
    Definition,
    /// The symbol is referenced (read/called) here.
    Reference,
    /// The symbol is imported here.
    Import,
    /// Unknown or other role.
    Other,
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// Parse a `.scip` protobuf file from disk.
pub fn parse_scip_file(path: &Path) -> Result<ScipIndex, ScipError> {
    let bytes = std::fs::read(path)
        .map_err(|e| ScipError::Parse(format!("read {}: {e}", path.display())))?;
    parse_scip_bytes(&bytes)
}

/// Parse SCIP protobuf bytes into our typed index.
///
/// SCIP files are a single `Index` protobuf message containing all documents.
/// We parse the whole thing at once using rust-protobuf's `Message` trait.
pub fn parse_scip_bytes(bytes: &[u8]) -> Result<ScipIndex, ScipError> {
    let index = scip::types::Index::parse_from_bytes(bytes)
        .map_err(|e| ScipError::Parse(format!("protobuf decode: {e}")))?;

    let documents = index.documents.iter().map(convert_document).collect();

    Ok(ScipIndex { documents })
}

fn convert_document(raw: &Document) -> ScipDocument {
    let symbols = raw.symbols.iter().map(convert_symbol_info).collect();
    let occurrences = raw.occurrences.iter().map(convert_occurrence).collect();

    ScipDocument {
        relative_path: raw.relative_path.clone(),
        language: raw.language.clone(),
        symbols,
        occurrences,
    }
}

fn convert_symbol_info(s: &SymbolInformation) -> ScipSymbolInfo {
    // Many indexers (notably scip-python v0.6.x) leave `display_name` empty.
    // When that happens, extract the name from the SCIP symbol string itself.
    // The symbol format is space-separated descriptors; the last descriptor
    // before any parameters is the symbol name. Suffix markers: `.` = method,
    // `:` = namespace, `#` = type, `()` = parameterless method, `(name)` = parameter.
    let display_name = if !s.display_name.is_empty() {
        s.display_name.clone()
    } else {
        extract_display_name_from_symbol(&s.symbol)
    };

    let relationships = s
        .relationships
        .iter()
        .map(|r| ScipRelation {
            symbol: r.symbol.clone(),
            is_reference: r.is_reference,
            is_implementation: r.is_implementation,
            is_type_definition: r.is_type_definition,
        })
        .collect();

    ScipSymbolInfo {
        symbol: s.symbol.clone(),
        display_name,
        relationships,
    }
}

/// Extract a human-readable name from a SCIP symbol string.
///
/// SCIP symbols are opaque identifiers formatted as space-separated
/// descriptors. The name is in the last descriptor, before any suffix marker.
///
/// Examples:
///   `scip-python python fixture abc auth/login().` → `login`
///   `scip-python python fixture abc utils/helper().` → `helper`
///   `scip-python python fixture abc auth/validate().` → `validate`
///   `scip-python python fixture abc auth/login().(user)` → `user` (param — skip)
fn extract_display_name_from_symbol(symbol: &str) -> String {
    let parts: Vec<&str> = symbol.split_whitespace().collect();

    // Walk backwards to find the first "definition-like" descriptor.
    for part in parts.iter().rev() {
        // Skip standalone parameter descriptors: `(name)`.
        if part.starts_with('(') && part.ends_with(')') {
            continue;
        }

        // For descriptors like `auth/login().(user)` — the parameter is
        // attached to the method. Extract the method name before the first `(`.
        if let Some(paren_pos) = part.find('(') {
            let before_paren = &part[..paren_pos];
            let name = extract_name_component(before_paren);
            if !name.is_empty() {
                return name.to_string();
            }
        }

        // No parens — extract the name component directly.
        let name = extract_name_component(part);
        if !name.is_empty() {
            return name.to_string();
        }
    }

    String::new()
}

/// Extract the human-readable name from a descriptor token.
///
/// Handles all SCIP descriptor formats across indexers:
/// - Python: `auth/login().` → `login` (strip `.`, split `/`)
/// - TypeScript: `User#greet` → `greet` (split `#`, take last)
/// - TypeScript constructor: `User#\`<constructor>\`` → ``<constructor>``
/// - Go/Java: `MyClass.myMethod().` → `myMethod` (split `.`, take last)
fn extract_name_component(token: &str) -> &str {
    // Strip trailing suffix markers: `.`, `:`, `#`, `()`.
    let s = token
        .trim_end_matches('.')
        .trim_end_matches(':')
        .trim_end_matches('#')
        .trim_end_matches("()");

    // Split on all common separator chars and take the last component.
    // This handles `User#greet`, `auth/login`, `MyClass.myMethod`.
    s.rsplit(['/', '#', '.']).next().unwrap_or(s)
}

fn convert_occurrence(o: &Occurrence) -> ScipOccurrence {
    let role = symbol_role_from_bits(o.symbol_roles);

    let range = if o.range.len() >= 4 {
        ScipRange {
            start_line: o.range[0],
            start_col: o.range[1],
            end_line: o.range[2],
            end_col: o.range[3],
        }
    } else if o.range.len() == 3 {
        // Compact format: [start_line, start_col, end_col] (same line)
        ScipRange {
            start_line: o.range[0],
            start_col: o.range[1],
            end_line: o.range[0],
            end_col: o.range[2],
        }
    } else {
        ScipRange {
            start_line: 0,
            start_col: 0,
            end_line: 0,
            end_col: 0,
        }
    };

    ScipOccurrence {
        symbol: o.symbol.clone(),
        range,
        role,
    }
}

/// Extract a `ScipSymbolRole` from the bitmask stored in `Occurrence.symbol_roles`.
///
/// SCIP stores roles as a bitset: Definition=1, Import=2, WriteAccess=4,
/// ReadAccess=8, Generated=16, Test=32, ForwardDefinition=64.
///
/// Note: scip-typescript emits cross-file reference occurrences with role=0
/// (no bits set). Since an occurrence that is not a definition is by definition
/// a reference, we treat role=0 as Reference rather than Other.
fn symbol_role_from_bits(roles: i32) -> ScipSymbolRole {
    const DEFINITION: i32 = 1;
    const IMPORT: i32 = 2;
    const WRITE_ACCESS: i32 = 4;
    const READ_ACCESS: i32 = 8;

    if roles & DEFINITION != 0 {
        ScipSymbolRole::Definition
    } else if roles & IMPORT != 0 {
        ScipSymbolRole::Import
    } else if roles & (WRITE_ACCESS | READ_ACCESS) != 0 {
        ScipSymbolRole::Reference
    } else if roles == 0 {
        // Role=0 means no bits are set. scip-typescript uses this for plain
        // references. Treat as Reference — if it were a definition, the
        // Definition bit would be set.
        ScipSymbolRole::Reference
    } else {
        // Other bits (Generated, Test, ForwardDefinition) without an
        // explicit access role.
        ScipSymbolRole::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbol_role_definition_bit() {
        assert_eq!(symbol_role_from_bits(1), ScipSymbolRole::Definition);
    }

    #[test]
    fn symbol_role_import_bit() {
        assert_eq!(symbol_role_from_bits(2), ScipSymbolRole::Import);
    }

    #[test]
    fn symbol_role_read_access_is_reference() {
        assert_eq!(symbol_role_from_bits(8), ScipSymbolRole::Reference);
    }

    #[test]
    fn symbol_role_write_access_is_reference() {
        assert_eq!(symbol_role_from_bits(4), ScipSymbolRole::Reference);
    }

    #[test]
    fn symbol_role_zero_is_reference() {
        // scip-typescript emits cross-file references with role=0 (no bits).
        // Since it's not a definition, it must be a reference.
        assert_eq!(symbol_role_from_bits(0), ScipSymbolRole::Reference);
    }

    #[test]
    fn symbol_role_forward_definition_is_other() {
        // ForwardDefinition (64) without explicit access role → Other.
        assert_eq!(symbol_role_from_bits(64), ScipSymbolRole::Other);
    }

    #[test]
    fn range_from_4_element_array() {
        let occ = Occurrence {
            range: vec![10, 5, 10, 20],
            ..Default::default()
        };
        let converted = convert_occurrence(&occ);
        assert_eq!(converted.range.start_line, 10);
        assert_eq!(converted.range.start_col, 5);
        assert_eq!(converted.range.end_line, 10);
        assert_eq!(converted.range.end_col, 20);
    }

    #[test]
    fn range_from_3_element_compact_array() {
        let occ = Occurrence {
            range: vec![7, 3, 15],
            ..Default::default()
        };
        let converted = convert_occurrence(&occ);
        assert_eq!(converted.range.start_line, 7);
        assert_eq!(converted.range.start_col, 3);
        assert_eq!(converted.range.end_line, 7);
        assert_eq!(converted.range.end_col, 15);
    }

    #[test]
    fn range_from_empty_array_defaults_to_zero() {
        let occ = Occurrence {
            range: vec![],
            ..Default::default()
        };
        let converted = convert_occurrence(&occ);
        assert_eq!(converted.range.start_line, 0);
    }

    #[test]
    fn convert_symbol_info_preserves_display_name() {
        let sym = SymbolInformation {
            symbol: "python src/auth login".into(),
            display_name: "login".into(),
            ..Default::default()
        };
        let info = convert_symbol_info(&sym);
        assert_eq!(info.display_name, "login");
        assert_eq!(info.symbol, "python src/auth login");
    }

    #[test]
    fn convert_symbol_info_preserves_relationships() {
        use scip::types::Relationship;
        let sym = SymbolInformation {
            symbol: "py auth login".into(),
            display_name: "login".into(),
            relationships: vec![Relationship {
                symbol: "py utils helper".into(),
                is_reference: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let info = convert_symbol_info(&sym);
        assert_eq!(info.relationships.len(), 1);
        assert_eq!(info.relationships[0].symbol, "py utils helper");
        assert!(info.relationships[0].is_reference);
    }

    #[test]
    fn extract_display_name_from_scip_symbol_string() {
        assert_eq!(
            extract_display_name_from_symbol("scip-python python fixture abc auth/login()."),
            "login"
        );
        assert_eq!(
            extract_display_name_from_symbol("scip-python python fixture abc utils/helper()."),
            "helper"
        );
    }

    #[test]
    fn extract_display_name_from_typescript_symbols() {
        // TypeScript uses `#` for class members, `.` for namespaces.
        assert_eq!(
            extract_display_name_from_symbol("scip-typescript npm . . path/ User#greet"),
            "greet"
        );
        assert_eq!(
            extract_display_name_from_symbol("scip-typescript npm . . path/ User#format()."),
            "format"
        );
        assert_eq!(
            extract_display_name_from_symbol("scip-typescript npm . . path/ UserService#add()."),
            "add"
        );
        // Interface properties: `IUser#id` → `id`
        assert_eq!(
            extract_display_name_from_symbol("scip-typescript npm . . path/ IUser#id."),
            "id"
        );
    }

    #[test]
    fn extract_display_name_skips_parameters() {
        // Parameter descriptors like `(user)` should be skipped, returning
        // the parent function name instead.
        let name =
            extract_display_name_from_symbol("scip-python python fixture abc auth/login().(user)");
        // The param `(user)` is skipped, then `login().` is found → `login`.
        assert_eq!(name, "login");
    }

    #[test]
    fn extract_display_name_from_empty_string() {
        assert_eq!(extract_display_name_from_symbol(""), "");
    }

    #[test]
    fn convert_symbol_info_falls_back_to_symbol_extraction() {
        // When display_name is empty, it should be extracted from the symbol string.
        let sym = SymbolInformation {
            symbol: "scip-python python fixture abc auth/login().".into(),
            display_name: "".into(), // empty — should trigger fallback
            ..Default::default()
        };
        let info = convert_symbol_info(&sym);
        assert_eq!(info.display_name, "login");
    }
}
