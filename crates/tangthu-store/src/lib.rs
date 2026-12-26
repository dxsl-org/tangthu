//! Three-layer storage architecture for Tàng thư:
//! - Layer 0: Open human files (`notes/**/*.md`, `library/*`)
//! - Layer 1: ACID bitemporal source-of-truth ledger (`ontology/ledger.sqlite`, 5 immutable tables)
//! - Layer 2: Derived zero-copy Apache Arrow Feather v2 (`hot_index/graph_csr.arrow`, `doc_vectors.arrow`, `concept_vectors.arrow`)
//!
//! `unsafe` is denied crate-wide except inside the single audited `mmap_io` module.

#![deny(unsafe_code)]

pub mod arrow_csr;
pub mod arrow_vectors;
pub mod delta_graph;
pub mod embedder;
pub mod engine;
pub mod error;
pub mod ledger;
pub mod library;
pub mod migrate_haily;
pub mod mmap_io;
pub mod vault_sync;

pub use arrow_csr::{write_graph_csr_arrow, CsrBuildEdge, MmapCsrGraph, SymbolMeta};
pub use arrow_vectors::{write_vectors_arrow, MmapVectorIndex, VectorRow, EMBEDDING_DIM};
pub use delta_graph::{DeltaGraph, GraphSnapshotView};
pub use embedder::{default_embedder, Embedder, FeatureHashEmbedder};
pub use engine::VaultEngine;
pub use error::StoreError;
pub use ledger::{ClaimRow, FtsHit, Ledger, NewClaimInput, NodeRow, TxRow};
pub use migrate_haily::{migrate_from_haily, MigrationReport};
pub use vault_sync::{
    extract_wikilinks, parse_markdown_note, render_markdown_note, scan_markdown_files,
    start_vault_watcher, write_note_atomic, NoteFrontmatter, ParsedNote, WikiLink,
};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tangthu_types::{ObjectId, SymbolId};

/// Canonical on-disk directory layout of a Tàng thư vault.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultLayout {
    pub root: PathBuf,
}

impl VaultLayout {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Human-authored Markdown notes (`notes/**/*.md`).
    pub fn notes_dir(&self) -> PathBuf {
        self.root.join("notes")
    }

    /// Reference documents and PDFs (`library/`).
    pub fn library_dir(&self) -> PathBuf {
        self.root.join("library")
    }

    /// ACID source-of-truth SQLite ledger (`ontology/ledger.sqlite`).
    pub fn ledger_db_path(&self) -> PathBuf {
        self.root.join("ontology").join("ledger.sqlite")
    }

    /// Derived cache folder (`hot_index/`).
    pub fn hot_index_dir(&self) -> PathBuf {
        self.root.join("hot_index")
    }

    /// Zero-copy Arrow Feather v2 bidirectional CSR graph snapshot.
    pub fn graph_csr_arrow_path(&self) -> PathBuf {
        self.hot_index_dir().join("graph_csr.arrow")
    }

    /// Zero-copy Arrow Feather v2 64-byte aligned chunk embeddings snapshot.
    pub fn doc_vectors_arrow_path(&self) -> PathBuf {
        self.hot_index_dir().join("doc_vectors.arrow")
    }

    /// Zero-copy Arrow Feather v2 64-byte aligned concept/entity embeddings snapshot.
    pub fn concept_vectors_arrow_path(&self) -> PathBuf {
        self.hot_index_dir().join("concept_vectors.arrow")
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

/// Bidirectional dense interner mapping 128-bit `ObjectId`s to compact `SymbolId(u32)`s
/// used across Arrow CSR arrays and the in-RAM `OntologyReasoner`.
#[derive(Clone, Debug, Default)]
pub struct SymbolInterner {
    to_sym: HashMap<ObjectId, SymbolId>,
    to_obj: Vec<ObjectId>,
}

impl SymbolInterner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the existing `SymbolId` or assigns the next dense `u32`.
    pub fn intern(&mut self, id: ObjectId) -> SymbolId {
        if let Some(&sym) = self.to_sym.get(&id) {
            return sym;
        }
        let sym = SymbolId(
            u32::try_from(self.to_obj.len()).expect("SymbolInterner exceeded u32::MAX entries"),
        );
        self.to_obj.push(id);
        self.to_sym.insert(id, sym);
        sym
    }

    pub fn get_symbol(&self, id: ObjectId) -> Option<SymbolId> {
        self.to_sym.get(&id).copied()
    }

    pub fn resolve(&self, sym: SymbolId) -> Option<ObjectId> {
        self.to_obj.get(sym.0 as usize).copied()
    }

    pub fn len(&self) -> usize {
        self.to_obj.len()
    }

    pub fn is_empty(&self) -> bool {
        self.to_obj.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tangthu_ontology::meta;
    use tangthu_types::rpc::{
        DisputeClaimRequest, ProposeClaimRequest, ProposeConceptRequest, ProposeRuleSliceRequest,
        ProposeSkillRequest, ResolveDisputeRequest, SaveDatalogRuleRequest, WriteNoteRequest,
    };
    use tangthu_types::{ClaimStatus, ClaimValue, CortexGateStatus, ProvenanceUri, Validity};

    #[test]
    fn symbol_interner_roundtrips_and_deduplicates() {
        let mut interner = SymbolInterner::new();
        let a = ObjectId::new(0x0194_aaaa);
        let b = ObjectId::new(0x0194_bbbb);

        let sa1 = interner.intern(a);
        let sb = interner.intern(b);
        let sa2 = interner.intern(a);

        assert_eq!(sa1, sa2);
        assert_ne!(sa1, sb);
        assert_eq!(interner.len(), 2);
        assert_eq!(interner.resolve(sa1), Some(a));
        assert_eq!(interner.resolve(sb), Some(b));
        assert_eq!(interner.get_symbol(b), Some(sb));
    }

    #[test]
    fn ledger_five_table_invariant_vietnamese_fts_and_universal_forget() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = VaultEngine::open(dir.path()).unwrap();
        engine.ledger().verify_five_table_invariant().unwrap();

        // Insert Vietnamese claims from a specific Haily conversation URI (including `_` and `%`)
        let prov = ProvenanceUri::new("haily://conversation/conv_100%/msg_1");
        let tx = engine
            .ledger()
            .begin_tx("agent:haily", &prov, meta::DOMAIN_GENERAL, None)
            .unwrap();
        let entity_id = engine
            .ledger()
            .upsert_node(
                ObjectId::new_v7(),
                meta::ENTITY,
                meta::DOMAIN_GENERAL,
                Some("dieu-15"),
                tx,
            )
            .unwrap();
        let txt_h = engine
            .ledger()
            .put_text("Điều 15 quy định phạt 5% nếu trễ hạn thanh toán")
            .unwrap();
        engine
            .ledger()
            .assert_claim(
                tx,
                NewClaimInput {
                    claim_id: None,
                    subject_id: entity_id,
                    predicate_id: meta::PROP_GLOSS,
                    value: ClaimValue::TextHash(txt_h),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 9_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )
            .unwrap();

        // Accent-insensitive Vietnamese search (`dieu 15 tre han` matches `Điều 15 ... trễ hạn`)
        let fts = engine.ledger().fts_search("dieu 15 tre han", 10).unwrap();
        assert!(!fts.is_empty());

        // Unrelated conversation must NOT be touched even though prefix has `%` and `_`
        let other_prov = ProvenanceUri::new("haily://conversation/convX100ZZZ/msg_1");
        let tx2 = engine
            .ledger()
            .begin_tx("agent:haily", &other_prov, meta::DOMAIN_GENERAL, None)
            .unwrap();
        let other_ent = engine
            .ledger()
            .upsert_node(
                ObjectId::new_v7(),
                meta::ENTITY,
                meta::DOMAIN_GENERAL,
                Some("keep-me"),
                tx2,
            )
            .unwrap();
        let keep_h = engine.ledger().put_text("Giữ nguyên ghi chú này").unwrap();
        engine
            .ledger()
            .assert_claim(
                tx2,
                NewClaimInput {
                    claim_id: None,
                    subject_id: other_ent,
                    predicate_id: meta::PROP_GLOSS,
                    value: ClaimValue::TextHash(keep_h),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )
            .unwrap();

        let rep = engine
            .forget_source_prefix("haily://conversation/conv_100%", "owner_ui")
            .unwrap();
        assert_eq!(rep.retracted_claim_count, 1);
        assert_eq!(rep.archived_node_count, 1);

        // Idempotent second call
        let rep2 = engine
            .forget_source_prefix("haily://conversation/conv_100%", "owner_ui")
            .unwrap();
        assert_eq!(rep2.retracted_claim_count, 0);

        // Unrelated node survived intact
        assert!(engine
            .ledger()
            .get_node(other_ent)
            .unwrap()
            .unwrap()
            .archived_tx
            .is_none());

        // URI-boundary safety: forgetting `conv-1` must NOT retract `conv-10`
        let p1 = ProvenanceUri::new("haily://conversation/conv-1/msg-1");
        let p10 = ProvenanceUri::new("haily://conversation/conv-10/msg-1");
        let t1 = engine
            .ledger()
            .begin_tx("agent:haily", &p1, meta::DOMAIN_GENERAL, None)
            .unwrap();
        let n1 = engine
            .ledger()
            .upsert_node(
                ObjectId::new_v7(),
                meta::ENTITY,
                meta::DOMAIN_GENERAL,
                Some("c1"),
                t1,
            )
            .unwrap();
        let h1 = engine.ledger().put_text("Tin nhắn conv 1").unwrap();
        engine
            .ledger()
            .assert_claim(
                t1,
                NewClaimInput {
                    claim_id: None,
                    subject_id: n1,
                    predicate_id: meta::PROP_GLOSS,
                    value: ClaimValue::TextHash(h1),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 9_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )
            .unwrap();

        let t10 = engine
            .ledger()
            .begin_tx("agent:haily", &p10, meta::DOMAIN_GENERAL, None)
            .unwrap();
        let n10 = engine
            .ledger()
            .upsert_node(
                ObjectId::new_v7(),
                meta::ENTITY,
                meta::DOMAIN_GENERAL,
                Some("c10"),
                t10,
            )
            .unwrap();
        let h10 = engine.ledger().put_text("Tin nhắn conv 10").unwrap();
        engine
            .ledger()
            .assert_claim(
                t10,
                NewClaimInput {
                    claim_id: None,
                    subject_id: n10,
                    predicate_id: meta::PROP_GLOSS,
                    value: ClaimValue::TextHash(h10),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 9_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )
            .unwrap();

        let rep_b = engine
            .forget_source_prefix("haily://conversation/conv-1", "owner_ui")
            .unwrap();
        assert_eq!(rep_b.retracted_claim_count, 1);
        assert!(engine
            .ledger()
            .get_node(n1)
            .unwrap()
            .unwrap()
            .archived_tx
            .is_some());
        assert!(engine
            .ledger()
            .get_node(n10)
            .unwrap()
            .unwrap()
            .archived_tx
            .is_none());
    }

    #[test]
    fn markdown_wikilinks_arrow_mmap_compaction_and_full_hot_index_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = VaultEngine::open(dir.path()).unwrap();

        // Write note with wikilinks inside prose AND ignored wikilinks inside code fences
        let detail = engine
            .write_note(
                &WriteNoteRequest {
                    id: None,
                    rel_path: "kien-truc.md".to_string(),
                    title: "Kiến trúc Tàng thư".to_string(),
                    domain: "work".to_string(),
                    markdown: "Liên kết tới [[cong-nghe|Công nghệ]] và `[[bo-qua-inline]]`.\n\n```rust\n// [[bo-qua-fence]]\n```\n".to_string(),
                    tags: vec!["rust".to_string()],
                    concepts: vec!["cong-nghe".to_string()],
                },
                "owner_ui",
            )
            .unwrap();
        assert_eq!(detail.title, "Kiến trúc Tàng thư");

        // Propose concept as Draft (quarantined in Inbox) with Cortex gate_status, then approve
        let (concept_id, claim_id) = engine
            .propose_or_upsert_concept(
                &ProposeConceptRequest {
                    slug: "cong-nghe".to_string(),
                    domain: "work".to_string(),
                    label: "Công nghệ".to_string(),
                    gloss: "Năng lực tạo ra và cải tiến sản phẩm".to_string(),
                    not_meaning: Some("Không đồng nghĩa đồ điện tử".to_string()),
                    parent_concept_slug: Some("nang-luc".to_string()),
                    disjoint_slugs: vec!["do-dien-tu".to_string()],
                    required_slot_slugs: vec!["quy-trinh".to_string()],
                    source_uri: Some("agent://cortex/sleep".to_string()),
                    gate_status: Some(CortexGateStatus::CompiledUnreviewed),
                },
                "agent:cortex",
                false,
            )
            .unwrap();
        let inbox = engine.list_inbox().unwrap();
        assert!(inbox.iter().any(|i| i.claim_id == claim_id
            && i.gate_status == Some(CortexGateStatus::CompiledUnreviewed)));

        assert!(engine
            .review_inbox_item(claim_id, true, "owner_ui", Some("Approved"))
            .unwrap());
        assert_eq!(
            engine
                .ledger()
                .get_latest_text_prop(claim_id, meta::PROP_GATE_STATUS)
                .unwrap()
                .as_deref(),
            Some("compiled_verified")
        );

        // Stress-test Windows repeated mmap compaction
        engine.compact_hot_index().unwrap();
        engine.compact_hot_index().unwrap();

        // Verify O(1) reverse CSR backlinks from `cong-nghe` back to `kien-truc.md`
        let nbr = engine.get_neighbors(concept_id, 2, None, None).unwrap();
        assert!(nbr.backlinks.iter().any(|b| b.id == detail.id));

        // Prove Hard Invariant #2: delete `hot_index/*.arrow` and rebuild 100% from Layer 0 + Layer 1
        engine.rebuild_hot_index().unwrap();
        assert!(engine.layout().graph_csr_arrow_path().exists());
        assert!(engine.layout().concept_vectors_arrow_path().exists());

        let hits = engine
            .hybrid_search("nang luc cai tien san pham", None, 5, None)
            .unwrap();
        assert!(!hits.is_empty());
    }

    #[test]
    fn idempotent_sync_dedup_vectors_yaml_concepts_skills_and_cortex_rule_slices() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = VaultEngine::open(dir.path()).unwrap();

        // 1. Write note with frontmatter `concepts:` & verify idempotent SHA-256 sync skip
        let note = engine
            .write_note(
                &WriteNoteRequest {
                    id: None,
                    rel_path: "hop-dong.md".to_string(),
                    title: "Hợp đồng lao động".to_string(),
                    domain: "work".to_string(),
                    markdown: "Nội dung hợp đồng mẫu.".to_string(),
                    tags: vec!["phap-ly".to_string()],
                    concepts: vec!["che-tai".to_string()],
                },
                "owner_ui",
            )
            .unwrap();
        let tx_after_write = engine.ledger().latest_tx_id().unwrap();
        let synced_again = engine.sync_note_file("hop-dong.md", "sync:fs").unwrap();
        assert_eq!(synced_again, note.id);
        assert_eq!(
            engine.ledger().latest_tx_id().unwrap(),
            tx_after_write,
            "identical content SHA-256 must create 0 new transactions"
        );

        // Frontmatter `concepts: ["che-tai"]` must create a CSR graph link
        let che_tai = engine
            .ledger()
            .find_node_by_slug(meta::DOMAIN_WORK, "che-tai")
            .unwrap()
            .expect("frontmatter concept node created");
        engine.compact_hot_index().unwrap();
        let nbr = engine.get_neighbors(che_tai, 1, None, None).unwrap();
        assert!(nbr.backlinks.iter().any(|b| b.id == note.id));

        // 2. Single-click proposal bundle review + bitemporal history + deduplicated vectors
        let (cid, draft_claim) = engine
            .propose_or_upsert_concept(
                &ProposeConceptRequest {
                    slug: "che-tai".to_string(),
                    domain: "work".to_string(),
                    label: "Chế tài".to_string(),
                    gloss: "Biện pháp xử lý khi vi phạm nghĩa vụ".to_string(),
                    not_meaning: Some("Không phải tiền thưởng".to_string()),
                    parent_concept_slug: Some("quy-pham".to_string()),
                    disjoint_slugs: vec!["khen-thuong".to_string()],
                    required_slot_slugs: vec!["muc-phat".to_string()],
                    source_uri: Some("agent://haily/turn-9".to_string()),
                    gate_status: None,
                },
                "agent:haily",
                false,
            )
            .unwrap();
        // Grouped into 1 single Inbox item instead of 7 fragmented claim rows
        let inbox = engine.list_inbox().unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].claim_id, draft_claim);
        // Pure-Draft concept must NOT leak into reviewed list_concepts yet
        assert!(!engine
            .list_concepts(None)
            .unwrap()
            .iter()
            .any(|c| c.id == cid));

        assert!(engine
            .review_inbox_item(draft_claim, true, "owner_ui", None)
            .unwrap());
        assert!(engine.list_inbox().unwrap().is_empty());

        // Supersede with v2 & confirm vector count stays deduplicated + v1 closed with valid_until
        let count_v1 = engine.status("local").unwrap().concept_vectors_count;
        let _ = engine
            .propose_or_upsert_concept(
                &ProposeConceptRequest {
                    slug: "che-tai".to_string(),
                    domain: "work".to_string(),
                    label: "Chế tài".to_string(),
                    gloss: "Biện pháp xử lý pháp lý khi vi phạm hợp đồng".to_string(),
                    not_meaning: Some("Không phải tiền thưởng".to_string()),
                    parent_concept_slug: Some("quy-pham".to_string()),
                    disjoint_slugs: vec!["khen-thuong".to_string()],
                    required_slot_slugs: vec!["muc-phat".to_string()],
                    source_uri: None,
                    gate_status: None,
                },
                "owner_ui",
                true,
            )
            .unwrap();
        let count_v2 = engine.status("local").unwrap().concept_vectors_count;
        assert_eq!(
            count_v2, count_v1,
            "updating an existing concept must deduplicate concept_vectors.arrow"
        );
        let hist = engine.get_concept_history(cid).unwrap();
        assert_eq!(hist.len(), 2);
        assert!(hist[0].validity.valid_until.is_some());
        assert!(hist[1].validity.valid_until.is_none());

        // 3. YAML export -> import into a fresh vault
        let exported = engine.export_concepts_yaml(Some("work")).unwrap();
        assert!(exported.concept_count >= 1);
        let dir2 = tempfile::tempdir().unwrap();
        let mut engine2 = VaultEngine::open(dir2.path()).unwrap();
        let imported = engine2
            .import_concepts_yaml(&exported.yaml, "owner_ui", true)
            .unwrap();
        assert_eq!(imported.upserted_concepts, exported.concept_count);
        assert!(engine2
            .list_concepts(None)
            .unwrap()
            .iter()
            .any(|c| c.slug == "che-tai" && c.parent_concept_slug.as_deref() == Some("quy-pham")));

        // 4. First-class SKILL.md + Cortex Monolithic Rule Slice (`D-30` / `D-37`)
        let (_, skill_claim) = engine
            .propose_or_upsert_skill(
                &ProposeSkillRequest {
                    slug: "review-hop-dong".to_string(),
                    domain: "work".to_string(),
                    name: "Soát xét Hợp đồng".to_string(),
                    description: "Kiểm tra điều khoản phạt chậm thanh toán".to_string(),
                    markdown_body: "# Bước 1\nKiểm tra mức phạt tối đa.".to_string(),
                    source_uri: Some("agent://haily/hermit".to_string()),
                },
                "agent:haily",
                false,
            )
            .unwrap();
        assert!(engine.list_skills(None).unwrap().is_empty());
        assert!(engine
            .review_inbox_item(skill_claim, true, "owner_ui", None)
            .unwrap());
        assert_eq!(engine.list_skills(None).unwrap().len(), 1);

        // `draft_failed_gate` MUST be rejected
        assert!(engine
            .propose_cortex_rule_slice(
                &ProposeRuleSliceRequest {
                    slug: "luat-loi".to_string(),
                    domain: "work".to_string(),
                    label: "Luật trượt kiểm".to_string(),
                    slice_yaml: "rule: invalid".to_string(),
                    support_sets_yaml: None,
                    gate_status: Some(CortexGateStatus::DraftFailedGate),
                    validity: Validity::UNBOUNDED,
                    head_slugs: vec![],
                    input_slugs: vec![],
                    support_unit_ids: vec![],
                    source_uri: None,
                },
                "agent:cortex",
                false,
            )
            .is_err());

        // `compiled_unreviewed` enters `unreviewed_rule_slices`, then review promotes to `verified_rule_slices`
        let (_, rule_claim) = engine
            .propose_cortex_rule_slice(
                &ProposeRuleSliceRequest {
                    slug: "phat-tre-han".to_string(),
                    domain: "work".to_string(),
                    label: "Điều 15 Phạt trễ hạn".to_string(),
                    slice_yaml: "head: phat\nwhen:\n  ge: [ngay_tre, 7]\nvalue: 0.05\n".to_string(),
                    support_sets_yaml: None,
                    gate_status: Some(CortexGateStatus::CompiledUnreviewed),
                    validity: Validity::UNBOUNDED,
                    head_slugs: vec!["phat".to_string()],
                    input_slugs: vec!["ngay-tre".to_string()],
                    support_unit_ids: vec![note.id],
                    source_uri: Some("cortex://sleep/run-1".to_string()),
                },
                "agent:cortex",
                false,
            )
            .unwrap();

        let ctx_before = engine.get_context("hợp đồng", &[], None, 1, None).unwrap();
        assert!(ctx_before.verified_rule_slices.is_empty());
        assert_eq!(ctx_before.unreviewed_rule_slices.len(), 1);

        assert!(engine
            .review_inbox_item(rule_claim, true, "owner_ui", None)
            .unwrap());
        let ctx_after = engine.get_context("hợp đồng", &[], None, 1, None).unwrap();
        assert_eq!(ctx_after.verified_rule_slices.len(), 1);
        assert!(ctx_after.unreviewed_rule_slices.is_empty());

        // 5. Deleting note removes its claims & prunes dead vectors; 5-table invariant still holds
        let removed = engine
            .remove_deleted_note("hop-dong.md", "sync:fs")
            .unwrap();
        assert!(removed.retracted_claim_count > 0);

        // 6. Reified Claim Disputes (`meta:disputes`), Persisted Stage 3 Datalog Rules & `retract_objects`
        let orig_claim = engine
            .propose_claim(
                &ProposeClaimRequest {
                    domain: "work".to_string(),
                    subject_slug: "du-an-x".to_string(),
                    predicate_slug: "gloss".to_string(),
                    object_slug: None,
                    text_value: Some("Ngân sách cũ 100 triệu".to_string()),
                    confidence_bps: 9_000,
                    validity: Validity::UNBOUNDED,
                    source_uri: None,
                    gate_status: None,
                },
                "owner_ui",
                true,
            )
            .unwrap();
        let challenger = engine
            .dispute_claim(
                &DisputeClaimRequest {
                    target_claim_id: orig_claim,
                    domain: "work".to_string(),
                    subject_slug: "du-an-x".to_string(),
                    predicate_slug: "gloss".to_string(),
                    object_slug: None,
                    text_value: Some("Ngân sách mới 150 triệu".to_string()),
                    reason: Some("Cập nhật phụ lục hợp đồng".to_string()),
                    source_uri: None,
                },
                "agent:haily",
            )
            .unwrap();
        let inbox_disputed = engine.list_inbox().unwrap();
        assert!(inbox_disputed
            .iter()
            .any(|i| i.claim_id == challenger && i.is_disputed));
        assert!(engine
            .resolve_dispute(
                &ResolveDisputeRequest {
                    disputing_claim_id: challenger,
                    keep_challenger: true,
                    note: Some("Chấp nhận phụ lục".to_string()),
                },
                "owner_ui",
            )
            .unwrap());
        assert!(engine
            .ledger()
            .get_claim(orig_claim)
            .unwrap()
            .unwrap()
            .retracted_tx
            .is_some());
        assert_eq!(
            engine
                .ledger()
                .get_claim(challenger)
                .unwrap()
                .unwrap()
                .status,
            ClaimStatus::Reviewed
        );

        // Save Stage 3 Datalog rule in ledger and invoke it without re-declaring in query program
        let _ = engine
            .propose_claim(
                &ProposeClaimRequest {
                    domain: "work".to_string(),
                    subject_slug: "node-a".to_string(),
                    predicate_slug: "links_to".to_string(),
                    object_slug: Some("node-b".to_string()),
                    text_value: None,
                    confidence_bps: 10_000,
                    validity: Validity::UNBOUNDED,
                    source_uri: None,
                    gate_status: None,
                },
                "owner_ui",
                true,
            )
            .unwrap();
        engine.compact_hot_index().unwrap();
        let _ = engine
            .save_datalog_rule(
                &SaveDatalogRuleRequest {
                    slug: "stored-reach".to_string(),
                    domain: "work".to_string(),
                    label: "Đường đi lưu trữ".to_string(),
                    program: "stored_reach(X, Y) :- edge(X, :links_to, Y).".to_string(),
                },
                "owner_ui",
            )
            .unwrap();
        assert_eq!(engine.list_datalog_rules(None).unwrap().len(), 1);
        let dl = engine
            .query_datalog("", "stored_reach(X, Y)", None, None)
            .unwrap();
        assert!(!dl.rows.is_empty());

        // Targeted `retract_objects` retracts challenger claim cleanly
        let retract_rep = engine.retract_objects(&[challenger], "owner_ui").unwrap();
        assert_eq!(retract_rep.retracted_claim_count, 1);
        assert!(engine
            .ledger()
            .get_claim(challenger)
            .unwrap()
            .unwrap()
            .retracted_tx
            .is_some());

        engine.ledger().verify_five_table_invariant().unwrap();
    }
}
