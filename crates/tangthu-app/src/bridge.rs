//! Thin background std-thread IPC bridge connecting `tangthu-app` (Lipos) exclusively to
//! `tangthu-daemon` over Named Pipe / UDS via `tangthu_types::ipc::StdIpcClient` and pumping
//! UI updates back onto the Lipos UI thread through `App::channel`.

use crate::graph_paint::{
    set_graph_click_callback, set_graph_model, GraphCanvasModel, PaintGraphEdge, PaintGraphNode,
};
use crate::pdf_raster::update_page_preview;
use crate::ui_logic::{active_wikilink_prefix, apply_wikilink_completion, parse_domain_csv};
use crate::{
    TangthuShell, UiAclItem, UiBacklinkItem, UiConceptItem, UiDatalogRuleItem, UiDomainItem,
    UiGraphEdgeItem, UiInboxItem, UiLibraryItem, UiNoteItem, UiSearchHit,
};
use lipos::prelude::*;
use lipos::widgets::MarkdownSource;
use serde_json::json;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;
use tangthu_types::ipc::{canonical_tangthu_bin_dir, default_endpoint, StdIpcClient};
use tangthu_types::rpc::{
    ConceptSummaryDto, ConceptVersionDto, CortexCompanionStatusDto, CortexInstallResultDto,
    DaemonEventDto, DatalogQueryRequest, DatalogQueryResultDto, DisputeClaimRequest, DomainDto,
    ExportConceptsYamlRequest, ExportConceptsYamlResponse, ImportConceptsYamlRequest,
    ImportConceptsYamlResponse, InboxItemDto, InspectObjectRequest, LibraryDocDto, NeighborhoodDto,
    NeighborsRequest, NoteDetailDto, NoteSummaryDto, ObjectInspectionDto, ProposeConceptRequest,
    ReadNoteRequest, ResolveDisputeRequest, ReviewDecisionRequest, SaveDatalogRuleRequest,
    SearchHitDto, SearchRequest, SetAclRequest, StoredDatalogRuleDto, UpsertDomainRequest,
    VaultStatusDto, WriteNoteRequest,
};
use tangthu_types::{AgentPrincipal, DomainAcl, ObjectId};

fn model_from_vec<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    let model = VecModel::new();
    for item in items {
        model.push(item);
    }
    ModelRc::new(model)
}

pub enum RpcCommand {
    RefreshAll,
    SearchPalette(String),
    InspectFocus(ObjectId),
    ReadNote(ObjectId),
    WriteNote(WriteNoteRequest),
    LoadNeighbors {
        center_id: ObjectId,
        as_of: Option<i64>,
    },
    RunDatalog {
        program: String,
        goal: String,
    },
    SaveDatalogRule(SaveDatalogRuleRequest),
    UpsertDomain(UpsertDomainRequest),
    LoadConceptHistory {
        id: ObjectId,
        label: String,
    },
    CreateConcept(ProposeConceptRequest),
    ExportConceptsYaml,
    ImportConceptsYaml(String),
    RescanLibrary,
    ReviewInbox {
        claim_id: ObjectId,
        approve: bool,
    },
    ResolveDispute {
        disputing_claim_id: ObjectId,
        keep_challenger: bool,
    },
    CreateDispute(DisputeClaimRequest),
    SaveAcl(DomainAcl),
    InstallCortex,
}

pub enum UiUpdate {
    Status(String),
    FullRefresh {
        status: VaultStatusDto,
        notes: Vec<NoteSummaryDto>,
        domains: Vec<DomainDto>,
        concepts: Vec<ConceptSummaryDto>,
        library: Vec<LibraryDocDto>,
        inbox: Vec<InboxItemDto>,
        acls: Vec<DomainAcl>,
        datalog_rules: Vec<StoredDatalogRuleDto>,
        cortex: Box<CortexCompanionStatusDto>,
    },
    CortexInstalled(Result<CortexInstallResultDto, String>),
    PaletteHits(Vec<SearchHitDto>),
    NoteLoaded(NoteDetailDto),
    NeighborsLoaded(NeighborhoodDto),
    DatalogResult(DatalogQueryResultDto),
    ConceptHistoryLoaded {
        label: String,
        versions: Vec<ConceptVersionDto>,
    },
    YamlExported(ExportConceptsYamlResponse),
    ObjectInspected(ObjectInspectionDto),
    FocusDeepLink(ObjectId),
}

/// Auto-spawns sibling `tangthu-daemon serve --vault <vault>` if no daemon is listening yet.
pub fn ensure_daemon_running(vault_root: &Path, endpoint: &str) {
    let probe = StdIpcClient::new(endpoint, AgentPrincipal::OwnerUi);
    if probe.is_reachable() {
        return;
    }
    let daemon_name = if cfg!(windows) {
        "tangthu-daemon.exe"
    } else {
        "tangthu-daemon"
    };
    let candidate = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join(daemon_name)))
        .filter(|p| p.exists())
        .or_else(|| {
            let p = canonical_tangthu_bin_dir().join(daemon_name);
            p.exists().then_some(p)
        })
        .unwrap_or_else(|| PathBuf::from(daemon_name));

    let mut cmd = std::process::Command::new(candidate);
    cmd.arg("serve")
        .arg("--vault")
        .arg(vault_root)
        .arg("--endpoint")
        .arg(endpoint)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = cmd.spawn();

    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(100));
        if probe.is_reachable() {
            break;
        }
    }
}

/// Wires all UI callbacks and background IPC worker + event subscriber threads into `app` & `ui`.
pub fn wire_ipc_bridge(
    app: &mut App,
    ui: &TangthuShell,
    md_source: MarkdownSource,
    vault_root: PathBuf,
    initial_focus: Option<ObjectId>,
) {
    let endpoint = default_endpoint(&vault_root);
    ensure_daemon_running(&vault_root, &endpoint);

    let notes_cache: Rc<RefCell<Vec<NoteSummaryDto>>> = Rc::new(RefCell::new(Vec::new()));
    let lib_cache: Rc<RefCell<Vec<LibraryDocDto>>> = Rc::new(RefCell::new(Vec::new()));
    let current_note_id: Rc<RefCell<Option<ObjectId>>> = Rc::new(RefCell::new(None));
    let current_graph_center: Rc<RefCell<Option<ObjectId>>> = Rc::new(RefCell::new(None));
    let all_wikilink_slugs: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

    let (cmd_tx, cmd_rx) = mpsc::channel::<RpcCommand>();

    let ui_for_ch = ui.clone();
    let notes_cache_ch = Rc::clone(&notes_cache);
    let lib_cache_ch = Rc::clone(&lib_cache);
    let note_id_ch = Rc::clone(&current_note_id);
    let graph_id_ch = Rc::clone(&current_graph_center);
    let slugs_ch = Rc::clone(&all_wikilink_slugs);
    let md_ch = md_source.clone();
    let cmd_tx_ch = cmd_tx.clone();

    let channel = app.channel(move |upd: UiUpdate| {
        apply_ui_update(
            &ui_for_ch,
            &md_ch,
            &notes_cache_ch,
            &lib_cache_ch,
            &note_id_ch,
            &graph_id_ch,
            &slugs_ch,
            &cmd_tx_ch,
            upd,
        );
    });

    // Dedicated RPC worker thread
    let rpc_ep = endpoint.clone();
    let rpc_sender = channel.clone();
    std::thread::spawn(move || {
        let client = StdIpcClient::new(rpc_ep, AgentPrincipal::OwnerUi);
        while let Ok(cmd) = cmd_rx.recv() {
            match handle_rpc_command(&client, cmd) {
                Ok(upd) => {
                    if !rpc_sender.send(upd) {
                        break;
                    }
                }
                Err(msg) => {
                    if !rpc_sender.send(UiUpdate::Status(format!("IPC: {msg}"))) {
                        break;
                    }
                }
            }
        }
    });

    // Dedicated event subscriber thread (separate pipe handle — avoids Windows overlapped contention)
    let ev_ep = endpoint;
    let ev_sender = channel;
    let ev_cmd_tx = cmd_tx.clone();
    std::thread::spawn(move || {
        let sub = StdIpcClient::new(ev_ep, AgentPrincipal::OwnerUi);
        let _ = sub.subscribe_events(|ev| match ev {
            DaemonEventDto::FocusObject { object_id, .. } => {
                ev_sender.send(UiUpdate::FocusDeepLink(object_id))
            }
            DaemonEventDto::VaultChanged { .. } => {
                let _ = ev_cmd_tx.send(RpcCommand::RefreshAll);
                true
            }
        });
    });

    // Wire `.lipos` callbacks -> `RpcCommand`
    wire_ui_callbacks(
        ui,
        md_source,
        cmd_tx.clone(),
        notes_cache,
        lib_cache,
        current_note_id,
        current_graph_center,
        all_wikilink_slugs,
    );

    let _ = cmd_tx.send(RpcCommand::RefreshAll);
    if let Some(oid) = initial_focus {
        let _ = cmd_tx.send(RpcCommand::InspectFocus(oid));
    }
}

/// Wires interactive UI callbacks for both live daemon mode and headless `lipos::testing::Harness` tests.
#[allow(clippy::too_many_arguments)]
pub fn wire_ui_callbacks(
    ui: &TangthuShell,
    md_source: MarkdownSource,
    cmd_tx: mpsc::Sender<RpcCommand>,
    notes_cache: Rc<RefCell<Vec<NoteSummaryDto>>>,
    lib_cache: Rc<RefCell<Vec<LibraryDocDto>>>,
    current_note_id: Rc<RefCell<Option<ObjectId>>>,
    current_graph_center: Rc<RefCell<Option<ObjectId>>>,
    all_wikilink_slugs: Rc<RefCell<Vec<String>>>,
) {
    // Palette search & jump
    {
        let tx = cmd_tx.clone();
        ui.on_palette_search(move |q| {
            let _ = tx.send(RpcCommand::SearchPalette(q));
        });
    }
    {
        let ui_c = ui.clone();
        let tx = cmd_tx.clone();
        ui.on_palette_pick(move |idx| {
            if let Some(hit) = ui_c.palette_hits.value().get(idx as usize) {
                if let Ok(oid) = ObjectId::from_hex(&hit.id) {
                    if hit.kind == "document" {
                        ui_c.active_tab.set(0);
                        let _ = tx.send(RpcCommand::ReadNote(oid));
                    } else if hit.kind == "concept" {
                        ui_c.active_tab.set(2);
                    } else {
                        ui_c.active_tab.set(1);
                    }
                    let _ = tx.send(RpcCommand::LoadNeighbors {
                        center_id: oid,
                        as_of: None,
                    });
                }
            }
        });
    }

    // Markdown Studio callbacks
    {
        let ui_c = ui.clone();
        let cache = Rc::clone(&notes_cache);
        ui.on_note_filter_changed(move |query| {
            apply_filtered_notes(&ui_c, &cache.borrow(), &query);
        });
    }
    {
        let ui_c = ui.clone();
        let tx = cmd_tx.clone();
        ui.on_note_selected(move |idx| {
            if let Some(item) = ui_c.notes.value().get(idx as usize) {
                if let Ok(oid) = ObjectId::from_hex(&item.id) {
                    let _ = tx.send(RpcCommand::ReadNote(oid));
                    let _ = tx.send(RpcCommand::LoadNeighbors {
                        center_id: oid,
                        as_of: None,
                    });
                }
            }
        });
    }
    {
        let ui_c = ui.clone();
        let md_c = md_source.clone();
        let cur_id = Rc::clone(&current_note_id);
        ui.on_note_new(move || {
            *cur_id.borrow_mut() = None;
            ui_c.note_title.set("Ghi chú mới".to_string());
            ui_c.note_domain.set("general".to_string());
            ui_c.note_rel_path.set("ghi-chu-moi.md".to_string());
            ui_c.note_tags.set(String::new());
            ui_c.note_concepts.set(String::new());
            ui_c.note_body.set("# Ghi chú mới\n\n".to_string());
            md_c.set("# Ghi chú mới\n\n");
        });
    }
    {
        let ui_c = ui.clone();
        let tx = cmd_tx.clone();
        let cur_id = Rc::clone(&current_note_id);
        ui.on_note_save(move || {
            let req = WriteNoteRequest {
                id: *cur_id.borrow(),
                rel_path: ui_c.note_rel_path.value(),
                title: ui_c.note_title.value(),
                domain: ui_c.note_domain.value(),
                markdown: ui_c.note_body.value(),
                tags: parse_domain_csv(&ui_c.note_tags.value()),
                concepts: parse_domain_csv(&ui_c.note_concepts.value()),
            };
            let _ = tx.send(RpcCommand::WriteNote(req));
        });
    }
    {
        let ui_c = ui.clone();
        let md_c = md_source.clone();
        let slugs_c = Rc::clone(&all_wikilink_slugs);
        ui.on_note_body_edited(move |text| {
            md_c.set(&text);
            if let Some(prefix) = active_wikilink_prefix(&text) {
                let low = prefix.to_lowercase();
                let matches: Vec<String> = slugs_c
                    .borrow()
                    .iter()
                    .filter(|s| s.to_lowercase().contains(&low))
                    .take(6)
                    .cloned()
                    .collect();
                ui_c.wikilink_candidates.set(model_from_vec(matches));
                ui_c.wikilink_open.set(true);
            } else {
                ui_c.wikilink_open.set(false);
            }
        });
    }
    {
        let ui_c = ui.clone();
        let md_c = md_source;
        ui.on_wikilink_picked(move |slug| {
            let updated = apply_wikilink_completion(&ui_c.note_body.value(), &slug);
            md_c.set(&updated);
            ui_c.note_body.set(updated);
            ui_c.wikilink_open.set(false);
        });
    }
    {
        let tx = cmd_tx.clone();
        ui.on_backlink_clicked(move |id_str| {
            if let Ok(oid) = ObjectId::from_hex(&id_str) {
                let _ = tx.send(RpcCommand::ReadNote(oid));
                let _ = tx.send(RpcCommand::LoadNeighbors {
                    center_id: oid,
                    as_of: None,
                });
            }
        });
    }

    // Graph & Datalog callbacks (including click-to-recenter on canvas node pills)
    {
        let ui_c = ui.clone();
        let tx = cmd_tx.clone();
        set_graph_click_callback(move |oid| {
            let as_of = ui_c.graph_as_of.value().trim().parse::<i64>().ok();
            let _ = tx.send(RpcCommand::LoadNeighbors {
                center_id: oid,
                as_of,
            });
        });
    }
    {
        let ui_c = ui.clone();
        let tx = cmd_tx.clone();
        let center_c = Rc::clone(&current_graph_center);
        ui.on_graph_refresh(move || {
            if let Some(cid) = *center_c.borrow() {
                let as_of = ui_c.graph_as_of.value().trim().parse::<i64>().ok();
                let _ = tx.send(RpcCommand::LoadNeighbors {
                    center_id: cid,
                    as_of,
                });
            }
        });
    }
    {
        let ui_c = ui.clone();
        let tx = cmd_tx.clone();
        ui.on_datalog_run(move || {
            let _ = tx.send(RpcCommand::RunDatalog {
                program: ui_c.datalog_program.value(),
                goal: ui_c.datalog_goal.value(),
            });
        });
    }
    {
        let ui_c = ui.clone();
        let tx = cmd_tx.clone();
        ui.on_datalog_save_rule(move || {
            let slug = ui_c.new_rule_slug.value().trim().to_string();
            let program = ui_c.datalog_program.value();
            if slug.is_empty() || program.trim().is_empty() {
                return;
            }
            let label = ui_c.new_rule_label.value();
            let _ = tx.send(RpcCommand::SaveDatalogRule(SaveDatalogRuleRequest {
                slug: slug.clone(),
                domain: ui_c.new_rule_domain.value(),
                label: if label.trim().is_empty() { slug } else { label },
                program,
            }));
            ui_c.new_rule_slug.set(String::new());
            ui_c.new_rule_label.set(String::new());
        });
    }
    {
        let ui_c = ui.clone();
        ui.on_datalog_pick_rule(move |idx| {
            if let Some(rule) = ui_c.saved_datalog_rules.value().get(idx as usize) {
                ui_c.datalog_program.set(rule.program);
            }
        });
    }

    // Concept & Domain Dictionary callbacks
    {
        let ui_c = ui.clone();
        let tx = cmd_tx.clone();
        ui.on_domain_create(move || {
            let slug = ui_c.new_domain_slug.value().trim().to_string();
            if slug.is_empty() {
                return;
            }
            let label_raw = ui_c.new_domain_label.value();
            let label = if label_raw.trim().is_empty() {
                slug.clone()
            } else {
                label_raw.trim().to_string()
            };
            let _ = tx.send(RpcCommand::UpsertDomain(UpsertDomainRequest {
                slug,
                label,
                description: String::new(),
                parent_slug: None,
            }));
            ui_c.new_domain_slug.set(String::new());
            ui_c.new_domain_label.set(String::new());
        });
    }
    {
        let ui_c = ui.clone();
        let tx = cmd_tx.clone();
        ui.on_concept_selected(move |idx| {
            if let Some(c) = ui_c.concepts.value().get(idx as usize) {
                if let Ok(oid) = ObjectId::from_hex(&c.id) {
                    let _ = tx.send(RpcCommand::LoadConceptHistory {
                        id: oid,
                        label: c.label.clone(),
                    });
                    let _ = tx.send(RpcCommand::LoadNeighbors {
                        center_id: oid,
                        as_of: None,
                    });
                }
            }
        });
    }
    {
        let ui_c = ui.clone();
        let tx = cmd_tx.clone();
        ui.on_concept_create(move || {
            let slug = ui_c.new_concept_slug.value();
            let label = ui_c.new_concept_label.value();
            let gloss = ui_c.new_concept_gloss.value();
            if slug.trim().is_empty() || gloss.trim().is_empty() {
                return;
            }
            let nm = ui_c.new_concept_not_meaning.value();
            let parent = ui_c.new_concept_parent.value();
            let _ = tx.send(RpcCommand::CreateConcept(ProposeConceptRequest {
                slug,
                domain: ui_c.new_concept_domain.value(),
                label: if label.trim().is_empty() {
                    ui_c.new_concept_slug.value()
                } else {
                    label
                },
                gloss,
                not_meaning: (!nm.trim().is_empty()).then_some(nm),
                parent_concept_slug: (!parent.trim().is_empty()).then_some(parent),
                disjoint_slugs: parse_domain_csv(&ui_c.new_concept_disjoint.value()),
                required_slot_slugs: parse_domain_csv(&ui_c.new_concept_slots.value()),
                source_uri: Some("tangthu://ui/concept-editor".to_string()),
                gate_status: None,
            }));
        });
    }
    {
        let tx = cmd_tx.clone();
        ui.on_concept_export_yaml(move || {
            let _ = tx.send(RpcCommand::ExportConceptsYaml);
        });
    }
    {
        let ui_c = ui.clone();
        let tx = cmd_tx.clone();
        ui.on_concept_import_yaml(move || {
            let yaml = ui_c.yaml_io_text.value();
            if !yaml.trim().is_empty() {
                let _ = tx.send(RpcCommand::ImportConceptsYaml(yaml));
            }
        });
    }

    // PDF / Library callbacks
    {
        let ui_c = ui.clone();
        let cache = Rc::clone(&lib_cache);
        ui.on_library_select(move |idx| {
            let docs = cache.borrow();
            if let Some(doc) = docs.get(idx as usize) {
                ui_c.lib_page_index.set(0);
                ui_c.lib_page_count.set(doc.page_count.max(1) as i32);
                let excerpt = doc.preview_pages.first().cloned().unwrap_or_default();
                update_page_preview(&doc.title, 1, doc.page_count.max(1), &excerpt);
                ui_c.lib_page_text.set(excerpt);
            }
        });
    }
    {
        let ui_c = ui.clone();
        let cache = lib_cache;
        ui.on_library_page_delta(move |delta| {
            let sel = ui_c.selected_lib.value();
            if sel < 0 {
                return;
            }
            let docs = cache.borrow();
            if let Some(doc) = docs.get(sel as usize) {
                let total = doc.page_count.max(1) as i32;
                let next = (ui_c.lib_page_index.value() + delta).clamp(0, total - 1);
                ui_c.lib_page_index.set(next);
                let excerpt = doc
                    .preview_pages
                    .get(next as usize)
                    .cloned()
                    .unwrap_or_default();
                update_page_preview(&doc.title, (next + 1) as usize, total as usize, &excerpt);
                ui_c.lib_page_text.set(excerpt);
            }
        });
    }
    {
        let tx = cmd_tx.clone();
        ui.on_library_rescan(move || {
            let _ = tx.send(RpcCommand::RescanLibrary);
        });
    }

    // Inbox, Disputes & Agent ACL callbacks
    {
        let tx = cmd_tx.clone();
        ui.on_inbox_decide(move |claim_id_str, approve, is_disputed| {
            if let Ok(claim_id) = ObjectId::from_hex(&claim_id_str) {
                if is_disputed {
                    let _ = tx.send(RpcCommand::ResolveDispute {
                        disputing_claim_id: claim_id,
                        keep_challenger: approve,
                    });
                } else {
                    let _ = tx.send(RpcCommand::ReviewInbox { claim_id, approve });
                }
            }
        });
    }
    {
        let ui_c = ui.clone();
        let tx = cmd_tx.clone();
        ui.on_dispute_create(move || {
            let Ok(target_claim_id) = ObjectId::from_hex(ui_c.dispute_target_id.value().trim())
            else {
                ui_c.status_line
                    .set("claim_id gốc không hợp lệ (cần 32 ký tự hex).".to_string());
                return;
            };
            let subject = ui_c.dispute_subject.value().trim().to_string();
            let predicate = ui_c.dispute_predicate.value().trim().to_string();
            let val = ui_c.dispute_value.value().trim().to_string();
            if subject.is_empty() || predicate.is_empty() || val.is_empty() {
                return;
            }
            let _ = tx.send(RpcCommand::CreateDispute(DisputeClaimRequest {
                target_claim_id,
                domain: ui_c.dispute_domain.value(),
                subject_slug: subject,
                predicate_slug: predicate,
                object_slug: None,
                text_value: Some(val),
                reason: Some("Tranh chấp từ giao diện Tàng thư".to_string()),
                source_uri: Some("tangthu://ui/dispute".to_string()),
            }));
            ui_c.dispute_target_id.set(String::new());
            ui_c.dispute_value.set(String::new());
        });
    }
    {
        let ui_c = ui.clone();
        let tx = cmd_tx.clone();
        ui.on_acl_save(move || {
            let agent_name = ui_c.edit_acl_agent.value().trim().to_string();
            if agent_name.is_empty() {
                return;
            }
            let acl = DomainAcl {
                principal: AgentPrincipal::Agent { name: agent_name },
                read_domains: parse_domain_csv(&ui_c.edit_acl_read.value()),
                propose_domains: parse_domain_csv(&ui_c.edit_acl_propose.value()),
                direct_review_write: false,
            };
            let _ = tx.send(RpcCommand::SaveAcl(acl));
        });
    }
    {
        let ui_c = ui.clone();
        let tx = cmd_tx.clone();
        ui.on_cortex_install(move || {
            ui_c.cortex_busy.set(true);
            ui_c.cortex_status_text
                .set("Đang tải & xác minh SHA-256 cho Cortex…".to_string());
            let _ = tx.send(RpcCommand::InstallCortex);
        });
    }
    {
        let tx = cmd_tx;
        ui.on_refresh_all(move || {
            let _ = tx.send(RpcCommand::RefreshAll);
        });
    }
}

fn handle_rpc_command(client: &StdIpcClient, cmd: RpcCommand) -> Result<UiUpdate, String> {
    match cmd {
        RpcCommand::RefreshAll => fetch_full_refresh(client),
        RpcCommand::SearchPalette(query) => {
            let hits: Vec<SearchHitDto> = client
                .call(
                    "tangthu.search",
                    &SearchRequest {
                        query,
                        domains: Vec::new(),
                        top_k: 12,
                        as_of_time_ms: None,
                    },
                )
                .map_err(|e| e.to_string())?;
            Ok(UiUpdate::PaletteHits(hits))
        }
        RpcCommand::InspectFocus(object_id) => {
            let info: ObjectInspectionDto = client
                .call(
                    "tangthu.inspect_object",
                    &InspectObjectRequest { object_id },
                )
                .map_err(|e| e.to_string())?;
            Ok(UiUpdate::ObjectInspected(info))
        }
        RpcCommand::ReadNote(id) => {
            let detail: NoteDetailDto = client
                .call(
                    "tangthu.read_note",
                    &ReadNoteRequest {
                        id: Some(id),
                        rel_path: None,
                    },
                )
                .map_err(|e| e.to_string())?;
            Ok(UiUpdate::NoteLoaded(detail))
        }
        RpcCommand::WriteNote(req) => {
            let detail: NoteDetailDto = client
                .call("tangthu.write_note", &req)
                .map_err(|e| e.to_string())?;
            Ok(UiUpdate::NoteLoaded(detail))
        }
        RpcCommand::LoadNeighbors { center_id, as_of } => {
            let nbr: NeighborhoodDto = client
                .call(
                    "tangthu.get_neighbors",
                    &NeighborsRequest {
                        center_id,
                        max_hops: 2,
                        as_of_time_ms: as_of,
                    },
                )
                .map_err(|e| e.to_string())?;
            Ok(UiUpdate::NeighborsLoaded(nbr))
        }
        RpcCommand::RunDatalog { program, goal } => {
            let res: DatalogQueryResultDto = client
                .call(
                    "tangthu.query_datalog",
                    &DatalogQueryRequest {
                        program,
                        goal,
                        as_of_time_ms: None,
                    },
                )
                .map_err(|e| e.to_string())?;
            Ok(UiUpdate::DatalogResult(res))
        }
        RpcCommand::SaveDatalogRule(req) => {
            let _: serde_json::Value = client
                .call("tangthu.save_datalog_rule", &req)
                .map_err(|e| e.to_string())?;
            fetch_full_refresh(client)
        }
        RpcCommand::UpsertDomain(req) => {
            let _: serde_json::Value = client
                .call("tangthu.upsert_domain", &req)
                .map_err(|e| e.to_string())?;
            fetch_full_refresh(client)
        }
        RpcCommand::LoadConceptHistory { id, label } => {
            let versions: Vec<ConceptVersionDto> = client
                .call("tangthu.get_concept_history", &json!({ "concept_id": id }))
                .map_err(|e| e.to_string())?;
            Ok(UiUpdate::ConceptHistoryLoaded { label, versions })
        }
        RpcCommand::CreateConcept(req) => {
            let _: serde_json::Value = client
                .call("tangthu.propose_concept", &req)
                .map_err(|e| e.to_string())?;
            fetch_full_refresh(client)
        }
        RpcCommand::ExportConceptsYaml => {
            let resp: ExportConceptsYamlResponse = client
                .call(
                    "tangthu.export_concepts_yaml",
                    &ExportConceptsYamlRequest { domain: None },
                )
                .map_err(|e| e.to_string())?;
            Ok(UiUpdate::YamlExported(resp))
        }
        RpcCommand::ImportConceptsYaml(yaml) => {
            let _: ImportConceptsYamlResponse = client
                .call(
                    "tangthu.import_concepts_yaml",
                    &ImportConceptsYamlRequest { yaml },
                )
                .map_err(|e| e.to_string())?;
            fetch_full_refresh(client)
        }
        RpcCommand::RescanLibrary => {
            let _: serde_json::Value = client
                .call("tangthu.index_library", &json!({}))
                .map_err(|e| e.to_string())?;
            fetch_full_refresh(client)
        }
        RpcCommand::ReviewInbox { claim_id, approve } => {
            let _: serde_json::Value = client
                .call(
                    "tangthu.review_item",
                    &ReviewDecisionRequest {
                        claim_id,
                        approve,
                        note: None,
                    },
                )
                .map_err(|e| e.to_string())?;
            fetch_full_refresh(client)
        }
        RpcCommand::ResolveDispute {
            disputing_claim_id,
            keep_challenger,
        } => {
            let _: serde_json::Value = client
                .call(
                    "tangthu.resolve_dispute",
                    &ResolveDisputeRequest {
                        disputing_claim_id,
                        keep_challenger,
                        note: None,
                    },
                )
                .map_err(|e| e.to_string())?;
            fetch_full_refresh(client)
        }
        RpcCommand::CreateDispute(req) => {
            let _: serde_json::Value = client
                .call("tangthu.dispute_claim", &req)
                .map_err(|e| e.to_string())?;
            fetch_full_refresh(client)
        }
        RpcCommand::SaveAcl(acl) => {
            let _: serde_json::Value = client
                .call("tangthu.set_acl", &SetAclRequest { acl })
                .map_err(|e| e.to_string())?;
            fetch_full_refresh(client)
        }
        RpcCommand::InstallCortex => {
            let res: Result<CortexInstallResultDto, String> = client
                .call("tangthu.cortex_install", &json!({}))
                .map_err(|e| e.to_string());
            Ok(UiUpdate::CortexInstalled(res))
        }
    }
}

fn fetch_full_refresh(client: &StdIpcClient) -> Result<UiUpdate, String> {
    let status: VaultStatusDto = client
        .call("tangthu.status", &json!({}))
        .map_err(|e| e.to_string())?;
    let notes: Vec<NoteSummaryDto> = client
        .call("tangthu.list_notes", &json!({}))
        .map_err(|e| e.to_string())?;
    let domains: Vec<DomainDto> = client
        .call("tangthu.list_domains", &json!({}))
        .map_err(|e| e.to_string())?;
    let concepts: Vec<ConceptSummaryDto> = client
        .call("tangthu.list_concepts", &json!({}))
        .map_err(|e| e.to_string())?;
    let library: Vec<LibraryDocDto> = client
        .call("tangthu.list_library", &json!({}))
        .map_err(|e| e.to_string())?;
    let inbox: Vec<InboxItemDto> = client
        .call("tangthu.list_inbox", &json!({}))
        .map_err(|e| e.to_string())?;
    let acls: Vec<DomainAcl> = client
        .call("tangthu.list_acls", &json!({}))
        .map_err(|e| e.to_string())?;
    let datalog_rules: Vec<StoredDatalogRuleDto> = client
        .call("tangthu.list_datalog_rules", &json!({}))
        .unwrap_or_default();
    let cortex: CortexCompanionStatusDto = client
        .call("tangthu.cortex_status", &json!({}))
        .unwrap_or_default();
    Ok(UiUpdate::FullRefresh {
        status,
        notes,
        domains,
        concepts,
        library,
        inbox,
        acls,
        datalog_rules,
        cortex: Box::new(cortex),
    })
}

pub fn apply_filtered_notes(ui: &TangthuShell, all_notes: &[NoteSummaryDto], query: &str) {
    let q = query.trim().to_lowercase();
    let ui_notes: Vec<UiNoteItem> = all_notes
        .iter()
        .filter(|n| {
            q.is_empty()
                || n.title.to_lowercase().contains(&q)
                || n.domain.to_lowercase().contains(&q)
                || n.rel_path.to_lowercase().contains(&q)
        })
        .map(|n| UiNoteItem {
            id: n.id.to_hex(),
            title: n.title.clone(),
            domain: n.domain.clone(),
            rel_path: n.rel_path.clone(),
            backlinks: n.backlink_count as i32,
        })
        .collect();
    ui.notes.set(model_from_vec(ui_notes));
}

#[allow(clippy::too_many_arguments)]
fn apply_ui_update(
    ui: &TangthuShell,
    md_source: &MarkdownSource,
    notes_cache: &Rc<RefCell<Vec<NoteSummaryDto>>>,
    lib_cache: &Rc<RefCell<Vec<LibraryDocDto>>>,
    current_note_id: &Rc<RefCell<Option<ObjectId>>>,
    current_graph_center: &Rc<RefCell<Option<ObjectId>>>,
    all_wikilink_slugs: &Rc<RefCell<Vec<String>>>,
    cmd_tx: &mpsc::Sender<RpcCommand>,
    upd: UiUpdate,
) {
    match upd {
        UiUpdate::Status(msg) => ui.status_line.set(msg),
        UiUpdate::FullRefresh {
            status,
            notes,
            domains,
            concepts,
            library,
            inbox,
            acls,
            datalog_rules,
            cortex,
        } => {
            ui.cortex_installed.set(cortex.installed);
            ui.cortex_busy.set(false);
            let cortex_label = if cortex.running {
                format!(
                    "Đang chạy (v{}) • {} quy tắc đã duyệt",
                    cortex.version.as_deref().unwrap_or("?"),
                    cortex.verified_rule_count
                )
            } else if cortex.installed {
                format!(
                    "Đã cài đặt (v{}, bật tự động khi cần)",
                    cortex.version.as_deref().unwrap_or("0.1.0")
                )
            } else {
                "Chưa cài đặt (tùy chọn — Tàng thư vẫn hoạt động độc lập)".to_string()
            };
            ui.cortex_status_text.set(cortex_label);
            ui.status_line.set(format!(
                "tx #{} • {} nút • {} mệnh đề • {} hộp thư AI • CSR {}",
                status.latest_tx.0,
                status.node_count,
                status.claim_count,
                status.draft_inbox_count,
                if status.graph_csr_ready {
                    "mmap OK"
                } else {
                    "đang dựng"
                }
            ));

            let mut slugs = Vec::new();
            for n in &notes {
                slugs.push(n.slug.clone());
            }
            for c in &concepts {
                if !slugs.contains(&c.slug) {
                    slugs.push(c.slug.clone());
                }
            }
            *all_wikilink_slugs.borrow_mut() = slugs;

            *notes_cache.borrow_mut() = notes.clone();
            let active_filter = ui.note_filter.value();
            apply_filtered_notes(ui, &notes, &active_filter);

            let ui_domains: Vec<UiDomainItem> = domains
                .iter()
                .map(|d| UiDomainItem {
                    slug: d.slug.clone(),
                    label: d.label.clone(),
                    description: d.description.clone(),
                })
                .collect();
            ui.domains.set(model_from_vec(ui_domains));

            let ui_concepts: Vec<UiConceptItem> = concepts
                .iter()
                .map(|c| UiConceptItem {
                    id: c.id.to_hex(),
                    slug: c.slug.clone(),
                    domain: c.domain.clone(),
                    label: c.label.clone(),
                    gloss: c.gloss.clone(),
                    not_meaning: c.not_meaning.clone().unwrap_or_default(),
                    version: c.version as i32,
                })
                .collect();
            ui.concepts.set(model_from_vec(ui_concepts));

            *lib_cache.borrow_mut() = library.clone();
            let ui_libs: Vec<UiLibraryItem> = library
                .iter()
                .map(|l| UiLibraryItem {
                    id: l.id.to_hex(),
                    title: l.title.clone(),
                    rel_path: l.rel_path.clone(),
                    chunks: l.chunk_count as i32,
                    pages: l.page_count as i32,
                })
                .collect();
            ui.library_docs.set(model_from_vec(ui_libs));

            let ui_inbox: Vec<UiInboxItem> = inbox
                .iter()
                .map(|i| UiInboxItem {
                    claim_id: i.claim_id.to_hex(),
                    summary: format!(
                        "{} — {} → {}",
                        i.subject_label, i.predicate_label, i.value_summary
                    ),
                    domain: i.domain_slug.clone(),
                    actor: i.actor_principal.clone(),
                    source_uri: i.source_uri.clone(),
                    gate_badge: i
                        .gate_status
                        .map(|g| format!("[{}]", g.as_slug()))
                        .unwrap_or_default(),
                    is_disputed: i.is_disputed,
                })
                .collect();
            ui.inbox_items.set(model_from_vec(ui_inbox));

            let ui_rules: Vec<UiDatalogRuleItem> = datalog_rules
                .iter()
                .map(|r| UiDatalogRuleItem {
                    slug: r.slug.clone(),
                    domain: r.domain.clone(),
                    label: r.label.clone(),
                    program: r.program.clone(),
                })
                .collect();
            ui.saved_datalog_rules.set(model_from_vec(ui_rules));

            let ui_acls: Vec<UiAclItem> = acls
                .iter()
                .map(|a| UiAclItem {
                    actor: a.principal.as_actor_str(),
                    read_domains: a.read_domains.join(", "),
                    propose_domains: a.propose_domains.join(", "),
                    direct_write: a.direct_review_write,
                })
                .collect();
            ui.acl_items.set(model_from_vec(ui_acls));
        }
        UiUpdate::CortexInstalled(res) => {
            ui.cortex_busy.set(false);
            match res {
                Ok(info) => {
                    ui.cortex_installed.set(true);
                    ui.cortex_status_text
                        .set(format!("Đã cài Cortex v{} ({})", info.version, info.source));
                    ui.status_line.set(format!(
                        "Đã cài Cortex v{} tại {}",
                        info.version, info.binary_path
                    ));
                    let _ = cmd_tx.send(RpcCommand::RefreshAll);
                }
                Err(err) => {
                    ui.cortex_status_text
                        .set(format!("Cài đặt thất bại: {err}"));
                }
            }
        }
        UiUpdate::PaletteHits(hits) => {
            let ui_hits: Vec<UiSearchHit> = hits
                .into_iter()
                .map(|h| UiSearchHit {
                    id: h.object_id.to_hex(),
                    kind: h.kind_slug,
                    title: h.title,
                    domain: h.domain_slug,
                    snippet: h.snippet,
                })
                .collect();
            ui.palette_hits.set(model_from_vec(ui_hits));
        }
        UiUpdate::NoteLoaded(detail) => {
            *current_note_id.borrow_mut() = Some(detail.id);
            ui.note_title.set(detail.title);
            ui.note_domain.set(detail.domain);
            ui.note_rel_path.set(detail.rel_path);
            ui.note_tags.set(detail.tags.join(", "));
            ui.note_concepts.set(detail.concepts.join(", "));
            md_source.set(&detail.markdown);
            ui.note_body.set(detail.markdown);
            let bls: Vec<UiBacklinkItem> = detail
                .backlinks
                .into_iter()
                .map(|b| UiBacklinkItem {
                    id: b.id.to_hex(),
                    title: b.title,
                    rel_path: b.rel_path,
                })
                .collect();
            ui.backlinks.set(model_from_vec(bls));
            let inf: Vec<String> = detail
                .inferred_claims
                .into_iter()
                .map(|ic| {
                    format!(
                        "{} —[{}]→ {} ({:.0}%)",
                        ic.subject_label,
                        ic.predicate_label,
                        ic.object_label,
                        ic.proof.confidence_bps as f32 / 100.0
                    )
                })
                .collect();
            ui.note_inferred.set(model_from_vec(inf));
        }
        UiUpdate::NeighborsLoaded(nbr) => {
            if let Some(center) = &nbr.center {
                *current_graph_center.borrow_mut() = Some(center.id);
                ui.graph_center_label
                    .set(format!("{} ({})", center.label, center.domain_slug));
            }
            let center_id = nbr.center.as_ref().map(|c| c.id);
            let contradicted: std::collections::HashSet<ObjectId> =
                nbr.contradictions.iter().map(|c| c.subject_id).collect();
            let mut idx_map = std::collections::HashMap::new();
            let mut paint_nodes = Vec::new();
            for n in &nbr.nodes {
                idx_map.insert(n.id, paint_nodes.len());
                paint_nodes.push(PaintGraphNode {
                    id: n.id,
                    label: n.label.clone(),
                    is_center: Some(n.id) == center_id,
                    has_contradiction: contradicted.contains(&n.id),
                });
            }
            let mut paint_edges = Vec::new();
            let mut ui_edges = Vec::new();
            for e in &nbr.edges {
                if let (Some(&fi), Some(&ti)) =
                    (idx_map.get(&e.source_id), idx_map.get(&e.target_id))
                {
                    paint_edges.push(PaintGraphEdge {
                        from_idx: fi,
                        to_idx: ti,
                        predicate_label: e.predicate_label.clone(),
                        inferred: e.inferred,
                    });
                }
                let proof_text = e
                    .proof
                    .as_ref()
                    .map(|p| {
                        format!(
                            "Độ tin cậy: {:.1}%\nHiệu lực: {:?}..{:?}\nChứng cứ gốc ({}): {:?}",
                            p.confidence_bps as f32 / 100.0,
                            p.validity.valid_from,
                            p.validity.valid_until,
                            p.support_claim_ids.len(),
                            p.support_claim_ids
                        )
                    })
                    .unwrap_or_else(|| "Không có vết chứng minh.".to_string());
                ui_edges.push(UiGraphEdgeItem {
                    label: format!(
                        "{} ({:.0}%)",
                        e.predicate_label,
                        e.confidence_bps as f32 / 100.0
                    ),
                    proof_text,
                    inferred: e.inferred,
                });
            }
            set_graph_model(GraphCanvasModel {
                nodes: paint_nodes,
                edges: paint_edges,
            });
            ui.graph_edges.set(model_from_vec(ui_edges));
            ui.graph_redraw_tick.update(|t| *t += 1);

            let mut alerts = Vec::new();
            for c in nbr.contradictions {
                alerts.push(format!(
                    "Mâu thuẫn: {} thuộc cả {} và {}",
                    c.subject_label, c.concept_a_label, c.concept_b_label
                ));
            }
            for m in nbr.missing_slots {
                alerts.push(format!(
                    "Thiếu slot: {} ({}) thiếu '{}'",
                    m.subject_label, m.concept_label, m.missing_slot_label
                ));
            }
            ui.integrity_alerts.set(model_from_vec(alerts));
        }
        UiUpdate::DatalogResult(res) => {
            let mut text = format!(
                "Cột: [{}] • {} dòng ({:.2} ms)\n",
                res.columns.join(", "),
                res.rows.len(),
                res.elapsed_ms
            );
            for row in res.rows.iter().take(20) {
                text.push_str(&format!("  • {}\n", row.join(" | ")));
            }
            ui.datalog_output.set(text);
        }
        UiUpdate::ConceptHistoryLoaded { label, versions } => {
            if versions.is_empty() {
                ui.concept_history_text
                    .set(format!("{label}: chưa có lịch sử phiên bản."));
            } else {
                let mut lines = vec![format!("Lịch sử phiên bản của \"{label}\":")];
                for v in versions {
                    lines.push(format!(
                        "• v{} [{:?}] {:?}..{:?} — {}",
                        v.version, v.status, v.validity.valid_from, v.validity.valid_until, v.gloss
                    ));
                }
                ui.concept_history_text.set(lines.join("\n"));
            }
        }
        UiUpdate::YamlExported(resp) => {
            ui.yaml_io_text.set(resp.yaml);
            ui.yaml_io_open.set(true);
            ui.status_line.set(format!(
                "Đã xuất YAML: {} lĩnh vực, {} khái niệm",
                resp.domain_count, resp.concept_count
            ));
        }
        UiUpdate::ObjectInspected(info) => {
            ui.status_line.set(format!(
                "Đang xem [{}] {} ({})",
                info.kind_slug, info.label, info.domain_slug
            ));
            if info.is_draft_claim {
                ui.active_tab.set(4);
                let _ = cmd_tx.send(RpcCommand::RefreshAll);
            } else if info.kind_slug == "document" && info.is_library_doc {
                ui.active_tab.set(3);
                let docs = lib_cache.borrow();
                if let Some((idx, doc)) = docs
                    .iter()
                    .enumerate()
                    .find(|(_, d)| d.id == info.object_id)
                {
                    ui.selected_lib.set(idx as i32);
                    ui.lib_page_index.set(0);
                    ui.lib_page_count.set(doc.page_count.max(1) as i32);
                    let excerpt = doc.preview_pages.first().cloned().unwrap_or_default();
                    update_page_preview(&doc.title, 1, doc.page_count.max(1), &excerpt);
                    ui.lib_page_text.set(excerpt);
                }
            } else if info.kind_slug == "document" {
                ui.active_tab.set(0);
                let _ = cmd_tx.send(RpcCommand::ReadNote(info.object_id));
                let _ = cmd_tx.send(RpcCommand::LoadNeighbors {
                    center_id: info.object_id,
                    as_of: None,
                });
            } else if info.kind_slug == "concept" {
                ui.active_tab.set(2);
                let _ = cmd_tx.send(RpcCommand::LoadConceptHistory {
                    id: info.object_id,
                    label: info.label,
                });
                let _ = cmd_tx.send(RpcCommand::LoadNeighbors {
                    center_id: info.object_id,
                    as_of: None,
                });
            } else {
                ui.active_tab.set(1);
                let center = info.subject_id.unwrap_or(info.object_id);
                let _ = cmd_tx.send(RpcCommand::LoadNeighbors {
                    center_id: center,
                    as_of: None,
                });
            }
        }
        UiUpdate::FocusDeepLink(oid) => {
            ui.status_line
                .set(format!("Mở liên kết sâu {}", oid.to_tangthu_uri()));
            let _ = cmd_tx.send(RpcCommand::InspectFocus(oid));
        }
    }
}
