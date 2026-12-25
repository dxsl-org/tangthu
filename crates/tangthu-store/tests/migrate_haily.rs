//! Integration test for Phase 06: Non-destructive `migrate_from_haily` over a faithful
//! `haily.db` SQLite fixture (`0002`, `0058`, `0061`, `0097`, `0098`).

use rusqlite::Connection;
use tangthu_store::{migrate_from_haily, VaultEngine, EMBEDDING_DIM};
use tangthu_types::sha256_bytes;

fn create_haily_fixture(path: &std::path::Path) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        r#"
        CREATE TABLE kms_domains (
            key         TEXT PRIMARY KEY,
            label       TEXT NOT NULL,
            description TEXT,
            parent_key  TEXT,
            origin      TEXT NOT NULL,
            created_at  TEXT NOT NULL,
            updated_at  TEXT NOT NULL,
            deleted_at  TEXT
        );
        CREATE TABLE kms_concepts (
            row_id            TEXT PRIMARY KEY,
            concept_id        TEXT NOT NULL,
            domain_key        TEXT NOT NULL,
            version           INTEGER NOT NULL,
            valid_from        TEXT,
            valid_until       TEXT,
            label             TEXT NOT NULL,
            gloss             TEXT NOT NULL,
            not_meaning       TEXT,
            examples          TEXT,
            intension         TEXT,
            boundary_criteria TEXT,
            contrast_pairs    TEXT,
            required_slots    TEXT,
            probe             TEXT,
            flags             TEXT,
            extension         TEXT,
            status            TEXT NOT NULL,
            origin            TEXT NOT NULL,
            source_refs       TEXT NOT NULL DEFAULT '[]',
            restrictions_json TEXT NOT NULL DEFAULT '{}',
            created_at        TEXT NOT NULL,
            updated_at        TEXT NOT NULL,
            deleted_at        TEXT
        );
        CREATE TABLE kms_concept_terms (
            id             TEXT PRIMARY KEY,
            concept_id     TEXT NOT NULL,
            term           TEXT NOT NULL,
            term_key       TEXT NOT NULL,
            exact_form     TEXT NOT NULL,
            exact_required INTEGER NOT NULL DEFAULT 0,
            lang           TEXT NOT NULL,
            created_at     TEXT NOT NULL,
            deleted_at     TEXT
        );
        CREATE TABLE kms_entities (
            id         TEXT PRIMARY KEY,
            name       TEXT NOT NULL,
            name_key   TEXT NOT NULL,
            salience   TEXT NOT NULL DEFAULT 'user',
            ref_count  INTEGER NOT NULL DEFAULT 1,
            pinned     INTEGER NOT NULL DEFAULT 0,
            revision   INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            deleted_at TEXT
        );
        CREATE TABLE kms_entity_edges (
            id               TEXT PRIMARY KEY,
            from_id          TEXT NOT NULL,
            to_id            TEXT NOT NULL,
            predicate_key    TEXT NOT NULL,
            fact_id          TEXT NOT NULL UNIQUE,
            fact_fingerprint TEXT NOT NULL,
            valid_from       TEXT,
            valid_until      TEXT,
            source_refs      TEXT NOT NULL DEFAULT '[]',
            status           TEXT NOT NULL DEFAULT 'eligible',
            created_at       TEXT NOT NULL,
            updated_at       TEXT NOT NULL
        );
        CREATE TABLE kms_facts (
            id          TEXT PRIMARY KEY,
            domain_id   TEXT NOT NULL,
            subject     TEXT NOT NULL,
            predicate   TEXT NOT NULL,
            object      TEXT NOT NULL,
            confidence  REAL NOT NULL DEFAULT 1.0,
            source      TEXT NOT NULL,
            source_ref  TEXT,
            embedding   BLOB,
            created_at  TEXT NOT NULL,
            updated_at  TEXT NOT NULL,
            deleted_at  TEXT,
            archived_at TEXT
        );
        CREATE TABLE kms_pages (
            id         TEXT PRIMARY KEY,
            title      TEXT NOT NULL,
            content    TEXT NOT NULL,
            status     TEXT NOT NULL DEFAULT 'active',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            deleted_at TEXT
        );
        CREATE TABLE kms_chunks (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            owner_id   TEXT NOT NULL,
            ord        INTEGER NOT NULL,
            breadcrumb TEXT NOT NULL,
            text       TEXT NOT NULL,
            embedding  BLOB
        );
        "#,
    )
    .unwrap();

    // Seed domains
    conn.execute(
        "INSERT INTO kms_domains VALUES ('law', 'Pháp luật', 'Văn bản pháp lý', NULL, 'owner', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO kms_domains VALUES ('law.labor', 'Luật Lao động', 'Hợp đồng & đãi ngộ', 'law', 'owner', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL)",
        [],
    )
    .unwrap();

    // Seed versioned bitemporal concept
    conn.execute(
        "INSERT INTO kms_concepts VALUES (
            'r1', 'cong_nghe', 'work', 1, '2025-01-01T00:00:00Z', '2026-01-01T00:00:00Z',
            'Công nghệ', 'Tập hợp công cụ kỹ thuật (v1)', 'Không phải đồ điện tử', NULL, NULL, NULL,
            '[\"do_dien_tu\"]', '[\"quy_trinh\"]', NULL, NULL, 'closed', 'reviewed', 'owner',
            '[\"haily://conversation/conv-001\"]', '{}', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z', NULL
        )",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO kms_concepts VALUES (
            'r2', 'cong_nghe', 'work', 2, '2026-01-01T00:00:00Z', NULL,
            'Công nghệ', 'Năng lực tạo ra và cải tiến sản phẩm/quy trình', 'Không chỉ là CNTT', NULL, NULL, NULL,
            '[\"do_dien_tu\"]', '[\"quy_trinh\"]', NULL, NULL, 'closed', 'reviewed', 'owner',
            '[\"haily://conversation/conv-002\"]', '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL
        )",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO kms_concept_terms VALUES ('t1', 'cong_nghe', 'công nghệ', 'cong nghe', 'công nghệ', 0, 'vi', '2026-01-01T00:00:00Z', NULL)",
        [],
    )
    .unwrap();

    // Seed entities + edge
    conn.execute(
        "INSERT INTO kms_entities VALUES ('e1', 'Hợp đồng A', 'hop dong a', 'user', 2, 1, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO kms_entities VALUES ('e2', 'Điều 15', 'dieu 15', 'user', 2, 0, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO kms_entity_edges VALUES ('ed1', 'e1', 'e2', 'chiu_dieu_chinh', 'f-edge', 'fp1', '2026-01-01T00:00:00Z', NULL, '[]', 'eligible', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();

    // Seed precomputed 768-dim e5-base f32 embedding BLOBs
    let mut emb_bytes = Vec::with_capacity(EMBEDDING_DIM * 4);
    for i in 0..EMBEDDING_DIM {
        let v = if i == 0 { 1.0f32 } else { 0.0f32 };
        emb_bytes.extend_from_slice(&v.to_le_bytes());
    }

    conn.execute(
        "INSERT INTO kms_facts VALUES ('f1', 'law.labor', 'Hợp đồng A', 'muc_phat', 'Phạt 5% nếu trễ 7 ngày', 0.92, 'conversation', 'conv-forget-me/msg-9', ?1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL, NULL)",
        [emb_bytes.as_slice()],
    )
    .unwrap();

    conn.execute(
        "INSERT INTO kms_pages VALUES ('p1', 'Sổ tay Lao động', '# Sổ tay\nTham khảo [[cong-nghe]] và Điều 15.', 'active', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL)",
        [],
    )
    .unwrap();

    conn.execute(
        "INSERT INTO kms_chunks (owner_id, ord, breadcrumb, text, embedding) VALUES ('p1', 0, 'Sổ tay Lao động > Điều 15', 'Mức phạt vi phạm tiến độ 5 phần trăm', ?1)",
        [emb_bytes.as_slice()],
    )
    .unwrap();
}

#[test]
fn migrate_from_haily_is_read_only_preserves_vectors_and_supports_universal_forget() {
    let tmp = tempfile::tempdir().unwrap();
    let haily_db = tmp.path().join("haily.db");
    let vault_root = tmp.path().join("tangthu-vault");
    create_haily_fixture(&haily_db);

    let before_hash = sha256_bytes(&std::fs::read(&haily_db).unwrap());

    let mut engine = VaultEngine::open(&vault_root).unwrap();

    // Dry run must report source counts without mutating vault
    let dry = migrate_from_haily(&haily_db, &mut engine, true).unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.source_domains, 2);
    assert_eq!(dry.source_concepts, 2);
    assert_eq!(dry.source_facts, 1);
    assert_eq!(dry.source_pages, 1);
    assert_eq!(dry.source_chunks, 1);
    assert_eq!(dry.migrated_facts, 0);

    // Real migration
    let rep = migrate_from_haily(&haily_db, &mut engine, false).unwrap();
    assert_eq!(rep.migrated_domains, rep.source_domains);
    assert_eq!(rep.migrated_concepts, rep.source_concepts);
    assert_eq!(rep.migrated_facts, rep.source_facts);
    assert_eq!(rep.migrated_entities, rep.source_entities);
    assert_eq!(rep.migrated_edges, rep.source_edges);
    assert_eq!(rep.migrated_pages, rep.source_pages);
    assert_eq!(rep.migrated_chunks, rep.source_chunks);
    assert_eq!(rep.copied_concept_vectors, 1);
    assert_eq!(rep.copied_doc_vectors, 1);

    // Verify source `haily.db` is byte-for-byte untouched
    let after_hash = sha256_bytes(&std::fs::read(&haily_db).unwrap());
    assert_eq!(before_hash, after_hash);

    // Verify 5-table invariant on target vault
    engine.ledger().verify_five_table_invariant().unwrap();

    // Verify migrated note exists as real Markdown file in `notes/`
    let notes = engine.list_notes(None).unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].title, "Sổ tay Lao động");
    assert!(vault_root.join("notes").join(&notes[0].rel_path).exists());

    // Verify migrated Arrow Feather v2 vector files exist and match counts
    let status = engine.status("test").unwrap();
    assert!(status.concept_vectors_count >= 1);
    assert_eq!(status.doc_vectors_count, 1);

    // Verify Universal Forget works on migrated Haily conversation provenance URI
    let forget = engine
        .forget_source_prefix("haily://conversation/conv-forget-me", "owner_ui")
        .unwrap();
    assert!(forget.retracted_claim_count >= 1);
}
