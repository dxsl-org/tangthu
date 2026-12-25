//! Stage 1 Reasoner: Zero-copy `u32` CSR graph contract, Personalized PageRank (PPR) /
//! Spreading Activation (< 2 ms for 20 power iterations), and Reciprocal Rank Fusion (RRF).

use std::collections::{HashMap, HashSet};
use tangthu_types::{ClaimStatus, ObjectId, SymbolId, Validity};

/// One compact directed edge in the `u32` symbol space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphEdge {
    pub source: SymbolId,
    pub target: SymbolId,
    pub predicate: SymbolId,
    pub claim_sym: SymbolId,
    pub confidence_bps: u16,
    pub validity: Validity,
    pub status: ClaimStatus,
}

/// Decoupled read-only view over the merged `(MmapCsr - retracted) ∪ added` graph in `tangthu-store`.
pub trait GraphView: Send + Sync {
    /// Total dense symbol count (`0..symbol_count()`).
    fn symbol_count(&self) -> usize;

    fn get_symbol(&self, id: ObjectId) -> Option<SymbolId>;
    fn resolve_object(&self, sym: SymbolId) -> Option<ObjectId>;
    fn node_domain(&self, sym: SymbolId) -> Option<SymbolId>;
    fn node_kind(&self, sym: SymbolId) -> Option<SymbolId>;

    /// Iterates outgoing edges from `source` (forward CSR + delta).
    fn for_each_out_edge(&self, source: SymbolId, f: &mut dyn FnMut(GraphEdge));

    /// Iterates incoming edges to `target` ($O(1)$ reverse CSR + delta).
    fn for_each_in_edge(&self, target: SymbolId, f: &mut dyn FnMut(GraphEdge));

    /// Iterates all active edges in the graph.
    fn for_each_edge(&self, f: &mut dyn FnMut(GraphEdge)) {
        for raw in 0..self.symbol_count() {
            self.for_each_out_edge(SymbolId(raw as u32), f);
        }
    }
}

/// Configuration for Stage 1 Personalized PageRank / Spreading Activation.
#[derive(Clone, Debug)]
pub struct PprConfig {
    pub iterations: usize,
    pub damping: f32,
    pub as_of_time_ms: i64,
    pub allowed_domains: Option<HashSet<SymbolId>>,
    pub include_drafts: bool,
}

impl Default for PprConfig {
    fn default() -> Self {
        Self {
            iterations: 20,
            damping: 0.85,
            as_of_time_ms: 0,
            allowed_domains: None,
            include_drafts: false,
        }
    }
}

/// Runs Personalized PageRank directly over the `u32` CSR adjacency structure.
///
/// Only traverses edges active at `cfg.as_of_time_ms`, matching `Reviewed` status (unless
/// `include_drafts`), and whose endpoints belong to `cfg.allowed_domains` (when set).
pub fn personalized_pagerank<G: GraphView + ?Sized>(
    graph: &G,
    seeds: &[(SymbolId, f32)],
    cfg: &PprConfig,
) -> Vec<(SymbolId, f32)> {
    let n = graph.symbol_count();
    if n == 0 || seeds.is_empty() {
        return Vec::new();
    }

    let mut teleport = vec![0.0_f32; n];
    let mut seed_sum = 0.0_f32;
    for &(sym, weight) in seeds {
        let idx = sym.0 as usize;
        if idx < n && weight > 0.0 {
            teleport[idx] += weight;
            seed_sum += weight;
        }
    }
    if seed_sum <= 0.0 {
        return Vec::new();
    }
    for v in &mut teleport {
        *v /= seed_sum;
    }

    let domain_allowed = |sym: SymbolId| -> bool {
        match &cfg.allowed_domains {
            None => true,
            Some(allowed) => graph
                .node_domain(sym)
                .is_none_or(|dom| allowed.contains(&dom)),
        }
    };

    let alpha = cfg.damping.clamp(0.05, 0.99);
    let one_minus_alpha = 1.0 - alpha;

    // Single O(V + E) validity/domain pushdown pass compiling the active subgraph into flat
    // contiguous pre-normalized CSR arrays so the 20 power iterations do zero virtual calls,
    // zero divisions, and zero validity/domain branches.
    let mut csr_offsets = Vec::with_capacity(n + 1);
    let mut csr_targets = Vec::new();
    let mut csr_alpha_weights = Vec::new();
    let mut scratch_edges: Vec<(u32, f32)> = Vec::new();
    csr_offsets.push(0u32);

    for u in 0..n {
        let u_sym = SymbolId(u as u32);
        if domain_allowed(u_sym) {
            scratch_edges.clear();
            let mut sum = 0.0_f32;
            graph.for_each_out_edge(u_sym, &mut |e| {
                let status_ok = e.status == ClaimStatus::Reviewed
                    || (cfg.include_drafts && e.status == ClaimStatus::Draft);
                if status_ok
                    && e.validity.contains(cfg.as_of_time_ms)
                    && (e.target.0 as usize) < n
                    && domain_allowed(e.target)
                {
                    let w = (e.confidence_bps as f32 / 10_000.0).max(0.05);
                    sum += w;
                    scratch_edges.push((e.target.0, w));
                }
            });
            if sum > 0.0 {
                let scale = alpha / sum;
                for &(dst, w) in &scratch_edges {
                    csr_targets.push(dst);
                    csr_alpha_weights.push(w * scale);
                }
            }
        }
        csr_offsets.push(csr_targets.len() as u32);
    }

    let mut rank = teleport.clone();
    let mut next = vec![0.0_f32; n];
    let teleport_nz: Vec<(usize, f32)> = teleport
        .iter()
        .enumerate()
        .filter(|&(_, &t)| t > 0.0)
        .map(|(i, &t)| (i, t))
        .collect();

    for _ in 0..cfg.iterations.max(1) {
        next.fill(0.0);
        let mut dangling_mass = 0.0_f32;
        for (u, &r) in rank.iter().enumerate() {
            if r == 0.0 {
                continue;
            }
            let start = csr_offsets[u] as usize;
            let end = csr_offsets[u + 1] as usize;
            if start == end {
                dangling_mass += r;
            } else {
                let targets = &csr_targets[start..end];
                let weights = &csr_alpha_weights[start..end];
                for (&dst, &aw) in targets.iter().zip(weights.iter()) {
                    next[dst as usize] += r * aw;
                }
            }
        }
        let teleport_scale = one_minus_alpha + alpha * dangling_mass;
        for &(i, t) in &teleport_nz {
            next[i] += teleport_scale * t;
        }
        std::mem::swap(&mut rank, &mut next);
    }

    let mut scored: Vec<(SymbolId, f32)> = rank
        .into_iter()
        .enumerate()
        .filter(|&(_, score)| score > 1e-6)
        .map(|(i, score)| (SymbolId(i as u32), score))
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored
}

/// Collects the k-hop undirected neighborhood cone around `seed_syms` for bounded Stage 2
/// deductive reasoning.
pub fn collect_k_hop_cone<G: GraphView + ?Sized>(
    graph: &G,
    seed_syms: &[SymbolId],
    max_hops: u8,
    as_of_time_ms: i64,
    allowed_domains: Option<&HashSet<SymbolId>>,
) -> HashSet<SymbolId> {
    let mut visited: HashSet<SymbolId> = seed_syms.iter().copied().collect();
    let mut frontier: Vec<SymbolId> = seed_syms.to_vec();
    let domain_ok = |sym: SymbolId| -> bool {
        match allowed_domains {
            None => true,
            Some(allowed) => graph
                .node_domain(sym)
                .is_none_or(|dom| allowed.contains(&dom)),
        }
    };

    for _ in 0..max_hops {
        let mut next_frontier = Vec::new();
        for &u in &frontier {
            graph.for_each_out_edge(u, &mut |e| {
                if e.status == ClaimStatus::Reviewed
                    && e.validity.contains(as_of_time_ms)
                    && domain_ok(e.target)
                    && visited.insert(e.target)
                {
                    next_frontier.push(e.target);
                }
            });
            graph.for_each_in_edge(u, &mut |e| {
                if e.status == ClaimStatus::Reviewed
                    && e.validity.contains(as_of_time_ms)
                    && domain_ok(e.source)
                    && visited.insert(e.source)
                {
                    next_frontier.push(e.source);
                }
            });
        }
        if next_frontier.is_empty() {
            break;
        }
        frontier = next_frontier;
    }
    visited
}

/// Reciprocal Rank Fusion (RRF) combining FTS5 lexical hits, 768-dim vector similarity hits,
/// and PPR graph salience scores.
pub fn rrf_fuse(
    fts_ranked: &[ObjectId],
    vec_ranked: &[ObjectId],
    ppr_ranked: &[ObjectId],
    k: f32,
) -> Vec<(ObjectId, f32)> {
    let mut scores: HashMap<ObjectId, f32> = HashMap::new();
    let k = k.max(1.0);
    for list in [fts_ranked, vec_ranked, ppr_ranked] {
        for (rank_idx, &id) in list.iter().enumerate() {
            let contrib = 1.0 / (k + (rank_idx as f32) + 1.0);
            *scores.entry(id).or_insert(0.0) += contrib;
        }
    }
    let mut out: Vec<(ObjectId, f32)> = scores.into_iter().collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}
