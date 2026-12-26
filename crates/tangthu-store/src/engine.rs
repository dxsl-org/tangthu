//! High-level 3-Layer `VaultEngine` unifying:
//! - Layer 0: `notes/**/*.md` & `library/**/*`
//! - Layer 1: `ontology/ledger.sqlite` (5 immutable atomic tables)
//! - Layer 2: `hot_index/{graph_csr,doc_vectors,concept_vectors}.arrow` (`mmap` + `DeltaGraph`)
//! - Layer 3: Staged Reasoner (Stage 1 PPR/RRF, Stage 2 `ascent` OWL 2 RL, Stage 3 `datafrog`)

use crate::arrow_csr::{write_graph_csr_arrow, CsrBuildEdge, MmapCsrGraph, SymbolMeta};
use crate::arrow_vectors::{write_vectors_arrow, MmapVectorIndex, VectorRow};
use crate::delta_graph::{DeltaGraph, GraphSnapshotView};
use crate::embedder::{default_embedder, Embedder};
use crate::error::StoreError;
use crate::ledger::{now_utc_ms, Ledger, NewClaimInput};
use crate::library::{extract_library_document, scan_library_files};
use crate::vault_sync::{
    infer_note_title, parse_markdown_note, render_markdown_note, scan_markdown_files,
    write_note_atomic, NoteFrontmatter,
};
use crate::{SymbolInterner, VaultLayout};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use tangthu_ontology::stage3::{
    evaluate_query, FactStore, QueryResult, Term, VirtualPredicateProvider,
};
use tangthu_ontology::{
    meta, personalized_pagerank, rrf_fuse, GraphEdge, GraphView, OntologyMetaFacts,
    OntologyReasoner, PprConfig, ProofLattice, StagedReasoner,
};
use tangthu_types::rpc::{
    ConceptSummaryDto, ConceptVersionDto, ContextBundleDto, ContradictionDto, CortexRuleSliceDto,
    DatalogQueryResultDto, DisputeClaimRequest, DomainDto, ExportConceptsYamlResponse,
    ForgetReportDto, GraphEdgeDto, GraphNodeDto, ImportConceptsYamlResponse, InboxItemDto,
    InferredClaimDto, LibraryDocDto, MissingSlotDto, NeighborhoodDto, NoteDetailDto,
    NoteSummaryDto, ObjectInspectionDto, ProofDto, ProposeClaimRequest, ProposeConceptRequest,
    ProposeRuleSliceRequest, ProposeSkillRequest, ResolveDisputeRequest, RetractObjectsReportDto,
    SaveDatalogRuleRequest, SearchHitDto, SkillDto, StoredDatalogRuleDto, VaultStatusDto,
    WriteNoteRequest,
};
use tangthu_types::{
    slugify, ClaimStatus, ClaimValue, CortexGateStatus, ObjectId, ProvenanceUri, RoleBinding,
    SymbolId, TxId, Validity,
};

/// Single-owner storage & reasoning engine for one Tàng thư vault.
pub struct VaultEngine {
    layout: VaultLayout,
    ledger: Ledger,
    mmap_graph: Option<Arc<MmapCsrGraph>>,
    delta: DeltaGraph,
    doc_vectors: Option<Arc<MmapVectorIndex>>,
    concept_vectors: Option<Arc<MmapVectorIndex>>,
    embedder: Box<dyn Embedder>,
    compaction_gen: u64,
}

impl VaultEngine {
    /// Opens or initializes a Tàng thư vault at `root`, mapping existing Feather v2 caches in `< 1 ms`
    /// or building them automatically from `ontology/ledger.sqlite` on first run.
    pub fn open(root: impl Into<std::path::PathBuf>) -> Result<Self, StoreError> {
        let layout = VaultLayout::new(root);
        std::fs::create_dir_all(layout.notes_dir())?;
        std::fs::create_dir_all(layout.library_dir())?;
        std::fs::create_dir_all(layout.hot_index_dir())?;

        let ledger = Ledger::open(&layout.ledger_db_path())?;
        let mmap_graph = if layout.graph_csr_arrow_path().exists() {
            MmapCsrGraph::open(&layout.graph_csr_arrow_path())
                .ok()
                .map(Arc::new)
        } else {
            None
        };
        let doc_vectors = if layout.doc_vectors_arrow_path().exists() {
            MmapVectorIndex::open(&layout.doc_vectors_arrow_path())
                .ok()
                .map(Arc::new)
        } else {
            None
        };
        let concept_vectors = if layout.concept_vectors_arrow_path().exists() {
            MmapVectorIndex::open(&layout.concept_vectors_arrow_path())
                .ok()
                .map(Arc::new)
        } else {
            None
        };

        let mut engine = Self {
            layout,
            ledger,
            mmap_graph,
            delta: DeltaGraph::new(),
            doc_vectors,
            concept_vectors,
            embedder: default_embedder(),
            compaction_gen: 0,
        };

        // Ensure hot_index exists & catches up any ledger tx newer than snapshot_tx_id
        let latest_tx = engine.ledger.latest_tx_id()?;
        let snap_tx = engine
            .mmap_graph
            .as_ref()
            .map_or(TxId(0), |g| g.snapshot_tx_id());
        if engine.mmap_graph.is_none() || snap_tx < latest_tx {
            engine.compact_hot_index()?;
        }
        Ok(engine)
    }

    pub fn layout(&self) -> &VaultLayout {
        &self.layout
    }

    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    pub fn ledger_mut(&mut self) -> &mut Ledger {
        &mut self.ledger
    }

    pub fn embedder(&self) -> &dyn Embedder {
        self.embedder.as_ref()
    }

    pub fn delta_mutations(&self) -> usize {
        self.delta.mutation_count()
    }

    pub fn graph_view(&self) -> GraphSnapshotView {
        GraphSnapshotView::new(self.mmap_graph.clone(), self.delta.clone())
    }

    pub fn symbol_of(&self, id: ObjectId) -> Option<SymbolId> {
        self.graph_view().get_symbol(id)
    }

    pub fn status(&self, endpoint: &str) -> Result<VaultStatusDto, StoreError> {
        let nodes = self.ledger.list_live_nodes()?;
        let claims = self.ledger.list_live_claims()?;
        let drafts = self.ledger.list_draft_claims()?;
        Ok(VaultStatusDto {
            version: env!("CARGO_PKG_VERSION").to_string(),
            ipc_api_version: tangthu_types::rpc::TANGTHU_IPC_API_VERSION,
            vault_root: self.layout.root().display().to_string(),
            endpoint: endpoint.to_string(),
            latest_tx: self.ledger.latest_tx_id()?,
            node_count: nodes.len(),
            claim_count: claims.len(),
            draft_inbox_count: drafts.len(),
            graph_csr_ready: self.mmap_graph.is_some(),
            doc_vectors_count: self.doc_vectors.as_ref().map_or(0, |v| v.len()),
            concept_vectors_count: self.concept_vectors.as_ref().map_or(0, |v| v.len()),
            embedder_model: self.embedder.model_id().to_string(),
        })
    }

    /// Windows-safe atomic compaction of `hot_index/graph_csr.arrow`.
    ///
    /// Writes to `.tmp`, calls `sync_all()`, and drops the old `MmapCsrGraph` before renaming
    /// when `Arc::strong_count == 1` so Windows never returns `ERROR_ACCESS_DENIED (os error 5)`.
    pub fn compact_hot_index(&mut self) -> Result<(), StoreError> {
        let latest_tx = self.ledger.latest_tx_id()?;
        let nodes = self.ledger.list_live_nodes()?;
        let claims = self.ledger.list_live_claims()?;

        let mut interner = SymbolInterner::new();
        let mut node_lookup: HashMap<ObjectId, (ObjectId, ObjectId)> = HashMap::new();
        for n in &nodes {
            interner.intern(n.id);
            node_lookup.insert(n.id, (n.kind_id, n.domain_id));
        }
        for c in &claims {
            interner.intern(c.claim_id);
            interner.intern(c.subject_id);
            interner.intern(c.predicate_id);
            if let ClaimValue::Ref(obj) = c.value {
                interner.intern(obj);
            }
        }

        let mut symbols = Vec::with_capacity(interner.len());
        for raw_sym in 0..interner.len() {
            let sym = SymbolId(raw_sym as u32);
            let oid = interner.resolve(sym).unwrap_or_default();
            let (kind_id, dom_id) = node_lookup
                .get(&oid)
                .copied()
                .unwrap_or((meta::TYPE, meta::DOMAIN_CORE));
            let kind_sym = interner.get_symbol(kind_id).unwrap_or(SymbolId(0));
            let domain_sym = interner.get_symbol(dom_id).unwrap_or(SymbolId(0));
            symbols.push(SymbolMeta {
                symbol_id: sym,
                object_id: oid,
                kind_sym,
                domain_sym,
            });
        }

        let mut edges = Vec::new();
        for c in &claims {
            if let ClaimValue::Ref(target_oid) = c.value {
                if let (Some(src), Some(dst), Some(pred), Some(csym)) = (
                    interner.get_symbol(c.subject_id),
                    interner.get_symbol(target_oid),
                    interner.get_symbol(c.predicate_id),
                    interner.get_symbol(c.claim_id),
                ) {
                    edges.push(CsrBuildEdge {
                        source: src,
                        target: dst,
                        predicate: pred,
                        claim_sym: csym,
                        confidence_bps: c.confidence_bps,
                        validity: c.validity,
                        status: c.status,
                    });
                }
            }
        }

        let canonical_path = self.layout.graph_csr_arrow_path();
        let tmp_path = canonical_path.with_extension("arrow.tmp");
        write_graph_csr_arrow(&tmp_path, latest_tx, &symbols, &edges)?;

        let final_path = self.swap_mmap_graph_file(&tmp_path, &canonical_path)?;
        self.mmap_graph = Some(Arc::new(MmapCsrGraph::open(&final_path)?));
        self.delta.clear();
        Ok(())
    }

    fn swap_mmap_graph_file(
        &mut self,
        tmp_path: &Path,
        canonical_path: &Path,
    ) -> Result<std::path::PathBuf, StoreError> {
        let can_drop_exclusively = self
            .mmap_graph
            .as_ref()
            .is_none_or(|arc| Arc::strong_count(arc) == 1);
        if can_drop_exclusively {
            self.mmap_graph = None;
            if std::fs::rename(tmp_path, canonical_path).is_ok() {
                return Ok(canonical_path.to_path_buf());
            }
            if canonical_path.exists() {
                let _ = std::fs::remove_file(canonical_path);
            }
            std::fs::rename(tmp_path, canonical_path)?;
            Ok(canonical_path.to_path_buf())
        } else {
            self.compaction_gen += 1;
            let gen_path = canonical_path
                .with_file_name(format!("graph_csr.gen{}.arrow", self.compaction_gen));
            std::fs::rename(tmp_path, &gen_path)?;
            Ok(gen_path)
        }
    }

    /// Reconstructs ALL derived Arrow Feather v2 indices (`graph_csr.arrow`, `concept_vectors.arrow`,
    /// `doc_vectors.arrow`) from scratch out of `notes/`, `library/`, and `ontology/ledger.sqlite`
    /// (verifying Hard Architectural Invariant #2).
    pub fn rebuild_hot_index(&mut self) -> Result<(), StoreError> {
        self.mmap_graph = None;
        self.doc_vectors = None;
        self.concept_vectors = None;
        self.delta.clear();

        if self.layout.hot_index_dir().exists() {
            for entry in std::fs::read_dir(self.layout.hot_index_dir())?.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("arrow") {
                    let _ = std::fs::remove_file(p);
                }
            }
        }

        // Rescan Layer 0 notes & library files
        self.sync_all_notes("sync:fs")?;
        self.sync_all_library("sync:fs")?;
        self.compact_hot_index()?;

        // Rebuild concept_vectors.arrow from live Concept/Entity/Document labels + glosses
        let view = self.graph_view();
        let nodes = self.ledger.list_live_nodes()?;
        let mut concept_texts = Vec::new();
        let mut concept_meta = Vec::new();
        let mut doc_texts = Vec::new();
        let mut doc_meta = Vec::new();

        for n in &nodes {
            if n.kind_id == meta::CONCEPT
                || n.kind_id == meta::ENTITY
                || n.kind_id == meta::DOCUMENT
            {
                let label = self.node_display_label(n.id)?;
                let gloss = self
                    .ledger
                    .get_latest_text_prop(n.id, meta::PROP_GLOSS)?
                    .unwrap_or_default();
                let combined = if gloss.is_empty() {
                    label
                } else {
                    format!("{label}: {gloss}")
                };
                if !combined.trim().is_empty() {
                    let sym = view.get_symbol(n.id).unwrap_or_default();
                    let dom_sym = view.get_symbol(n.domain_id).unwrap_or_default();
                    concept_texts.push(combined);
                    concept_meta.push((n.id, sym, dom_sym));
                }
            } else if n.kind_id == meta::CHUNK {
                if let Some(txt) = self.ledger.get_latest_text_prop(n.id, meta::PROP_GLOSS)? {
                    let owner_oid = self
                        .ledger
                        .list_claims_for_subject(n.id)?
                        .into_iter()
                        .find_map(|c| {
                            (c.predicate_id == meta::PROP_CHUNK_OWNER)
                                .then_some(c.value)
                                .and_then(|v| match v {
                                    ClaimValue::Ref(o) => Some(o),
                                    _ => None,
                                })
                        })
                        .unwrap_or(n.id);
                    let owner_sym = view.get_symbol(owner_oid).unwrap_or_default();
                    let dom_sym = view.get_symbol(n.domain_id).unwrap_or_default();
                    doc_texts.push(txt);
                    doc_meta.push((n.id, owner_sym, dom_sym));
                }
            }
        }

        if !concept_texts.is_empty() {
            let refs: Vec<&str> = concept_texts.iter().map(String::as_str).collect();
            let vecs = self.embedder.embed_passages(&refs)?;
            let rows: Vec<VectorRow> = concept_meta
                .into_iter()
                .zip(vecs)
                .map(|((item_id, owner_sym, domain_sym), embedding)| VectorRow {
                    item_id,
                    owner_sym,
                    domain_sym,
                    embedding,
                })
                .collect();
            self.write_concept_vectors_atomic(&rows)?;
        }

        if !doc_texts.is_empty() {
            let refs: Vec<&str> = doc_texts.iter().map(String::as_str).collect();
            let vecs = self.embedder.embed_passages(&refs)?;
            let rows: Vec<VectorRow> = doc_meta
                .into_iter()
                .zip(vecs)
                .map(|((item_id, owner_sym, domain_sym), embedding)| VectorRow {
                    item_id,
                    owner_sym,
                    domain_sym,
                    embedding,
                })
                .collect();
            self.write_doc_vectors_atomic(&rows)?;
        }

        Ok(())
    }

    pub fn append_concept_vectors(&mut self, extra: Vec<VectorRow>) -> Result<(), StoreError> {
        self.upsert_concept_vectors(extra)
    }

    pub fn append_doc_vectors(&mut self, mut extra: Vec<VectorRow>) -> Result<(), StoreError> {
        let replace_ids: HashSet<ObjectId> = extra.iter().map(|r| r.item_id).collect();
        let mut all: Vec<VectorRow> = self
            .doc_vectors
            .as_ref()
            .map(|m| m.to_rows())
            .unwrap_or_default()
            .into_iter()
            .filter(|r| !replace_ids.contains(&r.item_id) && self.is_live_node(r.item_id))
            .collect();
        all.append(&mut extra);
        self.write_doc_vectors_atomic(&all)
    }

    /// Deduplicating upsert into `concept_vectors.arrow` by `item_id`, pruning archived nodes.
    pub fn upsert_concept_vectors(
        &mut self,
        mut replacements: Vec<VectorRow>,
    ) -> Result<(), StoreError> {
        if replacements.is_empty() {
            return Ok(());
        }
        let replace_ids: HashSet<ObjectId> = replacements.iter().map(|r| r.item_id).collect();
        let mut all: Vec<VectorRow> = self
            .concept_vectors
            .as_ref()
            .map(|m| m.to_rows())
            .unwrap_or_default()
            .into_iter()
            .filter(|r| !replace_ids.contains(&r.item_id) && self.is_live_node(r.item_id))
            .collect();
        all.append(&mut replacements);
        self.write_concept_vectors_atomic(&all)
    }

    /// Replaces all `doc_vectors.arrow` chunk rows owned by `owner_sym`, pruning archived chunks.
    pub fn upsert_doc_vectors_for_owner(
        &mut self,
        owner_sym: SymbolId,
        mut replacements: Vec<VectorRow>,
    ) -> Result<(), StoreError> {
        let mut all: Vec<VectorRow> = self
            .doc_vectors
            .as_ref()
            .map(|m| m.to_rows())
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.owner_sym != owner_sym && self.is_live_node(r.item_id))
            .collect();
        all.append(&mut replacements);
        self.write_doc_vectors_atomic(&all)
    }

    /// Removes vector rows whose `item_id` node has been archived or forgotten from both vector indices.
    pub fn prune_dead_vectors(&mut self) -> Result<(), StoreError> {
        if let Some(cv) = &self.concept_vectors {
            let existing = cv.to_rows();
            let before = existing.len();
            let kept: Vec<VectorRow> = existing
                .into_iter()
                .filter(|r| self.is_live_node(r.item_id))
                .collect();
            if kept.len() != before {
                self.write_concept_vectors_atomic(&kept)?;
            }
        }
        if let Some(dv) = &self.doc_vectors {
            let existing = dv.to_rows();
            let before = existing.len();
            let kept: Vec<VectorRow> = existing
                .into_iter()
                .filter(|r| self.is_live_node(r.item_id))
                .collect();
            if kept.len() != before {
                self.write_doc_vectors_atomic(&kept)?;
            }
        }
        Ok(())
    }

    fn is_live_node(&self, id: ObjectId) -> bool {
        self.ledger
            .get_node(id)
            .ok()
            .flatten()
            .is_some_and(|n| n.archived_tx.is_none())
    }

    fn write_concept_vectors_atomic(&mut self, rows: &[VectorRow]) -> Result<(), StoreError> {
        let path = self.layout.concept_vectors_arrow_path();
        let tmp = path.with_extension("arrow.tmp");
        write_vectors_arrow(&tmp, rows)?;
        self.concept_vectors = None;
        if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
        std::fs::rename(&tmp, &path)?;
        self.concept_vectors = Some(Arc::new(MmapVectorIndex::open(&path)?));
        Ok(())
    }

    fn write_doc_vectors_atomic(&mut self, rows: &[VectorRow]) -> Result<(), StoreError> {
        let path = self.layout.doc_vectors_arrow_path();
        let tmp = path.with_extension("arrow.tmp");
        write_vectors_arrow(&tmp, rows)?;
        self.doc_vectors = None;
        if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
        std::fs::rename(&tmp, &path)?;
        self.doc_vectors = Some(Arc::new(MmapVectorIndex::open(&path)?));
        Ok(())
    }

    // ─── Domains & Concepts ───────────────────────────────────────────────────

    pub fn upsert_domain(
        &mut self,
        slug: &str,
        label: &str,
        description: &str,
        parent_slug: Option<&str>,
        actor: &str,
        source_uri: &ProvenanceUri,
    ) -> Result<ObjectId, StoreError> {
        let tx_id =
            self.ledger
                .begin_tx(actor, source_uri, meta::DOMAIN_CORE, Some("upsert_domain"))?;
        let dom_id = self.ledger.upsert_node(
            ObjectId::new_v7(),
            meta::DOMAIN,
            meta::DOMAIN_CORE,
            Some(slug),
            tx_id,
        )?;
        let lbl_h = self.ledger.put_text(label)?;
        self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: dom_id,
                predicate_id: meta::PROP_LABEL,
                value: ClaimValue::TextHash(lbl_h),
                validity: Validity::UNBOUNDED,
                confidence_bps: 10_000,
                status: ClaimStatus::Reviewed,
                roles: Vec::new(),
            },
        )?;
        if !description.trim().is_empty() {
            let desc_h = self.ledger.put_text(description)?;
            self.ledger.assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: dom_id,
                    predicate_id: meta::PROP_DESCRIPTION,
                    value: ClaimValue::TextHash(desc_h),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;
        }
        if let Some(p_slug) = parent_slug.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(p_id) = self.ledger.find_domain_by_slug(p_slug)? {
                let cid = self.ledger.assert_claim(
                    tx_id,
                    NewClaimInput {
                        claim_id: None,
                        subject_id: dom_id,
                        predicate_id: meta::PROP_PARENT_DOMAIN,
                        value: ClaimValue::Ref(p_id),
                        validity: Validity::UNBOUNDED,
                        confidence_bps: 10_000,
                        status: ClaimStatus::Reviewed,
                        roles: Vec::new(),
                    },
                )?;
                self.push_delta_ref_edge(
                    cid,
                    dom_id,
                    meta::PROP_PARENT_DOMAIN,
                    p_id,
                    10_000,
                    Validity::UNBOUNDED,
                    ClaimStatus::Reviewed,
                );
            }
        }
        Ok(dom_id)
    }

    pub fn list_domains(&self) -> Result<Vec<DomainDto>, StoreError> {
        let nodes = self.ledger.list_nodes_by_kind(meta::DOMAIN)?;
        let mut out = Vec::with_capacity(nodes.len());
        for n in nodes {
            let slug = n.slug.clone().unwrap_or_else(|| n.id.to_hex());
            let label = self
                .ledger
                .get_latest_text_prop(n.id, meta::PROP_LABEL)?
                .unwrap_or_else(|| slug.clone());
            let description = self
                .ledger
                .get_latest_text_prop(n.id, meta::PROP_DESCRIPTION)?
                .unwrap_or_default();
            let parent_slug = self
                .ledger
                .list_claims_for_subject(n.id)?
                .into_iter()
                .rev()
                .find_map(|c| {
                    (c.predicate_id == meta::PROP_PARENT_DOMAIN)
                        .then_some(c.value)
                        .and_then(|v| match v {
                            ClaimValue::Ref(pid) => self.ledger.get_node(pid).ok().flatten()?.slug,
                            _ => None,
                        })
                });
            out.push(DomainDto {
                id: n.id,
                slug,
                label,
                description,
                parent_slug,
            });
        }
        Ok(out)
    }

    pub fn propose_or_upsert_concept(
        &mut self,
        req: &ProposeConceptRequest,
        actor: &str,
        direct_review: bool,
    ) -> Result<(ObjectId, ObjectId), StoreError> {
        let dom_id = self
            .ledger
            .find_domain_by_slug(&req.domain)?
            .unwrap_or(meta::DOMAIN_GENERAL);
        let source = ProvenanceUri::new(
            req.source_uri
                .clone()
                .unwrap_or_else(|| format!("tangthu://concept/{}/{}", req.domain, req.slug)),
        );
        let tx_id = self
            .ledger
            .begin_tx(actor, &source, dom_id, Some("propose_concept"))?;
        let status = if direct_review {
            ClaimStatus::Reviewed
        } else {
            ClaimStatus::Draft
        };
        let slug = slugify(&req.slug);
        let node_id = self.ledger.upsert_node(
            ObjectId::new_v7(),
            meta::CONCEPT,
            dom_id,
            Some(&slug),
            tx_id,
        )?;

        // Determine next version number
        let prev_ver = self
            .ledger
            .list_claims_for_subject(node_id)?
            .into_iter()
            .filter_map(|c| {
                (c.predicate_id == meta::PROP_CONCEPT_VERSION)
                    .then_some(c.value)
                    .and_then(|v| match v {
                        ClaimValue::Int(i) => Some(i),
                        _ => None,
                    })
            })
            .max()
            .unwrap_or(0);
        let next_ver = prev_ver + 1;

        let now_ms = now_utc_ms();
        if direct_review {
            self.ledger
                .close_active_claims_validity(node_id, meta::PROP_GLOSS, now_ms, None)?;
        }

        let lbl_h = self.ledger.put_text(&req.label)?;
        self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: node_id,
                predicate_id: meta::PROP_LABEL,
                value: ClaimValue::TextHash(lbl_h),
                validity: Validity::UNBOUNDED,
                confidence_bps: 10_000,
                status,
                roles: Vec::new(),
            },
        )?;
        let gloss_h = self.ledger.put_text(&req.gloss)?;
        let primary_claim_id = self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: node_id,
                predicate_id: meta::PROP_GLOSS,
                value: ClaimValue::TextHash(gloss_h),
                validity: Validity {
                    valid_from: Some(now_ms),
                    valid_until: None,
                },
                confidence_bps: 10_000,
                status,
                roles: Vec::new(),
            },
        )?;
        if let Some(nm) = req.not_meaning.as_deref().filter(|s| !s.trim().is_empty()) {
            let nm_h = self.ledger.put_text(nm)?;
            self.ledger.assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: node_id,
                    predicate_id: meta::PROP_NOT_MEANING,
                    value: ClaimValue::TextHash(nm_h),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status,
                    roles: Vec::new(),
                },
            )?;
        }
        self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: node_id,
                predicate_id: meta::PROP_CONCEPT_VERSION,
                value: ClaimValue::Int(next_ver),
                validity: Validity::UNBOUNDED,
                confidence_bps: 10_000,
                status,
                roles: Vec::new(),
            },
        )?;

        if let Some(gate) = req.gate_status {
            let gh = self.ledger.put_text(gate.as_slug())?;
            self.ledger.assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: primary_claim_id,
                    predicate_id: meta::PROP_GATE_STATUS,
                    value: ClaimValue::TextHash(gh),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;
        }

        if let Some(parent_slug) = req
            .parent_concept_slug
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            let p_slug = slugify(parent_slug);
            let parent_id = self.ledger.upsert_node(
                ObjectId::new_v7(),
                meta::CONCEPT,
                dom_id,
                Some(&p_slug),
                tx_id,
            )?;
            let cid = self.ledger.assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: node_id,
                    predicate_id: meta::SUB_CONCEPT_OF,
                    value: ClaimValue::Ref(parent_id),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status,
                    roles: Vec::new(),
                },
            )?;
            self.push_delta_ref_edge(
                cid,
                node_id,
                meta::SUB_CONCEPT_OF,
                parent_id,
                10_000,
                Validity::UNBOUNDED,
                status,
            );
        }

        for disj in &req.disjoint_slugs {
            let d_slug = slugify(disj);
            let other_id = self.ledger.upsert_node(
                ObjectId::new_v7(),
                meta::CONCEPT,
                dom_id,
                Some(&d_slug),
                tx_id,
            )?;
            let cid = self.ledger.assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: node_id,
                    predicate_id: meta::DISJOINT_WITH,
                    value: ClaimValue::Ref(other_id),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status,
                    roles: Vec::new(),
                },
            )?;
            self.push_delta_ref_edge(
                cid,
                node_id,
                meta::DISJOINT_WITH,
                other_id,
                10_000,
                Validity::UNBOUNDED,
                status,
            );
        }

        for slot in &req.required_slot_slugs {
            let s_slug = slugify(slot);
            let slot_id = self.ledger.upsert_node(
                ObjectId::new_v7(),
                meta::SLOT,
                dom_id,
                Some(&s_slug),
                tx_id,
            )?;
            let cid = self.ledger.assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: node_id,
                    predicate_id: meta::REQUIRED_SLOT,
                    value: ClaimValue::Ref(slot_id),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status,
                    roles: Vec::new(),
                },
            )?;
            self.push_delta_ref_edge(
                cid,
                node_id,
                meta::REQUIRED_SLOT,
                slot_id,
                10_000,
                Validity::UNBOUNDED,
                status,
            );
        }

        // Index concept embedding only when immediately reviewed (Draft stays quarantined in Inbox)
        if direct_review {
            self.index_concept_vector(node_id, dom_id, &req.label, &req.gloss)?;
        }

        Ok((node_id, primary_claim_id))
    }

    fn index_concept_vector(
        &mut self,
        node_id: ObjectId,
        dom_id: ObjectId,
        label: &str,
        gloss: &str,
    ) -> Result<(), StoreError> {
        let text = if gloss.trim().is_empty() {
            label.to_string()
        } else {
            format!("{label}: {gloss}")
        };
        if text.trim().is_empty() {
            return Ok(());
        }
        let emb = self.embedder.embed_passages(&[text.as_str()])?;
        if let Some(v) = emb.into_iter().next() {
            let sym = self.ensure_delta_symbol(node_id, meta::CONCEPT, dom_id);
            let dom_sym = self.ensure_delta_symbol(dom_id, meta::DOMAIN, meta::DOMAIN_CORE);
            self.upsert_concept_vectors(vec![VectorRow {
                item_id: node_id,
                owner_sym: sym,
                domain_sym: dom_sym,
                embedding: v,
            }])?;
        }
        Ok(())
    }

    pub fn list_concepts(
        &self,
        allowed_domains: Option<&HashSet<String>>,
    ) -> Result<Vec<ConceptSummaryDto>, StoreError> {
        let nodes = self.ledger.list_nodes_by_kind(meta::CONCEPT)?;
        let mut out = Vec::new();
        for n in nodes {
            if self
                .ledger
                .get_latest_text_prop(n.id, meta::PROP_MIME_KIND)?
                .as_deref()
                == Some("text/x-tangthu-datalog")
            {
                continue;
            }
            let dom_slug = self.domain_slug_of(n.domain_id)?;
            if let Some(allowed) = allowed_domains {
                if !allowed.contains(&dom_slug) && dom_slug != "core" {
                    continue;
                }
            }
            let claims = self.ledger.list_claims_for_subject(n.id)?;
            let reviewed_claims: Vec<_> = claims
                .into_iter()
                .filter(|c| c.status == ClaimStatus::Reviewed)
                .collect();
            if reviewed_claims.is_empty() {
                // Pure Draft concepts remain quarantined in Candidate Inbox until reviewed.
                continue;
            }
            let mut label = n.slug.clone().unwrap_or_else(|| n.id.to_hex());
            let mut gloss = String::new();
            let mut not_meaning = None;
            let mut parent_concept_slug = None;
            let mut disjoint_slugs = Vec::new();
            let mut required_slot_slugs = Vec::new();
            let mut version = 1i64;

            for c in reviewed_claims {
                if c.predicate_id == meta::PROP_LABEL {
                    if let ClaimValue::TextHash(h) = c.value {
                        if let Some(t) = self.ledger.get_text(&h)? {
                            label = t;
                        }
                    }
                } else if c.predicate_id == meta::PROP_GLOSS {
                    if let ClaimValue::TextHash(h) = c.value {
                        if let Some(t) = self.ledger.get_text(&h)? {
                            gloss = t;
                        }
                    }
                } else if c.predicate_id == meta::PROP_NOT_MEANING {
                    if let ClaimValue::TextHash(h) = c.value {
                        not_meaning = self.ledger.get_text(&h)?;
                    }
                } else if c.predicate_id == meta::PROP_CONCEPT_VERSION {
                    if let ClaimValue::Int(v) = c.value {
                        version = version.max(v);
                    }
                } else if c.predicate_id == meta::SUB_CONCEPT_OF {
                    if let ClaimValue::Ref(oid) = c.value {
                        parent_concept_slug = self.ledger.get_node(oid)?.and_then(|x| x.slug);
                    }
                } else if c.predicate_id == meta::DISJOINT_WITH {
                    if let ClaimValue::Ref(oid) = c.value {
                        if let Some(sl) = self.ledger.get_node(oid)?.and_then(|x| x.slug) {
                            if !disjoint_slugs.contains(&sl) {
                                disjoint_slugs.push(sl);
                            }
                        }
                    }
                } else if c.predicate_id == meta::REQUIRED_SLOT {
                    if let ClaimValue::Ref(oid) = c.value {
                        if let Some(sl) = self.ledger.get_node(oid)?.and_then(|x| x.slug) {
                            if !required_slot_slugs.contains(&sl) {
                                required_slot_slugs.push(sl);
                            }
                        }
                    }
                }
            }

            out.push(ConceptSummaryDto {
                id: n.id,
                slug: n.slug.unwrap_or_else(|| n.id.to_hex()),
                domain: dom_slug,
                label,
                gloss,
                not_meaning,
                parent_concept_slug,
                disjoint_slugs,
                required_slot_slugs,
                status: ClaimStatus::Reviewed,
                version,
            });
        }
        Ok(out)
    }

    /// Exports domains and reviewed concepts to portable YAML (`serde-saphyr`).
    pub fn export_concepts_yaml(
        &self,
        domain_filter: Option<&str>,
    ) -> Result<ExportConceptsYamlResponse, StoreError> {
        let mut domains = self.list_domains()?;
        if let Some(df) = domain_filter.map(str::trim).filter(|s| !s.is_empty()) {
            domains.retain(|d| d.slug == df || tangthu_types::domain_matches(df, &d.slug));
        } else {
            domains.retain(|d| d.slug != "core");
        }
        let allowed_set: Option<HashSet<String>> = domain_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|d| [d.to_string()].into_iter().collect());
        let concepts = self.list_concepts(allowed_set.as_ref())?;

        let bundle = ConceptsYamlBundle {
            domains: domains
                .iter()
                .map(|d| YamlDomainEntry {
                    slug: d.slug.clone(),
                    label: d.label.clone(),
                    description: d.description.clone(),
                    parent_slug: d.parent_slug.clone(),
                })
                .collect(),
            concepts: concepts
                .iter()
                .map(|c| YamlConceptEntry {
                    slug: c.slug.clone(),
                    domain: c.domain.clone(),
                    label: c.label.clone(),
                    gloss: c.gloss.clone(),
                    not_meaning: c.not_meaning.clone(),
                    parent_concept_slug: c.parent_concept_slug.clone(),
                    disjoint_slugs: c.disjoint_slugs.clone(),
                    required_slot_slugs: c.required_slot_slugs.clone(),
                })
                .collect(),
        };
        let yaml = serde_saphyr::to_string(&bundle).map_err(|e| StoreError::Yaml(e.to_string()))?;
        Ok(ExportConceptsYamlResponse {
            yaml,
            domain_count: bundle.domains.len(),
            concept_count: bundle.concepts.len(),
        })
    }

    /// Imports domains and concepts from YAML (`serde-saphyr`) into the 5-table ledger.
    pub fn import_concepts_yaml(
        &mut self,
        yaml: &str,
        actor: &str,
        direct_review: bool,
    ) -> Result<ImportConceptsYamlResponse, StoreError> {
        let bundle: ConceptsYamlBundle =
            serde_saphyr::from_str(yaml).map_err(|e| StoreError::Yaml(e.to_string()))?;
        let mut upserted_domains = 0usize;
        for d in &bundle.domains {
            if d.slug.trim().is_empty() || d.slug == "core" {
                continue;
            }
            self.upsert_domain(
                &d.slug,
                &d.label,
                &d.description,
                d.parent_slug.as_deref(),
                actor,
                &ProvenanceUri::new(format!("tangthu://import-yaml/domain/{}", d.slug)),
            )?;
            upserted_domains += 1;
        }
        let mut upserted_concepts = 0usize;
        for c in &bundle.concepts {
            if c.slug.trim().is_empty() || c.gloss.trim().is_empty() {
                continue;
            }
            self.propose_or_upsert_concept(
                &ProposeConceptRequest {
                    slug: c.slug.clone(),
                    domain: if c.domain.trim().is_empty() {
                        "general".to_string()
                    } else {
                        c.domain.clone()
                    },
                    label: if c.label.trim().is_empty() {
                        c.slug.clone()
                    } else {
                        c.label.clone()
                    },
                    gloss: c.gloss.clone(),
                    not_meaning: c.not_meaning.clone(),
                    parent_concept_slug: c.parent_concept_slug.clone(),
                    disjoint_slugs: c.disjoint_slugs.clone(),
                    required_slot_slugs: c.required_slot_slugs.clone(),
                    source_uri: Some(format!("tangthu://import-yaml/concept/{}", c.slug)),
                    gate_status: None,
                },
                actor,
                direct_review,
            )?;
            upserted_concepts += 1;
        }
        Ok(ImportConceptsYamlResponse {
            upserted_domains,
            upserted_concepts,
        })
    }

    // ─── First-Class `SKILL.md` (`meta::SKILL`) ───────────────────────────────

    pub fn propose_or_upsert_skill(
        &mut self,
        req: &ProposeSkillRequest,
        actor: &str,
        direct_review: bool,
    ) -> Result<(ObjectId, ObjectId), StoreError> {
        let dom_id = self
            .ledger
            .find_domain_by_slug(&req.domain)?
            .unwrap_or(meta::DOMAIN_GENERAL);
        let slug = slugify(&req.slug);
        let source = ProvenanceUri::new(
            req.source_uri
                .clone()
                .unwrap_or_else(|| format!("tangthu://skill/{}/{}", req.domain, slug)),
        );
        let tx_id = self
            .ledger
            .begin_tx(actor, &source, dom_id, Some("propose_skill"))?;
        let status = if direct_review {
            ClaimStatus::Reviewed
        } else {
            ClaimStatus::Draft
        };
        let skill_id =
            self.ledger
                .upsert_node(ObjectId::new_v7(), meta::SKILL, dom_id, Some(&slug), tx_id)?;

        let lbl_h = self.ledger.put_text(&req.name)?;
        self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: skill_id,
                predicate_id: meta::PROP_LABEL,
                value: ClaimValue::TextHash(lbl_h),
                validity: Validity::UNBOUNDED,
                confidence_bps: 10_000,
                status,
                roles: Vec::new(),
            },
        )?;
        let desc_h = self.ledger.put_text(&req.description)?;
        self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: skill_id,
                predicate_id: meta::PROP_DESCRIPTION,
                value: ClaimValue::TextHash(desc_h),
                validity: Validity::UNBOUNDED,
                confidence_bps: 10_000,
                status,
                roles: Vec::new(),
            },
        )?;
        let body_h = self.ledger.put_text(&req.markdown_body)?;
        let primary_claim_id = self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: skill_id,
                predicate_id: meta::PROP_SKILL_BODY,
                value: ClaimValue::TextHash(body_h),
                validity: Validity::UNBOUNDED,
                confidence_bps: 10_000,
                status,
                roles: Vec::new(),
            },
        )?;
        Ok((skill_id, primary_claim_id))
    }

    pub fn list_skills(
        &self,
        allowed_domains: Option<&HashSet<String>>,
    ) -> Result<Vec<SkillDto>, StoreError> {
        let nodes = self.ledger.list_nodes_by_kind(meta::SKILL)?;
        let mut out = Vec::new();
        for n in nodes {
            if self
                .ledger
                .get_latest_text_prop(n.id, meta::PROP_MIME_KIND)?
                .as_deref()
                == Some("text/x-tangthu-datalog")
            {
                continue;
            }
            let dom_slug = self.domain_slug_of(n.domain_id)?;
            if let Some(allowed) = allowed_domains {
                if !allowed
                    .iter()
                    .any(|g| tangthu_types::domain_matches(g, &dom_slug))
                {
                    continue;
                }
            }
            let Some(markdown_body) = self
                .ledger
                .get_latest_text_prop(n.id, meta::PROP_SKILL_BODY)?
            else {
                continue;
            };
            let name = self.node_display_label(n.id)?;
            let description = self
                .ledger
                .get_latest_text_prop(n.id, meta::PROP_DESCRIPTION)?
                .unwrap_or_default();
            out.push(SkillDto {
                id: n.id,
                slug: n.slug.unwrap_or_else(|| n.id.to_hex()),
                domain: dom_slug,
                name,
                description,
                markdown_body,
                status: ClaimStatus::Reviewed,
            });
        }
        Ok(out)
    }

    // ─── Cortex Monolithic Rule Slices (`docs/01` §4.4 & `docs/06` §3) ────────

    pub fn propose_cortex_rule_slice(
        &mut self,
        req: &ProposeRuleSliceRequest,
        actor: &str,
        direct_review: bool,
    ) -> Result<(ObjectId, ObjectId), StoreError> {
        if req.slice_yaml.trim().is_empty() {
            return Err(StoreError::InvalidData(
                "cortex rule slice_yaml must not be empty".into(),
            ));
        }
        if req.gate_status == Some(CortexGateStatus::DraftFailedGate) {
            return Err(StoreError::InvalidData(
                "rule slice with gate_status=draft_failed_gate is blocked from ingestion".into(),
            ));
        }

        let dom_id = self
            .ledger
            .find_domain_by_slug(&req.domain)?
            .unwrap_or(meta::DOMAIN_GENERAL);
        let slug = slugify(&req.slug);
        let source = ProvenanceUri::new(
            req.source_uri
                .clone()
                .unwrap_or_else(|| format!("cortex://rule/{}/{}", req.domain, slug)),
        );
        let tx_id =
            self.ledger
                .begin_tx(actor, &source, dom_id, Some("propose_cortex_rule_slice"))?;

        // Boundary 3 (D-30 / D-37): only explicit owner review mints `CompiledVerified` + `Reviewed`.
        let (status, effective_gate) =
            if direct_review && req.gate_status == Some(CortexGateStatus::CompiledVerified) {
                (ClaimStatus::Reviewed, CortexGateStatus::CompiledVerified)
            } else {
                (ClaimStatus::Draft, CortexGateStatus::CompiledUnreviewed)
            };

        let rule_id =
            self.ledger
                .upsert_node(ObjectId::new_v7(), meta::RULE, dom_id, Some(&slug), tx_id)?;

        let lbl_h = self.ledger.put_text(&req.label)?;
        self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: rule_id,
                predicate_id: meta::PROP_LABEL,
                value: ClaimValue::TextHash(lbl_h),
                validity: Validity::UNBOUNDED,
                confidence_bps: 10_000,
                status,
                roles: Vec::new(),
            },
        )?;

        // Build metadata/dependency role bindings (never shredding expression AST!)
        let mut roles = Vec::new();
        for (ord, head) in req.head_slugs.iter().enumerate() {
            if head.trim().is_empty() {
                continue;
            }
            let h_id = self.resolve_or_create_slug_node(head, meta::CONCEPT, dom_id, tx_id)?;
            roles.push(RoleBinding {
                role_id: meta::ROLE_HEAD,
                target_id: h_id,
                ordinal: ord as i32,
            });
        }
        for (ord, inp) in req.input_slugs.iter().enumerate() {
            if inp.trim().is_empty() {
                continue;
            }
            let i_id = self.resolve_or_create_slug_node(inp, meta::CONCEPT, dom_id, tx_id)?;
            roles.push(RoleBinding {
                role_id: meta::ROLE_INPUT,
                target_id: i_id,
                ordinal: ord as i32,
            });
        }
        for (ord, &unit_id) in req.support_unit_ids.iter().enumerate() {
            roles.push(RoleBinding {
                role_id: meta::ROLE_SUPPORT_UNIT,
                target_id: unit_id,
                ordinal: ord as i32,
            });
        }

        let ast_hash = self.ledger.put_text(&req.slice_yaml)?;
        let primary_claim_id = self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: rule_id,
                predicate_id: meta::PROP_RULE_AST,
                value: ClaimValue::TextHash(ast_hash),
                validity: req.validity,
                confidence_bps: 10_000,
                status,
                roles,
            },
        )?;

        let gh = self.ledger.put_text(effective_gate.as_slug())?;
        self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: primary_claim_id,
                predicate_id: meta::PROP_GATE_STATUS,
                value: ClaimValue::TextHash(gh),
                validity: Validity::UNBOUNDED,
                confidence_bps: 10_000,
                status: ClaimStatus::Reviewed,
                roles: Vec::new(),
            },
        )?;

        Ok((rule_id, primary_claim_id))
    }

    /// Returns `(verified_rule_slices, unreviewed_rule_slices)` filtered by `allowed_domains`
    /// and bitemporal `as_of_time_ms`, strictly excluding `DraftFailedGate` and `Retracted`.
    pub fn list_cortex_rule_slices(
        &self,
        allowed_domains: Option<&HashSet<String>>,
        as_of_time_ms: Option<i64>,
    ) -> Result<(Vec<CortexRuleSliceDto>, Vec<CortexRuleSliceDto>), StoreError> {
        let ts = as_of_time_ms.unwrap_or_else(now_utc_ms);
        let nodes = self.ledger.list_nodes_by_kind(meta::RULE)?;
        let mut verified = Vec::new();
        let mut unreviewed = Vec::new();

        for n in nodes {
            if self
                .ledger
                .get_latest_text_prop(n.id, meta::PROP_MIME_KIND)?
                .as_deref()
                == Some("text/x-tangthu-datalog")
            {
                continue;
            }
            let dom_slug = self.domain_slug_of(n.domain_id)?;
            if let Some(allowed) = allowed_domains {
                if !allowed
                    .iter()
                    .any(|g| tangthu_types::domain_matches(g, &dom_slug))
                {
                    continue;
                }
            }
            let claims = self.ledger.list_claims_for_subject(n.id)?;
            let mut label = n.slug.clone().unwrap_or_else(|| n.id.to_hex());
            for c in &claims {
                if c.predicate_id == meta::PROP_LABEL {
                    if let ClaimValue::TextHash(h) = c.value {
                        if let Some(t) = self.ledger.get_text(&h)? {
                            label = t;
                        }
                    }
                }
            }

            for c in claims {
                if c.predicate_id != meta::PROP_RULE_AST || !c.validity.contains(ts) {
                    continue;
                }
                let ClaimValue::TextHash(ast_hash) = c.value else {
                    continue;
                };
                let Some(slice_yaml) = self.ledger.get_text(&ast_hash)? else {
                    continue;
                };
                let gate_status = self
                    .ledger
                    .get_latest_text_prop(c.claim_id, meta::PROP_GATE_STATUS)?
                    .and_then(|s| CortexGateStatus::from_slug(&s))
                    .unwrap_or(if c.status == ClaimStatus::Reviewed {
                        CortexGateStatus::CompiledVerified
                    } else {
                        CortexGateStatus::CompiledUnreviewed
                    });
                if matches!(
                    gate_status,
                    CortexGateStatus::DraftFailedGate | CortexGateStatus::Retracted
                ) {
                    continue;
                }

                let roles = self.ledger.list_role_bindings_for_claim(c.claim_id)?;
                let mut head_slugs = Vec::new();
                let mut input_slugs = Vec::new();
                let mut support_unit_ids = Vec::new();
                for rb in roles {
                    if rb.role_id == meta::ROLE_HEAD {
                        if let Some(sl) = self.ledger.get_node(rb.target_id)?.and_then(|x| x.slug) {
                            head_slugs.push(sl);
                        }
                    } else if rb.role_id == meta::ROLE_INPUT {
                        if let Some(sl) = self.ledger.get_node(rb.target_id)?.and_then(|x| x.slug) {
                            input_slugs.push(sl);
                        }
                    } else if rb.role_id == meta::ROLE_SUPPORT_UNIT {
                        support_unit_ids.push(rb.target_id);
                    }
                }

                let dto = CortexRuleSliceDto {
                    id: n.id,
                    claim_id: c.claim_id,
                    slug: n.slug.clone().unwrap_or_else(|| n.id.to_hex()),
                    domain: dom_slug.clone(),
                    label: label.clone(),
                    slice_yaml,
                    slice_sha256: tangthu_types::hex_encode_32(&ast_hash),
                    gate_status,
                    status: c.status,
                    validity: c.validity,
                    head_slugs,
                    input_slugs,
                    support_unit_ids,
                };
                if c.status == ClaimStatus::Reviewed
                    && gate_status == CortexGateStatus::CompiledVerified
                {
                    verified.push(dto);
                } else if c.status == ClaimStatus::Draft
                    && gate_status == CortexGateStatus::CompiledUnreviewed
                {
                    unreviewed.push(dto);
                }
            }
        }
        Ok((verified, unreviewed))
    }

    /// Inspects any `ObjectId` (either a `Node` or a `Claim`) so UI deep-links (`tangthu://object/<id>`)
    /// jump straight to the matching workspace tab.
    pub fn inspect_object(
        &self,
        object_id: ObjectId,
        allowed_domains: Option<&HashSet<String>>,
    ) -> Result<ObjectInspectionDto, StoreError> {
        if let Some(node) = self.ledger.get_node(object_id)? {
            let dom_slug = self.domain_slug_of(node.domain_id)?;
            if let Some(allowed) = allowed_domains {
                if dom_slug != "core"
                    && !allowed
                        .iter()
                        .any(|g| tangthu_types::domain_matches(g, &dom_slug))
                {
                    return Err(StoreError::InvalidData(format!(
                        "access denied to domain '{dom_slug}'"
                    )));
                }
            }
            let kind_slug = self
                .ledger
                .get_node(node.kind_id)?
                .and_then(|k| k.slug)
                .unwrap_or_else(|| "node".to_string());
            let is_library_doc = node.kind_id == meta::DOCUMENT
                && self
                    .ledger
                    .get_latest_text_prop(node.id, meta::PROP_FILE_PATH)?
                    .is_some_and(|p| p.starts_with("library/"));
            return Ok(ObjectInspectionDto {
                object_id,
                kind_slug,
                domain_slug: dom_slug,
                label: self.node_display_label(node.id)?,
                is_library_doc,
                is_draft_claim: false,
                subject_id: None,
            });
        }
        if let Some(claim) = self.ledger.get_claim(object_id)? {
            let tx_dom = self
                .ledger
                .get_tx(claim.asserted_tx)?
                .map(|t| t.domain_id)
                .unwrap_or(meta::DOMAIN_GENERAL);
            let dom_slug = self.domain_slug_of(tx_dom)?;
            if let Some(allowed) = allowed_domains {
                if dom_slug != "core"
                    && !allowed
                        .iter()
                        .any(|g| tangthu_types::domain_matches(g, &dom_slug))
                {
                    return Err(StoreError::InvalidData(format!(
                        "access denied to domain '{dom_slug}'"
                    )));
                }
            }
            let subj_lbl = self.node_display_label(claim.subject_id)?;
            let pred_lbl = self.node_display_label(claim.predicate_id)?;
            return Ok(ObjectInspectionDto {
                object_id,
                kind_slug: "claim".to_string(),
                domain_slug: dom_slug,
                label: format!("{subj_lbl} — {pred_lbl}"),
                is_library_doc: false,
                is_draft_claim: claim.status == ClaimStatus::Draft && claim.retracted_tx.is_none(),
                subject_id: Some(claim.subject_id),
            });
        }
        Err(StoreError::InvalidData(format!(
            "object not found: {object_id}"
        )))
    }

    // ─── Reified Claim Disputes (`meta::PROP_DISPUTES`) ───────────────────────

    pub fn dispute_claim(
        &mut self,
        req: &DisputeClaimRequest,
        actor: &str,
    ) -> Result<ObjectId, StoreError> {
        let Some(target_claim) = self.ledger.get_claim(req.target_claim_id)? else {
            return Err(StoreError::InvalidData(format!(
                "disputed target claim not found: {}",
                req.target_claim_id
            )));
        };
        if target_claim.retracted_tx.is_some() {
            return Err(StoreError::InvalidData(format!(
                "cannot dispute already-retracted claim {}",
                req.target_claim_id
            )));
        }

        let dom_id = self
            .ledger
            .find_domain_by_slug(&req.domain)?
            .unwrap_or(meta::DOMAIN_GENERAL);
        let source = ProvenanceUri::new(
            req.source_uri
                .clone()
                .unwrap_or_else(|| format!("tangthu://dispute/{}", req.target_claim_id)),
        );
        let tx_id = self
            .ledger
            .begin_tx(actor, &source, dom_id, Some("dispute_claim"))?;

        let subj_id =
            self.resolve_or_create_slug_node(&req.subject_slug, meta::ENTITY, dom_id, tx_id)?;
        let pred_id = self.resolve_predicate_slug(&req.predicate_slug, dom_id, tx_id)?;
        let value = if let Some(obj_slug) =
            req.object_slug.as_deref().filter(|s| !s.trim().is_empty())
        {
            let obj_id = self.resolve_or_create_slug_node(obj_slug, meta::ENTITY, dom_id, tx_id)?;
            ClaimValue::Ref(obj_id)
        } else {
            let txt = req.text_value.as_deref().unwrap_or("");
            let h = self.ledger.put_text(txt)?;
            ClaimValue::TextHash(h)
        };

        let challenger_id = self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: subj_id,
                predicate_id: pred_id,
                value,
                validity: Validity::UNBOUNDED,
                confidence_bps: 9_000,
                status: ClaimStatus::Draft,
                roles: Vec::new(),
            },
        )?;

        // Reified statement: `(challenger_claim_id, meta:disputes, target_claim_id)`
        let dispute_edge_id = self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: challenger_id,
                predicate_id: meta::PROP_DISPUTES,
                value: ClaimValue::Ref(req.target_claim_id),
                validity: Validity::UNBOUNDED,
                confidence_bps: 10_000,
                status: ClaimStatus::Reviewed,
                roles: Vec::new(),
            },
        )?;
        self.push_delta_ref_edge(
            dispute_edge_id,
            challenger_id,
            meta::PROP_DISPUTES,
            req.target_claim_id,
            10_000,
            Validity::UNBOUNDED,
            ClaimStatus::Reviewed,
        );

        if let Some(reason) = req.reason.as_deref().filter(|s| !s.trim().is_empty()) {
            let rh = self.ledger.put_text(reason)?;
            self.ledger.assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: challenger_id,
                    predicate_id: meta::PROP_DESCRIPTION,
                    value: ClaimValue::TextHash(rh),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;
        }

        if let ClaimValue::Ref(obj_id) = value {
            self.push_delta_ref_edge(
                challenger_id,
                subj_id,
                pred_id,
                obj_id,
                9_000,
                Validity::UNBOUNDED,
                ClaimStatus::Draft,
            );
        }
        Ok(challenger_id)
    }

    pub fn resolve_dispute(
        &mut self,
        req: &ResolveDisputeRequest,
        actor: &str,
    ) -> Result<bool, StoreError> {
        let Some(challenger) = self.ledger.get_claim(req.disputing_claim_id)? else {
            return Ok(false);
        };
        let sub_claims = self
            .ledger
            .list_claims_for_subject(req.disputing_claim_id)?;
        let mut dispute_link_ids = Vec::new();
        let mut target_claim_ids = Vec::new();
        for sc in sub_claims {
            if sc.predicate_id == meta::PROP_DISPUTES {
                dispute_link_ids.push(sc.claim_id);
                if let ClaimValue::Ref(tid) = sc.value {
                    target_claim_ids.push(tid);
                }
            }
        }
        if dispute_link_ids.is_empty() && challenger.status != ClaimStatus::Draft {
            return Ok(false);
        }

        let tx_id = self.ledger.begin_tx(
            actor,
            &ProvenanceUri::new(format!(
                "tangthu://resolve-dispute/{}",
                req.disputing_claim_id
            )),
            meta::DOMAIN_CORE,
            req.note.as_deref(),
        )?;

        for link_id in dispute_link_ids {
            if self.ledger.retract_claim(link_id, tx_id)? {
                self.delta
                    .retract_claim(self.mmap_graph.as_deref(), link_id);
            }
        }

        if req.keep_challenger {
            let _ = self
                .ledger
                .review_proposal_bundle(req.disputing_claim_id, true, tx_id)?;
            for tid in target_claim_ids {
                if self.ledger.retract_claim(tid, tx_id)? {
                    self.delta.retract_claim(self.mmap_graph.as_deref(), tid);
                }
            }
        } else {
            let affected =
                self.ledger
                    .review_proposal_bundle(req.disputing_claim_id, false, tx_id)?;
            for cid in affected {
                self.delta.retract_claim(self.mmap_graph.as_deref(), cid);
            }
        }

        self.compact_hot_index()?;
        Ok(true)
    }

    // ─── Persisted Stage 3 Datalog Rules (`meta::RULE` + `text/x-tangthu-datalog`) ──

    pub fn save_datalog_rule(
        &mut self,
        req: &SaveDatalogRuleRequest,
        actor: &str,
    ) -> Result<ObjectId, StoreError> {
        // Validate syntax upfront before committing to ledger
        tangthu_ontology::stage3::parse_program(&req.program)
            .map_err(|e| StoreError::InvalidData(format!("invalid Datalog rule: {e}")))?;

        let dom_id = self
            .ledger
            .find_domain_by_slug(&req.domain)?
            .unwrap_or(meta::DOMAIN_GENERAL);
        let slug = slugify(&req.slug);
        if slug.is_empty() {
            return Err(StoreError::InvalidData(
                "datalog rule slug must not be empty".into(),
            ));
        }
        let source = ProvenanceUri::new(format!("tangthu://datalog-rule/{}/{}", req.domain, slug));
        let tx_id = self
            .ledger
            .begin_tx(actor, &source, dom_id, Some("save_datalog_rule"))?;

        let rule_id =
            self.ledger
                .upsert_node(ObjectId::new_v7(), meta::RULE, dom_id, Some(&slug), tx_id)?;

        // Retract prior AST claims for this rule node so updates replace cleanly
        for old in self.ledger.list_claims_for_subject(rule_id)? {
            if old.predicate_id == meta::PROP_RULE_AST {
                self.ledger.retract_claim(old.claim_id, tx_id)?;
            }
        }

        let lbl_h = self.ledger.put_text(if req.label.trim().is_empty() {
            &slug
        } else {
            req.label.trim()
        })?;
        let mime_h = self.ledger.put_text("text/x-tangthu-datalog")?;
        let prog_h = self.ledger.put_text(req.program.trim())?;
        for (pred, h) in [
            (meta::PROP_LABEL, lbl_h),
            (meta::PROP_MIME_KIND, mime_h),
            (meta::PROP_RULE_AST, prog_h),
        ] {
            self.ledger.assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: rule_id,
                    predicate_id: pred,
                    value: ClaimValue::TextHash(h),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;
        }

        Ok(rule_id)
    }

    pub fn list_datalog_rules(
        &self,
        allowed_domains: Option<&HashSet<String>>,
    ) -> Result<Vec<StoredDatalogRuleDto>, StoreError> {
        let nodes = self.ledger.list_nodes_by_kind(meta::RULE)?;
        let mut out = Vec::new();
        for n in nodes {
            if self
                .ledger
                .get_latest_text_prop(n.id, meta::PROP_MIME_KIND)?
                .as_deref()
                != Some("text/x-tangthu-datalog")
            {
                continue;
            }
            let dom_slug = self.domain_slug_of(n.domain_id)?;
            if let Some(allowed) = allowed_domains {
                if dom_slug != "core"
                    && !allowed
                        .iter()
                        .any(|g| tangthu_types::domain_matches(g, &dom_slug))
                {
                    continue;
                }
            }
            let Some(program) = self
                .ledger
                .get_latest_text_prop(n.id, meta::PROP_RULE_AST)?
            else {
                continue;
            };
            let label = self.node_display_label(n.id)?;
            out.push(StoredDatalogRuleDto {
                id: n.id,
                slug: n.slug.unwrap_or_else(|| n.id.to_hex()),
                domain: dom_slug,
                label,
                program,
            });
        }
        Ok(out)
    }

    // ─── Targeted Object / Claim Retraction ───────────────────────────────────

    pub fn retract_objects(
        &mut self,
        object_ids: &[ObjectId],
        actor: &str,
    ) -> Result<RetractObjectsReportDto, StoreError> {
        if object_ids.is_empty() {
            return Ok(RetractObjectsReportDto::default());
        }
        let tx_id = self.ledger.begin_tx(
            actor,
            &ProvenanceUri::new("tangthu://retract-objects"),
            meta::DOMAIN_CORE,
            Some("Retract targeted objects/claims"),
        )?;
        let mut retracted_claim_count = 0usize;
        let mut archived_node_count = 0usize;

        for &oid in object_ids {
            if self.ledger.retract_claim(oid, tx_id)? {
                self.delta.retract_claim(self.mmap_graph.as_deref(), oid);
                retracted_claim_count += 1;
            }
            if self
                .ledger
                .get_node(oid)?
                .is_some_and(|n| n.archived_tx.is_none())
            {
                for c in self.ledger.list_claims_for_subject(oid)? {
                    if self.ledger.retract_claim(c.claim_id, tx_id)? {
                        self.delta
                            .retract_claim(self.mmap_graph.as_deref(), c.claim_id);
                        retracted_claim_count += 1;
                    }
                }
                self.ledger.archive_node(oid, tx_id)?;
                archived_node_count += 1;
            }
        }

        if archived_node_count > 0 {
            let _ = self.prune_dead_vectors();
        }
        Ok(RetractObjectsReportDto {
            retract_tx: tx_id,
            retracted_claim_count,
            archived_node_count,
        })
    }

    pub fn get_concept_history(
        &self,
        concept_id: ObjectId,
    ) -> Result<Vec<ConceptVersionDto>, StoreError> {
        let claims = self.ledger.list_claims_for_subject(concept_id)?;
        let mut versions = Vec::new();
        let mut idx = 1i64;
        let not_meaning = self
            .ledger
            .get_latest_text_prop(concept_id, meta::PROP_NOT_MEANING)?;
        for c in claims {
            if c.predicate_id == meta::PROP_GLOSS {
                let gloss = match c.value {
                    ClaimValue::TextHash(h) => self.ledger.get_text(&h)?.unwrap_or_default(),
                    _ => String::new(),
                };
                versions.push(ConceptVersionDto {
                    claim_id: c.claim_id,
                    version: idx,
                    gloss,
                    not_meaning: not_meaning.clone(),
                    validity: c.validity,
                    status: c.status,
                });
                idx += 1;
            }
        }
        Ok(versions)
    }

    pub fn propose_claim(
        &mut self,
        req: &ProposeClaimRequest,
        actor: &str,
        direct_review: bool,
    ) -> Result<ObjectId, StoreError> {
        let dom_id = self
            .ledger
            .find_domain_by_slug(&req.domain)?
            .unwrap_or(meta::DOMAIN_GENERAL);
        let source = ProvenanceUri::new(
            req.source_uri
                .clone()
                .unwrap_or_else(|| format!("tangthu://claim/{actor}")),
        );
        let tx_id = self
            .ledger
            .begin_tx(actor, &source, dom_id, Some("propose_claim"))?;
        let status = if direct_review {
            ClaimStatus::Reviewed
        } else {
            ClaimStatus::Draft
        };

        let subj_id =
            self.resolve_or_create_slug_node(&req.subject_slug, meta::ENTITY, dom_id, tx_id)?;
        let pred_id = self.resolve_predicate_slug(&req.predicate_slug, dom_id, tx_id)?;

        let value = if let Some(obj_slug) =
            req.object_slug.as_deref().filter(|s| !s.trim().is_empty())
        {
            let obj_id = self.resolve_or_create_slug_node(obj_slug, meta::ENTITY, dom_id, tx_id)?;
            ClaimValue::Ref(obj_id)
        } else {
            let txt = req.text_value.as_deref().unwrap_or("");
            let h = self.ledger.put_text(txt)?;
            ClaimValue::TextHash(h)
        };

        let claim_id = self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: subj_id,
                predicate_id: pred_id,
                value,
                validity: req.validity,
                confidence_bps: req.confidence_bps,
                status,
                roles: Vec::new(),
            },
        )?;

        if let Some(gate) = req.gate_status {
            let gh = self.ledger.put_text(gate.as_slug())?;
            self.ledger.assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: claim_id,
                    predicate_id: meta::PROP_GATE_STATUS,
                    value: ClaimValue::TextHash(gh),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;
        }

        if let ClaimValue::Ref(obj_id) = value {
            self.push_delta_ref_edge(
                claim_id,
                subj_id,
                pred_id,
                obj_id,
                req.confidence_bps,
                req.validity,
                status,
            );
        }
        Ok(claim_id)
    }

    // ─── Candidate Inbox & Review ─────────────────────────────────────────────

    pub fn list_inbox(&self) -> Result<Vec<InboxItemDto>, StoreError> {
        let drafts = self.ledger.list_draft_claims()?;
        // Group multi-claim proposal bundles by `(asserted_tx, subject_id)` and pick the
        // representative primary claim (`PROP_GLOSS`, `PROP_SKILL_BODY`, `PROP_RULE_AST`, or first).
        let mut grouped: HashMap<(TxId, ObjectId), crate::ledger::ClaimRow> = HashMap::new();
        let mut order: Vec<(TxId, ObjectId)> = Vec::new();
        for c in drafts {
            let key = (c.asserted_tx, c.subject_id);
            let is_primary = c.predicate_id == meta::PROP_GLOSS
                || c.predicate_id == meta::PROP_SKILL_BODY
                || c.predicate_id == meta::PROP_RULE_AST;
            if let Some(existing) = grouped.get(&key) {
                let existing_primary = existing.predicate_id == meta::PROP_GLOSS
                    || existing.predicate_id == meta::PROP_SKILL_BODY
                    || existing.predicate_id == meta::PROP_RULE_AST;
                if is_primary && !existing_primary {
                    grouped.insert(key, c);
                }
            } else {
                order.push(key);
                grouped.insert(key, c);
            }
        }

        let mut out = Vec::with_capacity(order.len());
        for key in order {
            let Some(c) = grouped.remove(&key) else {
                continue;
            };
            let tx = self.ledger.get_tx(c.asserted_tx)?;
            let (actor_principal, source_uri, domain_id) = tx
                .map(|t| (t.actor_principal, t.source_uri, t.domain_id))
                .unwrap_or_else(|| ("unknown".to_string(), String::new(), meta::DOMAIN_GENERAL));
            let domain_slug = self.domain_slug_of(domain_id)?;
            let subject_label = self.node_display_label(c.subject_id)?;
            let predicate_label = self.node_display_label(c.predicate_id)?;
            let value_summary = match c.value {
                ClaimValue::Ref(oid) => self.node_display_label(oid)?,
                ClaimValue::Int(i) => i.to_string(),
                ClaimValue::FloatBits(b) => format!("{:.4}", f64::from_bits(b)),
                ClaimValue::Bool(b) => b.to_string(),
                ClaimValue::TextHash(h) => {
                    truncate_snippet(&self.ledger.get_text(&h)?.unwrap_or_default(), 140)
                }
            };
            let gate_status = self
                .ledger
                .get_latest_text_prop(c.claim_id, meta::PROP_GATE_STATUS)?
                .and_then(|s| CortexGateStatus::from_slug(&s));
            let is_disputed = self
                .ledger
                .list_claims_for_subject(c.claim_id)?
                .iter()
                .any(|sub| sub.predicate_id == meta::PROP_DISPUTES);

            out.push(InboxItemDto {
                claim_id: c.claim_id,
                subject_id: c.subject_id,
                subject_label,
                predicate_label,
                value_summary,
                domain_slug,
                actor_principal,
                source_uri,
                confidence_bps: c.confidence_bps,
                gate_status,
                is_disputed,
            });
        }
        Ok(out)
    }

    pub fn review_inbox_item(
        &mut self,
        claim_id: ObjectId,
        approve: bool,
        actor: &str,
        note: Option<&str>,
    ) -> Result<bool, StoreError> {
        let Some(primary) = self.ledger.get_claim(claim_id)? else {
            return Ok(false);
        };
        let tx_id = self.ledger.begin_tx(
            actor,
            &ProvenanceUri::new(format!("tangthu://review/{claim_id}")),
            meta::DOMAIN_CORE,
            note,
        )?;
        let affected = self
            .ledger
            .review_proposal_bundle(claim_id, approve, tx_id)?;
        if affected.is_empty() {
            return Ok(false);
        }

        // Update Cortex gate_status metadata if present on any claim in the proposal bundle
        for &cid in &affected {
            if let Some(prev_gate) = self
                .ledger
                .get_latest_text_prop(cid, meta::PROP_GATE_STATUS)?
                .and_then(|s| CortexGateStatus::from_slug(&s))
            {
                let next_gate = if approve && prev_gate == CortexGateStatus::CompiledUnreviewed {
                    CortexGateStatus::CompiledVerified
                } else if !approve {
                    CortexGateStatus::Retracted
                } else {
                    prev_gate
                };
                let gh = self.ledger.put_text(next_gate.as_slug())?;
                self.ledger.assert_claim(
                    tx_id,
                    NewClaimInput {
                        claim_id: None,
                        subject_id: cid,
                        predicate_id: meta::PROP_GATE_STATUS,
                        value: ClaimValue::TextHash(gh),
                        validity: Validity::UNBOUNDED,
                        confidence_bps: 10_000,
                        status: ClaimStatus::Reviewed,
                        roles: Vec::new(),
                    },
                )?;
            }
        }

        if !approve {
            for &cid in &affected {
                self.delta.retract_claim(self.mmap_graph.as_deref(), cid);
            }
            if !self.ledger.has_live_claims_for_node(primary.subject_id)? {
                self.ledger.archive_node(primary.subject_id, tx_id)?;
                self.prune_dead_vectors()?;
            }
        } else {
            // If approving a Concept gloss, close superseded prior gloss validity and index its vector
            if let Some(subj_node) = self.ledger.get_node(primary.subject_id)? {
                if subj_node.kind_id == meta::CONCEPT {
                    let close_ts = primary.validity.valid_from.unwrap_or_else(now_utc_ms);
                    self.ledger.close_active_claims_validity(
                        primary.subject_id,
                        meta::PROP_GLOSS,
                        close_ts,
                        Some(claim_id),
                    )?;
                    let lbl = self.node_display_label(subj_node.id)?;
                    let gloss = self
                        .ledger
                        .get_latest_text_prop(subj_node.id, meta::PROP_GLOSS)?
                        .unwrap_or_default();
                    self.index_concept_vector(subj_node.id, subj_node.domain_id, &lbl, &gloss)?;
                }
            }
            // Compact so newly approved claims immediately enter CSR + Stage 2 reasoning
            self.compact_hot_index()?;
        }
        Ok(true)
    }

    // ─── Layer 0 Markdown Notes Bidirectional Sync ────────────────────────────

    pub fn sync_all_notes(&mut self, actor: &str) -> Result<usize, StoreError> {
        let files = scan_markdown_files(&self.layout.notes_dir());
        let mut count = 0;
        for (rel_path, _) in files {
            self.sync_note_file(&rel_path, actor)?;
            count += 1;
        }
        Ok(count)
    }

    pub fn sync_note_file(&mut self, rel_path: &str, actor: &str) -> Result<ObjectId, StoreError> {
        let full_path = self.layout.notes_dir().join(rel_path);
        let raw = std::fs::read_to_string(&full_path)?;
        let content_hash =
            tangthu_types::hex_encode_32(&tangthu_types::sha256_bytes(raw.as_bytes()));

        // Idempotent SHA-256 skip: avoid redundant tx_log churn when watcher echoes identical bytes
        if let Some(existing_id) = self.find_document_by_file_path(rel_path)? {
            if self
                .ledger
                .get_latest_text_prop(existing_id, meta::PROP_CONTENT_SHA256)?
                .as_deref()
                == Some(content_hash.as_str())
            {
                return Ok(existing_id);
            }
        }

        let parsed = parse_markdown_note(&raw)?;
        let domain_slug = parsed
            .frontmatter
            .domain
            .as_deref()
            .unwrap_or("general")
            .to_string();
        let dom_id = self
            .ledger
            .find_domain_by_slug(&domain_slug)?
            .unwrap_or(meta::DOMAIN_GENERAL);

        let source_uri = ProvenanceUri::new(format!("file://notes/{rel_path}"));
        // Retract prior claims asserted from this exact file URI before asserting fresh state
        let (_, retracted_ids) = self
            .ledger
            .forget_source_prefix(source_uri.as_str(), actor)?;
        for cid in retracted_ids {
            self.delta.retract_claim(self.mmap_graph.as_deref(), cid);
        }

        let tx_id = self.ledger.begin_tx(
            actor,
            &source_uri,
            dom_id,
            Some(&format!("Sync note {rel_path}")),
        )?;

        let note_slug = slugify(
            Path::new(rel_path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("note"),
        );
        let desired_id = parsed.frontmatter.id.unwrap_or_else(ObjectId::new_v7);
        let note_id =
            self.ledger
                .upsert_node(desired_id, meta::DOCUMENT, dom_id, Some(&note_slug), tx_id)?;

        let title = infer_note_title(&parsed.frontmatter, &parsed.body, rel_path);
        let title_h = self.ledger.put_text(&title)?;
        self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: note_id,
                predicate_id: meta::PROP_LABEL,
                value: ClaimValue::TextHash(title_h),
                validity: Validity::UNBOUNDED,
                confidence_bps: 10_000,
                status: ClaimStatus::Reviewed,
                roles: Vec::new(),
            },
        )?;

        let path_h = self.ledger.put_text(rel_path)?;
        self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: note_id,
                predicate_id: meta::PROP_FILE_PATH,
                value: ClaimValue::TextHash(path_h),
                validity: Validity::UNBOUNDED,
                confidence_bps: 10_000,
                status: ClaimStatus::Reviewed,
                roles: Vec::new(),
            },
        )?;

        let body_h = self.ledger.put_text(&parsed.body)?;
        self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: note_id,
                predicate_id: meta::PROP_GLOSS,
                value: ClaimValue::TextHash(body_h),
                validity: Validity::UNBOUNDED,
                confidence_bps: 10_000,
                status: ClaimStatus::Reviewed,
                roles: Vec::new(),
            },
        )?;

        let ch_h = self.ledger.put_text(&content_hash)?;
        self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: note_id,
                predicate_id: meta::PROP_CONTENT_SHA256,
                value: ClaimValue::TextHash(ch_h),
                validity: Validity::UNBOUNDED,
                confidence_bps: 10_000,
                status: ClaimStatus::Reviewed,
                roles: Vec::new(),
            },
        )?;

        for tag in &parsed.frontmatter.tags {
            let th = self.ledger.put_text(tag)?;
            self.ledger.assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: note_id,
                    predicate_id: meta::PROP_TAG,
                    value: ClaimValue::TextHash(th),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;
        }

        // Wikilinks + frontmatter `concepts:` -> `(note_id, PROP_LINKS_TO, target_id)`
        let mut linked_targets: HashSet<ObjectId> = HashSet::new();
        for link in &parsed.wikilinks {
            let link_dom = match &link.domain_override {
                Some(d) => self.ledger.find_domain_by_slug(d)?.unwrap_or(dom_id),
                None => dom_id,
            };
            let target_id = self
                .ledger
                .find_node_by_slug(link_dom, &link.target_slug)?
                .unwrap_or(ObjectId::new_v7());
            let resolved_target = self.ledger.upsert_node(
                target_id,
                meta::CONCEPT,
                link_dom,
                Some(&link.target_slug),
                tx_id,
            )?;
            if linked_targets.insert(resolved_target) {
                let cid = self.ledger.assert_claim(
                    tx_id,
                    NewClaimInput {
                        claim_id: None,
                        subject_id: note_id,
                        predicate_id: meta::PROP_LINKS_TO,
                        value: ClaimValue::Ref(resolved_target),
                        validity: Validity::UNBOUNDED,
                        confidence_bps: 10_000,
                        status: ClaimStatus::Reviewed,
                        roles: Vec::new(),
                    },
                )?;
                self.push_delta_ref_edge(
                    cid,
                    note_id,
                    meta::PROP_LINKS_TO,
                    resolved_target,
                    10_000,
                    Validity::UNBOUNDED,
                    ClaimStatus::Reviewed,
                );
            }
        }
        for c_raw in &parsed.frontmatter.concepts {
            let c_slug = slugify(c_raw);
            if c_slug.is_empty() {
                continue;
            }
            let target_id = self
                .ledger
                .find_node_by_slug(dom_id, &c_slug)?
                .unwrap_or(ObjectId::new_v7());
            let resolved_target =
                self.ledger
                    .upsert_node(target_id, meta::CONCEPT, dom_id, Some(&c_slug), tx_id)?;
            if linked_targets.insert(resolved_target) {
                let cid = self.ledger.assert_claim(
                    tx_id,
                    NewClaimInput {
                        claim_id: None,
                        subject_id: note_id,
                        predicate_id: meta::PROP_LINKS_TO,
                        value: ClaimValue::Ref(resolved_target),
                        validity: Validity::UNBOUNDED,
                        confidence_bps: 10_000,
                        status: ClaimStatus::Reviewed,
                        roles: Vec::new(),
                    },
                )?;
                self.push_delta_ref_edge(
                    cid,
                    note_id,
                    meta::PROP_LINKS_TO,
                    resolved_target,
                    10_000,
                    Validity::UNBOUNDED,
                    ClaimStatus::Reviewed,
                );
            }
        }

        // Index note embedding in concept_vectors.arrow so semantic search finds fresh notes immediately
        let excerpt = truncate_snippet(&parsed.body, 800);
        let _ = self.index_concept_vector(note_id, dom_id, &title, &excerpt);

        Ok(note_id)
    }

    /// Cleans up a Markdown note removed from `notes/` via Universal Forget + vector pruning.
    pub fn remove_deleted_note(
        &mut self,
        rel_path: &str,
        actor: &str,
    ) -> Result<ForgetReportDto, StoreError> {
        self.forget_source_prefix(&format!("file://notes/{rel_path}"), actor)
    }

    fn find_document_by_file_path(&self, rel_path: &str) -> Result<Option<ObjectId>, StoreError> {
        for d in self.ledger.list_nodes_by_kind(meta::DOCUMENT)? {
            if self
                .ledger
                .get_latest_text_prop(d.id, meta::PROP_FILE_PATH)?
                .as_deref()
                == Some(rel_path)
            {
                return Ok(Some(d.id));
            }
        }
        Ok(None)
    }

    pub fn write_note(
        &mut self,
        req: &WriteNoteRequest,
        actor: &str,
    ) -> Result<NoteDetailDto, StoreError> {
        let safe_rel = req
            .rel_path
            .trim()
            .trim_start_matches('/')
            .replace('\\', "/");
        let rel_path = if safe_rel.ends_with(".md") {
            safe_rel
        } else {
            format!("{safe_rel}.md")
        };
        let note_id = req.id.unwrap_or_else(ObjectId::new_v7);
        let fm = NoteFrontmatter {
            id: Some(note_id),
            title: Some(req.title.clone()),
            domain: Some(req.domain.clone()),
            tags: req.tags.clone(),
            concepts: req.concepts.clone(),
        };
        let rendered = render_markdown_note(&fm, &req.markdown)?;
        let full_path = self.layout.notes_dir().join(&rel_path);
        write_note_atomic(&full_path, &rendered)?;
        let synced_id = self.sync_note_file(&rel_path, actor)?;
        self.read_note(Some(synced_id), Some(&rel_path), None)
    }

    pub fn list_notes(
        &self,
        allowed_domains: Option<&HashSet<String>>,
    ) -> Result<Vec<NoteSummaryDto>, StoreError> {
        let docs = self.ledger.list_nodes_by_kind(meta::DOCUMENT)?;
        let view = self.graph_view();
        let mut out = Vec::new();
        for d in docs {
            let Some(rel_path) = self
                .ledger
                .get_latest_text_prop(d.id, meta::PROP_FILE_PATH)?
            else {
                continue;
            };
            if !rel_path.ends_with(".md") || rel_path.starts_with("library/") {
                continue;
            }
            let dom_slug = self.domain_slug_of(d.domain_id)?;
            if let Some(allowed) = allowed_domains {
                if !allowed.contains(&dom_slug) {
                    continue;
                }
            }
            let title = self.node_display_label(d.id)?;
            let mut backlink_count = 0usize;
            if let Some(sym) = view.get_symbol(d.id) {
                view.for_each_in_edge(sym, &mut |e| {
                    if e.status == ClaimStatus::Reviewed {
                        backlink_count += 1;
                    }
                });
            }
            out.push(NoteSummaryDto {
                id: d.id,
                slug: d.slug.unwrap_or_else(|| d.id.to_hex()),
                title,
                domain: dom_slug,
                rel_path,
                backlink_count,
            });
        }
        out.sort_by(|a, b| a.title.cmp(&b.title));
        Ok(out)
    }

    pub fn read_note(
        &self,
        id: Option<ObjectId>,
        rel_path: Option<&str>,
        allowed_domains: Option<&HashSet<String>>,
    ) -> Result<NoteDetailDto, StoreError> {
        let node = if let Some(oid) = id {
            self.ledger
                .get_node(oid)?
                .ok_or_else(|| StoreError::InvalidData(format!("note not found: {oid}")))?
        } else if let Some(rp) = rel_path {
            let found = self
                .ledger
                .list_nodes_by_kind(meta::DOCUMENT)?
                .into_iter()
                .find(|n| {
                    self.ledger
                        .get_latest_text_prop(n.id, meta::PROP_FILE_PATH)
                        .ok()
                        .flatten()
                        .as_deref()
                        == Some(rp)
                })
                .ok_or_else(|| StoreError::InvalidData(format!("note path not found: {rp}")))?;
            found
        } else {
            return Err(StoreError::InvalidData(
                "read_note requires id or rel_path".into(),
            ));
        };

        let dom_slug = self.domain_slug_of(node.domain_id)?;
        if let Some(allowed) = allowed_domains {
            if !allowed.contains(&dom_slug) {
                return Err(StoreError::InvalidData(format!(
                    "access denied to domain '{dom_slug}'"
                )));
            }
        }

        let rp = self
            .ledger
            .get_latest_text_prop(node.id, meta::PROP_FILE_PATH)?
            .unwrap_or_default();
        let disk_path = self.layout.notes_dir().join(&rp);
        let (markdown, tags, concepts) = if disk_path.exists() {
            let raw = std::fs::read_to_string(&disk_path)?;
            let parsed = parse_markdown_note(&raw)?;
            (
                parsed.body,
                parsed.frontmatter.tags,
                parsed.frontmatter.concepts,
            )
        } else {
            let body = self
                .ledger
                .get_latest_text_prop(node.id, meta::PROP_GLOSS)?
                .unwrap_or_default();
            (body, Vec::new(), Vec::new())
        };

        // O(1) Backlinks from Reverse CSR + DeltaGraph
        let view = self.graph_view();
        let mut backlinks = Vec::new();
        let mut seen_bl = HashSet::new();
        if let Some(sym) = view.get_symbol(node.id) {
            view.for_each_in_edge(sym, &mut |e| {
                if e.status == ClaimStatus::Reviewed {
                    if let Some(src_oid) = view.resolve_object(e.source) {
                        if seen_bl.insert(src_oid) {
                            if let Ok(Some(src_node)) = self.ledger.get_node(src_oid) {
                                let src_dom =
                                    self.domain_slug_of(src_node.domain_id).unwrap_or_default();
                                let src_rp = self
                                    .ledger
                                    .get_latest_text_prop(src_oid, meta::PROP_FILE_PATH)
                                    .ok()
                                    .flatten()
                                    .unwrap_or_default();
                                backlinks.push(NoteSummaryDto {
                                    id: src_oid,
                                    slug: src_node.slug.unwrap_or_else(|| src_oid.to_hex()),
                                    title: self.node_display_label(src_oid).unwrap_or_default(),
                                    domain: src_dom,
                                    rel_path: src_rp,
                                    backlink_count: 0,
                                });
                            }
                        }
                    }
                }
            });
        }

        let ctx = self.get_context("", &[node.id], allowed_domains, 2, None)?;
        Ok(NoteDetailDto {
            id: node.id,
            slug: node.slug.unwrap_or_else(|| node.id.to_hex()),
            title: self.node_display_label(node.id)?,
            domain: dom_slug,
            rel_path: rp,
            markdown,
            tags,
            concepts,
            backlinks,
            inferred_claims: ctx.inferred_claims,
        })
    }

    // ─── Layer 0 Library & PDF Indexing ───────────────────────────────────────

    pub fn sync_all_library(&mut self, actor: &str) -> Result<usize, StoreError> {
        let files = scan_library_files(&self.layout.library_dir());
        let live_paths: HashSet<String> = files
            .iter()
            .map(|(rel, _)| format!("library/{rel}"))
            .collect();

        // Remove library docs whose files were deleted from disk
        let existing_docs = self.ledger.list_nodes_by_kind(meta::DOCUMENT)?;
        for d in existing_docs {
            if let Some(rp) = self
                .ledger
                .get_latest_text_prop(d.id, meta::PROP_FILE_PATH)?
            {
                if let Some(rel) = rp.strip_prefix("library/") {
                    if !live_paths.contains(&rp) {
                        self.remove_deleted_library_file(rel, actor)?;
                    }
                }
            }
        }

        let mut count = 0;
        for (rel_path, _) in files {
            if self.sync_library_file(&rel_path, actor)?.is_some() {
                count += 1;
            }
        }
        Ok(count)
    }

    /// Incrementally indexes one library file (`library/<rel_path>`), skipping re-extraction &
    /// re-embedding when raw file SHA-256 is unchanged.
    pub fn sync_library_file(
        &mut self,
        rel_path: &str,
        actor: &str,
    ) -> Result<Option<ObjectId>, StoreError> {
        let full_path = self.layout.library_dir().join(rel_path);
        if !full_path.is_file() {
            return Ok(None);
        }
        let raw_bytes = std::fs::read(&full_path)?;
        let content_hash = tangthu_types::hex_encode_32(&tangthu_types::sha256_bytes(&raw_bytes));
        let stored_path = format!("library/{rel_path}");

        if let Some(existing_id) = self.find_document_by_file_path(&stored_path)? {
            if self
                .ledger
                .get_latest_text_prop(existing_id, meta::PROP_CONTENT_SHA256)?
                .as_deref()
                == Some(content_hash.as_str())
            {
                return Ok(Some(existing_id));
            }
        }

        let extracted = extract_library_document(rel_path, &full_path)?;
        let source_uri = ProvenanceUri::new(format!("file://library/{rel_path}"));
        let (_, retracted) = self
            .ledger
            .forget_source_prefix(source_uri.as_str(), actor)?;
        for cid in retracted {
            self.delta.retract_claim(self.mmap_graph.as_deref(), cid);
        }

        let tx_id = self.ledger.begin_tx(
            actor,
            &source_uri,
            meta::DOMAIN_GENERAL,
            Some(&format!("Index library {rel_path}")),
        )?;
        let doc_slug = format!("lib-{}", slugify(rel_path));
        let doc_id = self.ledger.upsert_node(
            ObjectId::new_v7(),
            meta::DOCUMENT,
            meta::DOMAIN_GENERAL,
            Some(&doc_slug),
            tx_id,
        )?;

        let title_h = self.ledger.put_text(&extracted.title)?;
        let path_h = self.ledger.put_text(&stored_path)?;
        let mime_h = self.ledger.put_text(&extracted.mime_kind)?;
        let ch_h = self.ledger.put_text(&content_hash)?;
        for (pred, h) in [
            (meta::PROP_LABEL, title_h),
            (meta::PROP_FILE_PATH, path_h),
            (meta::PROP_MIME_KIND, mime_h),
            (meta::PROP_CONTENT_SHA256, ch_h),
        ] {
            self.ledger.assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: doc_id,
                    predicate_id: pred,
                    value: ClaimValue::TextHash(h),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;
        }

        let doc_sym = self.ensure_delta_symbol(doc_id, meta::DOCUMENT, meta::DOMAIN_GENERAL);
        let dom_sym =
            self.ensure_delta_symbol(meta::DOMAIN_GENERAL, meta::DOMAIN, meta::DOMAIN_CORE);

        let chunk_texts: Vec<String> = extracted
            .chunks
            .iter()
            .map(|c| format!("{}\n{}", c.breadcrumb, c.text))
            .collect();
        let text_refs: Vec<&str> = chunk_texts.iter().map(String::as_str).collect();
        let embeddings = if text_refs.is_empty() {
            Vec::new()
        } else {
            self.embedder.embed_passages(&text_refs)?
        };

        let mut new_vec_rows = Vec::with_capacity(embeddings.len());
        for ((chunk, full_txt), emb) in extracted
            .chunks
            .iter()
            .zip(chunk_texts.iter())
            .zip(embeddings)
        {
            let chunk_oid = self.ledger.upsert_node(
                ObjectId::new_v7(),
                meta::CHUNK,
                meta::DOMAIN_GENERAL,
                Some(&format!("{doc_slug}-c{}", chunk.ord)),
                tx_id,
            )?;
            let th = self.ledger.put_text(full_txt)?;
            self.ledger.assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: chunk_oid,
                    predicate_id: meta::PROP_GLOSS,
                    value: ClaimValue::TextHash(th),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;
            self.ledger.assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: chunk_oid,
                    predicate_id: meta::PROP_CHUNK_OWNER,
                    value: ClaimValue::Ref(doc_id),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;
            self.ledger.assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: chunk_oid,
                    predicate_id: meta::PROP_CHUNK_ORD,
                    value: ClaimValue::Int(chunk.ord),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;
            new_vec_rows.push(VectorRow {
                item_id: chunk_oid,
                owner_sym: doc_sym,
                domain_sym: dom_sym,
                embedding: emb,
            });
        }

        self.upsert_doc_vectors_for_owner(doc_sym, new_vec_rows)?;
        Ok(Some(doc_id))
    }

    /// Cleans up a library file removed from `library/` via Universal Forget + vector pruning.
    pub fn remove_deleted_library_file(
        &mut self,
        rel_path: &str,
        actor: &str,
    ) -> Result<ForgetReportDto, StoreError> {
        self.forget_source_prefix(&format!("file://library/{rel_path}"), actor)
    }

    pub fn list_library_docs(
        &self,
        allowed_domains: Option<&HashSet<String>>,
    ) -> Result<Vec<LibraryDocDto>, StoreError> {
        let docs = self.ledger.list_nodes_by_kind(meta::DOCUMENT)?;
        let chunks = self.ledger.list_nodes_by_kind(meta::CHUNK)?;
        let mut chunks_by_doc: HashMap<ObjectId, Vec<String>> = HashMap::new();
        for ch in chunks {
            let claims = self.ledger.list_claims_for_subject(ch.id)?;
            let owner = claims.iter().find_map(|c| {
                (c.predicate_id == meta::PROP_CHUNK_OWNER)
                    .then_some(c.value)
                    .and_then(|v| match v {
                        ClaimValue::Ref(o) => Some(o),
                        _ => None,
                    })
            });
            if let Some(oid) = owner {
                let txt = self
                    .ledger
                    .get_latest_text_prop(ch.id, meta::PROP_GLOSS)?
                    .unwrap_or_default();
                chunks_by_doc.entry(oid).or_default().push(txt);
            }
        }

        let mut out = Vec::new();
        for d in docs {
            let Some(rp) = self
                .ledger
                .get_latest_text_prop(d.id, meta::PROP_FILE_PATH)?
            else {
                continue;
            };
            if !rp.starts_with("library/") {
                continue;
            }
            let dom_slug = self.domain_slug_of(d.domain_id)?;
            if let Some(allowed) = allowed_domains {
                if !allowed.contains(&dom_slug) {
                    continue;
                }
            }
            let mime = self
                .ledger
                .get_latest_text_prop(d.id, meta::PROP_MIME_KIND)?
                .unwrap_or_else(|| "application/octet-stream".to_string());
            let doc_chunks = chunks_by_doc.remove(&d.id).unwrap_or_default();
            out.push(LibraryDocDto {
                id: d.id,
                title: self.node_display_label(d.id)?,
                rel_path: rp,
                mime_kind: mime,
                domain: dom_slug,
                page_count: doc_chunks.len().max(1),
                chunk_count: doc_chunks.len(),
                preview_pages: doc_chunks,
            });
        }
        Ok(out)
    }

    // ─── Hybrid Search (FTS5 + Arrow Vectors + Stage 1 PPR -> RRF) ────────────

    pub fn hybrid_search(
        &self,
        query: &str,
        allowed_domains: Option<&HashSet<String>>,
        top_k: usize,
        as_of_time_ms: Option<i64>,
    ) -> Result<Vec<SearchHitDto>, StoreError> {
        let ts = as_of_time_ms.unwrap_or_else(now_utc_ms);
        let allowed_dom_syms = self.resolve_allowed_domain_syms(allowed_domains)?;
        let view = self.graph_view();

        // Leg 1: Vietnamese FTS5 lexical search
        let fts_hits = self.ledger.fts_search(query, top_k * 3)?;
        let mut fts_ranked = Vec::new();
        let mut snippet_map: HashMap<ObjectId, String> = HashMap::new();
        for h in fts_hits {
            for subj in self.ledger.find_subjects_by_text_hash(&h.sha256)? {
                let target = self.unwrap_chunk_owner(subj)?;
                if self.node_domain_allowed(target, allowed_domains)? {
                    if !fts_ranked.contains(&target) {
                        fts_ranked.push(target);
                    }
                    snippet_map
                        .entry(target)
                        .or_insert_with(|| truncate_snippet(&h.raw_text, 220));
                }
            }
        }

        // Leg 2: 768-dim Zero-Copy Arrow Vector Search (concept_vectors + doc_vectors)
        let mut vec_ranked = Vec::new();
        if !query.trim().is_empty() {
            let q_vec = self.embedder.embed_query(query)?;
            let mut combined_vec: Vec<(ObjectId, f32)> = Vec::new();
            if let Some(cv) = &self.concept_vectors {
                for (item_id, _owner, score) in
                    cv.search_top_k(&q_vec, top_k * 2, allowed_dom_syms.as_ref())
                {
                    combined_vec.push((item_id, score));
                }
            }
            if let Some(dv) = &self.doc_vectors {
                for (_chunk_id, owner_sym, score) in
                    dv.search_top_k(&q_vec, top_k * 2, allowed_dom_syms.as_ref())
                {
                    if let Some(owner_oid) = view.resolve_object(owner_sym) {
                        combined_vec.push((owner_oid, score));
                    }
                }
            }
            combined_vec.sort_by(|a, b| b.1.total_cmp(&a.1));
            for (oid, _) in combined_vec {
                if !vec_ranked.contains(&oid) && self.node_domain_allowed(oid, allowed_domains)? {
                    vec_ranked.push(oid);
                }
            }
        }

        // Leg 3: Stage 1 CSR Personalized PageRank seeded from lexical + vector hits
        let seed_syms: Vec<(SymbolId, f32)> = fts_ranked
            .iter()
            .chain(vec_ranked.iter())
            .take(8)
            .filter_map(|&oid| view.get_symbol(oid).map(|s| (s, 1.0)))
            .collect();
        let ppr_cfg = PprConfig {
            iterations: 20,
            damping: 0.85,
            as_of_time_ms: ts,
            allowed_domains: allowed_dom_syms,
            include_drafts: false,
        };
        let ppr_ranked: Vec<ObjectId> = personalized_pagerank(&view, &seed_syms, &ppr_cfg)
            .into_iter()
            .filter_map(|(sym, _)| view.resolve_object(sym))
            .filter(|&oid| {
                self.node_domain_allowed(oid, allowed_domains)
                    .unwrap_or(false)
            })
            .take(top_k * 2)
            .collect();

        let fused = rrf_fuse(&fts_ranked, &vec_ranked, &ppr_ranked, 60.0);
        let mut out = Vec::new();
        for (oid, score) in fused.into_iter().take(top_k) {
            let Some(node) = self.ledger.get_node(oid)? else {
                continue;
            };
            if node.kind_id == meta::TYPE
                || node.kind_id == meta::PREDICATE
                || node.kind_id == meta::DOMAIN
            {
                continue;
            }
            let kind_slug = self
                .ledger
                .get_node(node.kind_id)?
                .and_then(|n| n.slug)
                .unwrap_or_else(|| "node".to_string());
            let dom_slug = self.domain_slug_of(node.domain_id)?;
            let title = self.node_display_label(oid)?;
            let snippet = snippet_map.remove(&oid).unwrap_or_else(|| {
                self.ledger
                    .get_latest_text_prop(oid, meta::PROP_GLOSS)
                    .ok()
                    .flatten()
                    .map(|s| truncate_snippet(&s, 220))
                    .unwrap_or_default()
            });
            out.push(SearchHitDto {
                object_id: oid,
                kind_slug,
                domain_slug: dom_slug,
                slug: node.slug.unwrap_or_else(|| oid.to_hex()),
                title,
                snippet,
                score,
                uri: oid.to_tangthu_uri(),
            });
        }
        Ok(out)
    }

    // ─── Stage 2 Reasoned Context Bundle & Neighborhood Explorer ──────────────

    pub fn get_context(
        &self,
        query: &str,
        seed_ids: &[ObjectId],
        allowed_domains: Option<&HashSet<String>>,
        max_hops: u8,
        as_of_time_ms: Option<i64>,
    ) -> Result<ContextBundleDto, StoreError> {
        let ts = as_of_time_ms.unwrap_or_else(now_utc_ms);
        let hits = if query.trim().is_empty() {
            Vec::new()
        } else {
            self.hybrid_search(query, allowed_domains, 10, Some(ts))?
        };

        let mut seeds: Vec<ObjectId> = seed_ids.to_vec();
        for h in &hits {
            if !seeds.contains(&h.object_id) {
                seeds.push(h.object_id);
            }
        }

        let view = self.graph_view();
        let meta_facts = self.extract_ontology_meta_facts(&view)?;
        let allowed_dom_syms = self.resolve_allowed_domain_syms(allowed_domains)?;
        let mut reasoner = StagedReasoner::new(view.clone(), meta_facts);
        if let Some(doms) = allowed_dom_syms {
            reasoner = reasoner.with_allowed_domains(doms);
        }

        let as_of_tx = self.ledger.latest_tx_id()?;
        let bundle = reasoner.expand_context(&seeds, ts, as_of_tx, max_hops);

        let inferred_claims = bundle
            .inferred_claims
            .into_iter()
            .filter_map(|ic| {
                let s = view.resolve_object(ic.subject)?;
                let p = view.resolve_object(ic.predicate)?;
                let o = view.resolve_object(ic.object)?;
                Some(InferredClaimDto {
                    subject_id: s,
                    subject_label: self.node_display_label(s).unwrap_or_default(),
                    predicate_id: p,
                    predicate_label: self.node_display_label(p).unwrap_or_default(),
                    object_id: o,
                    object_label: self.node_display_label(o).unwrap_or_default(),
                    proof: proof_to_dto(&ic.proof, &view),
                })
            })
            .collect();

        let contradictions = bundle
            .contradictions
            .into_iter()
            .filter_map(|c| {
                let s = view.resolve_object(c.subject)?;
                let ca = view.resolve_object(c.concept_a)?;
                let cb = view.resolve_object(c.concept_b)?;
                Some(ContradictionDto {
                    subject_id: s,
                    subject_label: self.node_display_label(s).unwrap_or_default(),
                    concept_a_id: ca,
                    concept_a_label: self.node_display_label(ca).unwrap_or_default(),
                    concept_b_id: cb,
                    concept_b_label: self.node_display_label(cb).unwrap_or_default(),
                    proof: proof_to_dto(&c.proof, &view),
                })
            })
            .collect();

        let missing_slots = bundle
            .missing_slots
            .into_iter()
            .filter_map(|m| {
                let s = view.resolve_object(m.subject)?;
                let c = view.resolve_object(m.concept)?;
                let sl = view.resolve_object(m.missing_slot)?;
                Some(MissingSlotDto {
                    subject_id: s,
                    subject_label: self.node_display_label(s).unwrap_or_default(),
                    concept_id: c,
                    concept_label: self.node_display_label(c).unwrap_or_default(),
                    missing_slot_id: sl,
                    missing_slot_label: self.node_display_label(sl).unwrap_or_default(),
                })
            })
            .collect();

        let matched_concepts = self
            .list_concepts(allowed_domains)?
            .into_iter()
            .filter(|c| seeds.contains(&c.id))
            .collect();

        let (verified_rule_slices, unreviewed_rule_slices) =
            self.list_cortex_rule_slices(allowed_domains, Some(ts))?;

        Ok(ContextBundleDto {
            as_of_tx,
            hits,
            matched_concepts,
            inferred_claims,
            contradictions,
            missing_slots,
            verified_rule_slices,
            unreviewed_rule_slices,
        })
    }

    pub fn get_neighbors(
        &self,
        center_id: ObjectId,
        max_hops: u8,
        as_of_time_ms: Option<i64>,
        allowed_domains: Option<&HashSet<String>>,
    ) -> Result<NeighborhoodDto, StoreError> {
        let ts = as_of_time_ms.unwrap_or_else(now_utc_ms);
        let view = self.graph_view();
        let center = self.graph_node_dto(center_id)?;

        let mut node_map: HashMap<ObjectId, GraphNodeDto> = HashMap::new();
        if let Some(c) = &center {
            node_map.insert(c.id, c.clone());
        }
        let mut edges = Vec::new();
        let mut backlinks = Vec::new();

        if let Some(center_sym) = view.get_symbol(center_id) {
            view.for_each_out_edge(center_sym, &mut |e| {
                if e.status != ClaimStatus::Reviewed || !e.validity.contains(ts) {
                    return;
                }
                if let (Some(dst), Some(pred)) = (
                    view.resolve_object(e.target),
                    view.resolve_object(e.predicate),
                ) {
                    if let Ok(Some(dn)) = self.graph_node_dto(dst) {
                        node_map.insert(dst, dn);
                        edges.push(GraphEdgeDto {
                            source_id: center_id,
                            predicate_id: pred,
                            predicate_label: self.node_display_label(pred).unwrap_or_default(),
                            target_id: dst,
                            inferred: false,
                            confidence_bps: e.confidence_bps,
                            proof: Some(ProofDto {
                                confidence_bps: e.confidence_bps,
                                validity: e.validity,
                                support_claim_ids: view
                                    .resolve_object(e.claim_sym)
                                    .into_iter()
                                    .collect(),
                            }),
                        });
                    }
                }
            });

            view.for_each_in_edge(center_sym, &mut |e| {
                if e.status != ClaimStatus::Reviewed || !e.validity.contains(ts) {
                    return;
                }
                if let (Some(src), Some(pred)) = (
                    view.resolve_object(e.source),
                    view.resolve_object(e.predicate),
                ) {
                    if let Ok(Some(sn)) = self.graph_node_dto(src) {
                        backlinks.push(sn.clone());
                        node_map.insert(src, sn);
                        edges.push(GraphEdgeDto {
                            source_id: src,
                            predicate_id: pred,
                            predicate_label: self.node_display_label(pred).unwrap_or_default(),
                            target_id: center_id,
                            inferred: false,
                            confidence_bps: e.confidence_bps,
                            proof: Some(ProofDto {
                                confidence_bps: e.confidence_bps,
                                validity: e.validity,
                                support_claim_ids: view
                                    .resolve_object(e.claim_sym)
                                    .into_iter()
                                    .collect(),
                            }),
                        });
                    }
                }
            });
        }

        let ctx = self.get_context("", &[center_id], allowed_domains, max_hops, Some(ts))?;
        for ic in ctx.inferred_claims {
            if let Ok(Some(sn)) = self.graph_node_dto(ic.subject_id) {
                node_map.entry(ic.subject_id).or_insert(sn);
            }
            if let Ok(Some(on)) = self.graph_node_dto(ic.object_id) {
                node_map.entry(ic.object_id).or_insert(on);
            }
            edges.push(GraphEdgeDto {
                source_id: ic.subject_id,
                predicate_id: ic.predicate_id,
                predicate_label: ic.predicate_label,
                target_id: ic.object_id,
                inferred: true,
                confidence_bps: ic.proof.confidence_bps,
                proof: Some(ic.proof),
            });
        }

        Ok(NeighborhoodDto {
            center,
            nodes: node_map.into_values().collect(),
            edges,
            backlinks,
            contradictions: ctx.contradictions,
            missing_slots: ctx.missing_slots,
        })
    }

    // ─── Stage 3 Dynamic Datalog (`datafrog`) Query with Virtual Predicates ───

    pub fn query_datalog(
        &self,
        program: &str,
        goal: &str,
        as_of_time_ms: Option<i64>,
        allowed_domains: Option<&HashSet<String>>,
    ) -> Result<DatalogQueryResultDto, StoreError> {
        let start = std::time::Instant::now();
        let ts = as_of_time_ms.unwrap_or_else(now_utc_ms);
        let view = self.graph_view();
        let allowed_dom_syms = self.resolve_allowed_domain_syms(allowed_domains)?;

        let mut facts = FactStore::default();
        view.for_each_edge(&mut |e| {
            if e.status != ClaimStatus::Reviewed || !e.validity.contains(ts) {
                return;
            }
            if let Some(doms) = &allowed_dom_syms {
                let s_ok = view.node_domain(e.source).is_none_or(|d| doms.contains(&d));
                let t_ok = view.node_domain(e.target).is_none_or(|d| doms.contains(&d));
                if !s_ok || !t_ok {
                    return;
                }
            }
            facts.insert_3("edge", e.source, e.predicate, e.target);
        });

        struct EngineVirtualProvider<'a> {
            engine: &'a VaultEngine,
            view: &'a GraphSnapshotView,
            allowed_domains: Option<&'a HashSet<String>>,
            allowed_dom_syms: Option<&'a HashSet<SymbolId>>,
            slug_map: HashMap<String, SymbolId>,
        }

        impl VirtualPredicateProvider for EngineVirtualProvider<'_> {
            fn resolve_symbol(&self, name: &str) -> Option<SymbolId> {
                self.slug_map.get(name).copied().or_else(|| {
                    ObjectId::from_hex(name)
                        .ok()
                        .and_then(|oid| self.view.get_symbol(oid))
                })
            }

            fn fts_match(&self, query: &str, top_k: usize) -> Vec<SymbolId> {
                let Ok(hits) = self.engine.ledger.fts_search(query, top_k * 2) else {
                    return Vec::new();
                };
                let mut out = Vec::new();
                for h in hits {
                    if let Ok(subjs) = self.engine.ledger.find_subjects_by_text_hash(&h.sha256) {
                        for s in subjs {
                            let target = self.engine.unwrap_chunk_owner(s).unwrap_or(s);
                            if self
                                .engine
                                .node_domain_allowed(target, self.allowed_domains)
                                .unwrap_or(false)
                            {
                                if let Some(sym) = self.view.get_symbol(target) {
                                    if !out.contains(&sym) {
                                        out.push(sym);
                                    }
                                }
                            }
                        }
                    }
                }
                out.truncate(top_k);
                out
            }

            fn vec_similar(&self, seed: &Term, top_k: usize) -> Vec<SymbolId> {
                let query_text = match seed {
                    Term::StrLit(s) | Term::SymbolName(s) => s.clone(),
                    Term::Sym(sym) => self
                        .view
                        .resolve_object(*sym)
                        .and_then(|oid| self.engine.node_display_label(oid).ok())
                        .unwrap_or_default(),
                    _ => return Vec::new(),
                };
                let Ok(qvec) = self.engine.embedder.embed_query(&query_text) else {
                    return Vec::new();
                };
                let mut out = Vec::new();
                if let Some(cv) = &self.engine.concept_vectors {
                    for (_, owner_sym, _) in cv.search_top_k(&qvec, top_k, self.allowed_dom_syms) {
                        if !out.contains(&owner_sym) {
                            out.push(owner_sym);
                        }
                    }
                }
                if let Some(dv) = &self.engine.doc_vectors {
                    for (_, owner_sym, _) in dv.search_top_k(&qvec, top_k, self.allowed_dom_syms) {
                        if !out.contains(&owner_sym) {
                            out.push(owner_sym);
                        }
                    }
                }
                out.truncate(top_k);
                out
            }
        }

        let mut slug_map = HashMap::new();
        for n in self.ledger.list_live_nodes()? {
            if let (Some(slug), Some(sym)) = (n.slug, view.get_symbol(n.id)) {
                slug_map.insert(slug, sym);
            }
        }
        let provider = EngineVirtualProvider {
            engine: self,
            view: &view,
            allowed_domains,
            allowed_dom_syms: allowed_dom_syms.as_ref(),
            slug_map,
        };

        let stored_rules = self.list_datalog_rules(allowed_domains)?;
        let combined_program = if stored_rules.is_empty() {
            program.to_string()
        } else {
            let mut buf = String::new();
            for r in &stored_rules {
                buf.push_str(r.program.trim());
                buf.push('\n');
            }
            if !program.trim().is_empty() {
                buf.push_str(program);
            }
            buf
        };

        let res: QueryResult = evaluate_query(&combined_program, goal, &facts, &provider)
            .map_err(|e| StoreError::InvalidData(e.to_string()))?;

        let rows: Vec<Vec<String>> = res
            .rows
            .into_iter()
            .map(|r| {
                r.into_iter()
                    .map(|sym| {
                        view.resolve_object(sym)
                            .and_then(|oid| self.node_display_label(oid).ok())
                            .unwrap_or_else(|| format!("sym:{}", sym.0))
                    })
                    .collect()
            })
            .collect();

        Ok(DatalogQueryResultDto {
            columns: res.columns,
            rows,
            elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
        })
    }

    // ─── Universal Forget ─────────────────────────────────────────────────────

    pub fn forget_source_prefix(
        &mut self,
        source_prefix: &str,
        actor: &str,
    ) -> Result<ForgetReportDto, StoreError> {
        let (report, retracted_claim_ids) =
            self.ledger.forget_source_prefix(source_prefix, actor)?;
        for cid in retracted_claim_ids {
            self.delta.retract_claim(self.mmap_graph.as_deref(), cid);
        }
        if report.archived_node_count > 0 {
            let _ = self.prune_dead_vectors();
        }
        Ok(report)
    }

    // ─── Internal Helpers ─────────────────────────────────────────────────────

    fn ensure_delta_symbol(
        &mut self,
        id: ObjectId,
        kind_id: ObjectId,
        domain_id: ObjectId,
    ) -> SymbolId {
        if let Some(base) = &self.mmap_graph {
            if let Some(s) = base.get_symbol(id) {
                return s;
            }
        }
        let base_len = self.mmap_graph.as_ref().map_or(0, |b| b.symbol_count());
        let k_sym = self
            .mmap_graph
            .as_ref()
            .and_then(|b| b.get_symbol(kind_id))
            .unwrap_or(SymbolId(0));
        let d_sym = self
            .mmap_graph
            .as_ref()
            .and_then(|b| b.get_symbol(domain_id))
            .unwrap_or(SymbolId(0));
        self.delta.intern_symbol(base_len, id, k_sym, d_sym)
    }

    #[allow(clippy::too_many_arguments)]
    fn push_delta_ref_edge(
        &mut self,
        claim_id: ObjectId,
        subject_id: ObjectId,
        predicate_id: ObjectId,
        target_id: ObjectId,
        confidence_bps: u16,
        validity: Validity,
        status: ClaimStatus,
    ) {
        let s_sym = self.ensure_delta_symbol(subject_id, meta::ENTITY, meta::DOMAIN_GENERAL);
        let p_sym = self.ensure_delta_symbol(predicate_id, meta::PREDICATE, meta::DOMAIN_CORE);
        let t_sym = self.ensure_delta_symbol(target_id, meta::ENTITY, meta::DOMAIN_GENERAL);
        let c_sym = self.ensure_delta_symbol(claim_id, meta::TYPE, meta::DOMAIN_CORE);
        self.delta.push_edge(
            claim_id,
            GraphEdge {
                source: s_sym,
                target: t_sym,
                predicate: p_sym,
                claim_sym: c_sym,
                confidence_bps,
                validity,
                status,
            },
        );
    }

    fn resolve_or_create_slug_node(
        &self,
        raw: &str,
        default_kind: ObjectId,
        dom_id: ObjectId,
        tx_id: TxId,
    ) -> Result<ObjectId, StoreError> {
        if let Ok(oid) = ObjectId::from_hex(raw) {
            if self.ledger.get_node(oid)?.is_some() {
                return Ok(oid);
            }
        }
        let slug = slugify(raw);
        if let Some(existing) = self.ledger.find_node_by_slug(dom_id, &slug)? {
            return Ok(existing);
        }
        if let Some(existing) = self.ledger.find_node_by_slug(meta::DOMAIN_CORE, &slug)? {
            return Ok(existing);
        }
        let oid = self.ledger.upsert_node(
            ObjectId::new_v7(),
            default_kind,
            dom_id,
            Some(&slug),
            tx_id,
        )?;
        let lbl_h = self.ledger.put_text(raw)?;
        self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: oid,
                predicate_id: meta::PROP_LABEL,
                value: ClaimValue::TextHash(lbl_h),
                validity: Validity::UNBOUNDED,
                confidence_bps: 10_000,
                status: ClaimStatus::Reviewed,
                roles: Vec::new(),
            },
        )?;
        Ok(oid)
    }

    fn resolve_predicate_slug(
        &self,
        raw: &str,
        dom_id: ObjectId,
        tx_id: TxId,
    ) -> Result<ObjectId, StoreError> {
        let slug = slugify(raw).replace('-', "_");
        if let Some(core_pred) = self.ledger.find_node_by_slug(meta::DOMAIN_CORE, &slug)? {
            return Ok(core_pred);
        }
        if let Some(dom_pred) = self.ledger.find_node_by_slug(dom_id, &slug)? {
            return Ok(dom_pred);
        }
        self.resolve_or_create_slug_node(&slug, meta::PREDICATE, dom_id, tx_id)
    }

    fn extract_ontology_meta_facts(
        &self,
        view: &GraphSnapshotView,
    ) -> Result<OntologyMetaFacts, StoreError> {
        let mut mf = OntologyMetaFacts::default();
        let claims = self.ledger.list_live_claims()?;
        let role_map = self.ledger.list_all_live_role_bindings()?;

        for c in claims {
            if c.status != ClaimStatus::Reviewed {
                continue;
            }
            let Some(csym) = view.get_symbol(c.claim_id) else {
                continue;
            };
            let proof = ProofLattice::axiom(csym, c.confidence_bps, c.validity);
            if c.predicate_id == meta::TRANSITIVE && c.value == ClaimValue::Bool(true) {
                if let Some(p_sym) = view.get_symbol(c.subject_id) {
                    mf.transitive_preds.push((p_sym, proof));
                }
            } else if c.predicate_id == meta::SYMMETRIC && c.value == ClaimValue::Bool(true) {
                if let Some(p_sym) = view.get_symbol(c.subject_id) {
                    mf.symmetric_preds.push((p_sym, proof));
                }
            } else if c.predicate_id == meta::CHAIN_RULE {
                if let (ClaimValue::Ref(head_pred), Some(roles)) =
                    (c.value, role_map.get(&c.claim_id))
                {
                    let s1 = roles
                        .iter()
                        .find(|r| r.role_id == meta::ROLE_STEP_1)
                        .and_then(|r| view.get_symbol(r.target_id));
                    let s2 = roles
                        .iter()
                        .find(|r| r.role_id == meta::ROLE_STEP_2)
                        .and_then(|r| view.get_symbol(r.target_id));
                    let hp = view.get_symbol(head_pred);
                    if let (Some(p1), Some(p2), Some(p3)) = (s1, s2, hp) {
                        mf.chain_rules.push((p1, p2, p3, proof));
                    }
                }
            }

            if let Some(roles) = role_map.get(&c.claim_id) {
                if let Some(subj_sym) = view.get_symbol(c.subject_id) {
                    for rb in roles {
                        if let Some(role_sym) = view.get_symbol(rb.role_id) {
                            mf.role_slots.push((subj_sym, role_sym));
                        }
                    }
                }
            }
        }
        Ok(mf)
    }

    pub fn node_display_label(&self, id: ObjectId) -> Result<String, StoreError> {
        if let Some(lbl) = self.ledger.get_latest_text_prop(id, meta::PROP_LABEL)? {
            return Ok(lbl);
        }
        if let Some(node) = self.ledger.get_node(id)? {
            if let Some(slug) = node.slug {
                return Ok(slug);
            }
        }
        Ok(id.to_hex()[..8].to_string())
    }

    fn domain_slug_of(&self, domain_id: ObjectId) -> Result<String, StoreError> {
        Ok(self
            .ledger
            .get_node(domain_id)?
            .and_then(|n| n.slug)
            .unwrap_or_else(|| "general".to_string()))
    }

    fn graph_node_dto(&self, id: ObjectId) -> Result<Option<GraphNodeDto>, StoreError> {
        let Some(node) = self.ledger.get_node(id)? else {
            return Ok(None);
        };
        let kind_slug = self
            .ledger
            .get_node(node.kind_id)?
            .and_then(|n| n.slug)
            .unwrap_or_else(|| "node".to_string());
        let domain_slug = self.domain_slug_of(node.domain_id)?;
        let label = self.node_display_label(id)?;
        Ok(Some(GraphNodeDto {
            id,
            slug: node.slug.unwrap_or_else(|| id.to_hex()),
            label,
            kind_slug,
            domain_slug,
        }))
    }

    fn unwrap_chunk_owner(&self, id: ObjectId) -> Result<ObjectId, StoreError> {
        let Some(node) = self.ledger.get_node(id)? else {
            return Ok(id);
        };
        if node.kind_id != meta::CHUNK {
            return Ok(id);
        }
        for c in self.ledger.list_claims_for_subject(id)? {
            if c.predicate_id == meta::PROP_CHUNK_OWNER {
                if let ClaimValue::Ref(owner) = c.value {
                    return Ok(owner);
                }
            }
        }
        Ok(id)
    }

    fn node_domain_allowed(
        &self,
        id: ObjectId,
        allowed_domains: Option<&HashSet<String>>,
    ) -> Result<bool, StoreError> {
        let Some(allowed) = allowed_domains else {
            return Ok(true);
        };
        let Some(node) = self.ledger.get_node(id)? else {
            return Ok(false);
        };
        let dom_slug = self.domain_slug_of(node.domain_id)?;
        Ok(dom_slug == "core"
            || allowed
                .iter()
                .any(|g| tangthu_types::domain_matches(g, &dom_slug)))
    }

    fn resolve_allowed_domain_syms(
        &self,
        allowed_domains: Option<&HashSet<String>>,
    ) -> Result<Option<HashSet<SymbolId>>, StoreError> {
        let Some(allowed) = allowed_domains else {
            return Ok(None);
        };
        let view = self.graph_view();
        let mut syms = HashSet::new();
        if let Some(core_sym) = view.get_symbol(meta::DOMAIN_CORE) {
            syms.insert(core_sym);
        }
        for dom in self.ledger.list_nodes_by_kind(meta::DOMAIN)? {
            let slug = dom.slug.as_deref().unwrap_or("");
            if slug == "core"
                || allowed
                    .iter()
                    .any(|g| tangthu_types::domain_matches(g, slug))
            {
                if let Some(s) = view.get_symbol(dom.id) {
                    syms.insert(s);
                }
            }
        }
        Ok(Some(syms))
    }

    /// Helper for inserting a 2-hop data-driven `CHAIN_RULE` into the 5-table ledger.
    pub fn add_chain_rule(
        &mut self,
        step1_pred: ObjectId,
        step2_pred: ObjectId,
        head_pred: ObjectId,
        actor: &str,
    ) -> Result<ObjectId, StoreError> {
        let tx_id = self.ledger.begin_tx(
            actor,
            &ProvenanceUri::new("tangthu://meta/chain-rule"),
            meta::DOMAIN_CORE,
            Some("Add data-driven chain rule"),
        )?;
        let rule_node = self.ledger.upsert_node(
            ObjectId::new_v7(),
            meta::RULE,
            meta::DOMAIN_CORE,
            None,
            tx_id,
        )?;
        let cid = self.ledger.assert_claim(
            tx_id,
            NewClaimInput {
                claim_id: None,
                subject_id: rule_node,
                predicate_id: meta::CHAIN_RULE,
                value: ClaimValue::Ref(head_pred),
                validity: Validity::UNBOUNDED,
                confidence_bps: 10_000,
                status: ClaimStatus::Reviewed,
                roles: vec![
                    RoleBinding {
                        role_id: meta::ROLE_STEP_1,
                        target_id: step1_pred,
                        ordinal: 0,
                    },
                    RoleBinding {
                        role_id: meta::ROLE_STEP_2,
                        target_id: step2_pred,
                        ordinal: 1,
                    },
                ],
            },
        )?;
        self.compact_hot_index()?;
        Ok(cid)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ConceptsYamlBundle {
    #[serde(default)]
    domains: Vec<YamlDomainEntry>,
    #[serde(default)]
    concepts: Vec<YamlConceptEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct YamlDomainEntry {
    slug: String,
    label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent_slug: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct YamlConceptEntry {
    slug: String,
    domain: String,
    label: String,
    gloss: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    not_meaning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent_concept_slug: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    disjoint_slugs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    required_slot_slugs: Vec<String>,
}

fn proof_to_dto(proof: &ProofLattice, view: &GraphSnapshotView) -> ProofDto {
    ProofDto {
        confidence_bps: proof.confidence_bps,
        validity: proof.validity,
        support_claim_ids: proof
            .support_claims()
            .iter()
            .filter_map(|&s| view.resolve_object(s))
            .collect(),
    }
}

fn truncate_snippet(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut s: String = trimmed.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}
