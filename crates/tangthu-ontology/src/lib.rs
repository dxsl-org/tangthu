//! Staged in-RAM Ontology Reasoning Engine for Tàng thư.
//!
//! Progression:
//! - Stage 1 (v0.1): `u32` CSR Personalized PageRank / Spreading Activation (< 2 ms) + RRF.
//! - Stage 2 (v0.2): `ascent` (`MIT`) OWL 2 RL + Concept/Frame Meta-Rules with `ProofLattice`.
//! - Stage 3 (v0.3): `datafrog` (`MIT OR Apache-2.0`) clean-room dynamic Horn-clause graph rule compiler.

#![forbid(unsafe_code)]

pub mod meta;
pub mod proof;
pub mod stage1_ppr;
pub mod stage2_ascent;
pub mod stage3;

pub use proof::{ProofLattice, MAX_PROOF_SUPPORT};
pub use stage1_ppr::{
    collect_k_hop_cone, personalized_pagerank, rrf_fuse, GraphEdge, GraphView, PprConfig,
};
pub use stage2_ascent::{
    run_ascent, AscentInput, AscentOutput, OntologyMetaFacts, StagedReasoner,
};

use tangthu_types::{ObjectId, SymbolId, TxId};

/// One inferred relationship paired with its explainability proof lattice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferredClaim {
    pub subject: SymbolId,
    pub predicate: SymbolId,
    pub object: SymbolId,
    pub proof: ProofLattice,
}

/// Detected ontological contradiction (e.g., an object belongs to two `DISJOINT_WITH` / `contrast_pairs` concepts).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContradictionFinding {
    pub subject: SymbolId,
    pub concept_a: SymbolId,
    pub concept_b: SymbolId,
    pub proof: ProofLattice,
}

/// Missing mandatory slot reported by stratified negation (`!has_slot`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingSlotFinding {
    pub subject: SymbolId,
    pub concept: SymbolId,
    pub missing_slot: SymbolId,
}

/// Compact inferred context subgraph returned to Haily or external MCP agents.
#[derive(Clone, Debug, Default)]
pub struct SubgraphContextBundle {
    pub as_of_tx: TxId,
    pub ranked_nodes: Vec<(ObjectId, f32)>,
    pub inferred_claims: Vec<InferredClaim>,
    pub contradictions: Vec<ContradictionFinding>,
    pub missing_slots: Vec<MissingSlotFinding>,
}

/// Unified reasoning trait isolating callers from the underlying stage implementation
/// (Stage 1 CSR/PPR, Stage 2 `ascent`, Stage 3 `datafrog`).
pub trait OntologyReasoner: Send + Sync {
    /// Expands `seed_nodes` using graph activation + deductive ontology rules at `(as_of_time_ms, as_of_tx)`.
    fn expand_context(
        &self,
        seed_nodes: &[ObjectId],
        as_of_time_ms: i64,
        as_of_tx: TxId,
        max_hops: u8,
    ) -> SubgraphContextBundle;

    /// Runs integrity checks (disjoint contradictions & missing required slots) over a domain slice.
    fn check_integrity(
        &self,
        domain_root: ObjectId,
        as_of_time_ms: i64,
    ) -> (Vec<ContradictionFinding>, Vec<MissingSlotFinding>);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage3::{evaluate_query, FactStore, RuleError, StaticSymbolProvider};
    use std::collections::HashMap;
    use tangthu_types::{ClaimStatus, Validity};

    #[test]
    fn proof_lattice_compose_and_join_are_monotonic_and_bounded() {
        let p1 = ProofLattice::axiom(
            SymbolId(1),
            9_000,
            Validity {
                valid_from: Some(10),
                valid_until: Some(100),
            },
        );
        let p2 = ProofLattice::axiom(
            SymbolId(2),
            7_500,
            Validity {
                valid_from: Some(50),
                valid_until: Some(200),
            },
        );
        let combined = p1.compose(&p2).expect("overlapping validity");
        assert_eq!(combined.confidence_bps, 7_500);
        assert_eq!(
            combined.validity,
            Validity {
                valid_from: Some(50),
                valid_until: Some(100),
            }
        );
        assert_eq!(combined.support_claims(), &[SymbolId(1), SymbolId(2)]);

        let stronger = ProofLattice::axiom(SymbolId(3), 9_500, Validity::UNBOUNDED);
        assert_eq!(combined.join(&stronger), stronger);
        assert_eq!(stronger.join(&combined), stronger);

        // Commutativity even on equal confidence and equal support length
        let tie_a = ProofLattice::axiom(SymbolId(10), 8_000, Validity::UNBOUNDED);
        let tie_b = ProofLattice::axiom(SymbolId(20), 8_000, Validity::UNBOUNDED);
        assert_eq!(tie_a.join(&tie_b), tie_b.join(&tie_a));
    }

    #[test]
    fn stage2_ascent_handles_owl2_rl_chains_cycles_contradictions_and_missing_slots() {
        let s = SymbolId;
        let v = Validity {
            valid_from: Some(100),
            valid_until: Some(500),
        };
        let input = AscentInput {
            // Cyclic + multi-hop sub_concept hierarchy
            base_sub_concepts: vec![
                (s(10), s(11), ProofLattice::axiom(s(100), 9_500, v)), // tech -> capability
                (s(11), s(12), ProofLattice::axiom(s(101), 9_000, v)), // capability -> resource
                (s(12), s(11), ProofLattice::axiom(s(102), 8_000, v)), // cycle! must terminate
            ],
            // Disjoint concepts (contrast_pairs)
            base_disjoints: vec![(s(10), s(20), ProofLattice::axiom(s(103), 10_000, v))],
            // Entity 1 is instance of BOTH tech (10) and electronics (20) -> contradiction!
            base_instances: vec![
                (s(1), s(10), ProofLattice::axiom(s(104), 9_200, v)),
                (s(1), s(20), ProofLattice::axiom(s(105), 8_800, v)),
            ],
            // Required slot 50 on capability (11) inherited by tech (10) -> missing on entity 1!
            base_required_slots: vec![(s(11), s(50))],
            // Data-driven chain rule: father (60) + brother (61) => uncle (62)
            base_chain_rules: vec![(s(60), s(61), s(62), ProofLattice::axiom(s(106), 10_000, v))],
            // Transitive relation 70 + inverse 71 <-> 72 + symmetric 73
            base_transitives: vec![(s(70), ProofLattice::axiom(s(107), 10_000, v))],
            base_inverses: vec![(s(71), s(72), ProofLattice::axiom(s(108), 10_000, v))],
            base_symmetrics: vec![(s(73), ProofLattice::axiom(s(109), 10_000, v))],
            base_edges: vec![
                (s(2), s(60), s(3), ProofLattice::axiom(s(110), 9_000, v)),
                (s(3), s(61), s(4), ProofLattice::axiom(s(111), 8_500, v)),
                (s(5), s(70), s(6), ProofLattice::axiom(s(112), 9_000, v)),
                (s(6), s(70), s(7), ProofLattice::axiom(s(113), 8_000, v)),
                (s(8), s(71), s(9), ProofLattice::axiom(s(114), 9_500, v)),
                (s(8), s(73), s(9), ProofLattice::axiom(s(115), 9_500, v)),
            ],
            ..Default::default()
        };

        let out = run_ascent(input, Some(s(900)), Some(s(901)));

        // Chain rule derived: (2, 62, 4) with confidence min(9000, 8500, 10000) = 8500
        assert!(out.inferred_claims.iter().any(|c| {
            c.subject == s(2)
                && c.predicate == s(62)
                && c.object == s(4)
                && c.proof.confidence_bps == 8_500
        }));
        // Transitive derived: (5, 70, 7)
        assert!(out
            .inferred_claims
            .iter()
            .any(|c| c.subject == s(5) && c.predicate == s(70) && c.object == s(7)));
        // Inverse derived: (9, 72, 8)
        assert!(out
            .inferred_claims
            .iter()
            .any(|c| c.subject == s(9) && c.predicate == s(72) && c.object == s(8)));
        // Symmetric derived: (9, 73, 8)
        assert!(out
            .inferred_claims
            .iter()
            .any(|c| c.subject == s(9) && c.predicate == s(73) && c.object == s(8)));
        // Inherited instance_of: (1, 900, 12)
        assert!(out
            .inferred_claims
            .iter()
            .any(|c| c.subject == s(1) && c.predicate == s(900) && c.object == s(12)));

        // Contradiction detected on entity 1 for (10, 20)
        assert_eq!(out.contradictions.len(), 1);
        assert_eq!(out.contradictions[0].subject, s(1));
        assert_eq!(out.contradictions[0].concept_a, s(10));
        assert_eq!(out.contradictions[0].concept_b, s(20));
        assert_eq!(out.contradictions[0].proof.confidence_bps, 8_800);

        // Stratified negation detects missing inherited required_slot 50 on entity 1
        assert!(out
            .missing_slots
            .iter()
            .any(|m| m.subject == s(1) && m.missing_slot == s(50)));
    }

    #[test]
    fn stage3_datafrog_magic_sets_negation_virtuals_and_negative_cycle_rejection() {
        let mut provider = StaticSymbolProvider::default();
        provider.symbols.insert("links_to".into(), SymbolId(1));
        provider.symbols.insert("a".into(), SymbolId(10));
        provider.symbols.insert("b".into(), SymbolId(11));
        provider.symbols.insert("c".into(), SymbolId(12));
        provider.symbols.insert("d".into(), SymbolId(13));
        provider
            .fts_results
            .insert("hop dong".into(), vec![SymbolId(10)]);

        let mut facts = FactStore::default();
        facts.insert_3("edge", SymbolId(10), SymbolId(1), SymbolId(11));
        facts.insert_3("edge", SymbolId(11), SymbolId(1), SymbolId(12));
        facts.insert_3("edge", SymbolId(12), SymbolId(1), SymbolId(13));
        facts.insert_1("archived", SymbolId(13));

        let prog = r#"
            reach(X, Y) :- edge(X, :links_to, Y).
            reach(X, Z) :- reach(X, Y), edge(Y, :links_to, Z).
            live_hit(Y) :- *fts_match(X, "hop dong", 5), reach(X, Y), !archived(Y).
        "#;

        let res = evaluate_query(prog, "live_hit(Y)", &facts, &provider).unwrap();
        assert_eq!(res.columns, vec!["Y"]);
        assert_eq!(res.rows, vec![vec![SymbolId(11)], vec![SymbolId(12)]]);

        // Magic Sets bound query
        let bound_res = evaluate_query(prog, "reach(:a, Y)", &facts, &provider).unwrap();
        assert_eq!(
            bound_res.rows,
            vec![vec![SymbolId(11)], vec![SymbolId(12)], vec![SymbolId(13)]]
        );

        // Unstratifiable negative cycle must be rejected by Tarjan SCC
        let bad_prog = "p(X) :- edge(X, :links_to, _), !q(X).\nq(X) :- edge(X, :links_to, _), !p(X).";
        let err = evaluate_query(bad_prog, "p(X)", &facts, &provider).unwrap_err();
        assert!(matches!(err, RuleError::NegativeCycle { .. }));
    }

    struct MiniGraph {
        edges: Vec<GraphEdge>,
        objs: HashMap<SymbolId, ObjectId>,
        syms: HashMap<ObjectId, SymbolId>,
    }

    impl GraphView for MiniGraph {
        fn symbol_count(&self) -> usize {
            self.objs.len()
        }
        fn get_symbol(&self, id: ObjectId) -> Option<SymbolId> {
            self.syms.get(&id).copied()
        }
        fn resolve_object(&self, sym: SymbolId) -> Option<ObjectId> {
            self.objs.get(&sym).copied()
        }
        fn node_domain(&self, _sym: SymbolId) -> Option<SymbolId> {
            None
        }
        fn node_kind(&self, _sym: SymbolId) -> Option<SymbolId> {
            None
        }
        fn for_each_out_edge(&self, source: SymbolId, f: &mut dyn FnMut(GraphEdge)) {
            for &e in &self.edges {
                if e.source == source {
                    f(e);
                }
            }
        }
        fn for_each_in_edge(&self, target: SymbolId, f: &mut dyn FnMut(GraphEdge)) {
            for &e in &self.edges {
                if e.target == target {
                    f(e);
                }
            }
        }
    }

    #[test]
    fn stage1_ppr_conserves_mass_and_ranks_neighbors_and_rrf_fuses() {
        let mut objs = HashMap::new();
        let mut syms = HashMap::new();
        for i in 0..4u32 {
            let oid = ObjectId::new(100 + i as u128);
            objs.insert(SymbolId(i), oid);
            syms.insert(oid, SymbolId(i));
        }
        let g = MiniGraph {
            edges: vec![
                GraphEdge {
                    source: SymbolId(0),
                    target: SymbolId(1),
                    predicate: SymbolId(0),
                    claim_sym: SymbolId(0),
                    confidence_bps: 10_000,
                    validity: Validity::UNBOUNDED,
                    status: ClaimStatus::Reviewed,
                },
                GraphEdge {
                    source: SymbolId(1),
                    target: SymbolId(2),
                    predicate: SymbolId(0),
                    claim_sym: SymbolId(0),
                    confidence_bps: 10_000,
                    validity: Validity::UNBOUNDED,
                    status: ClaimStatus::Reviewed,
                },
            ],
            objs,
            syms,
        };
        let ranked = personalized_pagerank(&g, &[(SymbolId(0), 1.0)], &PprConfig::default());
        let total: f32 = ranked.iter().map(|(_, s)| *s).sum();
        assert!((total - 1.0).abs() < 1e-3, "total mass = {total}");
        assert_eq!(ranked[0].0, SymbolId(0));
        assert_eq!(ranked[1].0, SymbolId(1));
        assert_eq!(ranked[2].0, SymbolId(2));

        let fused = rrf_fuse(
            &[ObjectId(101), ObjectId(102)],
            &[ObjectId(101)],
            &[ObjectId(100), ObjectId(101)],
            60.0,
        );
        assert_eq!(fused[0].0, ObjectId(101));
    }
}
