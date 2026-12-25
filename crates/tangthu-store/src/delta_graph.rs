//! Real-time in-RAM `DeltaGraph` layered over the immutable zero-copy `MmapCsrGraph`.
//!
//! All reads transparently observe `(MmapCsrGraph - retracted_edges) ∪ added_edges` in both
//! forward ($u \to v$) and reverse ($v \leftarrow u$, $O(1)$ Backlinks) directions.

use crate::arrow_csr::MmapCsrGraph;
use roaring::RoaringBitmap;
use std::collections::HashMap;
use std::sync::Arc;
use tangthu_ontology::{GraphEdge, GraphView};
use tangthu_types::{ObjectId, SymbolId};

/// Real-time write buffer tracking changes since `MmapCsrGraph::snapshot_tx_id`.
#[derive(Clone, Debug, Default)]
pub struct DeltaGraph {
    /// Edge indices in `MmapCsrGraph` that have been retracted since snapshot compaction.
    pub retracted_edges: RoaringBitmap,
    /// Newly added edges since snapshot compaction.
    pub added_edges: Vec<GraphEdge>,
    /// Retracted indices within `added_edges` itself.
    pub retracted_added: RoaringBitmap,
    /// Newly interned symbols beyond `MmapCsrGraph::symbol_count()`.
    pub added_symbols: Vec<(ObjectId, SymbolId, SymbolId)>, // (object_id, kind_sym, domain_sym)
    pub added_obj_to_sym: HashMap<ObjectId, SymbolId>,
    pub added_claim_to_idx: HashMap<ObjectId, u32>,
    pub fwd_adj: HashMap<SymbolId, Vec<u32>>,
    pub rev_adj: HashMap<SymbolId, Vec<u32>>,
}

impl DeltaGraph {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mutation_count(&self) -> usize {
        self.retracted_edges.len() as usize + self.added_edges.len()
    }

    pub fn clear(&mut self) {
        self.retracted_edges.clear();
        self.added_edges.clear();
        self.retracted_added.clear();
        self.added_symbols.clear();
        self.added_obj_to_sym.clear();
        self.added_claim_to_idx.clear();
        self.fwd_adj.clear();
        self.rev_adj.clear();
    }

    pub fn intern_symbol(
        &mut self,
        base_len: usize,
        id: ObjectId,
        kind_sym: SymbolId,
        domain_sym: SymbolId,
    ) -> SymbolId {
        if let Some(&s) = self.added_obj_to_sym.get(&id) {
            return s;
        }
        let sym = SymbolId((base_len + self.added_symbols.len()) as u32);
        self.added_symbols.push((id, kind_sym, domain_sym));
        self.added_obj_to_sym.insert(id, sym);
        sym
    }

    pub fn push_edge(&mut self, claim_id: ObjectId, edge: GraphEdge) {
        let idx = self.added_edges.len() as u32;
        self.added_edges.push(edge);
        self.added_claim_to_idx.insert(claim_id, idx);
        self.fwd_adj.entry(edge.source).or_default().push(idx);
        self.rev_adj.entry(edge.target).or_default().push(idx);
    }

    pub fn retract_claim(&mut self, mmap: Option<&MmapCsrGraph>, claim_id: ObjectId) {
        if let Some(m) = mmap {
            if let Some(edge_idx) = m.edge_index_for_claim(claim_id) {
                self.retracted_edges.insert(edge_idx);
            }
        }
        if let Some(&delta_idx) = self.added_claim_to_idx.get(&claim_id) {
            self.retracted_added.insert(delta_idx);
        }
    }
}

/// Merged zero-copy snapshot implementing [`tangthu_ontology::GraphView`].
#[derive(Clone, Debug)]
pub struct GraphSnapshotView {
    pub base: Option<Arc<MmapCsrGraph>>,
    pub delta: DeltaGraph,
}

impl GraphSnapshotView {
    pub fn new(base: Option<Arc<MmapCsrGraph>>, delta: DeltaGraph) -> Self {
        Self { base, delta }
    }

    fn base_len(&self) -> usize {
        self.base.as_ref().map_or(0, |b| b.symbol_count())
    }
}

impl GraphView for GraphSnapshotView {
    fn symbol_count(&self) -> usize {
        self.base_len() + self.delta.added_symbols.len()
    }

    fn get_symbol(&self, id: ObjectId) -> Option<SymbolId> {
        if let Some(base) = &self.base {
            if let Some(sym) = base.get_symbol(id) {
                return Some(sym);
            }
        }
        self.delta.added_obj_to_sym.get(&id).copied()
    }

    fn resolve_object(&self, sym: SymbolId) -> Option<ObjectId> {
        let base_len = self.base_len();
        let idx = sym.0 as usize;
        if idx < base_len {
            self.base.as_ref()?.resolve_object(sym)
        } else {
            self.delta.added_symbols.get(idx - base_len).map(|x| x.0)
        }
    }

    fn node_kind(&self, sym: SymbolId) -> Option<SymbolId> {
        let base_len = self.base_len();
        let idx = sym.0 as usize;
        if idx < base_len {
            self.base.as_ref()?.node_kind(sym)
        } else {
            self.delta.added_symbols.get(idx - base_len).map(|x| x.1)
        }
    }

    fn node_domain(&self, sym: SymbolId) -> Option<SymbolId> {
        let base_len = self.base_len();
        let idx = sym.0 as usize;
        if idx < base_len {
            self.base.as_ref()?.node_domain(sym)
        } else {
            self.delta.added_symbols.get(idx - base_len).map(|x| x.2)
        }
    }

    fn for_each_out_edge(&self, source: SymbolId, f: &mut dyn FnMut(GraphEdge)) {
        if let Some(base) = &self.base {
            for edge_idx in base.forward_range(source) {
                if !self.delta.retracted_edges.contains(edge_idx as u32) {
                    f(base.edge_at(source, edge_idx));
                }
            }
        }
        if let Some(list) = self.delta.fwd_adj.get(&source) {
            for &idx in list {
                if !self.delta.retracted_added.contains(idx) {
                    f(self.delta.added_edges[idx as usize]);
                }
            }
        }
    }

    fn for_each_in_edge(&self, target: SymbolId, f: &mut dyn FnMut(GraphEdge)) {
        if let Some(base) = &self.base {
            for rev_pos in base.reverse_range(target) {
                let (src, edge_idx) = base.reverse_entry(rev_pos);
                if !self.delta.retracted_edges.contains(edge_idx) {
                    f(base.edge_at(src, edge_idx as usize));
                }
            }
        }
        if let Some(list) = self.delta.rev_adj.get(&target) {
            for &idx in list {
                if !self.delta.retracted_added.contains(idx) {
                    f(self.delta.added_edges[idx as usize]);
                }
            }
        }
    }
}
