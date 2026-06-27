//! Symbol mapping — match SCIP symbol identifiers to Synaptic graph nodes.
//!
//! SCIP symbols are opaque strings like `python src/auth py auth 5#login`.
//! Synaptic nodes are identified by `NodeId` with a `label` and `source_file`.
//! We match on `(relative_path, display_name)` since both are stable across
//! the two representations.

use std::collections::HashMap;
use std::path::Path;

use synaptic_core::NodeId;
use synaptic_graph::KnowledgeGraph;

use crate::parser::{ScipDocument, ScipIndex};

/// Maps SCIP symbol identifiers to Synaptic `NodeId`s.
#[derive(Debug, Clone, Default)]
pub struct SymbolMap {
    /// `symbol_id → NodeId`
    pub(crate) by_symbol: HashMap<String, NodeId>,
    /// Unmatched symbols (for diagnostics).
    unmatched: Vec<String>,
}

impl SymbolMap {
    /// Number of SCIP symbols successfully matched to graph nodes.
    pub fn matched_count(&self) -> usize {
        self.by_symbol.len()
    }

    /// Number of SCIP symbols that could not be matched.
    pub fn unmatched_count(&self) -> usize {
        self.unmatched.len()
    }

    /// Look up the Synaptic node for a SCIP symbol.
    pub fn get(&self, symbol: &str) -> Option<&NodeId> {
        self.by_symbol.get(symbol)
    }

    /// Unmatched symbol identifiers (for diagnostics/logging).
    pub fn unmatched(&self) -> &[String] {
        &self.unmatched
    }
}

/// Build a `SymbolMap` by matching SCIP definitions to Synaptic graph nodes.
///
/// Matching strategy:
/// 1. For each SCIP document, extract `(relative_path, display_name)` from
///    definition occurrences.
/// 2. Build a graph index: `(source_file, label_lowercase) → NodeId`.
/// 3. Match each SCIP definition to a graph node. We try several strategies
///    in order: exact path+name match, then last-descriptor match, then
///    global unique-label fallback (for cross-file symbols the SCIP indexer
///    resolved).
pub fn build_symbol_map(kg: &KnowledgeGraph, index: &ScipIndex) -> SymbolMap {
    // Build graph lookup: (source_file_normalized, label_lower) → NodeId.
    // Multiple nodes may share the same label in one file (overloads); we keep
    // the first — Synaptic's extraction already dedupes within a file.
    let mut graph_index: HashMap<(String, String), NodeId> = HashMap::new();
    let mut global_labels: HashMap<String, Vec<NodeId>> = HashMap::new();

    for n in kg.nodes() {
        if n.source_file.is_empty() {
            continue;
        }
        let path = normalize_path(&n.source_file);
        let label = normalize_label_for_match(&n.label);
        if label.is_empty() {
            continue;
        }
        graph_index
            .entry((path.clone(), label.clone()))
            .or_insert_with(|| n.id.clone());
        global_labels.entry(label).or_default().push(n.id.clone());
    }

    let mut by_symbol = HashMap::new();
    let mut unmatched = Vec::new();

    for doc in &index.documents {
        let doc_path = normalize_path(&doc.relative_path);

        // Collect definition symbols from this document.
        let definitions = collect_definitions(doc);

        for (symbol_id, display_name) in definitions {
            if display_name.is_empty() {
                continue;
            }
            let label_lower = normalize_label_for_match(&display_name);

            // Strategy (a): exact (path, label) match.
            if let Some(node_id) = graph_index.get(&(doc_path.clone(), label_lower.clone())) {
                by_symbol.insert(symbol_id, node_id.clone());
                continue;
            }

            // Strategy (b): path components may differ (e.g. SCIP uses
            // `src/auth.py`, Synaptic uses `auth.py`). Try basename match.
            let basename = path_basename(&doc_path);
            let matched = graph_index
                .iter()
                .find(|((p, l), _)| {
                    (p == &doc_path || path_basename(p) == basename) && l == &label_lower
                })
                .map(|(_, id)| id.clone());
            if let Some(node_id) = matched {
                by_symbol.insert(symbol_id, node_id);
                continue;
            }

            // Strategy (c): global unique label match.
            if let Some(candidates) = global_labels.get(&label_lower) {
                if candidates.len() == 1 {
                    by_symbol.insert(symbol_id, candidates[0].clone());
                    continue;
                }
            }

            unmatched.push(symbol_id);
        }
    }

    // Second pass: resolve symbols defined in OTHER documents that are referenced
    // by relationships. These cross-file symbols won't be in this document's
    // symbol list, so the first pass misses them.
    for doc in &index.documents {
        for sym in &doc.symbols {
            // If this symbol is already mapped, skip.
            if by_symbol.contains_key(&sym.symbol) {
                continue;
            }
            // Try to resolve this symbol's display_name against the graph
            // using global label match.
            if sym.display_name.is_empty() {
                continue;
            }
            let label_lower = normalize_label_for_match(&sym.display_name);
            if let Some(candidates) = global_labels.get(&label_lower) {
                if candidates.len() == 1 {
                    by_symbol.insert(sym.symbol.clone(), candidates[0].clone());
                }
            }
        }
    }

    SymbolMap {
        by_symbol,
        unmatched,
    }
}

/// Collect `(symbol_id, display_name)` pairs for definition occurrences.
fn collect_definitions(doc: &ScipDocument) -> Vec<(String, String)> {
    doc.symbols
        .iter()
        .map(|s| (s.symbol.clone(), s.display_name.clone()))
        .collect()
}

/// Normalize a path for matching: forward slashes, no leading `./`.
fn normalize_path(path: &str) -> String {
    let p = path.replace('\\', "/");
    let p = p.trim_start_matches("./");
    p.to_string()
}

/// Get the last path component (basename).
fn path_basename(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(path)
}

/// Normalize a label for matching between Synaptic and SCIP.
///
/// Synaptic labels often include `()` suffix (e.g. `login()`), while SCIP
/// display names may or may not. This strips `()`, `().`, `(param)` suffixes
/// and lowercases for case-insensitive comparison.
fn normalize_label_for_match(label: &str) -> String {
    let l = label.trim();
    // Strip trailing `()` or `(anything)` — function call indicators.
    let l = if l.ends_with(')') {
        // Find the opening paren and take everything before it.
        if let Some(pos) = l.rfind('(') {
            &l[..pos]
        } else {
            l
        }
    } else {
        l
    };
    // Strip trailing `.` (SCIP method suffix marker).
    let l = l.trim_end_matches('.');
    l.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{ScipOccurrence, ScipRange, ScipSymbolInfo, ScipSymbolRole};
    use synaptic_core::{FileType, Node};
    use synaptic_graph::{build_from_parts, BuildOptions};

    fn make_node(id: &str, label: &str, source_file: &str) -> Node {
        let mut n = Node {
            id: NodeId(id.into()),
            label: label.into(),
            file_type: FileType::Code,
            source_file: source_file.into(),
            source_location: None,
            community: None,
            repo: None,
            extra: serde_json::Map::new(),
        };
        n.set_kind(synaptic_core::NodeKind::Function);
        n
    }

    fn make_graph(nodes: Vec<Node>) -> KnowledgeGraph {
        build_from_parts(nodes, vec![], vec![], &BuildOptions::default())
    }

    fn make_doc(path: &str, symbols: &[(&str, &str)]) -> ScipDocument {
        ScipDocument {
            relative_path: path.into(),
            language: "python".into(),
            symbols: symbols
                .iter()
                .map(|(sym, name)| ScipSymbolInfo {
                    symbol: (*sym).into(),
                    display_name: (*name).into(),
                    relationships: vec![],
                })
                .collect(),
            occurrences: vec![],
        }
    }

    #[test]
    fn exact_path_label_match() {
        let kg = make_graph(vec![make_node("f1", "login", "src/auth.py")]);
        let index = ScipIndex {
            documents: vec![make_doc(
                "src/auth.py",
                &[("python src/auth login", "login")],
            )],
        };
        let map = build_symbol_map(&kg, &index);
        assert_eq!(map.matched_count(), 1);
        assert_eq!(map.unmatched_count(), 0);
        assert_eq!(map.get("python src/auth login"), Some(&NodeId("f1".into())));
    }

    #[test]
    fn basename_match_when_paths_differ() {
        let kg = make_graph(vec![make_node("f1", "login", "auth.py")]);
        let index = ScipIndex {
            documents: vec![make_doc(
                "src/auth.py",
                &[("python src/auth login", "login")],
            )],
        };
        let map = build_symbol_map(&kg, &index);
        assert_eq!(map.matched_count(), 1);
        assert_eq!(map.unmatched_count(), 0);
    }

    #[test]
    fn global_unique_label_fallback() {
        let kg = make_graph(vec![make_node("f1", "helper", "utils.py")]);
        let index = ScipIndex {
            documents: vec![make_doc("other.py", &[("python other helper", "helper")])],
        };
        let map = build_symbol_map(&kg, &index);
        assert_eq!(map.matched_count(), 1);
    }

    #[test]
    fn ambiguous_global_label_is_unmatched() {
        let kg = make_graph(vec![
            make_node("f1", "init", "a.py"),
            make_node("f2", "init", "b.py"),
        ]);
        let index = ScipIndex {
            documents: vec![make_doc("c.py", &[("python c init", "init")])],
        };
        let map = build_symbol_map(&kg, &index);
        assert_eq!(map.matched_count(), 0);
        assert_eq!(map.unmatched_count(), 1);
    }

    #[test]
    fn empty_display_name_skipped() {
        let kg = make_graph(vec![make_node("f1", "login", "src/auth.py")]);
        let index = ScipIndex {
            documents: vec![make_doc("src/auth.py", &[("python src/auth empty", "")])],
        };
        let map = build_symbol_map(&kg, &index);
        assert_eq!(map.matched_count(), 0);
        assert_eq!(map.unmatched_count(), 0); // skipped, not unmatched
    }

    #[test]
    fn normalize_path_strips_dot_slash() {
        assert_eq!(normalize_path("./src/main.py"), "src/main.py");
    }

    #[test]
    fn normalize_path_converts_backslashes() {
        assert_eq!(normalize_path("src\\main.py"), "src/main.py");
    }

    #[test]
    fn normalize_label_strips_parens() {
        assert_eq!(normalize_label_for_match("login()"), "login");
        assert_eq!(normalize_label_for_match("validate()"), "validate");
        assert_eq!(normalize_label_for_match("helper()"), "helper");
    }

    #[test]
    fn normalize_label_strips_scip_suffix_markers() {
        assert_eq!(normalize_label_for_match("login."), "login");
        assert_eq!(normalize_label_for_match("login"), "login");
    }

    #[test]
    fn normalize_label_strips_params() {
        assert_eq!(normalize_label_for_match("foo(x, y)"), "foo");
    }

    #[test]
    fn normalize_label_lowercases() {
        assert_eq!(normalize_label_for_match("Login()"), "login");
    }
}
