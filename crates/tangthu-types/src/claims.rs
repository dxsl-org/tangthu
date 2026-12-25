//! Core bitemporal validity, typed claim payloads, lifecycle status, Cortex gate status,
//! provenance URIs, and per-agent domain ACL types.

use crate::ids::ObjectId;
use serde::{Deserialize, Serialize};

/// Bitemporal valid-time half-open interval `[valid_from, valid_until)` in UTC epoch
/// milliseconds. `None` denotes an unbounded endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Validity {
    pub valid_from: Option<i64>,
    pub valid_until: Option<i64>,
}

impl Validity {
    pub const UNBOUNDED: Self = Self {
        valid_from: None,
        valid_until: None,
    };

    /// Returns `true` when `timestamp_ms` falls within `[valid_from, valid_until)`.
    pub fn contains(&self, timestamp_ms: i64) -> bool {
        let after_start = self.valid_from.is_none_or(|start| timestamp_ms >= start);
        let before_end = self.valid_until.is_none_or(|end| timestamp_ms < end);
        after_start && before_end
    }

    /// Computes the intersection of two validity intervals, returning `None` if disjoint/empty.
    pub fn intersects(&self, other: &Self) -> Option<Self> {
        let start = match (self.valid_from, other.valid_from) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        let end = match (self.valid_until, other.valid_until) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        if let (Some(s), Some(e)) = (start, end) {
            if s >= e {
                return None;
            }
        }
        Some(Self {
            valid_from: start,
            valid_until: end,
        })
    }
}

/// Typed payload stored on an atomic `Claim`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ClaimValue {
    /// Reference to another `Node` or reified `Claim` (`value_kind = 1`).
    Ref(ObjectId),
    /// Signed 64-bit integer scalar (`value_kind = 2`).
    Int(i64),
    /// IEEE-754 f64 canonical bit pattern (`value_kind = 3`).
    FloatBits(u64),
    /// Boolean scalar (`value_kind = 4`).
    Bool(bool),
    /// Content-addressed SHA-256 digest into `text_blobs` / `text_fts` (`value_kind = 5`).
    TextHash([u8; 32]),
}

impl ClaimValue {
    pub fn from_f64(value: f64) -> Self {
        let canonical = if value.is_nan() {
            f64::NAN.to_bits()
        } else if value == 0.0 {
            0.0_f64.to_bits()
        } else {
            value.to_bits()
        };
        Self::FloatBits(canonical)
    }

    pub fn as_f64(self) -> Option<f64> {
        match self {
            Self::FloatBits(bits) => Some(f64::from_bits(bits)),
            _ => None,
        }
    }

    pub const fn value_kind(self) -> u8 {
        match self {
            Self::Ref(_) => 1,
            Self::Int(_) => 2,
            Self::FloatBits(_) => 3,
            Self::Bool(_) => 4,
            Self::TextHash(_) => 5,
        }
    }
}

/// Lifecycle review state of a `Claim`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum ClaimStatus {
    /// Proposed by an external/AI agent, awaiting owner review in Candidate Inbox.
    Draft = 0,
    /// Accepted or authored directly by the owner.
    Reviewed = 1,
    /// Superseded or retracted in a later transaction.
    Retracted = 2,
}

impl ClaimStatus {
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    pub const fn to_i64(self) -> i64 {
        self as i64
    }

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Draft),
            1 => Some(Self::Reviewed),
            2 => Some(Self::Retracted),
            _ => None,
        }
    }

    pub const fn from_i64(v: i64) -> Option<Self> {
        match v {
            0 => Some(Self::Draft),
            1 => Some(Self::Reviewed),
            2 => Some(Self::Retracted),
            _ => None,
        }
    }
}

/// Compilation-gate status for Cortex normative rule/vocabulary candidates stored as metadata
/// in Tàng thư (Boundary 3 in `docs/06-tri-architecture-haily-cortex-tangthu.md`, invariants D-30/D-37).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CortexGateStatus {
    DraftFailedGate,
    CompiledUnreviewed,
    CompiledVerified,
    Retracted,
}

impl CortexGateStatus {
    pub const fn as_slug(self) -> &'static str {
        match self {
            Self::DraftFailedGate => "draft_failed_gate",
            Self::CompiledUnreviewed => "compiled_unreviewed",
            Self::CompiledVerified => "compiled_verified",
            Self::Retracted => "retracted",
        }
    }

    pub fn from_slug(s: &str) -> Option<Self> {
        match s.trim() {
            "draft_failed_gate" => Some(Self::DraftFailedGate),
            "compiled_unreviewed" => Some(Self::CompiledUnreviewed),
            "compiled_verified" => Some(Self::CompiledVerified),
            "retracted" => Some(Self::Retracted),
            _ => None,
        }
    }
}

/// N-ary hyperedge role attachment for a reified `Claim` (Semantic Frame / Operator / Chain Rule).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RoleBinding {
    pub role_id: ObjectId,
    pub target_id: ObjectId,
    pub ordinal: i32,
}

/// Loose provenance URI linking claims back to files or external agent histories without
/// cross-database foreign keys (e.g., `file://notes/arch.md`, `haily://conversation/<uuid>/message/<id>`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ProvenanceUri(pub String);

impl ProvenanceUri {
    pub fn new(uri: impl Into<String>) -> Self {
        Self(uri.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn starts_with_prefix(&self, prefix: &str) -> bool {
        self.0.starts_with(prefix)
    }
}

/// Caller identity used by `tangthu-daemon` for per-agent domain isolation and write quarantine.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentPrincipal {
    OwnerUi,
    SyncFs,
    Agent { name: String },
}

impl AgentPrincipal {
    pub fn as_actor_str(&self) -> String {
        match self {
            Self::OwnerUi => "owner_ui".to_string(),
            Self::SyncFs => "sync:fs".to_string(),
            Self::Agent { name } => format!("agent:{name}"),
        }
    }

    pub fn parse_actor_str(raw: &str) -> Self {
        match raw.trim() {
            "owner_ui" => Self::OwnerUi,
            "sync:fs" => Self::SyncFs,
            other => {
                let name = other.strip_prefix("agent:").unwrap_or(other);
                Self::Agent {
                    name: name.to_string(),
                }
            }
        }
    }
}

/// Domain-level access grant enforced by `tangthu-daemon` on every IPC and MCP request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainAcl {
    pub principal: AgentPrincipal,
    /// Domain slugs this principal may read (e.g. `["general", "work.project_a"]`).
    pub read_domains: Vec<String>,
    /// Domain slugs where this principal may submit `Draft` proposals (never silent overwrite).
    pub propose_domains: Vec<String>,
    /// Whether this principal may write `Reviewed` claims directly (normally `OwnerUi` only).
    pub direct_review_write: bool,
}

impl DomainAcl {
    pub fn can_read(&self, domain_slug: &str) -> bool {
        if matches!(
            self.principal,
            AgentPrincipal::OwnerUi | AgentPrincipal::SyncFs
        ) {
            return true;
        }
        domain_slug == "core"
            || self
                .read_domains
                .iter()
                .any(|allowed| domain_matches(allowed, domain_slug))
    }

    pub fn can_propose(&self, domain_slug: &str) -> bool {
        if matches!(
            self.principal,
            AgentPrincipal::OwnerUi | AgentPrincipal::SyncFs
        ) {
            return true;
        }
        self.propose_domains
            .iter()
            .any(|allowed| domain_matches(allowed, domain_slug))
    }
}

/// Matches either exact domain slug (`"work"`) or hierarchical sub-domain (`"work.project_a"`),
/// or wildcard `"*"`.
pub fn domain_matches(grant: &str, candidate: &str) -> bool {
    if grant == "*" || grant == candidate {
        return true;
    }
    candidate
        .strip_prefix(grant)
        .is_some_and(|rest| rest.starts_with('.'))
}
