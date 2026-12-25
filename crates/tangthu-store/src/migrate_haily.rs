//! Phase 06: Non-destructive one-time migration from `haily.db` (`SQLITE_OPEN_READ_ONLY`).
//!
//! Migrates general knowledge (`kms_domains`, `kms_concepts` + `kms_concept_terms`,
//! `kms_entities` + `kms_entity_edges`, `kms_facts`, `kms_pages` -> `notes/*.md`, `kms_skills`,
//! and `kms_chunks`) into Tàng thư's 5-table ledger and directly copies precomputed 768-dim
//! `multilingual-e5-base` embeddings into `hot_index/concept_vectors.arrow` & `doc_vectors.arrow`
//! with zero embedding recomputation.

use crate::arrow_vectors::{VectorRow, EMBEDDING_DIM};
use crate::engine::VaultEngine;
use crate::error::StoreError;
use crate::ledger::NewClaimInput;
use crate::vault_sync::{render_markdown_note, write_note_atomic, NoteFrontmatter};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use tangthu_ontology::meta;
use tangthu_types::{slugify, ClaimStatus, ClaimValue, ObjectId, ProvenanceUri, Validity};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationReport {
    pub dry_run: bool,
    pub source_domains: usize,
    pub migrated_domains: usize,
    pub source_concepts: usize,
    pub migrated_concepts: usize,
    pub source_facts: usize,
    pub migrated_facts: usize,
    pub source_entities: usize,
    pub migrated_entities: usize,
    pub source_edges: usize,
    pub migrated_edges: usize,
    pub source_pages: usize,
    pub migrated_pages: usize,
    pub source_skills: usize,
    pub migrated_skills: usize,
    pub source_chunks: usize,
    pub migrated_chunks: usize,
    pub copied_concept_vectors: usize,
    pub copied_doc_vectors: usize,
}

/// Runs a non-destructive migration from `haily_db_path` (opened strictly `SQLITE_OPEN_READ_ONLY`)
/// into `engine`.
pub fn migrate_from_haily(
    haily_db_path: &Path,
    engine: &mut VaultEngine,
    dry_run: bool,
) -> Result<MigrationReport, StoreError> {
    let src = Connection::open_with_flags(
        haily_db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;

    let tables = list_tables(&src)?;
    let mut report = MigrationReport {
        dry_run,
        ..Default::default()
    };

    // Map Haily domain keys/ids -> Tangthu ObjectId
    let mut domain_map: HashMap<String, ObjectId> = HashMap::new();
    for (slug, id) in [
        ("core", meta::DOMAIN_CORE),
        ("general", meta::DOMAIN_GENERAL),
        ("personal", meta::DOMAIN_PERSONAL),
        ("work", meta::DOMAIN_WORK),
        ("health", meta::DOMAIN_HEALTH),
    ] {
        domain_map.insert(slug.to_string(), id);
    }

    // 1. Migrate `kms_domains` (supports both 0097 `key/label/parent_key` and 0002 `id/name`)
    if tables.contains("kms_domains") {
        let cols = table_columns(&src, "kms_domains")?;
        if cols.contains("key") {
            let mut stmt = src.prepare(
                "SELECT key, label, description, parent_key FROM kms_domains
                 WHERE deleted_at IS NULL ORDER BY length(key) ASC, key ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })?;
            for r in rows {
                let (key, label, desc, parent_key) = r?;
                report.source_domains += 1;
                if dry_run {
                    continue;
                }
                let dom_id = engine.upsert_domain(
                    &key,
                    &label,
                    desc.as_deref().unwrap_or(""),
                    parent_key.as_deref(),
                    "migration:haily",
                    &ProvenanceUri::new(format!("haily://domain/{key}")),
                )?;
                domain_map.insert(key, dom_id);
                report.migrated_domains += 1;
            }
        } else if cols.contains("name") {
            let mut stmt = src.prepare(
                "SELECT id, name, description FROM kms_domains WHERE deleted_at IS NULL",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?;
            for r in rows {
                let (id_str, name, desc) = r?;
                report.source_domains += 1;
                if dry_run {
                    continue;
                }
                let slug = slugify(&name);
                let dom_id = engine.upsert_domain(
                    &slug,
                    &name,
                    desc.as_deref().unwrap_or(""),
                    None,
                    "migration:haily",
                    &ProvenanceUri::new(format!("haily://domain/{id_str}")),
                )?;
                domain_map.insert(id_str, dom_id);
                domain_map.insert(slug, dom_id);
                report.migrated_domains += 1;
            }
        }
    }

    // 2. Migrate `kms_concepts` + `kms_concept_terms` (preserving bitemporal versions)
    let mut concept_map: HashMap<String, ObjectId> = HashMap::new();
    if tables.contains("kms_concepts") {
        let mut stmt = src.prepare(
            "SELECT row_id, concept_id, domain_key, version, valid_from, valid_until,
                    label, gloss, not_meaning, boundary_criteria, examples,
                    contrast_pairs, required_slots, status, source_refs
             FROM kms_concepts WHERE deleted_at IS NULL ORDER BY concept_id ASC, version ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, Option<String>>(10)?,
                r.get::<_, Option<String>>(11)?,
                r.get::<_, Option<String>>(12)?,
                r.get::<_, String>(13)?,
                r.get::<_, String>(14)?,
            ))
        })?;
        for r in rows {
            let (
                row_id,
                concept_id,
                domain_key,
                version,
                valid_from,
                valid_until,
                label,
                gloss,
                not_meaning,
                boundary_criteria,
                examples,
                contrast_pairs,
                required_slots,
                status_str,
                source_refs,
            ) = r?;
            report.source_concepts += 1;
            if dry_run {
                continue;
            }

            let dom_id = *domain_map.get(&domain_key).unwrap_or(&meta::DOMAIN_GENERAL);
            let prov = extract_primary_provenance(&source_refs)
                .unwrap_or_else(|| ProvenanceUri::new(format!("haily://concept/{concept_id}/v{version}/{row_id}")));
            let tx_id = engine.ledger().begin_tx(
                "migration:haily",
                &prov,
                dom_id,
                Some(&format!("Migrate concept {concept_id} v{version}")),
            )?;
            let slug = slugify(&concept_id);
            let node_id = engine.ledger().upsert_node(
                ObjectId::new_v7(),
                meta::CONCEPT,
                dom_id,
                Some(&slug),
                tx_id,
            )?;
            concept_map.insert(concept_id.clone(), node_id);
            concept_map.insert(slug.clone(), node_id);

            let validity = Validity {
                valid_from: valid_from.as_deref().and_then(parse_iso_to_utc_ms),
                valid_until: valid_until.as_deref().and_then(parse_iso_to_utc_ms),
            };
            let status = match status_str.as_str() {
                "reviewed" => ClaimStatus::Reviewed,
                "retired" => ClaimStatus::Retracted,
                _ => ClaimStatus::Draft,
            };

            let assert_text = |engine: &VaultEngine, pred: ObjectId, text: &str| -> Result<(), StoreError> {
                let h = engine.ledger().put_text(text)?;
                engine.ledger().assert_claim(
                    tx_id,
                    NewClaimInput {
                        claim_id: None,
                        subject_id: node_id,
                        predicate_id: pred,
                        value: ClaimValue::TextHash(h),
                        validity,
                        confidence_bps: 10_000,
                        status,
                        roles: Vec::new(),
                    },
                )?;
                Ok(())
            };

            assert_text(engine, meta::PROP_LABEL, &label)?;
            assert_text(engine, meta::PROP_GLOSS, &gloss)?;
            if let Some(nm) = not_meaning.as_deref().filter(|s| !s.trim().is_empty()) {
                assert_text(engine, meta::PROP_NOT_MEANING, nm)?;
            }
            if let Some(bc) = boundary_criteria.as_deref().filter(|s| !s.trim().is_empty()) {
                assert_text(engine, meta::PROP_BOUNDARY_CRITERIA, bc)?;
            }
            if let Some(ex) = examples.as_deref().filter(|s| !s.trim().is_empty()) {
                assert_text(engine, meta::PROP_EXAMPLES, ex)?;
            }
            engine.ledger().assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: node_id,
                    predicate_id: meta::PROP_CONCEPT_VERSION,
                    value: ClaimValue::Int(version),
                    validity,
                    confidence_bps: 10_000,
                    status,
                    roles: Vec::new(),
                },
            )?;

            // Convert `contrast_pairs` -> `DISJOINT_WITH` ref claims
            for other in parse_string_list_or_csv(contrast_pairs.as_deref()) {
                let other_slug = slugify(&other);
                let other_id = engine.ledger().upsert_node(
                    ObjectId::new_v7(),
                    meta::CONCEPT,
                    dom_id,
                    Some(&other_slug),
                    tx_id,
                )?;
                engine.ledger().assert_claim(
                    tx_id,
                    NewClaimInput {
                        claim_id: None,
                        subject_id: node_id,
                        predicate_id: meta::DISJOINT_WITH,
                        value: ClaimValue::Ref(other_id),
                        validity,
                        confidence_bps: 10_000,
                        status,
                        roles: Vec::new(),
                    },
                )?;
            }

            // Convert `required_slots` -> `REQUIRED_SLOT` ref claims
            for slot_name in parse_string_list_or_csv(required_slots.as_deref()) {
                let slot_slug = slugify(&slot_name);
                let slot_id = engine.ledger().upsert_node(
                    ObjectId::new_v7(),
                    meta::SLOT,
                    dom_id,
                    Some(&slot_slug),
                    tx_id,
                )?;
                let lbl_h = engine.ledger().put_text(&slot_name)?;
                engine.ledger().assert_claim(
                    tx_id,
                    NewClaimInput {
                        claim_id: None,
                        subject_id: slot_id,
                        predicate_id: meta::PROP_LABEL,
                        value: ClaimValue::TextHash(lbl_h),
                        validity: Validity::UNBOUNDED,
                        confidence_bps: 10_000,
                        status: ClaimStatus::Reviewed,
                        roles: Vec::new(),
                    },
                )?;
                engine.ledger().assert_claim(
                    tx_id,
                    NewClaimInput {
                        claim_id: None,
                        subject_id: node_id,
                        predicate_id: meta::REQUIRED_SLOT,
                        value: ClaimValue::Ref(slot_id),
                        validity,
                        confidence_bps: 10_000,
                        status,
                        roles: Vec::new(),
                    },
                )?;
            }

            report.migrated_concepts += 1;
        }
    }

    if tables.contains("kms_concept_terms") && !dry_run {
        let mut stmt = src.prepare(
            "SELECT concept_id, term FROM kms_concept_terms WHERE deleted_at IS NULL",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for r in rows {
            let (cid, term) = r?;
            if let Some(&node_id) = concept_map.get(&cid).or_else(|| concept_map.get(&slugify(&cid))) {
                let tx_id = engine.ledger().begin_tx(
                    "migration:haily",
                    &ProvenanceUri::new(format!("haily://concept/{cid}/term")),
                    meta::DOMAIN_GENERAL,
                    None,
                )?;
                let h = engine.ledger().put_text(&term)?;
                engine.ledger().assert_claim(
                    tx_id,
                    NewClaimInput {
                        claim_id: None,
                        subject_id: node_id,
                        predicate_id: meta::PROP_TERM,
                        value: ClaimValue::TextHash(h),
                        validity: Validity::UNBOUNDED,
                        confidence_bps: 10_000,
                        status: ClaimStatus::Reviewed,
                        roles: Vec::new(),
                    },
                )?;
            }
        }
    }

    // 3. Migrate `kms_entities` & `kms_entity_edges`
    let mut entity_map: HashMap<String, ObjectId> = HashMap::new();
    if tables.contains("kms_entities") {
        let mut stmt = src.prepare(
            "SELECT id, name, name_key FROM kms_entities WHERE deleted_at IS NULL",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for r in rows {
            let (id_str, name, name_key) = r?;
            report.source_entities += 1;
            if dry_run {
                continue;
            }
            let tx_id = engine.ledger().begin_tx(
                "migration:haily",
                &ProvenanceUri::new(format!("haily://entity/{id_str}")),
                meta::DOMAIN_GENERAL,
                None,
            )?;
            let slug = slugify(&name_key);
            let oid = engine.ledger().upsert_node(
                ObjectId::new_v7(),
                meta::ENTITY,
                meta::DOMAIN_GENERAL,
                Some(&slug),
                tx_id,
            )?;
            let lbl_h = engine.ledger().put_text(&name)?;
            engine.ledger().assert_claim(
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
            entity_map.insert(id_str, oid);
            report.migrated_entities += 1;
        }
    }

    if tables.contains("kms_entity_edges") {
        let mut stmt = src.prepare(
            "SELECT id, from_id, to_id, predicate_key, valid_from, valid_until, source_refs, status
             FROM kms_entity_edges WHERE status != 'invalid'",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?;
        for r in rows {
            let (edge_id, from_id, to_id, pred_key, vf, vu, source_refs, _status) = r?;
            report.source_edges += 1;
            if dry_run {
                continue;
            }
            let (Some(&src_oid), Some(&dst_oid)) =
                (entity_map.get(&from_id), entity_map.get(&to_id))
            else {
                continue;
            };
            let prov = extract_primary_provenance(&source_refs)
                .unwrap_or_else(|| ProvenanceUri::new(format!("haily://edge/{edge_id}")));
            let tx_id = engine.ledger().begin_tx(
                "migration:haily",
                &prov,
                meta::DOMAIN_GENERAL,
                None,
            )?;
            let pred_slug = slugify(&pred_key);
            let pred_oid = engine.ledger().upsert_node(
                ObjectId::new_v7(),
                meta::PREDICATE,
                meta::DOMAIN_GENERAL,
                Some(&pred_slug),
                tx_id,
            )?;
            engine.ledger().assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: src_oid,
                    predicate_id: pred_oid,
                    value: ClaimValue::Ref(dst_oid),
                    validity: Validity {
                        valid_from: vf.as_deref().and_then(parse_iso_to_utc_ms),
                        valid_until: vu.as_deref().and_then(parse_iso_to_utc_ms),
                    },
                    confidence_bps: 9_500,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;
            report.migrated_edges += 1;
        }
    }

    // 4. Migrate `kms_facts` + direct 768-dim `e5-base` embedding copy (0 recomputation!)
    let mut precomputed_concept_vecs: Vec<(ObjectId, ObjectId, [f32; EMBEDDING_DIM])> = Vec::new();
    let mut fact_conv_map: HashMap<String, String> = HashMap::new();
    if tables.contains("kms_fact_sources") && tables.contains("kms_source_states") {
        if let Ok(mut stmt) = src.prepare(
            "SELECT fs.fact_id, ss.conversation_id
             FROM kms_fact_sources fs
             JOIN kms_source_states ss ON ss.source_id = fs.source_id
             WHERE ss.conversation_id IS NOT NULL",
        ) {
            if let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            {
                for (fid, cid) in rows.flatten() {
                    fact_conv_map.entry(fid).or_insert(cid);
                }
            }
        }
    }

    if tables.contains("kms_facts") {
        let fact_cols = table_columns(&src, "kms_facts")?;
        let vf_col = if fact_cols.contains("valid_from") {
            "valid_from"
        } else {
            "NULL"
        };
        let vu_col = if fact_cols.contains("valid_until") {
            "valid_until"
        } else {
            "NULL"
        };
        let st_col = if fact_cols.contains("status") {
            "status"
        } else {
            "'active'"
        };
        let sql = format!(
            "SELECT id, domain_id, subject, predicate, object, confidence, source, source_ref, embedding,
                    {vf_col}, {vu_col}, {st_col}
             FROM kms_facts WHERE deleted_at IS NULL AND archived_at IS NULL"
        );
        let mut stmt = src.prepare(&sql)?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, f64>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<Vec<u8>>>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, Option<String>>(10)?,
                r.get::<_, Option<String>>(11)?,
            ))
        })?;
        for r in rows {
            let (
                fact_id,
                dom_key,
                subj,
                pred,
                obj,
                conf,
                source,
                source_ref,
                emb_blob,
                vf,
                vu,
                st_str,
            ) = r?;
            report.source_facts += 1;
            if dry_run {
                if emb_blob.as_deref().and_then(decode_f32_le_768).is_some() {
                    report.copied_concept_vectors += 1;
                }
                continue;
            }
            let dom_id = *domain_map
                .get(&dom_key)
                .or_else(|| domain_map.get(&slugify(&dom_key)))
                .unwrap_or(&meta::DOMAIN_GENERAL);
            let prov = if source_ref
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
            {
                if let Some(conv_id) = fact_conv_map.get(&fact_id) {
                    ProvenanceUri::new(format!("haily://conversation/{conv_id}/fact/{fact_id}"))
                } else {
                    build_fact_provenance(&source, None, &fact_id)
                }
            } else {
                build_fact_provenance(&source, source_ref.as_deref(), &fact_id)
            };
            let tx_id = engine.ledger().begin_tx(
                "migration:haily",
                &prov,
                dom_id,
                Some(&format!("Migrate fact {fact_id}")),
            )?;
            let subj_slug = slugify(&subj);
            let subj_id = engine.ledger().upsert_node(
                ObjectId::new_v7(),
                meta::ENTITY,
                dom_id,
                Some(&subj_slug),
                tx_id,
            )?;
            let subj_lbl = engine.ledger().put_text(&subj)?;
            engine.ledger().assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: subj_id,
                    predicate_id: meta::PROP_LABEL,
                    value: ClaimValue::TextHash(subj_lbl),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;

            let pred_slug = slugify(&pred);
            let pred_id = engine.ledger().upsert_node(
                ObjectId::new_v7(),
                meta::PREDICATE,
                dom_id,
                Some(&pred_slug),
                tx_id,
            )?;
            let obj_hash = engine.ledger().put_text(&obj)?;
            let conf_bps = (conf.clamp(0.0, 1.0) * 10_000.0).round() as u16;
            let validity = Validity {
                valid_from: vf.as_deref().and_then(parse_iso_to_utc_ms),
                valid_until: vu.as_deref().and_then(parse_iso_to_utc_ms),
            };
            let status = if st_str.as_deref() == Some("disputed") {
                ClaimStatus::Draft
            } else {
                ClaimStatus::Reviewed
            };
            let claim_id = engine.ledger().assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: subj_id,
                    predicate_id: pred_id,
                    value: ClaimValue::TextHash(obj_hash),
                    validity,
                    confidence_bps: conf_bps,
                    status,
                    roles: Vec::new(),
                },
            )?;

            if let Some(blob) = emb_blob.as_deref() {
                if let Some(vec768) = decode_f32_le_768(blob) {
                    precomputed_concept_vecs.push((claim_id, dom_id, vec768));
                }
            }
            report.migrated_facts += 1;
        }
    }

    // 5. Migrate `kms_pages` -> real `.md` files in `notes/`
    let mut page_id_map: HashMap<String, ObjectId> = HashMap::new();
    if tables.contains("kms_pages") {
        let mut stmt = src.prepare(
            "SELECT id, title, content FROM kms_pages
             WHERE deleted_at IS NULL AND status = 'active'",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        let mut used_paths = HashSet::new();
        for r in rows {
            let (page_id, title, content) = r?;
            report.source_pages += 1;
            if dry_run {
                continue;
            }
            let base_slug = slugify(&title);
            let mut rel_path = format!("{base_slug}.md");
            let mut suffix = 2usize;
            while !used_paths.insert(rel_path.clone()) {
                rel_path = format!("{base_slug}-{suffix}.md");
                suffix += 1;
            }
            let note_oid = ObjectId::new_v7();
            let fm = NoteFrontmatter {
                id: Some(note_oid),
                title: Some(title.clone()),
                domain: Some("general".to_string()),
                tags: vec!["migrated-from-haily".to_string()],
                concepts: Vec::new(),
            };
            let full_md = render_markdown_note(&fm, &content)?;
            let target_path = engine.layout().notes_dir().join(&rel_path);
            write_note_atomic(&target_path, &full_md)?;
            let synced_id = engine.sync_note_file(&rel_path, "migration:haily")?;
            page_id_map.insert(page_id, synced_id);
            report.migrated_pages += 1;
        }
    }

    // 6. Migrate `kms_skills` (when present)
    if tables.contains("kms_skills") {
        let cols = table_columns(&src, "kms_skills")?;
        if cols.contains("id") && cols.contains("name") {
            let body_col = if cols.contains("body") {
                "body"
            } else if cols.contains("content") {
                "content"
            } else {
                "''"
            };
            let sql = format!(
                "SELECT id, name, {body_col} FROM kms_skills WHERE deleted_at IS NULL"
            );
            if let Ok(mut stmt) = src.prepare(&sql) {
                if let Ok(rows) = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                }) {
                    for r in rows.flatten() {
                        let (skill_id, name, body) = r;
                        report.source_skills += 1;
                        if dry_run {
                            continue;
                        }
                        let tx_id = engine.ledger().begin_tx(
                            "migration:haily",
                            &ProvenanceUri::new(format!("haily://skill/{skill_id}")),
                            meta::DOMAIN_GENERAL,
                            None,
                        )?;
                        let slug = slugify(&name);
                        let oid = engine.ledger().upsert_node(
                            ObjectId::new_v7(),
                            meta::SKILL,
                            meta::DOMAIN_GENERAL,
                            Some(&slug),
                            tx_id,
                        )?;
                        let lbl_h = engine.ledger().put_text(&name)?;
                        engine.ledger().assert_claim(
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
                        if let Some(b) = body.filter(|s| !s.is_empty()) {
                            let bh = engine.ledger().put_text(&b)?;
                            engine.ledger().assert_claim(
                                tx_id,
                                NewClaimInput {
                                    claim_id: None,
                                    subject_id: oid,
                                    predicate_id: meta::PROP_SKILL_BODY,
                                    value: ClaimValue::TextHash(bh),
                                    validity: Validity::UNBOUNDED,
                                    confidence_bps: 10_000,
                                    status: ClaimStatus::Reviewed,
                                    roles: Vec::new(),
                                },
                            )?;
                        }
                        report.migrated_skills += 1;
                    }
                }
            }
        }
    }

    // 6b. Migrate `kms_corpus_docs` (Library docs) so library chunks preserve their parent document node
    let mut doc_id_map: HashMap<String, ObjectId> = HashMap::new();
    if tables.contains("kms_corpus_docs") && !dry_run {
        if let Ok(mut stmt) = src.prepare(
            "SELECT id, title, rel_path, kind FROM kms_corpus_docs WHERE corpus_key = 'library'",
        ) {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            }) {
                for (doc_id_str, title, rel_path, kind) in rows.flatten() {
                    let tx_id = engine.ledger().begin_tx(
                        "migration:haily",
                        &ProvenanceUri::new(format!("haily://library/{doc_id_str}")),
                        meta::DOMAIN_GENERAL,
                        None,
                    )?;
                    let slug = format!("lib-{}", slugify(&rel_path));
                    let doc_oid = engine.ledger().upsert_node(
                        ObjectId::new_v7(),
                        meta::DOCUMENT,
                        meta::DOMAIN_GENERAL,
                        Some(&slug),
                        tx_id,
                    )?;
                    let title_h = engine.ledger().put_text(&title)?;
                    let path_h = engine.ledger().put_text(&format!("library/{rel_path}"))?;
                    let mime_h = engine.ledger().put_text(&kind)?;
                    for (pred, h) in [
                        (meta::PROP_LABEL, title_h),
                        (meta::PROP_FILE_PATH, path_h),
                        (meta::PROP_MIME_KIND, mime_h),
                    ] {
                        engine.ledger().assert_claim(
                            tx_id,
                            NewClaimInput {
                                claim_id: None,
                                subject_id: doc_oid,
                                predicate_id: pred,
                                value: ClaimValue::TextHash(h),
                                validity: Validity::UNBOUNDED,
                                confidence_bps: 10_000,
                                status: ClaimStatus::Reviewed,
                                roles: Vec::new(),
                            },
                        )?;
                    }
                    doc_id_map.insert(doc_id_str, doc_oid);
                }
            }
        }
    }

    // 7. Migrate `kms_chunks` + direct 768-dim `e5-base` embedding copy (0 recomputation!)
    let mut precomputed_doc_vecs: Vec<(ObjectId, ObjectId, ObjectId, [f32; EMBEDDING_DIM])> =
        Vec::new();
    if tables.contains("kms_chunks") {
        let mut stmt = src.prepare(
            "SELECT id, owner_id, ord, breadcrumb, text, embedding FROM kms_chunks ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<Vec<u8>>>(5)?,
            ))
        })?;
        for r in rows {
            let (chunk_row_id, owner_id_str, ord, breadcrumb, text, emb_blob) = r?;
            report.source_chunks += 1;
            if dry_run {
                if emb_blob.as_deref().and_then(decode_f32_le_768).is_some() {
                    report.copied_doc_vectors += 1;
                }
                continue;
            }
            let owner_oid = page_id_map
                .get(&owner_id_str)
                .or_else(|| doc_id_map.get(&owner_id_str))
                .copied()
                .unwrap_or(meta::DOMAIN_GENERAL);
            let tx_id = engine.ledger().begin_tx(
                "migration:haily",
                &ProvenanceUri::new(format!("haily://chunk/{chunk_row_id}")),
                meta::DOMAIN_GENERAL,
                None,
            )?;
            let chunk_oid = engine.ledger().upsert_node(
                ObjectId::new_v7(),
                meta::CHUNK,
                meta::DOMAIN_GENERAL,
                Some(&format!("haily-chunk-{chunk_row_id}")),
                tx_id,
            )?;
            let combined = format!("{breadcrumb}\n{text}");
            let h = engine.ledger().put_text(&combined)?;
            engine.ledger().assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: chunk_oid,
                    predicate_id: meta::PROP_GLOSS,
                    value: ClaimValue::TextHash(h),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;
            engine.ledger().assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: chunk_oid,
                    predicate_id: meta::PROP_CHUNK_OWNER,
                    value: ClaimValue::Ref(owner_oid),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;
            engine.ledger().assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: chunk_oid,
                    predicate_id: meta::PROP_CHUNK_ORD,
                    value: ClaimValue::Int(ord),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;
            if let Some(blob) = emb_blob.as_deref() {
                if let Some(vec768) = decode_f32_le_768(blob) {
                    precomputed_doc_vecs.push((chunk_oid, owner_oid, meta::DOMAIN_GENERAL, vec768));
                }
            }
            report.migrated_chunks += 1;
        }
    }

    if !dry_run {
        // First compact CSR so every migrated node & claim has a stable SymbolId
        engine.compact_hot_index()?;

        // Inject copied 768-dim embeddings directly into Arrow Feather v2 without recomputing ONNX!
        let mut concept_rows = Vec::with_capacity(precomputed_concept_vecs.len());
        for (item_id, dom_id, embedding) in precomputed_concept_vecs {
            let owner_sym = engine.symbol_of(item_id).unwrap_or_default();
            let domain_sym = engine.symbol_of(dom_id).unwrap_or_default();
            concept_rows.push(VectorRow {
                item_id,
                owner_sym,
                domain_sym,
                embedding,
            });
        }
        report.copied_concept_vectors = concept_rows.len();
        if !concept_rows.is_empty() {
            engine.append_concept_vectors(concept_rows)?;
        }

        let mut doc_rows = Vec::with_capacity(precomputed_doc_vecs.len());
        for (chunk_id, owner_id, dom_id, embedding) in precomputed_doc_vecs {
            let owner_sym = engine.symbol_of(owner_id).unwrap_or_default();
            let domain_sym = engine.symbol_of(dom_id).unwrap_or_default();
            doc_rows.push(VectorRow {
                item_id: chunk_id,
                owner_sym,
                domain_sym,
                embedding,
            });
        }
        report.copied_doc_vectors = doc_rows.len();
        if !doc_rows.is_empty() {
            engine.append_doc_vectors(doc_rows)?;
        }
    }

    Ok(report)
}

fn list_tables(conn: &Connection) -> Result<HashSet<String>, StoreError> {
    let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut out = HashSet::new();
    for r in rows {
        out.insert(r?);
    }
    Ok(out)
}

fn table_columns(conn: &Connection, table: &str) -> Result<HashSet<String>, StoreError> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    let mut out = HashSet::new();
    for r in rows {
        out.insert(r?);
    }
    Ok(out)
}

fn decode_f32_le_768(blob: &[u8]) -> Option<[f32; EMBEDDING_DIM]> {
    if blob.len() != EMBEDDING_DIM * 4 {
        return None;
    }
    let mut out = [0.0f32; EMBEDDING_DIM];
    let (chunks, _) = blob.as_chunks::<4>();
    for (dst, &chunk) in out.iter_mut().zip(chunks.iter()) {
        *dst = f32::from_le_bytes(chunk);
    }
    Some(out)
}

fn build_fact_provenance(source: &str, source_ref: Option<&str>, fact_id: &str) -> ProvenanceUri {
    if let Some(sr) = source_ref.map(str::trim).filter(|s| !s.is_empty()) {
        if sr.starts_with("haily://") || sr.starts_with("file://") {
            return ProvenanceUri::new(sr.to_string());
        }
        if source == "conversation" || source == "chat" {
            return ProvenanceUri::new(format!("haily://conversation/{sr}"));
        }
        return ProvenanceUri::new(format!("haily://{source}/{sr}"));
    }
    ProvenanceUri::new(format!("haily://fact/{fact_id}"))
}

fn extract_primary_provenance(source_refs_json: &str) -> Option<ProvenanceUri> {
    let val: serde_json::Value = serde_json::from_str(source_refs_json).ok()?;
    let arr = val.as_array()?;
    let first = arr.first()?;
    if let Some(s) = first.as_str() {
        return Some(ProvenanceUri::new(s.to_string()));
    }
    if let Some(obj) = first.as_object() {
        if let Some(cid) = obj.get("conversation_id").and_then(|v| v.as_str()) {
            return Some(ProvenanceUri::new(format!("haily://conversation/{cid}")));
        }
        if let Some(sr) = obj.get("source_ref").and_then(|v| v.as_str()) {
            return Some(ProvenanceUri::new(format!("haily://source/{sr}")));
        }
    }
    None
}

fn parse_string_list_or_csv(raw: Option<&str>) -> Vec<String> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    if s.starts_with('[') {
        if let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(s) {
            return arr
                .into_iter()
                .filter_map(|v| match v {
                    serde_json::Value::String(st) => Some(st),
                    serde_json::Value::Object(map) => map
                        .get("term")
                        .or_else(|| map.get("name"))
                        .or_else(|| map.get("other"))
                        .and_then(|x| x.as_str())
                        .map(ToString::to_string),
                    _ => None,
                })
                .filter(|x| !x.trim().is_empty())
                .collect();
        }
    }
    s.split([',', ';'])
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// Parses ISO-8601 / RFC3339 date or timestamp (`YYYY-MM-DD` or `YYYY-MM-DDTHH:MM:SSZ`) into UTC ms.
pub fn parse_iso_to_utc_ms(s: &str) -> Option<i64> {
    let trimmed = s.trim();
    if let Ok(ms) = trimmed.parse::<i64>() {
        return Some(ms);
    }
    let date_part = trimmed.get(..10)?;
    let mut parts = date_part.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Howard Hinnant's civil-from-days inverse algorithm (exact proleptic Gregorian days since 1970-01-01)
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;

    let mut secs = days * 86_400;
    if let Some(time_part) = trimmed.get(11..19) {
        let mut tp = time_part.split(':');
        if let (Some(h), Some(mi), Some(se)) = (
            tp.next().and_then(|x| x.parse::<i64>().ok()),
            tp.next().and_then(|x| x.parse::<i64>().ok()),
            tp.next().and_then(|x| x.parse::<i64>().ok()),
        ) {
            secs += h * 3600 + mi * 60 + se;
        }
    }
    Some(secs * 1000)
}
