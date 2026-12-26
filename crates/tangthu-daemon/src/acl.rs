//! Per-Agent Domain ACL registry persisted purely as data claims (`meta::PROP_ACL_JSON`)
//! on `DOMAIN_CORE` inside `ontology/ledger.sqlite` (zero extra SQL tables).

use std::collections::{HashMap, HashSet};
use tangthu_ontology::meta;
use tangthu_store::{NewClaimInput, StoreError, VaultEngine};
use tangthu_types::{
    slugify, AgentPrincipal, ClaimStatus, ClaimValue, DomainAcl, ProvenanceUri, Validity,
};

#[derive(Clone, Debug)]
pub struct AclRegistry {
    policies: HashMap<String, DomainAcl>,
}

impl Default for AclRegistry {
    fn default() -> Self {
        Self::new_defaults()
    }
}

impl AclRegistry {
    pub fn new_defaults() -> Self {
        let mut policies = HashMap::new();
        for acl in [
            DomainAcl {
                principal: AgentPrincipal::OwnerUi,
                read_domains: vec!["*".to_string()],
                propose_domains: vec!["*".to_string()],
                direct_review_write: true,
            },
            DomainAcl {
                principal: AgentPrincipal::Agent {
                    name: "haily".to_string(),
                },
                read_domains: vec![
                    "general".to_string(),
                    "work".to_string(),
                    "personal".to_string(),
                    "law".to_string(),
                ],
                propose_domains: vec![
                    "general".to_string(),
                    "work".to_string(),
                    "personal".to_string(),
                    "law".to_string(),
                ],
                direct_review_write: false,
            },
            DomainAcl {
                principal: AgentPrincipal::Agent {
                    name: "cortex".to_string(),
                },
                read_domains: vec!["*".to_string()],
                propose_domains: vec!["*".to_string()],
                direct_review_write: false,
            },
            DomainAcl {
                principal: AgentPrincipal::Agent {
                    name: "claude-code".to_string(),
                },
                read_domains: vec!["general".to_string(), "work".to_string()],
                propose_domains: vec!["work".to_string()],
                direct_review_write: false,
            },
            DomainAcl {
                principal: AgentPrincipal::Agent {
                    name: "cursor".to_string(),
                },
                read_domains: vec!["general".to_string(), "work".to_string()],
                propose_domains: vec!["work".to_string()],
                direct_review_write: false,
            },
            DomainAcl {
                principal: AgentPrincipal::Agent {
                    name: "antigravity".to_string(),
                },
                read_domains: vec!["general".to_string(), "work".to_string()],
                propose_domains: vec!["general".to_string(), "work".to_string()],
                direct_review_write: false,
            },
        ] {
            policies.insert(acl.principal.as_actor_str(), acl);
        }
        Self { policies }
    }

    /// Loads persisted ACL policies from `PROP_ACL_JSON` claims on `DOMAIN_CORE`, overlaying defaults.
    pub fn load_from_engine(engine: &VaultEngine) -> Result<Self, StoreError> {
        let mut reg = Self::new_defaults();
        for claim in engine.ledger().list_claims_for_subject(meta::DOMAIN_CORE)? {
            if claim.predicate_id == meta::PROP_ACL_JSON && claim.status == ClaimStatus::Reviewed {
                if let ClaimValue::TextHash(h) = claim.value {
                    if let Some(json) = engine.ledger().get_text(&h)? {
                        if let Ok(acl) = serde_json::from_str::<DomainAcl>(&json) {
                            reg.policies.insert(acl.principal.as_actor_str(), acl);
                        }
                    }
                }
            }
        }
        Ok(reg)
    }

    /// Persists an updated `DomainAcl` as an append-only claim on `DOMAIN_CORE`.
    pub fn set_policy(
        &mut self,
        engine: &mut VaultEngine,
        acl: DomainAcl,
    ) -> Result<(), StoreError> {
        let key = acl.principal.as_actor_str();
        let json = serde_json::to_string(&acl)?;
        let tx = engine.ledger().begin_tx(
            "owner_ui",
            &ProvenanceUri::new(format!("tangthu://acl/{}", slugify(&key))),
            meta::DOMAIN_CORE,
            Some("Update DomainAcl policy"),
        )?;
        let h = engine.ledger().put_text(&json)?;
        engine.ledger().assert_claim(
            tx,
            NewClaimInput {
                claim_id: None,
                subject_id: meta::DOMAIN_CORE,
                predicate_id: meta::PROP_ACL_JSON,
                value: ClaimValue::TextHash(h),
                validity: Validity::UNBOUNDED,
                confidence_bps: 10_000,
                status: ClaimStatus::Reviewed,
                roles: Vec::new(),
            },
        )?;
        self.policies.insert(key, acl);
        Ok(())
    }

    pub fn resolve(&self, principal: &AgentPrincipal) -> DomainAcl {
        if let Some(existing) = self.policies.get(&principal.as_actor_str()) {
            return existing.clone();
        }
        match principal {
            AgentPrincipal::OwnerUi | AgentPrincipal::SyncFs => DomainAcl {
                principal: principal.clone(),
                read_domains: vec!["*".to_string()],
                propose_domains: vec!["*".to_string()],
                direct_review_write: true,
            },
            AgentPrincipal::Agent { .. } => DomainAcl {
                principal: principal.clone(),
                read_domains: vec!["general".to_string()],
                propose_domains: vec!["general".to_string()],
                direct_review_write: false,
            },
        }
    }

    pub fn list_all(&self) -> Vec<DomainAcl> {
        let mut out: Vec<DomainAcl> = self.policies.values().cloned().collect();
        out.sort_by_key(|a| a.principal.as_actor_str());
        out
    }

    /// Computes effective allowed read domain slugs for `principal`, intersected with an optional
    /// caller-requested domain filter. Returns `None` only for unrestricted (`*`) owner reads
    /// with no explicit filter.
    pub fn effective_read_domains(
        &self,
        principal: &AgentPrincipal,
        requested: &[String],
    ) -> Option<HashSet<String>> {
        let acl = self.resolve(principal);
        let unrestricted = matches!(principal, AgentPrincipal::OwnerUi | AgentPrincipal::SyncFs)
            || acl.read_domains.iter().any(|d| d == "*");

        if unrestricted {
            if requested.is_empty() {
                None
            } else {
                Some(requested.iter().cloned().collect())
            }
        } else if requested.is_empty() {
            Some(acl.read_domains.into_iter().collect())
        } else {
            let filtered: HashSet<String> = requested
                .iter()
                .filter(|d| acl.can_read(d))
                .cloned()
                .collect();
            Some(filtered)
        }
    }
}
