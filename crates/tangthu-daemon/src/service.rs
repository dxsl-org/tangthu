//! Single-owner `DaemonState` holding the sole RW `VaultEngine`, `AclRegistry`, and live
//! `DaemonEventDto` broadcast channel, dispatching all `tangthu.*` JSON-RPC methods.

use crate::acl::AclRegistry;
use crate::cortex_companion;
use crate::screen::{screen_proposal, ScreenVerdict};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tangthu_store::{StoreError, VaultEngine};
use tangthu_types::rpc::{
    ConsultCortexRequest, ContextRequest, DaemonEventDto, DatalogQueryRequest, DisputeClaimRequest,
    EmbedRequest, EmbedResponse, ExportConceptsYamlRequest, FocusObjectRequest, ForgetRequest,
    ImportConceptsYamlRequest, InspectObjectRequest, NeighborsRequest, ProposeClaimRequest,
    ProposeConceptRequest, ProposeRuleSliceRequest, ProposeSkillRequest, ReadNoteRequest,
    ResolveDisputeRequest, RetractObjectsRequest, ReviewDecisionRequest, RpcRequest, RpcResponse,
    SaveDatalogRuleRequest, SearchRequest, SetAclRequest, UpsertDomainRequest, WriteNoteRequest,
};
use tangthu_types::{AgentPrincipal, CortexGateStatus, ObjectId, ProvenanceUri};
use tokio::sync::broadcast;

pub struct DaemonState {
    vault_root: PathBuf,
    endpoint: String,
    engine: Mutex<VaultEngine>,
    acls: Mutex<AclRegistry>,
    events: broadcast::Sender<DaemonEventDto>,
}

impl DaemonState {
    pub fn open(vault_root: &Path, endpoint: String) -> Result<Arc<Self>, StoreError> {
        let engine = VaultEngine::open(vault_root)?;
        let acls = AclRegistry::load_from_engine(&engine)?;
        let (events, _) = broadcast::channel(128);
        Ok(Arc::new(Self {
            vault_root: vault_root.to_path_buf(),
            endpoint,
            engine: Mutex::new(engine),
            acls: Mutex::new(acls),
            events,
        }))
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DaemonEventDto> {
        self.events.subscribe()
    }

    pub fn emit_event(&self, ev: DaemonEventDto) {
        let _ = self.events.send(ev);
    }

    /// Triggers background idle compaction when delta mutations exceed threshold.
    pub fn maybe_compact(&self, threshold: usize) -> Result<bool, StoreError> {
        let mut engine = self
            .engine
            .lock()
            .map_err(|_| StoreError::InvalidData("engine lock poisoned".into()))?;
        if engine.delta_mutations() >= threshold {
            engine.compact_hot_index()?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Re-syncs or cleans up a single changed/deleted path under `notes/` or `library/`
    /// notified by the filesystem watcher.
    pub fn sync_changed_path(&self, changed: &Path) -> Result<(), StoreError> {
        let mut engine = self
            .engine
            .lock()
            .map_err(|_| StoreError::InvalidData("engine lock poisoned".into()))?;
        let before_tx = engine.ledger().latest_tx_id()?;
        if let Ok(rel) = changed.strip_prefix(engine.layout().notes_dir()) {
            let is_md = changed
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("md"));
            if is_md {
                let posix = rel.to_string_lossy().replace('\\', "/");
                if changed.is_file() {
                    engine.sync_note_file(&posix, "sync:fs")?;
                } else if !changed.exists() {
                    engine.remove_deleted_note(&posix, "sync:fs")?;
                }
            }
        } else if let Ok(rel) = changed.strip_prefix(engine.layout().library_dir()) {
            let posix = rel.to_string_lossy().replace('\\', "/");
            if changed.is_file() {
                engine.sync_library_file(&posix, "sync:fs")?;
            } else if !changed.exists() {
                engine.remove_deleted_library_file(&posix, "sync:fs")?;
            }
        }
        let after_tx = engine.ledger().latest_tx_id()?;
        if after_tx > before_tx {
            self.emit_event(DaemonEventDto::VaultChanged { tx_id: after_tx });
        }
        Ok(())
    }

    /// Dispatches one JSON-RPC request under the caller's `AgentPrincipal` and `DomainAcl`.
    pub fn dispatch(&self, req: RpcRequest) -> RpcResponse {
        let principal = req.principal.unwrap_or(AgentPrincipal::OwnerUi);
        match self.dispatch_inner(&req.method, req.params, &principal) {
            Ok(val) => RpcResponse::ok(req.id, val),
            Err((code, msg)) => RpcResponse::err(req.id, code, msg),
        }
    }

    fn dispatch_inner(
        &self,
        method: &str,
        params: Value,
        principal: &AgentPrincipal,
    ) -> Result<Value, (i32, String)> {
        let acls = self
            .acls
            .lock()
            .map_err(|_| (-32603, "ACL lock poisoned".to_string()))?
            .clone();
        let caller_acl = acls.resolve(principal);

        match method {
            "tangthu.status" => {
                let engine = self.lock_engine()?;
                let status = engine
                    .status(&self.endpoint)
                    .map_err(|e| (-32000, e.to_string()))?;
                to_val(status)
            }
            "tangthu.search" => {
                let p: SearchRequest = parse_params(params)?;
                let allowed = acls.effective_read_domains(principal, &p.domains);
                let engine = self.lock_engine()?;
                let hits = engine
                    .hybrid_search(&p.query, allowed.as_ref(), p.top_k, p.as_of_time_ms)
                    .map_err(|e| (-32000, e.to_string()))?;
                to_val(hits)
            }
            "tangthu.get_context" => {
                let p: ContextRequest = parse_params(params)?;
                let allowed = acls.effective_read_domains(principal, &p.domains);
                let engine = self.lock_engine()?;
                let ctx = engine
                    .get_context(
                        &p.query,
                        &p.seed_ids,
                        allowed.as_ref(),
                        p.max_hops,
                        p.as_of_time_ms,
                    )
                    .map_err(|e| (-32000, e.to_string()))?;
                to_val(ctx)
            }
            "tangthu.list_notes" => {
                let allowed = acls.effective_read_domains(principal, &[]);
                let engine = self.lock_engine()?;
                let notes = engine
                    .list_notes(allowed.as_ref())
                    .map_err(|e| (-32000, e.to_string()))?;
                to_val(notes)
            }
            "tangthu.read_note" => {
                let p: ReadNoteRequest = parse_params(params)?;
                let allowed = acls.effective_read_domains(principal, &[]);
                let engine = self.lock_engine()?;
                let note = engine
                    .read_note(p.id, p.rel_path.as_deref(), allowed.as_ref())
                    .map_err(|e| (-32001, e.to_string()))?;
                to_val(note)
            }
            "tangthu.write_note" => {
                if !caller_acl.direct_review_write {
                    return Err((
                        -32003,
                        "external agents cannot overwrite human notes; use tangthu.propose_claim"
                            .to_string(),
                    ));
                }
                let p: WriteNoteRequest = parse_params(params)?;
                let mut engine = self.lock_engine()?;
                let detail = engine
                    .write_note(&p, &principal.as_actor_str())
                    .map_err(|e| (-32000, e.to_string()))?;
                if let Ok(tx_id) = engine.ledger().latest_tx_id() {
                    self.emit_event(DaemonEventDto::VaultChanged { tx_id });
                }
                to_val(detail)
            }
            "tangthu.list_domains" => {
                let engine = self.lock_engine()?;
                let doms = engine.list_domains().map_err(|e| (-32000, e.to_string()))?;
                to_val(doms)
            }
            "tangthu.upsert_domain" => {
                if !caller_acl.direct_review_write {
                    return Err((-32003, "owner_ui required to manage domains".to_string()));
                }
                let p: UpsertDomainRequest = parse_params(params)?;
                let mut engine = self.lock_engine()?;
                let id = engine
                    .upsert_domain(
                        &p.slug,
                        &p.label,
                        &p.description,
                        p.parent_slug.as_deref(),
                        &principal.as_actor_str(),
                        &ProvenanceUri::new(format!("tangthu://domain/{}", p.slug)),
                    )
                    .map_err(|e| (-32000, e.to_string()))?;
                to_val(json!({ "id": id }))
            }
            "tangthu.list_concepts" => {
                let allowed = acls.effective_read_domains(principal, &[]);
                let engine = self.lock_engine()?;
                let concepts = engine
                    .list_concepts(allowed.as_ref())
                    .map_err(|e| (-32000, e.to_string()))?;
                to_val(concepts)
            }
            "tangthu.get_concept_history" => {
                let id: ObjectId =
                    parse_params(params.get("concept_id").cloned().unwrap_or(Value::Null))?;
                let engine = self.lock_engine()?;
                let history = engine
                    .get_concept_history(id)
                    .map_err(|e| (-32000, e.to_string()))?;
                to_val(history)
            }
            "tangthu.propose_concept" => {
                let p: ProposeConceptRequest = parse_params(params)?;
                if !caller_acl.can_propose(&p.domain) {
                    return Err((
                        -32003,
                        format!(
                            "principal '{}' is not permitted to propose into domain '{}'",
                            principal.as_actor_str(),
                            p.domain
                        ),
                    ));
                }
                if !caller_acl.direct_review_write {
                    for field in [
                        p.label.as_str(),
                        p.gloss.as_str(),
                        p.not_meaning.as_deref().unwrap_or(""),
                    ] {
                        if let ScreenVerdict::Blocked { reason } = screen_proposal(field) {
                            return Err((
                                -32004,
                                format!("proposal blocked by safety screen: {reason}"),
                            ));
                        }
                    }
                }
                let mut engine = self.lock_engine()?;
                let (node_id, claim_id) = engine
                    .propose_or_upsert_concept(
                        &p,
                        &principal.as_actor_str(),
                        caller_acl.direct_review_write,
                    )
                    .map_err(|e| (-32000, e.to_string()))?;
                if let Ok(tx_id) = engine.ledger().latest_tx_id() {
                    self.emit_event(DaemonEventDto::VaultChanged { tx_id });
                }
                to_val(json!({
                    "concept_id": node_id,
                    "claim_id": claim_id,
                    "status": if caller_acl.direct_review_write { "reviewed" } else { "draft" }
                }))
            }
            "tangthu.propose_claim" => {
                let p: ProposeClaimRequest = parse_params(params)?;
                if !caller_acl.can_propose(&p.domain) {
                    return Err((
                        -32003,
                        format!(
                            "principal '{}' is not permitted to propose into domain '{}'",
                            principal.as_actor_str(),
                            p.domain
                        ),
                    ));
                }
                if !caller_acl.direct_review_write {
                    for field in [
                        p.subject_slug.as_str(),
                        p.predicate_slug.as_str(),
                        p.object_slug.as_deref().unwrap_or(""),
                        p.text_value.as_deref().unwrap_or(""),
                    ] {
                        if let ScreenVerdict::Blocked { reason } = screen_proposal(field) {
                            return Err((
                                -32004,
                                format!("proposal blocked by safety screen: {reason}"),
                            ));
                        }
                    }
                }
                let mut engine = self.lock_engine()?;
                let claim_id = engine
                    .propose_claim(
                        &p,
                        &principal.as_actor_str(),
                        caller_acl.direct_review_write,
                    )
                    .map_err(|e| (-32000, e.to_string()))?;
                if let Ok(tx_id) = engine.ledger().latest_tx_id() {
                    self.emit_event(DaemonEventDto::VaultChanged { tx_id });
                }
                to_val(json!({
                    "claim_id": claim_id,
                    "status": if caller_acl.direct_review_write { "reviewed" } else { "draft" }
                }))
            }
            "tangthu.list_inbox" => {
                let engine = self.lock_engine()?;
                let items = engine.list_inbox().map_err(|e| (-32000, e.to_string()))?;
                to_val(items)
            }
            "tangthu.review_item" => {
                if !caller_acl.direct_review_write {
                    return Err((
                        -32003,
                        "owner_ui required to review Candidate Inbox".to_string(),
                    ));
                }
                let p: ReviewDecisionRequest = parse_params(params)?;
                let mut engine = self.lock_engine()?;
                let updated = engine
                    .review_inbox_item(
                        p.claim_id,
                        p.approve,
                        &principal.as_actor_str(),
                        p.note.as_deref(),
                    )
                    .map_err(|e| (-32000, e.to_string()))?;
                if updated {
                    if let Ok(tx_id) = engine.ledger().latest_tx_id() {
                        self.emit_event(DaemonEventDto::VaultChanged { tx_id });
                    }
                }
                to_val(json!({ "updated": updated }))
            }
            "tangthu.list_acls" => to_val(acls.list_all()),
            "tangthu.set_acl" => {
                if !caller_acl.direct_review_write {
                    return Err((-32003, "owner_ui required to modify Agent ACLs".to_string()));
                }
                let p: SetAclRequest = parse_params(params)?;
                let mut engine = self.lock_engine()?;
                let mut acls_guard = self
                    .acls
                    .lock()
                    .map_err(|_| (-32603, "ACL lock poisoned".to_string()))?;
                acls_guard
                    .set_policy(&mut engine, p.acl)
                    .map_err(|e| (-32000, e.to_string()))?;
                to_val(acls_guard.list_all())
            }
            "tangthu.list_library" => {
                let allowed = acls.effective_read_domains(principal, &[]);
                let engine = self.lock_engine()?;
                let docs = engine
                    .list_library_docs(allowed.as_ref())
                    .map_err(|e| (-32000, e.to_string()))?;
                to_val(docs)
            }
            "tangthu.index_library" => {
                let mut engine = self.lock_engine()?;
                let count = engine
                    .sync_all_library(&principal.as_actor_str())
                    .map_err(|e| (-32000, e.to_string()))?;
                if let Ok(tx_id) = engine.ledger().latest_tx_id() {
                    self.emit_event(DaemonEventDto::VaultChanged { tx_id });
                }
                to_val(json!({ "indexed_docs": count }))
            }
            "tangthu.get_neighbors" => {
                let p: NeighborsRequest = parse_params(params)?;
                let allowed = acls.effective_read_domains(principal, &[]);
                let engine = self.lock_engine()?;
                let nbr = engine
                    .get_neighbors(p.center_id, p.max_hops, p.as_of_time_ms, allowed.as_ref())
                    .map_err(|e| (-32000, e.to_string()))?;
                to_val(nbr)
            }
            "tangthu.query_datalog" => {
                let p: DatalogQueryRequest = parse_params(params)?;
                let allowed = acls.effective_read_domains(principal, &[]);
                let engine = self.lock_engine()?;
                let res = engine
                    .query_datalog(&p.program, &p.goal, p.as_of_time_ms, allowed.as_ref())
                    .map_err(|e| (-32002, e.to_string()))?;
                to_val(res)
            }
            "tangthu.forget_source_prefix" => {
                let p: ForgetRequest = parse_params(params)?;
                let mut engine = self.lock_engine()?;
                let report = engine
                    .forget_source_prefix(&p.source_prefix, &principal.as_actor_str())
                    .map_err(|e| (-32000, e.to_string()))?;
                if report.retracted_claim_count > 0 {
                    self.emit_event(DaemonEventDto::VaultChanged {
                        tx_id: report.retract_tx,
                    });
                }
                to_val(report)
            }
            "tangthu.embed" => {
                let p: EmbedRequest = parse_params(params)?;
                let engine = self.lock_engine()?;
                let mut vectors = Vec::with_capacity(p.texts.len());
                if p.is_query {
                    for t in &p.texts {
                        let v = engine
                            .embedder()
                            .embed_query(t)
                            .map_err(|e| (-32000, e.to_string()))?;
                        vectors.push(v.to_vec());
                    }
                } else {
                    let refs: Vec<&str> = p.texts.iter().map(String::as_str).collect();
                    let raw = engine
                        .embedder()
                        .embed_passages(&refs)
                        .map_err(|e| (-32000, e.to_string()))?;
                    for v in raw {
                        vectors.push(v.to_vec());
                    }
                }
                let resp = EmbedResponse {
                    model_id: engine.embedder().model_id().to_string(),
                    dimension: tangthu_store::EMBEDDING_DIM,
                    vectors,
                };
                to_val(resp)
            }
            "tangthu.focus_object" => {
                let p: FocusObjectRequest = parse_params(params)?;
                let uri = p.object_id.to_tangthu_uri();
                let has_live_subscriber = self.events.receiver_count() > 0;
                self.emit_event(DaemonEventDto::FocusObject {
                    object_id: p.object_id,
                    uri: uri.clone(),
                });
                let spawned_app = if has_live_subscriber {
                    false
                } else {
                    try_spawn_tangthu_app(&self.vault_root, &uri)
                };
                to_val(json!({
                    "focused": true,
                    "spawned_app": spawned_app,
                    "uri": uri
                }))
            }
            "tangthu.compact" => {
                let mut engine = self.lock_engine()?;
                engine
                    .compact_hot_index()
                    .map_err(|e| (-32000, e.to_string()))?;
                to_val(json!({ "compacted": true }))
            }
            "tangthu.inspect_object" => {
                let p: InspectObjectRequest = parse_params(params)?;
                let allowed = acls.effective_read_domains(principal, &[]);
                let engine = self.lock_engine()?;
                let info = engine
                    .inspect_object(p.object_id, allowed.as_ref())
                    .map_err(|e| (-32001, e.to_string()))?;
                to_val(info)
            }
            "tangthu.export_concepts_yaml" => {
                let p: ExportConceptsYamlRequest = parse_params(params)?;
                let engine = self.lock_engine()?;
                let resp = engine
                    .export_concepts_yaml(p.domain.as_deref())
                    .map_err(|e| (-32000, e.to_string()))?;
                to_val(resp)
            }
            "tangthu.import_concepts_yaml" => {
                if !caller_acl.direct_review_write {
                    return Err((
                        -32003,
                        "owner_ui required to bulk-import concepts YAML".to_string(),
                    ));
                }
                let p: ImportConceptsYamlRequest = parse_params(params)?;
                let mut engine = self.lock_engine()?;
                let resp = engine
                    .import_concepts_yaml(&p.yaml, &principal.as_actor_str(), true)
                    .map_err(|e| (-32000, e.to_string()))?;
                if let Ok(tx_id) = engine.ledger().latest_tx_id() {
                    self.emit_event(DaemonEventDto::VaultChanged { tx_id });
                }
                to_val(resp)
            }
            "tangthu.list_skills" => {
                let allowed = acls.effective_read_domains(principal, &[]);
                let engine = self.lock_engine()?;
                let skills = engine
                    .list_skills(allowed.as_ref())
                    .map_err(|e| (-32000, e.to_string()))?;
                to_val(skills)
            }
            "tangthu.propose_skill" => {
                let p: ProposeSkillRequest = parse_params(params)?;
                if !caller_acl.can_propose(&p.domain) {
                    return Err((
                        -32003,
                        format!(
                            "principal '{}' is not permitted to propose skill into domain '{}'",
                            principal.as_actor_str(),
                            p.domain
                        ),
                    ));
                }
                if !caller_acl.direct_review_write {
                    for field in [
                        p.name.as_str(),
                        p.description.as_str(),
                        p.markdown_body.as_str(),
                    ] {
                        if let ScreenVerdict::Blocked { reason } = screen_proposal(field) {
                            return Err((
                                -32004,
                                format!("skill proposal blocked by safety screen: {reason}"),
                            ));
                        }
                    }
                }
                let mut engine = self.lock_engine()?;
                let (skill_id, claim_id) = engine
                    .propose_or_upsert_skill(
                        &p,
                        &principal.as_actor_str(),
                        caller_acl.direct_review_write,
                    )
                    .map_err(|e| (-32000, e.to_string()))?;
                if let Ok(tx_id) = engine.ledger().latest_tx_id() {
                    self.emit_event(DaemonEventDto::VaultChanged { tx_id });
                }
                to_val(json!({
                    "skill_id": skill_id,
                    "claim_id": claim_id,
                    "status": if caller_acl.direct_review_write { "reviewed" } else { "draft" }
                }))
            }
            "tangthu.list_rule_slices" => {
                let allowed = acls.effective_read_domains(principal, &[]);
                let as_of = params.get("as_of_time_ms").and_then(Value::as_i64);
                let engine = self.lock_engine()?;
                let (verified, unreviewed) = engine
                    .list_cortex_rule_slices(allowed.as_ref(), as_of)
                    .map_err(|e| (-32000, e.to_string()))?;
                to_val(json!({
                    "verified": verified,
                    "unreviewed": unreviewed
                }))
            }
            "tangthu.propose_rule_slice" => {
                let mut p: ProposeRuleSliceRequest = parse_params(params)?;
                if !caller_acl.can_propose(&p.domain) {
                    return Err((
                        -32003,
                        format!(
                            "principal '{}' is not permitted to propose rule slice into domain '{}'",
                            principal.as_actor_str(),
                            p.domain
                        ),
                    ));
                }
                if p.gate_status == Some(CortexGateStatus::DraftFailedGate) {
                    return Err((
                        -32004,
                        "rule slice has gate_status=draft_failed_gate (Boundary 3)".to_string(),
                    ));
                }
                if !caller_acl.direct_review_write {
                    for field in [p.label.as_str(), p.slice_yaml.as_str()] {
                        if let ScreenVerdict::Blocked { reason } = screen_proposal(field) {
                            return Err((
                                -32004,
                                format!("rule slice blocked by safety screen: {reason}"),
                            ));
                        }
                    }
                }
                // Server-side 7-check compile gate when Cortex is installed and caller is not already `agent:cortex`.
                if principal.as_actor_str() != "agent:cortex" {
                    if let Ok(Some(outcome)) = cortex_companion::check_rule_slice_gate(
                        Some(&self.endpoint),
                        &p.slice_yaml,
                        p.support_sets_yaml.as_deref(),
                    ) {
                        if outcome.gate_status == CortexGateStatus::DraftFailedGate {
                            return Err((
                                -32004,
                                format!(
                                    "rule slice rejected by Cortex 7-check compile gate: {:?}",
                                    outcome.findings
                                ),
                            ));
                        }
                        if p.gate_status.is_none() || !caller_acl.direct_review_write {
                            p.gate_status = Some(CortexGateStatus::CompiledUnreviewed);
                        }
                        if p.head_slugs.is_empty() && !outcome.head_slugs.is_empty() {
                            p.head_slugs = outcome.head_slugs;
                        }
                        if p.input_slugs.is_empty() && !outcome.input_slugs.is_empty() {
                            p.input_slugs = outcome.input_slugs;
                        }
                    }
                }
                let mut engine = self.lock_engine()?;
                let (rule_id, claim_id) = engine
                    .propose_cortex_rule_slice(
                        &p,
                        &principal.as_actor_str(),
                        caller_acl.direct_review_write,
                    )
                    .map_err(|e| (-32002, e.to_string()))?;
                if let Ok(tx_id) = engine.ledger().latest_tx_id() {
                    self.emit_event(DaemonEventDto::VaultChanged { tx_id });
                }
                to_val(json!({
                    "rule_id": rule_id,
                    "claim_id": claim_id,
                    "status": if caller_acl.direct_review_write
                        && p.gate_status == Some(CortexGateStatus::CompiledVerified)
                    {
                        "reviewed"
                    } else {
                        "draft"
                    }
                }))
            }
            "tangthu.dispute_claim" => {
                let p: DisputeClaimRequest = parse_params(params)?;
                if !caller_acl.can_propose(&p.domain) {
                    return Err((
                        -32003,
                        format!(
                            "principal '{}' is not permitted to dispute claims in domain '{}'",
                            principal.as_actor_str(),
                            p.domain
                        ),
                    ));
                }
                if !caller_acl.direct_review_write {
                    for field in [
                        p.subject_slug.as_str(),
                        p.predicate_slug.as_str(),
                        p.object_slug.as_deref().unwrap_or(""),
                        p.text_value.as_deref().unwrap_or(""),
                        p.reason.as_deref().unwrap_or(""),
                    ] {
                        if let ScreenVerdict::Blocked { reason } = screen_proposal(field) {
                            return Err((
                                -32004,
                                format!("dispute blocked by safety screen: {reason}"),
                            ));
                        }
                    }
                }
                let mut engine = self.lock_engine()?;
                let cid = engine
                    .dispute_claim(&p, &principal.as_actor_str())
                    .map_err(|e| (-32002, e.to_string()))?;
                if let Ok(tx_id) = engine.ledger().latest_tx_id() {
                    self.emit_event(DaemonEventDto::VaultChanged { tx_id });
                }
                to_val(json!({ "disputing_claim_id": cid, "status": "draft" }))
            }
            "tangthu.resolve_dispute" => {
                if !caller_acl.direct_review_write {
                    return Err((
                        -32003,
                        "owner_ui required to resolve claim disputes".to_string(),
                    ));
                }
                let p: ResolveDisputeRequest = parse_params(params)?;
                let mut engine = self.lock_engine()?;
                let resolved = engine
                    .resolve_dispute(&p, &principal.as_actor_str())
                    .map_err(|e| (-32000, e.to_string()))?;
                if resolved {
                    if let Ok(tx_id) = engine.ledger().latest_tx_id() {
                        self.emit_event(DaemonEventDto::VaultChanged { tx_id });
                    }
                }
                to_val(json!({ "resolved": resolved }))
            }
            "tangthu.list_datalog_rules" => {
                let allowed = acls.effective_read_domains(principal, &[]);
                let engine = self.lock_engine()?;
                let rules = engine
                    .list_datalog_rules(allowed.as_ref())
                    .map_err(|e| (-32000, e.to_string()))?;
                to_val(rules)
            }
            "tangthu.save_datalog_rule" => {
                if !caller_acl.direct_review_write {
                    return Err((
                        -32003,
                        "owner_ui required to persist Stage 3 Datalog rules".to_string(),
                    ));
                }
                let p: SaveDatalogRuleRequest = parse_params(params)?;
                let mut engine = self.lock_engine()?;
                let rule_id = engine
                    .save_datalog_rule(&p, &principal.as_actor_str())
                    .map_err(|e| (-32002, e.to_string()))?;
                if let Ok(tx_id) = engine.ledger().latest_tx_id() {
                    self.emit_event(DaemonEventDto::VaultChanged { tx_id });
                }
                to_val(json!({ "rule_id": rule_id }))
            }
            "tangthu.retract_objects" => {
                let is_haily = matches!(
                    principal,
                    AgentPrincipal::Agent { name } if name == "haily"
                );
                if !caller_acl.direct_review_write && !is_haily {
                    return Err((
                        -32003,
                        "owner_ui or agent:haily required to retract objects".to_string(),
                    ));
                }
                let p: RetractObjectsRequest = parse_params(params)?;
                let mut engine = self.lock_engine()?;
                let rep = engine
                    .retract_objects(&p.object_ids, &principal.as_actor_str())
                    .map_err(|e| (-32000, e.to_string()))?;
                if rep.retracted_claim_count > 0 || rep.archived_node_count > 0 {
                    self.emit_event(DaemonEventDto::VaultChanged {
                        tx_id: rep.retract_tx,
                    });
                }
                to_val(rep)
            }
            "tangthu.cortex_status" => to_val(cortex_companion::cortex_status()),
            "tangthu.cortex_install" => {
                if !caller_acl.direct_review_write {
                    return Err((
                        -32003,
                        "owner_ui required to install or update Cortex companion".to_string(),
                    ));
                }
                let res = cortex_companion::install_cortex().map_err(|e| (-32000, e))?;
                to_val(res)
            }
            "tangthu.consult_cortex" => {
                let p: ConsultCortexRequest = parse_params(params)?;
                let allowed = acls.effective_read_domains(principal, &[]);
                let (verified, unreviewed) = {
                    let engine = self.lock_engine()?;
                    engine
                        .list_cortex_rule_slices(allowed.as_ref(), p.as_of_time_ms)
                        .map_err(|e| (-32000, e.to_string()))?
                };
                let ans = cortex_companion::consult_cortex(
                    Some(&self.endpoint),
                    &p,
                    &verified,
                    &unreviewed,
                )
                .map_err(|e| (-32002, e))?;
                Ok(ans)
            }
            other => Err((-32601, format!("method not found: {other}"))),
        }
    }

    fn lock_engine(&self) -> Result<std::sync::MutexGuard<'_, VaultEngine>, (i32, String)> {
        self.engine
            .lock()
            .map_err(|_| (-32603, "vault engine lock poisoned".to_string()))
    }
}

fn parse_params<T: serde::de::DeserializeOwned>(val: Value) -> Result<T, (i32, String)> {
    serde_json::from_value(val).map_err(|e| (-32602, format!("invalid params: {e}")))
}

fn to_val<T: serde::Serialize>(v: T) -> Result<Value, (i32, String)> {
    serde_json::to_value(v).map_err(|e| (-32603, format!("serialize error: {e}")))
}

/// Launches sibling `tangthu-app` detached with `--vault` and `--focus` when no live GUI
/// window is currently subscribed to daemon events (skipped under `cargo test`).
fn try_spawn_tangthu_app(vault_root: &Path, focus_uri: &str) -> bool {
    let Ok(cur_exe) = std::env::current_exe() else {
        return false;
    };
    let cur_str = cur_exe.to_string_lossy();
    if cur_str.contains("\\deps\\") || cur_str.contains("/deps/") {
        return false;
    }
    let bin_name = if cfg!(windows) {
        "tangthu-app.exe"
    } else {
        "tangthu-app"
    };
    let Some(app_bin) = cur_exe
        .parent()
        .map(|d| d.join(bin_name))
        .filter(|p| p.exists())
    else {
        return false;
    };
    std::process::Command::new(app_bin)
        .arg("--vault")
        .arg(vault_root)
        .arg("--focus")
        .arg(focus_uri)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}
