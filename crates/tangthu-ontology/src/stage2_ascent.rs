//! Stage 2 Reasoner: OWL 2 RL + Concept/Frame Meta-Rules compiled via `ascent!` (`MIT`)
//! carrying `ProofLattice` witnesses, `ContradictionFinding`, and stratified `!has_slot`
//! `MissingSlotFinding`.

use crate::meta;
use crate::proof::ProofLattice;
use crate::stage1_ppr::{collect_k_hop_cone, personalized_pagerank, GraphView, PprConfig};
use crate::{
    ContradictionFinding, InferredClaim, MissingSlotFinding, OntologyReasoner,
    SubgraphContextBundle,
};
use std::collections::{HashMap, HashSet};
use tangthu_types::{ClaimStatus, ObjectId, SymbolId, TxId};

/// Input fact snapshot fed into the Stage 2 `ascent!` program after bitemporal validity pushdown.
#[derive(Clone, Debug, Default)]
pub struct AscentInput {
    pub base_edges: Vec<(SymbolId, SymbolId, SymbolId, ProofLattice)>,
    pub base_instances: Vec<(SymbolId, SymbolId, ProofLattice)>,
    pub base_sub_concepts: Vec<(SymbolId, SymbolId, ProofLattice)>,
    pub base_sub_preds: Vec<(SymbolId, SymbolId, ProofLattice)>,
    pub base_disjoints: Vec<(SymbolId, SymbolId, ProofLattice)>,
    pub base_inverses: Vec<(SymbolId, SymbolId, ProofLattice)>,
    pub base_transitives: Vec<(SymbolId, ProofLattice)>,
    pub base_symmetrics: Vec<(SymbolId, ProofLattice)>,
    pub base_chain_rules: Vec<(SymbolId, SymbolId, SymbolId, ProofLattice)>,
    pub base_required_slots: Vec<(SymbolId, SymbolId)>,
    /// Additional satisfied slots derived from N-ary `role_bindings` on claims attached to a subject.
    pub base_role_slots: Vec<(SymbolId, SymbolId)>,
    /// Reified dispute links `(disputing_claim, disputed_claim)`.
    pub base_disputes: Vec<(SymbolId, SymbolId)>,
}

/// Output of one Stage 2 `ascent!` fixpoint run.
#[derive(Clone, Debug, Default)]
pub struct AscentOutput {
    pub inferred_claims: Vec<InferredClaim>,
    pub contradictions: Vec<ContradictionFinding>,
    pub missing_slots: Vec<MissingSlotFinding>,
    pub disputed_claims: Vec<(SymbolId, SymbolId)>,
}

ascent::ascent! {
    struct OntologyProgram;

    // Input EDB relations (post bitemporal pushdown)
    relation base_edge(SymbolId, SymbolId, SymbolId, ProofLattice);
    relation base_instance_of(SymbolId, SymbolId, ProofLattice);
    relation base_sub_concept(SymbolId, SymbolId, ProofLattice);
    relation base_sub_pred(SymbolId, SymbolId, ProofLattice);
    relation base_disjoint(SymbolId, SymbolId, ProofLattice);
    relation base_inverse(SymbolId, SymbolId, ProofLattice);
    relation base_transitive(SymbolId, ProofLattice);
    relation base_symmetric(SymbolId, ProofLattice);
    relation base_chain_rule(SymbolId, SymbolId, SymbolId, ProofLattice);
    relation base_required_slot(SymbolId, SymbolId);
    relation base_role_slot(SymbolId, SymbolId);
    relation base_dispute(SymbolId, SymbolId);

    // Proof-carrying lattices (at most 1 optimal ProofLattice per tuple key)
    lattice sub_concept(SymbolId, SymbolId, ProofLattice);
    lattice sub_pred(SymbolId, SymbolId, ProofLattice);
    lattice instance_of(SymbolId, SymbolId, ProofLattice);
    lattice edge(SymbolId, SymbolId, SymbolId, ProofLattice);
    lattice disjoint(SymbolId, SymbolId, ProofLattice);
    lattice inverse(SymbolId, SymbolId, ProofLattice);
    lattice contradiction(SymbolId, SymbolId, SymbolId, ProofLattice);

    // Stratified upper-stratum relations for negation (`!has_slot`)
    relation has_slot(SymbolId, SymbolId);
    relation effective_required_slot(SymbolId, SymbolId);
    relation missing_slot(SymbolId, SymbolId, SymbolId);
    relation disputed(SymbolId, SymbolId);

    // 1. Seed lattices from base facts
    sub_concept(a, b, pr.clone()) <-- base_sub_concept(a, b, pr);
    sub_pred(p1, p2, pr.clone()) <-- base_sub_pred(p1, p2, pr);
    instance_of(x, c, pr.clone()) <-- base_instance_of(x, c, pr);
    edge(x, p, y, pr.clone()) <-- base_edge(x, p, y, pr);
    disjoint(c1, c2, pr.clone()) <-- base_disjoint(c1, c2, pr);
    inverse(p, q, pr.clone()) <-- base_inverse(p, q, pr);
    disputed(a, b) <-- base_dispute(a, b);

    // 2. Transitive closure of concept hierarchy (`sub_concept_of`)
    sub_concept(a, c, pr3) <--
        sub_concept(a, b, pr1),
        sub_concept(b, c, pr2),
        if a != c,
        if let Some(pr3) = pr1.compose(pr2);

    // 3. Upward concept inheritance (`instance_of`)
    instance_of(x, c2, pr3) <--
        instance_of(x, c1, pr1),
        sub_concept(c1, c2, pr2),
        if let Some(pr3) = pr1.compose(pr2);

    // 4. Transitive closure of predicate hierarchy (`sub_predicate_of`)
    sub_pred(p1, p3, pr3) <--
        sub_pred(p1, p2, pr1),
        sub_pred(p2, p3, pr2),
        if p1 != p3,
        if let Some(pr3) = pr1.compose(pr2);

    // 5. Sub-predicate lifting
    edge(x, p2, y, pr3) <--
        edge(x, p1, y, pr1),
        sub_pred(p1, p2, pr2),
        if let Some(pr3) = pr1.compose(pr2);

    // 6. Symmetric inverse declaration & edge inversion
    inverse(q, p, pr.clone()) <-- inverse(p, q, pr);
    edge(y, q, x, pr3) <--
        edge(x, p, y, pr1),
        inverse(p, q, pr2),
        if let Some(pr3) = pr1.compose(pr2);

    // 7. Symmetric predicate mirroring
    edge(y, p, x, pr3) <--
        base_symmetric(p, pr_s),
        edge(x, p, y, pr1),
        if let Some(pr3) = pr1.compose(pr_s);

    // 8. Transitive predicate closure
    edge(x, p, z, pr3) <--
        base_transitive(p, pr_t),
        edge(x, p, y, pr1),
        edge(y, p, z, pr2),
        if x != z,
        if let Some(pr12) = pr1.compose(pr2),
        if let Some(pr3) = pr12.compose(pr_t);

    // 9. Data-driven 2-hop property chain rules (`meta:chain_rule` + `role:step_1`/`role:step_2`)
    edge(x, p3, z, pr3) <--
        base_chain_rule(p1, p2, p3, pr_r),
        edge(x, p1, y, pr1),
        edge(y, p2, z, pr2),
        if let Some(pr12) = pr1.compose(pr2),
        if let Some(pr3) = pr12.compose(pr_r);

    // 10. Disjointness symmetry & inheritance down sub-concepts
    disjoint(c2, c1, pr.clone()) <-- disjoint(c1, c2, pr);
    disjoint(c_sub, c2, pr3) <--
        sub_concept(c_sub, c1, pr1),
        disjoint(c1, c2, pr2),
        if let Some(pr3) = pr1.compose(pr2);

    // 11. Contradiction detection (canonical c1 < c2 to eliminate duplicate symmetric findings)
    contradiction(x, c1, c2, pr3) <--
        disjoint(c1, c2, pr_d),
        if c1 < c2,
        instance_of(x, c1, pr1),
        instance_of(x, c2, pr2),
        if let Some(pr12) = pr1.compose(pr2),
        if let Some(pr3) = pr12.compose(pr_d);

    // 12. Effective required slots (direct + inherited from super-concepts)
    effective_required_slot(c, s) <-- base_required_slot(c, s);
    effective_required_slot(c_sub, s) <--
        sub_concept(c_sub, c_sup, _),
        base_required_slot(c_sup, s);

    // 13. Stratified negation: slot satisfaction & missing mandatory slot detection
    has_slot(x, s) <-- edge(x, s, _, _);
    has_slot(x, s) <-- base_role_slot(x, s);
    missing_slot(x, c, s) <--
        instance_of(x, c, _),
        effective_required_slot(c, s),
        !has_slot(x, s);
}

/// Runs the Stage 2 `ascent!` OWL 2 RL + Frame reasoning program to fixpoint.
///
/// Uses TBox active-predicate projection: passive ground ABox edges whose predicate participates
/// in no `sub_pred` / `inverse` / `transitive` / `symmetric` / `chain_rule` axiom never need to
/// populate the `edge` lattice (they only feed `base_role_slot` when matching a `required_slot`),
/// keeping 100,000-claim evaluation under 5 ms with mathematically identical outputs.
pub fn run_ascent(
    input: AscentInput,
    instance_of_sym: Option<SymbolId>,
    sub_concept_sym: Option<SymbolId>,
) -> AscentOutput {
    let mut deductive_preds: HashSet<SymbolId> = HashSet::new();
    for &(p1, p2, _) in &input.base_sub_preds {
        deductive_preds.insert(p1);
        deductive_preds.insert(p2);
    }
    for &(p, q, _) in &input.base_inverses {
        deductive_preds.insert(p);
        deductive_preds.insert(q);
    }
    for &(p, _) in &input.base_transitives {
        deductive_preds.insert(p);
    }
    for &(p, _) in &input.base_symmetrics {
        deductive_preds.insert(p);
    }
    for &(p1, p2, p3, _) in &input.base_chain_rules {
        deductive_preds.insert(p1);
        deductive_preds.insert(p2);
        deductive_preds.insert(p3);
    }

    let required_slot_preds: HashSet<SymbolId> =
        input.base_required_slots.iter().map(|&(_, s)| s).collect();

    let mut active_edges = Vec::new();
    let mut base_edge_keys: HashSet<(SymbolId, SymbolId, SymbolId)> = HashSet::new();
    let mut base_role_slots = input.base_role_slots;

    for (s, p, o, pr) in input.base_edges {
        if deductive_preds.contains(&p) {
            base_edge_keys.insert((s, p, o));
            active_edges.push((s, p, o, pr));
        } else if required_slot_preds.contains(&p) {
            base_role_slots.push((s, p));
        }
    }

    let base_instance_keys: HashSet<(SymbolId, SymbolId)> = input
        .base_instances
        .iter()
        .map(|(x, c, _)| (*x, *c))
        .collect();
    let base_sub_keys: HashSet<(SymbolId, SymbolId)> = input
        .base_sub_concepts
        .iter()
        .map(|(a, b, _)| (*a, *b))
        .collect();

    let mut prog = OntologyProgram {
        base_edge: active_edges,
        base_instance_of: input.base_instances,
        base_sub_concept: input.base_sub_concepts,
        base_sub_pred: input.base_sub_preds,
        base_disjoint: input.base_disjoints,
        base_inverse: input.base_inverses,
        base_transitive: input.base_transitives,
        base_symmetric: input.base_symmetrics,
        base_chain_rule: input.base_chain_rules,
        base_required_slot: input.base_required_slots,
        base_role_slot: base_role_slots,
        base_dispute: input.base_disputes,
        ..Default::default()
    };

    prog.run();

    let mut inferred_claims = Vec::new();
    for (s, p, o, proof) in prog.edge {
        if !base_edge_keys.contains(&(s, p, o)) {
            inferred_claims.push(InferredClaim {
                subject: s,
                predicate: p,
                object: o,
                proof,
            });
        }
    }
    if let Some(inst_pred) = instance_of_sym {
        for (x, c, proof) in prog.instance_of {
            if !base_instance_keys.contains(&(x, c)) {
                inferred_claims.push(InferredClaim {
                    subject: x,
                    predicate: inst_pred,
                    object: c,
                    proof,
                });
            }
        }
    }
    if let Some(sub_pred) = sub_concept_sym {
        for (a, b, proof) in prog.sub_concept {
            if !base_sub_keys.contains(&(a, b)) {
                inferred_claims.push(InferredClaim {
                    subject: a,
                    predicate: sub_pred,
                    object: b,
                    proof,
                });
            }
        }
    }

    inferred_claims.sort_by(|a, b| {
        b.proof
            .confidence_bps
            .cmp(&a.proof.confidence_bps)
            .then_with(|| a.subject.cmp(&b.subject))
            .then_with(|| a.predicate.cmp(&b.predicate))
            .then_with(|| a.object.cmp(&b.object))
    });

    let mut contradictions: Vec<ContradictionFinding> = prog
        .contradiction
        .into_iter()
        .map(|(subject, concept_a, concept_b, proof)| ContradictionFinding {
            subject,
            concept_a,
            concept_b,
            proof,
        })
        .collect();
    contradictions.sort_by_key(|c| (c.subject, c.concept_a, c.concept_b));

    let mut missing_slots: Vec<MissingSlotFinding> = prog
        .missing_slot
        .into_iter()
        .map(|(subject, concept, missing_slot)| MissingSlotFinding {
            subject,
            concept,
            missing_slot,
        })
        .collect();
    missing_slots.sort_by_key(|m| (m.subject, m.concept, m.missing_slot));

    let mut disputed_claims = prog.disputed;
    disputed_claims.sort_unstable();

    AscentOutput {
        inferred_claims,
        contradictions,
        missing_slots,
        disputed_claims,
    }
}

/// Optional supplementary ontology metadata not encoded as plain ref edges
/// (boolean flags like `TRANSITIVE`/`SYMMETRIC`, `CHAIN_RULE` step bindings, and frame role slots).
#[derive(Clone, Debug, Default)]
pub struct OntologyMetaFacts {
    pub transitive_preds: Vec<(SymbolId, ProofLattice)>,
    pub symmetric_preds: Vec<(SymbolId, ProofLattice)>,
    pub chain_rules: Vec<(SymbolId, SymbolId, SymbolId, ProofLattice)>,
    pub role_slots: Vec<(SymbolId, SymbolId)>,
}

/// Unified Stage 1 (CSR/PPR) + Stage 2 (`ascent` OWL 2 RL + `ProofLattice`) reasoner backed
/// by any [`GraphView`].
pub struct StagedReasoner<G: GraphView> {
    pub graph: G,
    pub meta_facts: OntologyMetaFacts,
    pub allowed_domains: Option<HashSet<SymbolId>>,
}

impl<G: GraphView> StagedReasoner<G> {
    pub fn new(graph: G, meta_facts: OntologyMetaFacts) -> Self {
        Self {
            graph,
            meta_facts,
            allowed_domains: None,
        }
    }

    pub fn with_allowed_domains(mut self, domains: HashSet<SymbolId>) -> Self {
        self.allowed_domains = Some(domains);
        self
    }

    fn extract_ascent_input(
        &self,
        filter_nodes: Option<&HashSet<SymbolId>>,
        as_of_time_ms: i64,
    ) -> AscentInput {
        let mut input = AscentInput {
            base_transitives: self.meta_facts.transitive_preds.clone(),
            base_symmetrics: self.meta_facts.symmetric_preds.clone(),
            base_chain_rules: self.meta_facts.chain_rules.clone(),
            base_role_slots: self.meta_facts.role_slots.clone(),
            ..Default::default()
        };

        let p_instance = self.graph.get_symbol(meta::INSTANCE_OF);
        let p_sub_concept = self.graph.get_symbol(meta::SUB_CONCEPT_OF);
        let p_sub_pred = self.graph.get_symbol(meta::SUB_PREDICATE_OF);
        let p_disjoint = self.graph.get_symbol(meta::DISJOINT_WITH);
        let p_inverse = self.graph.get_symbol(meta::INVERSE_OF);
        let p_required_slot = self.graph.get_symbol(meta::REQUIRED_SLOT);
        let p_disputes = self.graph.get_symbol(meta::PROP_DISPUTES);

        let domain_ok = |sym: SymbolId| -> bool {
            match &self.allowed_domains {
                None => true,
                Some(allowed) => self
                    .graph
                    .node_domain(sym)
                    .is_none_or(|dom| allowed.contains(&dom)),
            }
        };

        // Always include schema-level ontology axioms (`sub_concept`, `sub_pred`, `disjoint`,
        // `inverse`, `required_slot`) plus instance/data edges touching `filter_nodes`.
        let mut seen_meta = HashMap::<(SymbolId, SymbolId, SymbolId), ()>::new();
        self.graph.for_each_edge(&mut |e| {
            if e.status != ClaimStatus::Reviewed || !e.validity.contains(as_of_time_ms) {
                return;
            }
            if !domain_ok(e.source) || !domain_ok(e.target) {
                return;
            }

            let is_schema_pred = Some(e.predicate) == p_sub_concept
                || Some(e.predicate) == p_sub_pred
                || Some(e.predicate) == p_disjoint
                || Some(e.predicate) == p_inverse
                || Some(e.predicate) == p_required_slot;

            if !is_schema_pred {
                if let Some(cone) = filter_nodes {
                    if !cone.contains(&e.source) && !cone.contains(&e.target) {
                        return;
                    }
                }
            }

            let proof = ProofLattice::axiom(e.claim_sym, e.confidence_bps, e.validity);
            if Some(e.predicate) == p_instance {
                input.base_instances.push((e.source, e.target, proof));
            } else if Some(e.predicate) == p_sub_concept {
                if seen_meta.insert((e.source, e.predicate, e.target), ()).is_none() {
                    input.base_sub_concepts.push((e.source, e.target, proof));
                }
            } else if Some(e.predicate) == p_sub_pred {
                input.base_sub_preds.push((e.source, e.target, proof));
            } else if Some(e.predicate) == p_disjoint {
                input.base_disjoints.push((e.source, e.target, proof));
            } else if Some(e.predicate) == p_inverse {
                input.base_inverses.push((e.source, e.target, proof));
            } else if Some(e.predicate) == p_required_slot {
                input.base_required_slots.push((e.source, e.target));
            } else if Some(e.predicate) == p_disputes {
                input.base_disputes.push((e.source, e.target));
            } else {
                input.base_edges.push((e.source, e.predicate, e.target, proof));
            }
        });

        input
    }
}

impl<G: GraphView> OntologyReasoner for StagedReasoner<G> {
    fn expand_context(
        &self,
        seed_nodes: &[ObjectId],
        as_of_time_ms: i64,
        as_of_tx: TxId,
        max_hops: u8,
    ) -> SubgraphContextBundle {
        let seed_syms: Vec<SymbolId> = seed_nodes
            .iter()
            .filter_map(|&id| self.graph.get_symbol(id))
            .collect();
        if seed_syms.is_empty() {
            return SubgraphContextBundle {
                as_of_tx,
                ..Default::default()
            };
        }

        let weighted_seeds: Vec<(SymbolId, f32)> = seed_syms.iter().map(|&s| (s, 1.0)).collect();
        let ppr_cfg = PprConfig {
            iterations: 20,
            damping: 0.85,
            as_of_time_ms,
            allowed_domains: self.allowed_domains.clone(),
            include_drafts: false,
        };
        let ranked_syms = personalized_pagerank(&self.graph, &weighted_seeds, &ppr_cfg);
        let ranked_nodes: Vec<(ObjectId, f32)> = ranked_syms
            .iter()
            .filter_map(|&(sym, score)| self.graph.resolve_object(sym).map(|id| (id, score)))
            .collect();

        let cone = collect_k_hop_cone(
            &self.graph,
            &seed_syms,
            max_hops,
            as_of_time_ms,
            self.allowed_domains.as_ref(),
        );
        let input = self.extract_ascent_input(Some(&cone), as_of_time_ms);
        let out = run_ascent(
            input,
            self.graph.get_symbol(meta::INSTANCE_OF),
            self.graph.get_symbol(meta::SUB_CONCEPT_OF),
        );

        SubgraphContextBundle {
            as_of_tx,
            ranked_nodes,
            inferred_claims: out.inferred_claims,
            contradictions: out.contradictions,
            missing_slots: out.missing_slots,
        }
    }

    fn check_integrity(
        &self,
        domain_root: ObjectId,
        as_of_time_ms: i64,
    ) -> (Vec<ContradictionFinding>, Vec<MissingSlotFinding>) {
        let domain_sym = self.graph.get_symbol(domain_root);
        let filter: Option<HashSet<SymbolId>> = domain_sym.map(|ds| {
            let mut nodes = HashSet::new();
            for i in 0..self.graph.symbol_count() {
                let sym = SymbolId(i as u32);
                if self.graph.node_domain(sym) == Some(ds) {
                    nodes.insert(sym);
                }
            }
            nodes
        });
        let input = self.extract_ascent_input(filter.as_ref(), as_of_time_ms);
        let out = run_ascent(
            input,
            self.graph.get_symbol(meta::INSTANCE_OF),
            self.graph.get_symbol(meta::SUB_CONCEPT_OF),
        );
        (out.contradictions, out.missing_slots)
    }
}
