//! Typed JSON-RPC 2.0 wire contracts shared between `tangthu-daemon`, `tangthu-app`,
//! MCP adapters, and external callers (such as Haily).

use crate::claims::{AgentPrincipal, ClaimStatus, CortexGateStatus, DomainAcl, Validity};
use crate::ids::{ObjectId, TxId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RpcRequest {
    pub jsonrpc: String,
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub principal: Option<AgentPrincipal>,
    #[serde(default)]
    pub params: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RpcResponse {
    pub jsonrpc: String,
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl RpcResponse {
    pub fn ok(id: u64, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: u64, code: i32, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: None,
            error: Some(RpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

pub const TANGTHU_IPC_API_VERSION: u32 = 1;

fn default_ipc_api_version() -> u32 {
    TANGTHU_IPC_API_VERSION
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VaultStatusDto {
    pub version: String,
    #[serde(default = "default_ipc_api_version")]
    pub ipc_api_version: u32,
    pub vault_root: String,
    pub endpoint: String,
    pub latest_tx: TxId,
    pub node_count: usize,
    pub claim_count: usize,
    pub draft_inbox_count: usize,
    pub graph_csr_ready: bool,
    pub doc_vectors_count: usize,
    pub concept_vectors_count: usize,
    pub embedder_model: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchRequest {
    pub query: String,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default = "default_top_k")]
    pub top_k: usize,
    #[serde(default)]
    pub as_of_time_ms: Option<i64>,
}

fn default_top_k() -> usize {
    12
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchHitDto {
    pub object_id: ObjectId,
    pub kind_slug: String,
    pub domain_slug: String,
    pub slug: String,
    pub title: String,
    pub snippet: String,
    pub score: f32,
    pub uri: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContextRequest {
    pub query: String,
    #[serde(default)]
    pub seed_ids: Vec<ObjectId>,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default = "default_hops")]
    pub max_hops: u8,
    #[serde(default)]
    pub as_of_time_ms: Option<i64>,
}

fn default_hops() -> u8 {
    2
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProofDto {
    pub confidence_bps: u16,
    pub validity: Validity,
    pub support_claim_ids: Vec<ObjectId>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InferredClaimDto {
    pub subject_id: ObjectId,
    pub subject_label: String,
    pub predicate_id: ObjectId,
    pub predicate_label: String,
    pub object_id: ObjectId,
    pub object_label: String,
    pub proof: ProofDto,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContradictionDto {
    pub subject_id: ObjectId,
    pub subject_label: String,
    pub concept_a_id: ObjectId,
    pub concept_a_label: String,
    pub concept_b_id: ObjectId,
    pub concept_b_label: String,
    pub proof: ProofDto,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MissingSlotDto {
    pub subject_id: ObjectId,
    pub subject_label: String,
    pub concept_id: ObjectId,
    pub concept_label: String,
    pub missing_slot_id: ObjectId,
    pub missing_slot_label: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ContextBundleDto {
    pub as_of_tx: TxId,
    pub hits: Vec<SearchHitDto>,
    pub matched_concepts: Vec<ConceptSummaryDto>,
    pub inferred_claims: Vec<InferredClaimDto>,
    pub contradictions: Vec<ContradictionDto>,
    pub missing_slots: Vec<MissingSlotDto>,
    #[serde(default)]
    pub verified_rule_slices: Vec<CortexRuleSliceDto>,
    #[serde(default)]
    pub unreviewed_rule_slices: Vec<CortexRuleSliceDto>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NoteSummaryDto {
    pub id: ObjectId,
    pub slug: String,
    pub title: String,
    pub domain: String,
    pub rel_path: String,
    pub backlink_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NoteDetailDto {
    pub id: ObjectId,
    pub slug: String,
    pub title: String,
    pub domain: String,
    pub rel_path: String,
    pub markdown: String,
    pub tags: Vec<String>,
    pub concepts: Vec<String>,
    pub backlinks: Vec<NoteSummaryDto>,
    pub inferred_claims: Vec<InferredClaimDto>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadNoteRequest {
    #[serde(default)]
    pub id: Option<ObjectId>,
    #[serde(default)]
    pub rel_path: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WriteNoteRequest {
    #[serde(default)]
    pub id: Option<ObjectId>,
    pub rel_path: String,
    pub title: String,
    pub domain: String,
    pub markdown: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub concepts: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DomainDto {
    pub id: ObjectId,
    pub slug: String,
    pub label: String,
    pub description: String,
    pub parent_slug: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UpsertDomainRequest {
    pub slug: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub parent_slug: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConceptSummaryDto {
    pub id: ObjectId,
    pub slug: String,
    pub domain: String,
    pub label: String,
    pub gloss: String,
    pub not_meaning: Option<String>,
    #[serde(default)]
    pub parent_concept_slug: Option<String>,
    pub disjoint_slugs: Vec<String>,
    pub required_slot_slugs: Vec<String>,
    pub status: ClaimStatus,
    pub version: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConceptVersionDto {
    pub claim_id: ObjectId,
    pub version: i64,
    pub gloss: String,
    pub not_meaning: Option<String>,
    pub validity: Validity,
    pub status: ClaimStatus,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProposeConceptRequest {
    pub slug: String,
    pub domain: String,
    pub label: String,
    pub gloss: String,
    #[serde(default)]
    pub not_meaning: Option<String>,
    #[serde(default)]
    pub parent_concept_slug: Option<String>,
    #[serde(default)]
    pub disjoint_slugs: Vec<String>,
    #[serde(default)]
    pub required_slot_slugs: Vec<String>,
    #[serde(default)]
    pub source_uri: Option<String>,
    #[serde(default)]
    pub gate_status: Option<CortexGateStatus>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProposeClaimRequest {
    pub domain: String,
    pub subject_slug: String,
    pub predicate_slug: String,
    #[serde(default)]
    pub object_slug: Option<String>,
    #[serde(default)]
    pub text_value: Option<String>,
    #[serde(default = "default_confidence")]
    pub confidence_bps: u16,
    #[serde(default)]
    pub validity: Validity,
    #[serde(default)]
    pub source_uri: Option<String>,
    #[serde(default)]
    pub gate_status: Option<CortexGateStatus>,
}

fn default_confidence() -> u16 {
    8_500
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InboxItemDto {
    pub claim_id: ObjectId,
    pub subject_id: ObjectId,
    pub subject_label: String,
    pub predicate_label: String,
    pub value_summary: String,
    pub domain_slug: String,
    pub actor_principal: String,
    pub source_uri: String,
    pub confidence_bps: u16,
    pub gate_status: Option<CortexGateStatus>,
    pub is_disputed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewDecisionRequest {
    pub claim_id: ObjectId,
    pub approve: bool,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NeighborsRequest {
    pub center_id: ObjectId,
    #[serde(default = "default_hops")]
    pub max_hops: u8,
    #[serde(default)]
    pub as_of_time_ms: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GraphNodeDto {
    pub id: ObjectId,
    pub slug: String,
    pub label: String,
    pub kind_slug: String,
    pub domain_slug: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GraphEdgeDto {
    pub source_id: ObjectId,
    pub predicate_id: ObjectId,
    pub predicate_label: String,
    pub target_id: ObjectId,
    pub inferred: bool,
    pub confidence_bps: u16,
    pub proof: Option<ProofDto>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct NeighborhoodDto {
    pub center: Option<GraphNodeDto>,
    pub nodes: Vec<GraphNodeDto>,
    pub edges: Vec<GraphEdgeDto>,
    pub backlinks: Vec<GraphNodeDto>,
    pub contradictions: Vec<ContradictionDto>,
    pub missing_slots: Vec<MissingSlotDto>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LibraryDocDto {
    pub id: ObjectId,
    pub title: String,
    pub rel_path: String,
    pub mime_kind: String,
    pub domain: String,
    pub page_count: usize,
    pub chunk_count: usize,
    pub preview_pages: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DatalogQueryRequest {
    pub program: String,
    pub goal: String,
    #[serde(default)]
    pub as_of_time_ms: Option<i64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DatalogQueryResultDto {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub elapsed_ms: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ForgetRequest {
    pub source_prefix: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ForgetReportDto {
    pub retract_tx: TxId,
    pub matched_tx_count: usize,
    pub retracted_claim_count: usize,
    pub archived_node_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EmbedRequest {
    pub texts: Vec<String>,
    #[serde(default)]
    pub is_query: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EmbedResponse {
    pub model_id: String,
    pub dimension: usize,
    pub vectors: Vec<Vec<f32>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FocusObjectRequest {
    pub object_id: ObjectId,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetAclRequest {
    pub acl: DomainAcl,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ExportConceptsYamlRequest {
    #[serde(default)]
    pub domain: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ExportConceptsYamlResponse {
    pub yaml: String,
    pub domain_count: usize,
    pub concept_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImportConceptsYamlRequest {
    pub yaml: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ImportConceptsYamlResponse {
    pub upserted_domains: usize,
    pub upserted_concepts: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SkillDto {
    pub id: ObjectId,
    pub slug: String,
    pub domain: String,
    pub name: String,
    pub description: String,
    pub markdown_body: String,
    pub status: ClaimStatus,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProposeSkillRequest {
    pub slug: String,
    pub domain: String,
    pub name: String,
    pub description: String,
    pub markdown_body: String,
    #[serde(default)]
    pub source_uri: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CortexRuleSliceDto {
    pub id: ObjectId,
    pub claim_id: ObjectId,
    pub slug: String,
    pub domain: String,
    pub label: String,
    pub slice_yaml: String,
    pub slice_sha256: String,
    pub gate_status: CortexGateStatus,
    pub status: ClaimStatus,
    pub validity: Validity,
    #[serde(default)]
    pub head_slugs: Vec<String>,
    #[serde(default)]
    pub input_slugs: Vec<String>,
    #[serde(default)]
    pub support_unit_ids: Vec<ObjectId>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProposeRuleSliceRequest {
    pub slug: String,
    pub domain: String,
    pub label: String,
    pub slice_yaml: String,
    #[serde(default)]
    pub support_sets_yaml: Option<String>,
    #[serde(default)]
    pub gate_status: Option<CortexGateStatus>,
    #[serde(default)]
    pub validity: Validity,
    #[serde(default)]
    pub head_slugs: Vec<String>,
    #[serde(default)]
    pub input_slugs: Vec<String>,
    #[serde(default)]
    pub support_unit_ids: Vec<ObjectId>,
    #[serde(default)]
    pub source_uri: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CortexCompanionStatusDto {
    pub installed: bool,
    pub running: bool,
    pub binary_path: Option<String>,
    pub endpoint: String,
    pub version: Option<String>,
    pub ipc_api_version: Option<u32>,
    pub verified_rule_count: usize,
    pub unreviewed_rule_count: usize,
    #[serde(default)]
    pub bases: Vec<String>,
    pub license_notice: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CortexInstallResultDto {
    pub installed: bool,
    pub version: String,
    pub binary_path: String,
    pub sha256: String,
    pub source: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConsultCortexRequest {
    #[serde(default)]
    pub base_id: Option<String>,
    pub goal: String,
    #[serde(default)]
    pub facts: Value,
    #[serde(default = "default_true")]
    pub require_verified: bool,
    #[serde(default)]
    pub with_cases: bool,
    #[serde(default)]
    pub as_of_time_ms: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InspectObjectRequest {
    pub object_id: ObjectId,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ObjectInspectionDto {
    pub object_id: ObjectId,
    pub kind_slug: String,
    pub domain_slug: String,
    pub label: String,
    pub is_library_doc: bool,
    pub is_draft_claim: bool,
    pub subject_id: Option<ObjectId>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DisputeClaimRequest {
    pub target_claim_id: ObjectId,
    pub domain: String,
    pub subject_slug: String,
    pub predicate_slug: String,
    #[serde(default)]
    pub object_slug: Option<String>,
    #[serde(default)]
    pub text_value: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub source_uri: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResolveDisputeRequest {
    pub disputing_claim_id: ObjectId,
    pub keep_challenger: bool,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredDatalogRuleDto {
    pub id: ObjectId,
    pub slug: String,
    pub domain: String,
    pub label: String,
    pub program: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SaveDatalogRuleRequest {
    pub slug: String,
    pub domain: String,
    pub label: String,
    pub program: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RetractObjectsRequest {
    pub object_ids: Vec<ObjectId>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RetractObjectsReportDto {
    pub retract_tx: TxId,
    pub retracted_claim_count: usize,
    pub archived_node_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum DaemonEventDto {
    FocusObject { object_id: ObjectId, uri: String },
    VaultChanged { tx_id: TxId },
}
