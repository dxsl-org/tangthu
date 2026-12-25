//! Layer 1 ACID Source-of-Truth Ledger (`ontology/ledger.sqlite`).
//!
//! Hard Architectural Invariant: strictly 5 logical atomic tables (`tx_log`, `nodes`, `claims`,
//! `role_bindings`, `text_blobs` + external-content `text_fts`), ZERO business tables, ZERO vector BLOBs.

use crate::error::StoreError;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use tangthu_ontology::meta;
use tangthu_types::rpc::ForgetReportDto;
use tangthu_types::{
    fold_vietnamese, sha256_bytes, ClaimStatus, ClaimValue, ObjectId, ProvenanceUri, RoleBinding,
    TxId, Validity,
};

const LEDGER_DDL: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;

-- 1. Immutable transaction log (Provenance, Actor, Domain)
CREATE TABLE IF NOT EXISTS tx_log (
    tx_id           INTEGER PRIMARY KEY AUTOINCREMENT,
    timestamp_ms    INTEGER NOT NULL,
    actor_principal TEXT    NOT NULL,
    source_uri      TEXT    NOT NULL,
    domain_id       BLOB    NOT NULL,
    note            TEXT
);
CREATE INDEX IF NOT EXISTS idx_tx_source ON tx_log(source_uri);

-- 2. Universal Nodes (Entities, Concepts, Meta-Types, Domains, Docs, Skills, Frames, Rules, Chunks)
CREATE TABLE IF NOT EXISTS nodes (
    id              BLOB    PRIMARY KEY,
    kind_id         BLOB    NOT NULL,
    domain_id       BLOB    NOT NULL,
    slug            TEXT,
    created_tx      INTEGER NOT NULL REFERENCES tx_log(tx_id),
    archived_tx     INTEGER REFERENCES tx_log(tx_id)
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_nodes_domain_slug
    ON nodes(domain_id, slug) WHERE slug IS NOT NULL AND archived_tx IS NULL;
CREATE INDEX IF NOT EXISTS idx_nodes_kind
    ON nodes(kind_id) WHERE archived_tx IS NULL;

-- 3. Bitemporal & Reified Append-Only Claims
CREATE TABLE IF NOT EXISTS claims (
    claim_id        BLOB    PRIMARY KEY,
    subject_id      BLOB    NOT NULL,
    predicate_id    BLOB    NOT NULL,
    value_kind      INTEGER NOT NULL,
    value_blob      BLOB,
    value_i64       INTEGER,
    value_f64       REAL,
    valid_from_ms   INTEGER,
    valid_until_ms  INTEGER,
    asserted_tx     INTEGER NOT NULL REFERENCES tx_log(tx_id),
    retracted_tx    INTEGER REFERENCES tx_log(tx_id),
    confidence_bps  INTEGER NOT NULL CHECK (confidence_bps BETWEEN 0 AND 10000),
    status          INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_claims_spo
    ON claims(subject_id, predicate_id) WHERE retracted_tx IS NULL;
CREATE INDEX IF NOT EXISTS idx_claims_pos
    ON claims(predicate_id, value_blob) WHERE retracted_tx IS NULL AND value_kind = 1;
CREATE INDEX IF NOT EXISTS idx_claims_tx
    ON claims(asserted_tx);

-- 4. N-ary Hyperedge Role Bindings (Semantic Frames / Operators / Chain Rules)
CREATE TABLE IF NOT EXISTS role_bindings (
    claim_id        BLOB    NOT NULL REFERENCES claims(claim_id),
    role_id         BLOB    NOT NULL,
    target_id       BLOB    NOT NULL,
    ordinal         INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (claim_id, role_id, target_id, ordinal)
);
CREATE INDEX IF NOT EXISTS idx_roles_target ON role_bindings(target_id, role_id);

-- 5. Content-Addressed Text Deduplication & Vietnamese FTS5 (zero vector BLOBs)
CREATE TABLE IF NOT EXISTS text_blobs (
    sha256          BLOB    PRIMARY KEY,
    raw_text        TEXT    NOT NULL,
    folded_text     TEXT    NOT NULL
);
CREATE VIRTUAL TABLE IF NOT EXISTS text_fts USING fts5(
    raw_text,
    folded_text,
    content='text_blobs',
    content_rowid='rowid',
    tokenize='unicode61'
);

CREATE TRIGGER IF NOT EXISTS trg_text_blobs_ai AFTER INSERT ON text_blobs BEGIN
    INSERT INTO text_fts(rowid, raw_text, folded_text)
    VALUES (new.rowid, new.raw_text, new.folded_text);
END;

CREATE TRIGGER IF NOT EXISTS trg_text_blobs_ad AFTER DELETE ON text_blobs BEGIN
    INSERT INTO text_fts(text_fts, rowid, raw_text, folded_text)
    VALUES ('delete', old.rowid, old.raw_text, old.folded_text);
END;
"#;

pub fn now_utc_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Clone, Debug)]
pub struct NodeRow {
    pub id: ObjectId,
    pub kind_id: ObjectId,
    pub domain_id: ObjectId,
    pub slug: Option<String>,
    pub created_tx: TxId,
    pub archived_tx: Option<TxId>,
}

#[derive(Clone, Debug)]
pub struct ClaimRow {
    pub claim_id: ObjectId,
    pub subject_id: ObjectId,
    pub predicate_id: ObjectId,
    pub value: ClaimValue,
    pub validity: Validity,
    pub asserted_tx: TxId,
    pub retracted_tx: Option<TxId>,
    pub confidence_bps: u16,
    pub status: ClaimStatus,
}

#[derive(Clone, Debug)]
pub struct TxRow {
    pub tx_id: TxId,
    pub timestamp_ms: i64,
    pub actor_principal: String,
    pub source_uri: String,
    pub domain_id: ObjectId,
    pub note: Option<String>,
}

#[derive(Clone, Debug)]
pub struct NewClaimInput {
    pub claim_id: Option<ObjectId>,
    pub subject_id: ObjectId,
    pub predicate_id: ObjectId,
    pub value: ClaimValue,
    pub validity: Validity,
    pub confidence_bps: u16,
    pub status: ClaimStatus,
    pub roles: Vec<RoleBinding>,
}

#[derive(Clone, Debug)]
pub struct FtsHit {
    pub sha256: [u8; 32],
    pub raw_text: String,
    pub bm25_score: f64,
}

/// Single-owner ACID ledger over `ontology/ledger.sqlite`.
pub struct Ledger {
    conn: Connection,
}

impl Ledger {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.execute_batch(LEDGER_DDL)?;
        let mut ledger = Self { conn };
        ledger.bootstrap_meta_ontology()?;
        Ok(ledger)
    }

    pub fn open_in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(LEDGER_DDL)?;
        let mut ledger = Self { conn };
        ledger.bootstrap_meta_ontology()?;
        Ok(ledger)
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Asserts that `ledger.sqlite` contains ONLY the 5 canonical atomic tables
    /// (`tx_log`, `nodes`, `claims`, `role_bindings`, `text_blobs` + `text_fts` & its FTS5 shadows).
    pub fn verify_five_table_invariant(&self) -> Result<(), StoreError> {
        let mut stmt = self
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let allowed: HashSet<&str> = [
            "tx_log",
            "nodes",
            "claims",
            "role_bindings",
            "text_blobs",
            "text_fts",
            "text_fts_data",
            "text_fts_idx",
            "text_fts_docsize",
            "text_fts_config",
            "sqlite_sequence",
        ]
        .into_iter()
        .collect();

        for r in rows {
            let name = r?;
            if !allowed.contains(name.as_str()) {
                return Err(StoreError::SchemaInvariant(format!(
                    "forbidden non-atomic SQL table detected: '{name}'"
                )));
            }
        }
        Ok(())
    }

    /// Idempotently seeds all Meta-Ontology bootstrap nodes (`0x01..0x57`) and intrinsic
    /// OWL 2 RL predicate properties (`SUB_CONCEPT_OF` transitive, `DISJOINT_WITH` symmetric, etc.).
    fn bootstrap_meta_ontology(&mut self) -> Result<(), StoreError> {
        let existing: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM nodes WHERE id = ?1", [meta::TYPE.to_be_bytes()], |r| r.get(0))?;
        if existing > 0 {
            return Ok(());
        }

        let tx_id = self.begin_tx(
            "system:bootstrap",
            &ProvenanceUri::new("tangthu://bootstrap/meta-ontology"),
            meta::DOMAIN_CORE,
            Some("Bootstrap Meta-Ontology 0x01..0x57"),
        )?;

        for spec in meta::bootstrap_specs() {
            self.upsert_node(spec.id, spec.kind_id, spec.domain_id, Some(spec.slug), tx_id)?;
            let label_hash = self.put_text(spec.label)?;
            self.assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: spec.id,
                    predicate_id: meta::PROP_LABEL,
                    value: ClaimValue::TextHash(label_hash),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;
        }

        // Intrinsic algebraic meta-facts stored purely as data claims
        for pred in [meta::SUB_CONCEPT_OF, meta::SUB_PREDICATE_OF] {
            self.assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: pred,
                    predicate_id: meta::TRANSITIVE,
                    value: ClaimValue::Bool(true),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;
        }
        for pred in [meta::DISJOINT_WITH, meta::INVERSE_OF] {
            self.assert_claim(
                tx_id,
                NewClaimInput {
                    claim_id: None,
                    subject_id: pred,
                    predicate_id: meta::SYMMETRIC,
                    value: ClaimValue::Bool(true),
                    validity: Validity::UNBOUNDED,
                    confidence_bps: 10_000,
                    status: ClaimStatus::Reviewed,
                    roles: Vec::new(),
                },
            )?;
        }
        Ok(())
    }

    pub fn begin_tx(
        &self,
        actor_principal: &str,
        source_uri: &ProvenanceUri,
        domain_id: ObjectId,
        note: Option<&str>,
    ) -> Result<TxId, StoreError> {
        let ts = now_utc_ms();
        self.conn.execute(
            "INSERT INTO tx_log (timestamp_ms, actor_principal, source_uri, domain_id, note)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                ts,
                actor_principal,
                source_uri.as_str(),
                domain_id.to_be_bytes(),
                note
            ],
        )?;
        Ok(TxId(self.conn.last_insert_rowid() as u64))
    }

    pub fn latest_tx_id(&self) -> Result<TxId, StoreError> {
        let raw: Option<i64> = self
            .conn
            .query_row("SELECT MAX(tx_id) FROM tx_log", [], |r| r.get(0))?;
        Ok(TxId(raw.unwrap_or(0) as u64))
    }

    pub fn get_tx(&self, tx_id: TxId) -> Result<Option<TxRow>, StoreError> {
        self.conn
            .query_row(
                "SELECT tx_id, timestamp_ms, actor_principal, source_uri, domain_id, note
                 FROM tx_log WHERE tx_id = ?1",
                [tx_id.0 as i64],
                |r| {
                    let dom_bytes: Vec<u8> = r.get(4)?;
                    let domain_id = ObjectId::from_slice(&dom_bytes).unwrap_or(meta::DOMAIN_GENERAL);
                    Ok(TxRow {
                        tx_id: TxId(r.get::<_, i64>(0)? as u64),
                        timestamp_ms: r.get(1)?,
                        actor_principal: r.get(2)?,
                        source_uri: r.get(3)?,
                        domain_id,
                        note: r.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn upsert_node(
        &self,
        id: ObjectId,
        kind_id: ObjectId,
        domain_id: ObjectId,
        slug: Option<&str>,
        tx_id: TxId,
    ) -> Result<ObjectId, StoreError> {
        let existing: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT id FROM nodes WHERE id = ?1",
                [id.to_be_bytes()],
                |r| r.get(0),
            )
            .optional()?;
        if existing.is_some() {
            self.conn.execute(
                "UPDATE nodes SET kind_id = ?2, domain_id = ?3, slug = COALESCE(?4, slug), archived_tx = NULL
                 WHERE id = ?1",
                params![id.to_be_bytes(), kind_id.to_be_bytes(), domain_id.to_be_bytes(), slug],
            )?;
            return Ok(id);
        }

        // If a live node already owns `(domain_id, slug)`, reuse its canonical ObjectId
        if let Some(s) = slug {
            if let Some(existing_id) = self.find_node_by_slug(domain_id, s)? {
                return Ok(existing_id);
            }
        }

        self.conn.execute(
            "INSERT INTO nodes (id, kind_id, domain_id, slug, created_tx, archived_tx)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
            params![
                id.to_be_bytes(),
                kind_id.to_be_bytes(),
                domain_id.to_be_bytes(),
                slug,
                tx_id.0 as i64
            ],
        )?;
        Ok(id)
    }

    pub fn find_node_by_slug(
        &self,
        domain_id: ObjectId,
        slug: &str,
    ) -> Result<Option<ObjectId>, StoreError> {
        let bytes: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT id FROM nodes WHERE domain_id = ?1 AND slug = ?2 AND archived_tx IS NULL",
                params![domain_id.to_be_bytes(), slug],
                |r| r.get(0),
            )
            .optional()?;
        bytes
            .map(|b| ObjectId::from_slice(&b).map_err(|e| StoreError::InvalidData(e.to_string())))
            .transpose()
    }

    pub fn find_domain_by_slug(&self, slug: &str) -> Result<Option<ObjectId>, StoreError> {
        let bytes: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT id FROM nodes WHERE kind_id = ?1 AND slug = ?2 AND archived_tx IS NULL",
                params![meta::DOMAIN.to_be_bytes(), slug],
                |r| r.get(0),
            )
            .optional()?;
        bytes
            .map(|b| ObjectId::from_slice(&b).map_err(|e| StoreError::InvalidData(e.to_string())))
            .transpose()
    }

    pub fn get_node(&self, id: ObjectId) -> Result<Option<NodeRow>, StoreError> {
        self.conn
            .query_row(
                "SELECT id, kind_id, domain_id, slug, created_tx, archived_tx FROM nodes WHERE id = ?1",
                [id.to_be_bytes()],
                row_to_node,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn list_live_nodes(&self) -> Result<Vec<NodeRow>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, kind_id, domain_id, slug, created_tx, archived_tx
             FROM nodes WHERE archived_tx IS NULL ORDER BY created_tx ASC, id ASC",
        )?;
        let rows = stmt.query_map([], row_to_node)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_nodes_by_kind(&self, kind_id: ObjectId) -> Result<Vec<NodeRow>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, kind_id, domain_id, slug, created_tx, archived_tx
             FROM nodes WHERE kind_id = ?1 AND archived_tx IS NULL ORDER BY slug ASC",
        )?;
        let rows = stmt.query_map([kind_id.to_be_bytes()], row_to_node)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn archive_node(&self, id: ObjectId, tx_id: TxId) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE nodes SET archived_tx = ?2 WHERE id = ?1 AND archived_tx IS NULL",
            params![id.to_be_bytes(), tx_id.0 as i64],
        )?;
        Ok(())
    }

    /// Content-addressed insertion into `text_blobs` (automatically mirrored into `text_fts`
    /// by `trg_text_blobs_ai` on first insert).
    pub fn put_text(&self, raw_text: &str) -> Result<[u8; 32], StoreError> {
        let digest = sha256_bytes(raw_text.as_bytes());
        let folded = fold_vietnamese(raw_text);
        self.conn.execute(
            "INSERT OR IGNORE INTO text_blobs (sha256, raw_text, folded_text) VALUES (?1, ?2, ?3)",
            params![digest.as_slice(), raw_text, folded],
        )?;
        Ok(digest)
    }

    pub fn get_text(&self, sha256: &[u8; 32]) -> Result<Option<String>, StoreError> {
        self.conn
            .query_row(
                "SELECT raw_text FROM text_blobs WHERE sha256 = ?1",
                [sha256.as_slice()],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    /// Searches Vietnamese & accent-folded text via FTS5 with safe token quoting.
    pub fn fts_search(&self, query: &str, top_k: usize) -> Result<Vec<FtsHit>, StoreError> {
        let fts_expr = build_safe_fts_query(query);
        if fts_expr.is_empty() || top_k == 0 {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT tb.sha256, tb.raw_text, bm25(text_fts) AS rank
             FROM text_fts
             JOIN text_blobs tb ON tb.rowid = text_fts.rowid
             WHERE text_fts MATCH ?1
             ORDER BY rank ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![fts_expr, top_k as i64], |r| {
            let blob: Vec<u8> = r.get(0)?;
            let mut sha = [0u8; 32];
            if blob.len() == 32 {
                sha.copy_from_slice(&blob);
            }
            Ok(FtsHit {
                sha256: sha,
                raw_text: r.get(1)?,
                bm25_score: r.get(2)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn assert_claim(&self, tx_id: TxId, input: NewClaimInput) -> Result<ObjectId, StoreError> {
        let claim_id = input.claim_id.unwrap_or_else(ObjectId::new_v7);
        let (value_kind, value_blob, value_i64, value_f64): (
            i64,
            Option<Vec<u8>>,
            Option<i64>,
            Option<f64>,
        ) = match input.value {
            ClaimValue::Ref(oid) => (1, Some(oid.to_be_bytes().to_vec()), None, None),
            ClaimValue::Int(i) => (2, None, Some(i), None),
            ClaimValue::FloatBits(bits) => (3, None, None, Some(f64::from_bits(bits))),
            ClaimValue::Bool(b) => (4, None, Some(i64::from(b)), None),
            ClaimValue::TextHash(h) => (5, Some(h.to_vec()), None, None),
        };

        self.conn.execute(
            "INSERT INTO claims (
                claim_id, subject_id, predicate_id, value_kind,
                value_blob, value_i64, value_f64,
                valid_from_ms, valid_until_ms, asserted_tx, retracted_tx,
                confidence_bps, status
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, ?11, ?12)",
            params![
                claim_id.to_be_bytes(),
                input.subject_id.to_be_bytes(),
                input.predicate_id.to_be_bytes(),
                value_kind,
                value_blob,
                value_i64,
                value_f64,
                input.validity.valid_from,
                input.validity.valid_until,
                tx_id.0 as i64,
                input.confidence_bps.min(10_000) as i64,
                input.status.to_i64()
            ],
        )?;

        for rb in input.roles {
            self.conn.execute(
                "INSERT OR IGNORE INTO role_bindings (claim_id, role_id, target_id, ordinal)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    claim_id.to_be_bytes(),
                    rb.role_id.to_be_bytes(),
                    rb.target_id.to_be_bytes(),
                    rb.ordinal
                ],
            )?;
        }

        Ok(claim_id)
    }

    pub fn retract_claim(&self, claim_id: ObjectId, retract_tx: TxId) -> Result<bool, StoreError> {
        let changed = self.conn.execute(
            "UPDATE claims SET retracted_tx = ?2, status = 2
             WHERE claim_id = ?1 AND retracted_tx IS NULL",
            params![claim_id.to_be_bytes(), retract_tx.0 as i64],
        )?;
        Ok(changed > 0)
    }

    /// Transitions a `Draft (0)` claim in Candidate Inbox to `Reviewed (1)` or `Retracted (2)`.
    pub fn review_claim(
        &self,
        claim_id: ObjectId,
        approve: bool,
        review_tx: TxId,
    ) -> Result<bool, StoreError> {
        let changed = if approve {
            self.conn.execute(
                "UPDATE claims SET status = 1 WHERE claim_id = ?1 AND status = 0 AND retracted_tx IS NULL",
                params![claim_id.to_be_bytes()],
            )?
        } else {
            self.conn.execute(
                "UPDATE claims SET status = 2, retracted_tx = ?2
                 WHERE claim_id = ?1 AND status = 0 AND retracted_tx IS NULL",
                params![claim_id.to_be_bytes(), review_tx.0 as i64],
            )?
        };
        Ok(changed > 0)
    }

    /// Transitions `primary_claim_id` and all sibling `Draft (0)` claims asserted in the same
    /// `(asserted_tx, subject_id)` proposal bundle to `Reviewed (1)` or `Retracted (2)`.
    pub fn review_proposal_bundle(
        &self,
        primary_claim_id: ObjectId,
        approve: bool,
        review_tx: TxId,
    ) -> Result<Vec<ObjectId>, StoreError> {
        let Some(primary) = self.get_claim(primary_claim_id)? else {
            return Ok(Vec::new());
        };
        if primary.status != ClaimStatus::Draft || primary.retracted_tx.is_some() {
            return Ok(Vec::new());
        }

        let mut stmt = self.conn.prepare(
            "SELECT claim_id FROM claims
             WHERE asserted_tx = ?1 AND subject_id = ?2 AND status = 0 AND retracted_tx IS NULL",
        )?;
        let rows = stmt.query_map(
            params![primary.asserted_tx.0 as i64, primary.subject_id.to_be_bytes()],
            |r| {
                let b: Vec<u8> = r.get(0)?;
                Ok(ObjectId::from_slice(&b).unwrap_or_default())
            },
        )?;
        let mut bundle_ids = Vec::new();
        for r in rows {
            bundle_ids.push(r?);
        }
        if bundle_ids.is_empty() {
            return Ok(Vec::new());
        }

        if approve {
            self.conn.execute(
                "UPDATE claims SET status = 1
                 WHERE asserted_tx = ?1 AND subject_id = ?2 AND status = 0 AND retracted_tx IS NULL",
                params![primary.asserted_tx.0 as i64, primary.subject_id.to_be_bytes()],
            )?;
        } else {
            self.conn.execute(
                "UPDATE claims SET status = 2, retracted_tx = ?3
                 WHERE asserted_tx = ?1 AND subject_id = ?2 AND status = 0 AND retracted_tx IS NULL",
                params![
                    primary.asserted_tx.0 as i64,
                    primary.subject_id.to_be_bytes(),
                    review_tx.0 as i64
                ],
            )?;
        }
        Ok(bundle_ids)
    }

    /// Closes open-ended (`valid_until_ms IS NULL`) active `Reviewed` claims for `(subject_id, predicate_id)`
    /// at `valid_until_ms`, preserving bitemporal history when a newer version supersedes them.
    pub fn close_active_claims_validity(
        &self,
        subject_id: ObjectId,
        predicate_id: ObjectId,
        valid_until_ms: i64,
        exclude_claim_id: Option<ObjectId>,
    ) -> Result<(), StoreError> {
        if let Some(ex) = exclude_claim_id {
            self.conn.execute(
                "UPDATE claims SET valid_until_ms = ?3
                 WHERE subject_id = ?1 AND predicate_id = ?2
                   AND status = 1 AND retracted_tx IS NULL AND valid_until_ms IS NULL
                   AND claim_id != ?4",
                params![
                    subject_id.to_be_bytes(),
                    predicate_id.to_be_bytes(),
                    valid_until_ms,
                    ex.to_be_bytes()
                ],
            )?;
        } else {
            self.conn.execute(
                "UPDATE claims SET valid_until_ms = ?3
                 WHERE subject_id = ?1 AND predicate_id = ?2
                   AND status = 1 AND retracted_tx IS NULL AND valid_until_ms IS NULL",
                params![
                    subject_id.to_be_bytes(),
                    predicate_id.to_be_bytes(),
                    valid_until_ms
                ],
            )?;
        }
        Ok(())
    }

    /// Returns `true` if `node_id` participates in at least one live (non-retracted) claim.
    pub fn has_live_claims_for_node(&self, node_id: ObjectId) -> Result<bool, StoreError> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM claims
             WHERE retracted_tx IS NULL
               AND (subject_id = ?1 OR (value_kind = 1 AND value_blob = ?1))",
            [node_id.to_be_bytes()],
            |r| r.get(0),
        )?;
        Ok(count > 0)
    }

    pub fn list_live_claims(&self) -> Result<Vec<ClaimRow>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT claim_id, subject_id, predicate_id, value_kind, value_blob, value_i64, value_f64,
                    valid_from_ms, valid_until_ms, asserted_tx, retracted_tx, confidence_bps, status
             FROM claims WHERE retracted_tx IS NULL ORDER BY asserted_tx ASC",
        )?;
        let rows = stmt.query_map([], row_to_claim)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_claims_for_subject(&self, subject_id: ObjectId) -> Result<Vec<ClaimRow>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT claim_id, subject_id, predicate_id, value_kind, value_blob, value_i64, value_f64,
                    valid_from_ms, valid_until_ms, asserted_tx, retracted_tx, confidence_bps, status
             FROM claims WHERE subject_id = ?1 AND retracted_tx IS NULL ORDER BY asserted_tx ASC",
        )?;
        let rows = stmt.query_map([subject_id.to_be_bytes()], row_to_claim)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_draft_claims(&self) -> Result<Vec<ClaimRow>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT claim_id, subject_id, predicate_id, value_kind, value_blob, value_i64, value_f64,
                    valid_from_ms, valid_until_ms, asserted_tx, retracted_tx, confidence_bps, status
             FROM claims WHERE status = 0 AND retracted_tx IS NULL ORDER BY asserted_tx DESC",
        )?;
        let rows = stmt.query_map([], row_to_claim)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_claim(&self, claim_id: ObjectId) -> Result<Option<ClaimRow>, StoreError> {
        self.conn
            .query_row(
                "SELECT claim_id, subject_id, predicate_id, value_kind, value_blob, value_i64, value_f64,
                        valid_from_ms, valid_until_ms, asserted_tx, retracted_tx, confidence_bps, status
                 FROM claims WHERE claim_id = ?1",
                [claim_id.to_be_bytes()],
                row_to_claim,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn list_role_bindings_for_claim(
        &self,
        claim_id: ObjectId,
    ) -> Result<Vec<RoleBinding>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT role_id, target_id, ordinal FROM role_bindings WHERE claim_id = ?1 ORDER BY ordinal ASC",
        )?;
        let rows = stmt.query_map([claim_id.to_be_bytes()], |r| {
            let role_b: Vec<u8> = r.get(0)?;
            let target_b: Vec<u8> = r.get(1)?;
            Ok(RoleBinding {
                role_id: ObjectId::from_slice(&role_b).unwrap_or_default(),
                target_id: ObjectId::from_slice(&target_b).unwrap_or_default(),
                ordinal: r.get(2)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_all_live_role_bindings(&self) -> Result<HashMap<ObjectId, Vec<RoleBinding>>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT rb.claim_id, rb.role_id, rb.target_id, rb.ordinal
             FROM role_bindings rb
             JOIN claims c ON c.claim_id = rb.claim_id
             WHERE c.retracted_tx IS NULL
             ORDER BY rb.ordinal ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let cid_b: Vec<u8> = r.get(0)?;
            let role_b: Vec<u8> = r.get(1)?;
            let target_b: Vec<u8> = r.get(2)?;
            Ok((
                ObjectId::from_slice(&cid_b).unwrap_or_default(),
                RoleBinding {
                    role_id: ObjectId::from_slice(&role_b).unwrap_or_default(),
                    target_id: ObjectId::from_slice(&target_b).unwrap_or_default(),
                    ordinal: r.get(3)?,
                },
            ))
        })?;
        let mut map: HashMap<ObjectId, Vec<RoleBinding>> = HashMap::new();
        for r in rows {
            let (cid, rb) = r?;
            map.entry(cid).or_default().push(rb);
        }
        Ok(map)
    }

    /// Resolves subjects that hold a live claim referencing a given text hash `sha256`.
    pub fn find_subjects_by_text_hash(&self, sha256: &[u8; 32]) -> Result<Vec<ObjectId>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT subject_id FROM claims
             WHERE value_kind = 5 AND value_blob = ?1 AND retracted_tx IS NULL AND status = 1",
        )?;
        let rows = stmt.query_map([sha256.as_slice()], |r| {
            let b: Vec<u8> = r.get(0)?;
            Ok(ObjectId::from_slice(&b).unwrap_or_default())
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Reads the latest live `Reviewed` text value for `(subject_id, predicate_id)`.
    pub fn get_latest_text_prop(
        &self,
        subject_id: ObjectId,
        predicate_id: ObjectId,
    ) -> Result<Option<String>, StoreError> {
        let hash_opt: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT value_blob FROM claims
                 WHERE subject_id = ?1 AND predicate_id = ?2
                   AND value_kind = 5 AND retracted_tx IS NULL AND status = 1
                 ORDER BY asserted_tx DESC LIMIT 1",
                params![subject_id.to_be_bytes(), predicate_id.to_be_bytes()],
                |r| r.get(0),
            )
            .optional()?;
        let Some(bytes) = hash_opt else {
            return Ok(None);
        };
        if bytes.len() != 32 {
            return Ok(None);
        }
        let mut sha = [0u8; 32];
        sha.copy_from_slice(&bytes);
        self.get_text(&sha)
    }

    /// Universal Forget: in ONE ACID transaction, finds every `tx_log` entry whose `source_uri`
    /// begins with exact prefix `source_prefix` (using `substr` — never `LIKE` wildcards!),
    /// retracts all live claims asserted in those transactions, and archives any nodes created
    /// in those transactions that have no remaining live claims.
    ///
    /// Idempotent: calling twice with the same prefix retracts 0 additional rows on the second run.
    pub fn forget_source_prefix(
        &mut self,
        source_prefix: &str,
        actor_principal: &str,
    ) -> Result<(ForgetReportDto, Vec<ObjectId>), StoreError> {
        if source_prefix.is_empty() {
            return Err(StoreError::InvalidData(
                "forget source_prefix must not be empty".to_string(),
            ));
        }

        let tx = self.conn.transaction()?;
        let matched_txs: Vec<i64> = {
            let mut stmt = if source_prefix.ends_with('/') {
                tx.prepare(
                    "SELECT tx_id FROM tx_log
                     WHERE substr(source_uri, 1, length(?1)) = ?1",
                )?
            } else {
                tx.prepare(
                    "SELECT tx_id FROM tx_log
                     WHERE source_uri = ?1
                        OR substr(source_uri, 1, length(?1) + 1) IN (?1 || '/', ?1 || '?', ?1 || '#')",
                )?
            };
            let rows = stmt.query_map([source_prefix], |r| r.get::<_, i64>(0))?;
            let mut v = Vec::new();
            for r in rows {
                v.push(r?);
            }
            v
        };

        if matched_txs.is_empty() {
            tx.commit()?;
            return Ok((ForgetReportDto::default(), Vec::new()));
        }

        // Insert retraction audit transaction
        let ts = now_utc_ms();
        tx.execute(
            "INSERT INTO tx_log (timestamp_ms, actor_principal, source_uri, domain_id, note)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                ts,
                actor_principal,
                format!("tangthu://forget?prefix={source_prefix}"),
                meta::DOMAIN_CORE.to_be_bytes(),
                format!("Universal Forget prefix={source_prefix}")
            ],
        )?;
        let retract_tx_raw = tx.last_insert_rowid();

        let mut retracted_claim_ids = Vec::new();
        for &old_tx in &matched_txs {
            let mut stmt = tx.prepare(
                "SELECT claim_id FROM claims WHERE asserted_tx = ?1 AND retracted_tx IS NULL",
            )?;
            let ids = stmt.query_map([old_tx], |r| {
                let b: Vec<u8> = r.get(0)?;
                Ok(ObjectId::from_slice(&b).unwrap_or_default())
            })?;
            for id in ids {
                retracted_claim_ids.push(id?);
            }
        }

        for &old_tx in &matched_txs {
            tx.execute(
                "UPDATE claims SET retracted_tx = ?1, status = 2
                 WHERE asserted_tx = ?2 AND retracted_tx IS NULL",
                params![retract_tx_raw, old_tx],
            )?;
        }

        let mut archived_node_count = 0usize;
        for &old_tx in &matched_txs {
            let changed = tx.execute(
                "UPDATE nodes SET archived_tx = ?1
                 WHERE created_tx = ?2 AND archived_tx IS NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM claims c
                       WHERE c.retracted_tx IS NULL
                         AND (c.subject_id = nodes.id OR (c.value_kind = 1 AND c.value_blob = nodes.id))
                   )",
                params![retract_tx_raw, old_tx],
            )?;
            archived_node_count += changed;
        }

        tx.commit()?;

        let report = ForgetReportDto {
            retract_tx: TxId(retract_tx_raw as u64),
            matched_tx_count: matched_txs.len(),
            retracted_claim_count: retracted_claim_ids.len(),
            archived_node_count,
        };
        Ok((report, retracted_claim_ids))
    }

    /// Creates a compact, consistent single-file backup using SQLite `VACUUM INTO`.
    pub fn vacuum_backup_into(&self, dest_file: &Path) -> Result<(), StoreError> {
        if let Some(parent) = dest_file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if dest_file.exists() {
            std::fs::remove_file(dest_file)?;
        }
        let dest_str = dest_file.to_string_lossy().replace('\'', "''");
        self.conn
            .execute(&format!("VACUUM INTO '{dest_str}'"), [])?;
        Ok(())
    }
}

fn row_to_node(r: &rusqlite::Row<'_>) -> rusqlite::Result<NodeRow> {
    let id_b: Vec<u8> = r.get(0)?;
    let kind_b: Vec<u8> = r.get(1)?;
    let dom_b: Vec<u8> = r.get(2)?;
    let created: i64 = r.get(4)?;
    let archived: Option<i64> = r.get(5)?;
    Ok(NodeRow {
        id: ObjectId::from_slice(&id_b).unwrap_or_default(),
        kind_id: ObjectId::from_slice(&kind_b).unwrap_or_default(),
        domain_id: ObjectId::from_slice(&dom_b).unwrap_or_default(),
        slug: r.get(3)?,
        created_tx: TxId(created as u64),
        archived_tx: archived.map(|v| TxId(v as u64)),
    })
}

fn row_to_claim(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClaimRow> {
    let cid_b: Vec<u8> = r.get(0)?;
    let sid_b: Vec<u8> = r.get(1)?;
    let pid_b: Vec<u8> = r.get(2)?;
    let vkind: i64 = r.get(3)?;
    let vblob: Option<Vec<u8>> = r.get(4)?;
    let vi64: Option<i64> = r.get(5)?;
    let vf64: Option<f64> = r.get(6)?;
    let vfrom: Option<i64> = r.get(7)?;
    let vuntil: Option<i64> = r.get(8)?;
    let asserted: i64 = r.get(9)?;
    let retracted: Option<i64> = r.get(10)?;
    let conf: i64 = r.get(11)?;
    let status_raw: i64 = r.get(12)?;

    let value = match vkind {
        1 => {
            let oid = vblob
                .as_deref()
                .and_then(|b| ObjectId::from_slice(b).ok())
                .unwrap_or_default();
            ClaimValue::Ref(oid)
        }
        2 => ClaimValue::Int(vi64.unwrap_or(0)),
        3 => ClaimValue::from_f64(vf64.unwrap_or(0.0)),
        4 => ClaimValue::Bool(vi64.unwrap_or(0) != 0),
        5 => {
            let mut sha = [0u8; 32];
            if let Some(b) = vblob.as_deref() {
                if b.len() == 32 {
                    sha.copy_from_slice(b);
                }
            }
            ClaimValue::TextHash(sha)
        }
        _ => ClaimValue::Int(0),
    };

    Ok(ClaimRow {
        claim_id: ObjectId::from_slice(&cid_b).unwrap_or_default(),
        subject_id: ObjectId::from_slice(&sid_b).unwrap_or_default(),
        predicate_id: ObjectId::from_slice(&pid_b).unwrap_or_default(),
        value,
        validity: Validity {
            valid_from: vfrom,
            valid_until: vuntil,
        },
        asserted_tx: TxId(asserted as u64),
        retracted_tx: retracted.map(|v| TxId(v as u64)),
        confidence_bps: conf.clamp(0, 10_000) as u16,
        status: ClaimStatus::from_i64(status_raw).unwrap_or(ClaimStatus::Draft),
    })
}

/// Safely quotes user query tokens into an FTS5 prefix expression so punctuation, colons,
/// hyphens, or reserved boolean words (`OR`, `NOT`, `NEAR`) never trigger FTS5 syntax errors.
pub fn build_safe_fts_query(raw: &str) -> String {
    let folded = fold_vietnamese(raw);
    let mut terms = Vec::new();
    for part in folded.split(|c: char| !c.is_alphanumeric()) {
        if !part.is_empty() {
            let escaped = part.replace('"', "\"\"");
            terms.push(format!("\"{escaped}\"*"));
        }
    }
    terms.join(" AND ")
}
