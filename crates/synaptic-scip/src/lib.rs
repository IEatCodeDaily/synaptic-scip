//! SCIP (Sourcegraph Code Intelligence Protocol) semantic enrichment for Synaptic.
//!
//! This crate enriches a Synaptic `KnowledgeGraph` with type-resolved edges
//! derived from SCIP indexes. It bridges the gap between tree-sitter structural
//! analysis (fast, imprecise) and full semantic type resolution (precise).
//!
//! ## Pipeline
//!
//! 1. **Parse** — read `.scip` protobuf index files produced by language-specific
//!    SCIP indexers (scip-python, scip-typescript, scip-go, etc.)
//! 2. **Map** — match SCIP symbol identifiers to Synaptic graph nodes by
//!    `(relative_path, label)` lookup
//! 3. **Enrich** — inject type-resolved edges (`resolved_calls`, `usage`,
//!    `implements`) and upgrade existing `calls` edges from `INFERRED` to
//!    `EXTRACTED` when SCIP confirms them

pub mod enrich;
pub mod error;
pub mod indexer;
pub mod mapping;
pub mod parser;

pub use enrich::{enrich_from_index, enrich_graph};
pub use error::{ScipEnrichmentResult, ScipError};
pub use indexer::{run_indexers, IndexerConfig, IndexerSpec};
pub use mapping::{build_symbol_map, SymbolMap};
pub use parser::{
    parse_scip_bytes, parse_scip_file, ScipDocument, ScipIndex, ScipOccurrence, ScipRange,
    ScipRelation, ScipSymbolInfo, ScipSymbolRole,
};

use serde::{Deserialize, Serialize};

/// Configuration for a SCIP enrichment run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScipConfig {
    /// Root directory of the repository (for relative path computation).
    pub root: Option<String>,
    /// If true, attempt to run SCIP indexers automatically before enrichment.
    /// If false, only consume pre-existing `.scip` files.
    pub run_indexers: bool,
    /// Directory to search for `.scip` index files (defaults to
    /// `{root}/.scip/`).
    pub index_dir: Option<String>,
}
