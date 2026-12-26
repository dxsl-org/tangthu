//! Leaf ontology primitives, bitemporal validity intervals, provenance URIs, agent ACL types,
//! Vietnamese text folding, JSON-RPC wire DTOs, and zero-unsafe local IPC client.

#![forbid(unsafe_code)]

pub mod claims;
pub mod fold;
pub mod ids;
pub mod ipc;
pub mod rpc;

pub use claims::{
    domain_matches, AgentPrincipal, ClaimStatus, ClaimValue, CortexGateStatus, DomainAcl,
    ProvenanceUri, RoleBinding, Validity,
};
pub use fold::{fold_vietnamese, hex_decode_32, hex_encode_32, sha256_bytes, slugify};
pub use ids::{IdError, ObjectId, SymbolId, TxId};
pub use ipc::{
    canonical_cortex_home, canonical_tangthu_bin_dir, default_cortex_endpoint, default_endpoint,
    default_user_cortex_endpoint, default_vault_dir, read_frame_sync, write_frame_sync, IpcError,
    StdIpcClient,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn validity_contains_and_intersects_correctly() {
        let a = Validity {
            valid_from: Some(100),
            valid_until: Some(300),
        };
        let b = Validity {
            valid_from: Some(200),
            valid_until: Some(400),
        };
        assert!(a.contains(100));
        assert!(!a.contains(300));
        assert_eq!(
            a.intersects(&b),
            Some(Validity {
                valid_from: Some(200),
                valid_until: Some(300),
            })
        );

        let disjoint = Validity {
            valid_from: Some(300),
            valid_until: Some(500),
        };
        assert_eq!(a.intersects(&disjoint), None);
        assert_eq!(Validity::UNBOUNDED.intersects(&a), Some(a));
    }

    #[test]
    fn object_id_roundtrips_bytes_hex_uri_and_json() {
        let id = ObjectId::new_v7();
        let bytes = id.to_be_bytes();
        assert_eq!(ObjectId::from_be_bytes(bytes), id);
        let hex = id.to_hex();
        assert_eq!(hex.len(), 32);
        assert_eq!(ObjectId::from_hex(&hex).unwrap(), id);

        let uri = id.to_tangthu_uri();
        assert_eq!(ObjectId::from_tangthu_uri(&uri), Some(id));

        let json = serde_json::to_string(&id).unwrap();
        let back: ObjectId = serde_json::from_str(&json).unwrap();
        assert_eq!(back, id);
    }

    #[test]
    fn vietnamese_folding_and_slugify_handle_diacritics_and_d_stroke() {
        assert_eq!(
            fold_vietnamese("  Điều 15 — Hợp đồng   Lao động & Đãi ngộ "),
            "dieu 15 — hop dong lao dong & dai ngo"
        );
        assert_eq!(slugify("Công nghệ & Đời sống"), "cong-nghe-doi-song");
    }

    #[test]
    fn ipc_framing_roundtrips_and_rejects_oversized_frames() {
        let mut buf = Vec::new();
        write_frame_sync(&mut buf, b"{\"ok\":true}").unwrap();
        let mut cur = Cursor::new(buf);
        let out = read_frame_sync(&mut cur).unwrap();
        assert_eq!(out, b"{\"ok\":true}");

        let bad_len = (ipc::MAX_IPC_FRAME_BYTES as u32 + 1).to_le_bytes();
        let mut bad_cur = Cursor::new(bad_len.to_vec());
        assert!(matches!(
            read_frame_sync(&mut bad_cur),
            Err(IpcError::FrameTooLarge(_))
        ));
    }

    #[test]
    fn domain_acl_enforces_hierarchy_isolation() {
        let acl = DomainAcl {
            principal: AgentPrincipal::Agent {
                name: "claude-code".to_string(),
            },
            read_domains: vec!["general".to_string(), "work.project_a".to_string()],
            propose_domains: vec!["work.project_a".to_string()],
            direct_review_write: false,
        };
        assert!(acl.can_read("general"));
        assert!(acl.can_read("work.project_a"));
        assert!(acl.can_read("work.project_a.backend"));
        assert!(!acl.can_read("work.project_b"));
        assert!(!acl.can_read("personal"));
        assert!(!acl.can_read("health"));
        assert!(acl.can_propose("work.project_a"));
        assert!(!acl.can_propose("general"));
    }

    #[test]
    fn endpoint_hash_matches_before_and_after_dir_creation() {
        let base =
            std::env::temp_dir().join(format!("tangthu-ep-test-{}", ObjectId::new_v7().to_hex()));
        let target = base.join("not-created-yet").join("vault");
        let before = default_endpoint(&target);
        std::fs::create_dir_all(&target).unwrap();
        let after = default_endpoint(&target);
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(before, after);
    }
}
