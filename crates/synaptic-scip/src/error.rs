//! SCIP semantic enrichment errors.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors produced by the SCIP enrichment pipeline.
#[derive(Debug, Error)]
pub enum ScipError {
    /// Failed to parse a `.scip` protobuf index file.
    #[error("failed to parse SCIP index: {0}")]
    Parse(String),

    /// A SCIP indexer binary returned a non-zero exit code.
    #[error("SCIP indexer '{indexer}' failed (exit {code}): {stderr}")]
    IndexerFailed {
        indexer: String,
        code: i32,
        stderr: String,
    },

    /// A required SCIP indexer binary was not found on PATH.
    #[error("SCIP indexer '{0}' not found on PATH; install it or run without --scip")]
    IndexerNotFound(String),

    /// I/O error reading/writing files.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Result of enriching a graph with SCIP data.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScipEnrichmentResult {
    /// New edges added that did not exist in the graph before.
    pub edges_added: usize,
    /// Existing `calls` edges upgraded to SCIP-resolved confidence.
    pub edges_upgraded: usize,
    /// Number of SCIP documents processed.
    pub documents_processed: usize,
    /// Number of SCIP symbols matched to graph nodes.
    pub symbols_matched: usize,
    /// Number of SCIP symbols that could not be matched (informational).
    pub symbols_unmatched: usize,
}
