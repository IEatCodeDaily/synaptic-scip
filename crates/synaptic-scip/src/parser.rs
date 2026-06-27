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
    let display_name = s.display_name.clone();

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
fn symbol_role_from_bits(roles: i32) -> ScipSymbolRole {
    // SCIP SymbolRole bit values: Definition=1, Import=2, WriteAccess=4,
    // ReadAccess=8, Generated=16, Test=32, ForwardDefinition=64.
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
    } else {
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
    fn symbol_role_zero_is_other() {
        assert_eq!(symbol_role_from_bits(0), ScipSymbolRole::Other);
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
}
