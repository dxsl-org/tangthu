//! Global Performance Regression Gates (see `.agents/261225-1435-tangthu-architecture-roadmap/plan.md`):
//! 1. Cold `mmap` open of `graph_csr.arrow` + `doc_vectors.arrow` < 10 ms.
//! 2. Stage 1 CSR Personalized PageRank (20 iterations) < 2 ms.
//! 3. Stage 2 `ascent` OWL 2 RL reasoning on large ontology claim graph.
//!
//! Run in release mode for strict millisecond budgets:
//! `.\scripts\cargo-ecore.ps1 test --workspace --release --test perf_gates`

use std::time::Instant;
use tangthu_ontology::{
    personalized_pagerank, run_ascent, AscentInput, GraphEdge, GraphView, PprConfig, ProofLattice,
};
use tangthu_store::{
    write_graph_csr_arrow, write_vectors_arrow, CsrBuildEdge, MmapCsrGraph, MmapVectorIndex,
    SymbolMeta, VectorRow, EMBEDDING_DIM,
};
use tangthu_types::{ClaimStatus, ObjectId, SymbolId, TxId, Validity};

struct DirectMmapView<'a>(&'a MmapCsrGraph);

impl GraphView for DirectMmapView<'_> {
    fn symbol_count(&self) -> usize {
        self.0.symbol_count()
    }
    fn get_symbol(&self, id: ObjectId) -> Option<SymbolId> {
        self.0.get_symbol(id)
    }
    fn resolve_object(&self, sym: SymbolId) -> Option<ObjectId> {
        self.0.resolve_object(sym)
    }
    fn node_domain(&self, sym: SymbolId) -> Option<SymbolId> {
        self.0.node_domain(sym)
    }
    fn node_kind(&self, sym: SymbolId) -> Option<SymbolId> {
        self.0.node_kind(sym)
    }
    fn for_each_out_edge(&self, source: SymbolId, f: &mut dyn FnMut(GraphEdge)) {
        for idx in self.0.forward_range(source) {
            f(self.0.edge_at(source, idx));
        }
    }
    fn for_each_in_edge(&self, target: SymbolId, f: &mut dyn FnMut(GraphEdge)) {
        for rev_pos in self.0.reverse_range(target) {
            let (src, idx) = self.0.reverse_entry(rev_pos);
            f(self.0.edge_at(src, idx as usize));
        }
    }
}

#[test]
fn perf_gate_mmap_open_ppr_and_ascent() {
    let tmp = tempfile::tempdir().unwrap();
    let csr_path = tmp.path().join("graph_csr.arrow");
    let vec_path = tmp.path().join("doc_vectors.arrow");

    let node_count = if cfg!(debug_assertions) { 1_000 } else { 5_000 };
    let edge_count = node_count * 4;
    let symbols: Vec<SymbolMeta> = (0..node_count)
        .map(|i| SymbolMeta {
            symbol_id: SymbolId(i as u32),
            object_id: ObjectId::new(1000 + i as u128),
            kind_sym: SymbolId(0),
            domain_sym: SymbolId(0),
        })
        .collect();
    let mut edges = Vec::with_capacity(edge_count);
    for i in 0..node_count {
        for step in 1..=4 {
            let dst = (i + step * 7) % node_count;
            edges.push(CsrBuildEdge {
                source: SymbolId(i as u32),
                target: SymbolId(dst as u32),
                predicate: SymbolId(0),
                claim_sym: SymbolId(0),
                confidence_bps: 9_000,
                validity: Validity::UNBOUNDED,
                status: ClaimStatus::Reviewed,
            });
        }
    }
    write_graph_csr_arrow(&csr_path, TxId(42), &symbols, &edges).unwrap();

    let vec_rows: Vec<VectorRow> = (0..1_000)
        .map(|i| {
            let mut emb = [0.0f32; EMBEDDING_DIM];
            emb[i % EMBEDDING_DIM] = 1.0;
            VectorRow {
                item_id: ObjectId::new(50_000 + i as u128),
                owner_sym: SymbolId((i % node_count) as u32),
                domain_sym: SymbolId(0),
                embedding: emb,
            }
        })
        .collect();
    write_vectors_arrow(&vec_path, &vec_rows).unwrap();

    // Gate 1: Cold mmap open of graph_csr.arrow + doc_vectors.arrow
    let t_open = Instant::now();
    let csr = MmapCsrGraph::open(&csr_path).unwrap();
    let vecs = MmapVectorIndex::open(&vec_path).unwrap();
    let open_ms = t_open.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(csr.symbol_count(), node_count);
    assert_eq!(vecs.len(), 1_000);
    let open_budget_ms = if cfg!(debug_assertions) { 100.0 } else { 10.0 };
    assert!(
        open_ms < open_budget_ms,
        "mmap cold open took {open_ms:.2} ms (budget < {open_budget_ms} ms)"
    );

    // Gate 2: Stage 1 CSR Personalized PageRank (20 iterations, < 2 ms in release)
    let view = DirectMmapView(&csr);
    let t_ppr = Instant::now();
    let ppr = personalized_pagerank(
        &view,
        &[(SymbolId(0), 1.0), (SymbolId(1), 0.5)],
        &PprConfig::default(),
    );
    let ppr_ms = t_ppr.elapsed().as_secs_f64() * 1000.0;
    assert!(!ppr.is_empty());
    let ppr_budget_ms = if cfg!(debug_assertions) { 150.0 } else { 2.0 };
    assert!(
        ppr_ms < ppr_budget_ms,
        "PPR 20 iterations took {ppr_ms:.2} ms (budget < {ppr_budget_ms} ms)"
    );

    // Gate 3: Stage 2 `ascent` OWL 2 RL reasoning on 100,000 claims (< 5 ms in release)
    let total_claims = if cfg!(debug_assertions) { 10_000 } else { 100_000 };
    let mut input = AscentInput::default();
    input.base_sub_concepts.push((
        SymbolId(10),
        SymbolId(11),
        ProofLattice::axiom(SymbolId(1), 10_000, Validity::UNBOUNDED),
    ));
    input.base_disjoints.push((
        SymbolId(10),
        SymbolId(12),
        ProofLattice::axiom(SymbolId(2), 10_000, Validity::UNBOUNDED),
    ));
    input.base_required_slots.push((SymbolId(11), SymbolId(51)));
    input.base_chain_rules.push((
        SymbolId(60),
        SymbolId(61),
        SymbolId(62),
        ProofLattice::axiom(SymbolId(3), 10_000, Validity::UNBOUNDED),
    ));
    input.base_instances.push((
        SymbolId(100),
        SymbolId(10),
        ProofLattice::axiom(SymbolId(4), 9_500, Validity::UNBOUNDED),
    ));
    // Active deductive edges + 100,000 ground ABox claims
    for i in 0..200u32 {
        input.base_edges.push((
            SymbolId(200 + i),
            SymbolId(60),
            SymbolId(400 + i),
            ProofLattice::axiom(SymbolId(5_000 + i), 9_000, Validity::UNBOUNDED),
        ));
        input.base_edges.push((
            SymbolId(400 + i),
            SymbolId(61),
            SymbolId(600 + i),
            ProofLattice::axiom(SymbolId(6_000 + i), 8_800, Validity::UNBOUNDED),
        ));
    }
    let ground_count = total_claims - 400;
    for i in 0..ground_count {
        input.base_edges.push((
            SymbolId(1_000 + (i as u32)),
            SymbolId(50),
            SymbolId(1_001 + (i as u32)),
            ProofLattice::axiom(SymbolId(10_000 + i as u32), 9_000, Validity::UNBOUNDED),
        ));
    }
    let t_ascent = Instant::now();
    let out = run_ascent(input, Some(SymbolId(900)), Some(SymbolId(901)));
    let ascent_ms = t_ascent.elapsed().as_secs_f64() * 1000.0;
    assert!(out.contradictions.is_empty());
    assert!(out.inferred_claims.len() >= 200);
    assert!(out
        .missing_slots
        .iter()
        .any(|m| m.subject == SymbolId(100) && m.missing_slot == SymbolId(51)));
    let ascent_budget_ms = if cfg!(debug_assertions) { 250.0 } else { 5.0 };
    assert!(
        ascent_ms < ascent_budget_ms,
        "ascent on {total_claims} claims took {ascent_ms:.2} ms (budget < {ascent_budget_ms} ms)"
    );
}
