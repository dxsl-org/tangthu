//! Clean-room MCP Server (Model Context Protocol `2025-06-18`) over JSON-RPC 2.0 stdio.
//!
//! Enforces Single-Owner RAM Authority: if a `tangthu-daemon serve` process is already running
//! on the vault's Local IPC endpoint, every MCP tool call is forwarded over IPC under
//! `AgentPrincipal::Agent { name }`. Otherwise it hosts `DaemonState` locally.

use crate::service::DaemonState;
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::sync::Arc;
use tangthu_types::ipc::StdIpcClient;
use tangthu_types::rpc::{
    ConsultCortexRequest, ContextRequest, ProposeClaimRequest, ProposeConceptRequest,
    ProposeRuleSliceRequest, ProposeSkillRequest, ReadNoteRequest, RpcRequest, SearchRequest,
};
use tangthu_types::{AgentPrincipal, ObjectId};

pub const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

pub enum McpBackend {
    Local(Arc<DaemonState>),
    RemoteIpc(StdIpcClient),
}

impl McpBackend {
    fn invoke(
        &self,
        method: &str,
        params: Value,
        principal: &AgentPrincipal,
    ) -> Result<Value, String> {
        match self {
            Self::Local(state) => {
                let resp = state.dispatch(RpcRequest {
                    jsonrpc: "2.0".to_string(),
                    id: 1,
                    method: method.to_string(),
                    principal: Some(principal.clone()),
                    params,
                });
                if let Some(err) = resp.error {
                    Err(err.message)
                } else {
                    Ok(resp.result.unwrap_or(Value::Null))
                }
            }
            Self::RemoteIpc(client) => client
                .call::<Value, Value>(method, &params)
                .map_err(|e| e.to_string()),
        }
    }
}

/// Returns the JSON Schema catalog of MCP tools exposed to Claude Code / Cursor / Codex / Antigravity / Haily.
pub fn mcp_tools_catalog() -> Value {
    json!({
        "tools": [
            {
                "name": "tangthu_search",
                "description": "Hybrid search (Vietnamese FTS5 + 768-dim Arrow vectors + CSR Personalized PageRank RRF) filtered by DomainAcl.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" },
                        "domains": { "type": "array", "items": { "type": "string" } },
                        "top_k": { "type": "integer", "minimum": 1, "maximum": 50 }
                    },
                    "required": ["query"]
                }
            },
            {
                "name": "tangthu_get_context",
                "description": "Returns a reasoned SubgraphContextBundle with matched concepts, not_meaning warnings, OWL 2 RL inferred claims, ProofLattice traces, contradictions, and missing slots.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" },
                        "domains": { "type": "array", "items": { "type": "string" } },
                        "max_hops": { "type": "integer", "minimum": 1, "maximum": 4 }
                    },
                    "required": ["query"]
                }
            },
            {
                "name": "tangthu_read_note",
                "description": "Reads a Markdown note and its O(1) CSR backlinks if permitted by DomainAcl.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "rel_path": { "type": "string" }
                    }
                }
            },
            {
                "name": "tangthu_propose_claim",
                "description": "Proposes a new atomic claim into the owner's Candidate Inbox (status=Draft). Never overwrites human notes directly.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "domain": { "type": "string" },
                        "subject_slug": { "type": "string" },
                        "predicate_slug": { "type": "string" },
                        "object_slug": { "type": "string" },
                        "text_value": { "type": "string" },
                        "confidence_bps": { "type": "integer", "minimum": 0, "maximum": 10000 },
                        "source_uri": { "type": "string" }
                    },
                    "required": ["domain", "subject_slug", "predicate_slug"]
                }
            },
            {
                "name": "tangthu_propose_concept",
                "description": "Proposes a new or updated Concept definition (gloss, not_meaning, disjoint_slugs, required_slot_slugs) into Candidate Inbox (status=Draft).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "slug": { "type": "string" },
                        "domain": { "type": "string" },
                        "label": { "type": "string" },
                        "gloss": { "type": "string" },
                        "not_meaning": { "type": "string" },
                        "parent_concept_slug": { "type": "string" },
                        "disjoint_slugs": { "type": "array", "items": { "type": "string" } },
                        "required_slot_slugs": { "type": "array", "items": { "type": "string" } },
                        "source_uri": { "type": "string" }
                    },
                    "required": ["slug", "domain", "label", "gloss"]
                }
            },
            {
                "name": "tangthu_propose_skill",
                "description": "Proposes a reusable SKILL.md entry into Candidate Inbox (status=Draft) after safety screening.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "slug": { "type": "string" },
                        "domain": { "type": "string" },
                        "name": { "type": "string" },
                        "description": { "type": "string" },
                        "markdown_body": { "type": "string" },
                        "source_uri": { "type": "string" }
                    },
                    "required": ["slug", "domain", "name", "description", "markdown_body"]
                }
            },
            {
                "name": "tangthu_propose_rule_slice",
                "description": "Proposes a monolithic Cortex YAML/JSON rule slice into Candidate Inbox (status=Draft, gate_status=compiled_unreviewed). Rejects draft_failed_gate slices.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "slug": { "type": "string" },
                        "domain": { "type": "string" },
                        "label": { "type": "string" },
                        "slice_yaml": { "type": "string" },
                        "gate_status": { "type": "string" },
                        "head_slugs": { "type": "array", "items": { "type": "string" } },
                        "input_slugs": { "type": "array", "items": { "type": "string" } },
                        "source_uri": { "type": "string" }
                    },
                    "required": ["slug", "domain", "label", "slice_yaml"]
                }
            },
            {
                "name": "tangthu_consult_cortex",
                "description": "Evaluates a normative goal via the optional Cortex Thinking Engine companion using 3-valued case-splitting (enforcing D-30 require_verified=true by default).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "base_id": { "type": "string" },
                        "goal": { "type": "string" },
                        "facts": { "type": "object" },
                        "require_verified": { "type": "boolean" },
                        "with_cases": { "type": "boolean" }
                    },
                    "required": ["goal"]
                }
            }
        ]
    })
}

/// Processes one JSON-RPC 2.0 MCP message and returns `Some(response)` for requests (`id` present)
/// or `None` for notifications.
pub fn handle_mcp_message(
    raw: &str,
    backend: &McpBackend,
    principal: &AgentPrincipal,
) -> Option<Value> {
    let msg: Value = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(e) => {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": format!("parse error: {e}") }
            }));
        }
    };

    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    // Notifications (no `id`) require no JSON-RPC response
    let id = id?;

    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {
                "tools": { "listChanged": false }
            },
            "serverInfo": {
                "name": "tangthu",
                "version": env!("CARGO_PKG_VERSION")
            }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(mcp_tools_catalog()),
        "tools/call" => {
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match execute_tool_call(tool_name, args, backend, principal) {
                Ok(payload) => {
                    let pretty = serde_json::to_string_pretty(&payload).unwrap_or_default();
                    Ok(json!({
                        "content": [{ "type": "text", "text": pretty }],
                        "isError": false
                    }))
                }
                Err(err_msg) => Ok(json!({
                    "content": [{ "type": "text", "text": err_msg }],
                    "isError": true
                })),
            }
        }
        other => Err((-32601, format!("unsupported MCP method '{other}'"))),
    };

    Some(match result {
        Ok(res) => json!({ "jsonrpc": "2.0", "id": id, "result": res }),
        Err((code, message)) => {
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
        }
    })
}

fn execute_tool_call(
    name: &str,
    args: Value,
    backend: &McpBackend,
    principal: &AgentPrincipal,
) -> Result<Value, String> {
    match name {
        "tangthu_search" => {
            let req: SearchRequest = serde_json::from_value(args).map_err(|e| e.to_string())?;
            backend.invoke(
                "tangthu.search",
                serde_json::to_value(req).unwrap(),
                principal,
            )
        }
        "tangthu_get_context" => {
            let req: ContextRequest = serde_json::from_value(args).map_err(|e| e.to_string())?;
            backend.invoke(
                "tangthu.get_context",
                serde_json::to_value(req).unwrap(),
                principal,
            )
        }
        "tangthu_read_note" => {
            let id = args
                .get("id")
                .and_then(Value::as_str)
                .map(ObjectId::from_hex)
                .transpose()
                .map_err(|e| e.to_string())?;
            let rel_path = args
                .get("rel_path")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let req = ReadNoteRequest { id, rel_path };
            backend.invoke(
                "tangthu.read_note",
                serde_json::to_value(req).unwrap(),
                principal,
            )
        }
        "tangthu_propose_claim" => {
            let req: ProposeClaimRequest =
                serde_json::from_value(args).map_err(|e| e.to_string())?;
            backend.invoke(
                "tangthu.propose_claim",
                serde_json::to_value(req).unwrap(),
                principal,
            )
        }
        "tangthu_propose_concept" => {
            let req: ProposeConceptRequest =
                serde_json::from_value(args).map_err(|e| e.to_string())?;
            backend.invoke(
                "tangthu.propose_concept",
                serde_json::to_value(req).unwrap(),
                principal,
            )
        }
        "tangthu_propose_skill" => {
            let req: ProposeSkillRequest =
                serde_json::from_value(args).map_err(|e| e.to_string())?;
            backend.invoke(
                "tangthu.propose_skill",
                serde_json::to_value(req).unwrap(),
                principal,
            )
        }
        "tangthu_propose_rule_slice" => {
            let req: ProposeRuleSliceRequest =
                serde_json::from_value(args).map_err(|e| e.to_string())?;
            backend.invoke(
                "tangthu.propose_rule_slice",
                serde_json::to_value(req).unwrap(),
                principal,
            )
        }
        "tangthu_consult_cortex" => {
            let req: ConsultCortexRequest =
                serde_json::from_value(args).map_err(|e| e.to_string())?;
            backend.invoke(
                "tangthu.consult_cortex",
                serde_json::to_value(req).unwrap(),
                principal,
            )
        }
        other => Err(format!("unknown MCP tool '{other}'")),
    }
}

/// Runs the newline-delimited JSON-RPC 2.0 MCP loop on `reader`/`writer` (stdio).
pub fn run_mcp_stdio<R: BufRead, W: Write>(
    reader: R,
    mut writer: W,
    backend: &McpBackend,
    principal: &AgentPrincipal,
) -> std::io::Result<()> {
    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(resp) = handle_mcp_message(trimmed, backend, principal) {
            let out = serde_json::to_string(&resp).unwrap_or_default();
            writeln!(writer, "{out}")?;
            writer.flush()?;
        }
    }
    Ok(())
}
