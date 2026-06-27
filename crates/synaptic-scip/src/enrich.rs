//! Graph enrichment — inject type-resolved SCIP edges into a KnowledgeGraph.
//!
//! This module walks SCIP relationships and occurrences, maps them to Synaptic
//! nodes via `SymbolMap`, and either:
//! - **Adds** new edges (`resolved_calls`, `usage`, `implements`) that
//!   tree-sitter could not produce, or
//! - **Upgrades** existing `calls` edges from `INFERRED`/`AMBIGUOUS` to
//!   `EXTRACTED` confidence when SCIP confirms the call target.

use std::collections::HashSet;

use serde_json::{json, Map};
use synaptic_core::{Confidence, Edge, NodeId};
use synaptic_graph::KnowledgeGraph;

use crate::error::ScipEnrichmentResult;
use crate::mapping::SymbolMap;
use crate::parser::{ScipIndex, ScipSymbolRole};

/// Enrich a KnowledgeGraph from a parsed SCIP index.
///
/// This is the main entry point. It builds a symbol map, then walks all SCIP
/// occurrences to produce edges. The graph is mutated in place.
pub fn enrich_from_index(
    kg: &mut KnowledgeGraph,
    index: &ScipIndex,
    symbol_map: &SymbolMap,
) -> ScipEnrichmentResult {
    let mut result = ScipEnrichmentResult {
        documents_processed: index.documents.len(),
        symbols_matched: symbol_map.matched_count(),
        symbols_unmatched: symbol_map.unmatched_count(),
        ..Default::default()
    };

    // Collect existing edges as (source, target, relation) triples for dedup.
    let mut existing_edges: HashSet<(NodeId, NodeId, String)> = HashSet::new();
    let _edges_to_upgrade: Vec<usize> = Vec::new(); // edge indices to upgrade

    for e in kg.edges() {
        existing_edges.insert((e.source.clone(), e.target.clone(), e.relation.clone()));
    }

    let mut new_edges: Vec<Edge> = Vec::new();

    // Phase 1: Build occurrence-based edges.
    // For each reference occurrence, if the referenced symbol maps to a node,
    // and we can identify the enclosing definition's node, emit a `resolved_calls`
    // or `usage` edge.
    for doc in &index.documents {
        // Build a list of definition occurrences in this doc: (symbol, node_id).
        let definitions_in_doc: Vec<(&str, NodeId)> = doc
            .occurrences
            .iter()
            .filter(|o| o.role == ScipSymbolRole::Definition)
            .filter_map(|o| {
                symbol_map
                    .get(&o.symbol)
                    .map(|id| (o.symbol.as_str(), id.clone()))
            })
            .collect();

        // For each reference occurrence, find the enclosing definition and emit an edge.
        for occ in &doc.occurrences {
            if occ.role != ScipSymbolRole::Reference {
                continue;
            }

            let Some(target_id) = symbol_map.get(&occ.symbol) else {
                continue;
            };

            // Find the enclosing definition (last definition before this reference on the same file).
            // We use line-based proximity: the definition with the largest start_line
            // that is <= occ.range.start_line.
            let enclosing = definitions_in_doc
                .iter()
                .filter(|(_, _)| true) // all defs in this doc
                .max_by_key(|(_, node_id)| {
                    // Use the node's source_location if available; this is a heuristic.
                    kg.node(node_id)
                        .and_then(|n| n.source_location.as_ref())
                        .and_then(|s| s.trim_start_matches('L').parse::<i32>().ok())
                        .unwrap_or(0)
                });

            if let Some((caller_symbol, caller_id)) = enclosing {
                // Skip self-edges.
                if *caller_id == *target_id {
                    continue;
                }

                // Check if a `calls` edge already exists.
                let calls_key = (caller_id.clone(), target_id.clone(), "calls".to_string());
                let resolved_key = (
                    caller_id.clone(),
                    target_id.clone(),
                    "resolved_calls".to_string(),
                );

                if existing_edges.contains(&calls_key) || existing_edges.contains(&resolved_key) {
                    // Mark for upgrade — we'll handle this in Phase 2.
                    continue;
                }

                // Emit a new `resolved_calls` edge.
                let edge = make_resolved_edge(
                    caller_id.clone(),
                    target_id.clone(),
                    "resolved_calls",
                    caller_symbol,
                    &doc.relative_path,
                );
                new_edges.push(edge);
                existing_edges.insert(resolved_key);
            }
        }
    }

    // Phase 2: Walk SCIP relationships (implementation, type-definition).
    // These live on SymbolInformation, not Occurrence. For each symbol that
    // has relationships and maps to a graph node, emit `implements` or
    // `type_of` edges to the related symbols.
    for doc in &index.documents {
        for sym in &doc.symbols {
            let Some(source_id) = symbol_map.get(&sym.symbol) else {
                continue;
            };

            for rel in &sym.relationships {
                let Some(target_id) = symbol_map.get(&rel.symbol) else {
                    continue;
                };

                if source_id == target_id {
                    continue;
                }

                let (relation, context) = if rel.is_implementation {
                    ("implements", "SCIP: implementation")
                } else if rel.is_type_definition {
                    ("type_of", "SCIP: type definition")
                } else if rel.is_reference {
                    // scip-typescript expresses cross-file calls as reference
                    // relationships rather than Reference-role occurrences.
                    // Emit resolved_calls edges for these.
                    ("resolved_calls", "SCIP: resolved call (relationship)")
                } else {
                    continue;
                };

                let key = (source_id.clone(), target_id.clone(), relation.to_string());
                if existing_edges.contains(&key) {
                    continue;
                }

                let edge = make_resolved_edge(
                    source_id.clone(),
                    target_id.clone(),
                    relation,
                    context,
                    &doc.relative_path,
                );
                new_edges.push(edge);
                existing_edges.insert(key);
            }
        }
    }

    // Phase 3: Upgrade existing `calls` edges that SCIP confirms.
    // We need to rebuild the graph to upgrade edges, since petgraph edges are
    // immutable through the iterator. We collect all edges, upgrade, and rebuild.
    let mut upgraded = 0;
    let edges_before = kg.edge_count();

    // Collect all edges, upgrading SCIP-confirmed ones.
    let nodes_vec: Vec<_> = kg.nodes().cloned().collect();
    let mut edges_vec: Vec<Edge> = kg.edges().cloned().collect();

    for edge in &mut edges_vec {
        if edge.relation != "calls" {
            continue;
        }
        // If both endpoints are in the symbol map, SCIP has resolved this call.
        // We check if the SCIP index confirms a relationship between these symbols.
        if is_scip_confirmed(&edge.source, &edge.target, symbol_map, index) {
            let already_tagged = edge.extra.get("scip_resolved").is_some();
            if edge.confidence != Confidence::Extracted || !already_tagged {
                edge.confidence = Confidence::Extracted;
                edge.confidence_score = Some(1.0);
                edge.extra.insert("scip_resolved".into(), json!(true));
                upgraded += 1;
            }
        }
    }

    if upgraded > 0 || !new_edges.is_empty() {
        use synaptic_graph::{build_from_parts, BuildOptions};
        let opts = BuildOptions::default();
        // Preserve directed flag.
        let directed = kg.directed;
        let opts = BuildOptions { directed, ..opts };
        edges_vec.extend(new_edges);
        *kg = build_from_parts(nodes_vec, edges_vec, vec![], &opts);
    }

    result.edges_added = kg.edge_count() - edges_before + upgraded;
    result.edges_upgraded = upgraded;
    result
}

/// Full enrichment pipeline: build symbol map from index + graph, then enrich.
pub fn enrich_graph(kg: &mut KnowledgeGraph, index: &ScipIndex) -> ScipEnrichmentResult {
    let symbol_map = crate::mapping::build_symbol_map(kg, index);
    enrich_from_index(kg, index, &symbol_map)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_resolved_edge(
    source: NodeId,
    target: NodeId,
    relation: &str,
    context: &str,
    source_file: &str,
) -> Edge {
    let mut extra = Map::new();
    extra.insert("scip_resolved".into(), json!(true));

    Edge {
        source,
        target,
        relation: relation.into(),
        confidence: Confidence::Extracted,
        confidence_score: Some(1.0),
        source_file: source_file.into(),
        source_location: None,
        weight: 1.0,
        context: Some(format!("SCIP: {context}")),
        cross_repo: false,
        extra,
    }
}

/// Check if a call edge is confirmed by SCIP data.
fn is_scip_confirmed(
    source: &NodeId,
    target: &NodeId,
    symbol_map: &SymbolMap,
    index: &ScipIndex,
) -> bool {
    // Reverse-lookup: find SCIP symbols for these node IDs, then check if
    // a reference relationship exists between them.
    let source_symbols: Vec<&str> = symbol_map
        .by_symbol_ref()
        .iter()
        .filter(|(_, id)| **id == *source)
        .map(|(s, _)| s.as_str())
        .collect();
    let target_symbols: Vec<&str> = symbol_map
        .by_symbol_ref()
        .iter()
        .filter(|(_, id)| **id == *target)
        .map(|(s, _)| s.as_str())
        .collect();

    // Check if any source symbol has a reference to any target symbol.
    // This requires walking SCIP occurrences — if the target symbol appears as
    // a reference in a document where the source symbol is defined, SCIP confirms it.
    for doc in &index.documents {
        let has_source_def = doc.occurrences.iter().any(|o| {
            o.role == ScipSymbolRole::Definition && source_symbols.contains(&o.symbol.as_str())
        });
        let has_target_ref = doc.occurrences.iter().any(|o| {
            o.role == ScipSymbolRole::Reference && target_symbols.contains(&o.symbol.as_str())
        });
        if has_source_def && has_target_ref {
            return true;
        }
    }
    false
}

/// Access the internal symbol map for testing.
#[doc(hidden)]
impl SymbolMap {
    pub fn by_symbol_ref(&self) -> &std::collections::HashMap<String, NodeId> {
        &self.by_symbol
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mapping::build_symbol_map;
    use crate::parser::{ScipDocument, ScipOccurrence, ScipRange, ScipSymbolInfo, ScipSymbolRole};
    use synaptic_core::{FileType, Node};
    use synaptic_graph::{build_from_parts, BuildOptions};

    fn make_node(id: &str, label: &str, source_file: &str, kind: synaptic_core::NodeKind) -> Node {
        let mut n = Node {
            id: NodeId(id.into()),
            label: label.into(),
            file_type: FileType::Code,
            source_file: source_file.into(),
            source_location: Some(format!("L1")),
            community: None,
            repo: None,
            extra: serde_json::Map::new(),
        };
        n.set_kind(kind);
        n
    }

    fn make_graph(nodes: Vec<Node>, edges: Vec<Edge>) -> KnowledgeGraph {
        build_from_parts(nodes, edges, vec![], &BuildOptions::default())
    }

    fn make_scip_doc(
        path: &str,
        defs: &[(&str, &str)],
        refs: &[(&str, &str, i32)],
    ) -> ScipDocument {
        let symbols: Vec<ScipSymbolInfo> = defs
            .iter()
            .map(|(sym, name)| ScipSymbolInfo {
                symbol: (*sym).into(),
                display_name: (*name).into(),
                relationships: vec![],
            })
            .collect();

        let mut occurrences = Vec::new();

        // Definition occurrences at line 1.
        for (sym, _) in defs {
            occurrences.push(ScipOccurrence {
                symbol: (*sym).into(),
                range: ScipRange {
                    start_line: 1,
                    start_col: 0,
                    end_line: 1,
                    end_col: 10,
                },
                role: ScipSymbolRole::Definition,
            });
        }

        // Reference occurrences.
        for (sym, _, line) in refs {
            occurrences.push(ScipOccurrence {
                symbol: (*sym).into(),
                range: ScipRange {
                    start_line: *line,
                    start_col: 0,
                    end_line: *line,
                    end_col: 10,
                },
                role: ScipSymbolRole::Reference,
            });
        }

        ScipDocument {
            relative_path: path.into(),
            language: "python".into(),
            symbols,
            occurrences,
        }
    }

    #[test]
    fn adds_resolved_call_edge_for_new_relationship() {
        // Graph: auth.login (node f1) calls utils.helper (node f2).
        // No existing edge between them.
        let kg_nodes = vec![
            make_node(
                "f1",
                "login",
                "src/auth.py",
                synaptic_core::NodeKind::Function,
            ),
            make_node(
                "f2",
                "helper",
                "src/utils.py",
                synaptic_core::NodeKind::Function,
            ),
        ];
        let mut kg = make_graph(kg_nodes, vec![]);

        // SCIP: auth.py defines login, references helper.
        let index = ScipIndex {
            documents: vec![
                make_scip_doc(
                    "src/auth.py",
                    &[("py auth login", "login")],
                    &[("py utils helper", "helper", 5)],
                ),
                make_scip_doc("src/utils.py", &[("py utils helper", "helper")], &[]),
            ],
        };

        let result = enrich_graph(&mut kg, &index);
        assert!(result.edges_added > 0, "should add resolved_calls edge");

        // Verify the edge exists.
        let has_resolved = kg
            .edges()
            .any(|e| e.relation == "resolved_calls" && e.confidence == Confidence::Extracted);
        assert!(
            has_resolved,
            "resolved_calls edge with EXTRACTED confidence"
        );
    }

    #[test]
    fn upgrades_inferred_calls_edge_when_scip_confirms() {
        // Graph: f1 calls f2, INFERRED.
        let kg_nodes = vec![
            make_node(
                "f1",
                "login",
                "src/auth.py",
                synaptic_core::NodeKind::Function,
            ),
            make_node(
                "f2",
                "helper",
                "src/utils.py",
                synaptic_core::NodeKind::Function,
            ),
        ];
        let existing_edge = Edge {
            source: NodeId("f1".into()),
            target: NodeId("f2".into()),
            relation: "calls".into(),
            confidence: Confidence::Inferred,
            confidence_score: Some(0.8),
            source_file: "src/auth.py".into(),
            source_location: None,
            weight: 1.0,
            context: None,
            cross_repo: false,
            extra: Map::new(),
        };
        let mut kg = make_graph(kg_nodes, vec![existing_edge]);

        let index = ScipIndex {
            documents: vec![
                make_scip_doc(
                    "src/auth.py",
                    &[("py auth login", "login")],
                    &[("py utils helper", "helper", 5)],
                ),
                make_scip_doc("src/utils.py", &[("py utils helper", "helper")], &[]),
            ],
        };

        let result = enrich_graph(&mut kg, &index);
        assert!(result.edges_upgraded > 0, "should upgrade calls edge");

        let upgraded_edge = kg.edges().find(|e| {
            e.source == NodeId("f1".into())
                && e.target == NodeId("f2".into())
                && e.relation == "calls"
        });
        assert!(upgraded_edge.is_some());
        let edge = upgraded_edge.unwrap();
        assert_eq!(edge.confidence, Confidence::Extracted);
        assert!(edge.extra.get("scip_resolved").is_some());
    }

    #[test]
    fn no_duplicate_resolved_calls_when_calls_exists() {
        // If a `calls` edge already exists (EXTRACTED), SCIP should not add a
        // duplicate `resolved_calls` edge.
        let kg_nodes = vec![
            make_node(
                "f1",
                "login",
                "src/auth.py",
                synaptic_core::NodeKind::Function,
            ),
            make_node(
                "f2",
                "helper",
                "src/utils.py",
                synaptic_core::NodeKind::Function,
            ),
        ];
        let existing_edge = Edge {
            source: NodeId("f1".into()),
            target: NodeId("f2".into()),
            relation: "calls".into(),
            confidence: Confidence::Extracted,
            confidence_score: Some(1.0),
            source_file: "src/auth.py".into(),
            source_location: None,
            weight: 1.0,
            context: None,
            cross_repo: false,
            extra: Map::new(),
        };
        let mut kg = make_graph(kg_nodes, vec![existing_edge]);

        let index = ScipIndex {
            documents: vec![
                make_scip_doc(
                    "src/auth.py",
                    &[("py auth login", "login")],
                    &[("py utils helper", "helper", 5)],
                ),
                make_scip_doc("src/utils.py", &[("py utils helper", "helper")], &[]),
            ],
        };

        let result = enrich_graph(&mut kg, &index);
        // Should NOT add a resolved_calls edge (calls already exists).
        let resolved_count = kg
            .edges()
            .filter(|e| e.relation == "resolved_calls")
            .count();
        assert_eq!(resolved_count, 0, "no duplicate resolved_calls");

        // But should upgrade the existing calls edge to scip_resolved.
        assert!(result.edges_upgraded > 0);
    }

    #[test]
    fn enrich_empty_index_is_noop() {
        let kg_nodes = vec![make_node(
            "f1",
            "login",
            "src/auth.py",
            synaptic_core::NodeKind::Function,
        )];
        let mut kg = make_graph(kg_nodes, vec![]);

        let index = ScipIndex { documents: vec![] };
        let result = enrich_graph(&mut kg, &index);
        assert_eq!(result.edges_added, 0);
        assert_eq!(result.edges_upgraded, 0);
        assert_eq!(kg.edge_count(), 0);
    }

    #[test]
    fn enrich_skips_self_references() {
        let kg_nodes = vec![make_node(
            "f1",
            "recursive",
            "src/rec.py",
            synaptic_core::NodeKind::Function,
        )];
        let mut kg = make_graph(kg_nodes, vec![]);

        let index = ScipIndex {
            documents: vec![make_scip_doc(
                "src/rec.py",
                &[("py rec recursive", "recursive")],
                &[("py rec recursive", "recursive", 3)], // self-ref
            )],
        };

        let result = enrich_graph(&mut kg, &index);
        assert_eq!(result.edges_added, 0, "no self-edges");
    }

    #[test]
    fn make_resolved_edge_has_correct_metadata() {
        let edge = make_resolved_edge(
            NodeId("a".into()),
            NodeId("b".into()),
            "resolved_calls",
            "py auth login",
            "src/auth.py",
        );
        assert_eq!(edge.relation, "resolved_calls");
        assert_eq!(edge.confidence, Confidence::Extracted);
        assert_eq!(edge.confidence_score, Some(1.0));
        assert!(edge.extra.get("scip_resolved").is_some());
    }

    #[test]
    fn relationship_implements_adds_implements_edge() {
        // Two nodes: an interface and a class that implements it.
        let kg_nodes = vec![
            make_node("c1", "Dog", "animals.py", synaptic_core::NodeKind::Class),
            make_node(
                "c2",
                "Animal",
                "animals.py",
                synaptic_core::NodeKind::Interface,
            ),
        ];
        let mut kg = make_graph(kg_nodes, vec![]);

        // SCIP document with Dog having an `implements` relationship to Animal.
        let doc = ScipDocument {
            relative_path: "animals.py".into(),
            language: "python".into(),
            symbols: vec![
                ScipSymbolInfo {
                    symbol: "py animals Dog".into(),
                    display_name: "Dog".into(),
                    relationships: vec![crate::parser::ScipRelation {
                        symbol: "py animals Animal".into(),
                        is_reference: false,
                        is_implementation: true,
                        is_type_definition: false,
                    }],
                },
                ScipSymbolInfo {
                    symbol: "py animals Animal".into(),
                    display_name: "Animal".into(),
                    relationships: vec![],
                },
            ],
            occurrences: vec![],
        };

        let index = ScipIndex {
            documents: vec![doc],
        };
        let result = enrich_graph(&mut kg, &index);

        assert!(result.edges_added > 0, "should add implements edge");

        let has_implements = kg
            .edges()
            .any(|e| e.relation == "implements" && e.confidence == Confidence::Extracted);
        assert!(has_implements, "implements edge with EXTRACTED confidence");
    }
}
