//! CLI & daemon entrypoint shared by both the `tangthu` and `tangthu-daemon` binaries.

use crate::ipc_server::run_ipc_server;
use crate::mcp::{run_mcp_stdio, McpBackend};
use crate::service::DaemonState;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::sync::Arc;
use tangthu_store::{migrate_from_haily, start_vault_watcher, VaultEngine};
use tangthu_types::ipc::{default_endpoint, StdIpcClient};
use tangthu_types::AgentPrincipal;

#[derive(Parser)]
#[command(
    name = "tangthu",
    version,
    about = "Tàng thư single-owner knowledge daemon, CLI & MCP server"
)]
struct Cli {
    /// Vault root directory (defaults to current working directory).
    #[arg(long, global = true)]
    vault: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run single-owner per-user Named Pipe / UDS IPC daemon + filesystem watcher + idle compaction.
    Serve {
        /// Optional custom IPC pipe/socket path.
        #[arg(long)]
        endpoint: Option<String>,
    },
    /// Run MCP 2025-06-18 JSON-RPC stdio server (auto-proxies over IPC if `serve` is running).
    Mcp {
        /// Caller agent identity enforced against DomainAcl (e.g. `claude-code`, `cursor`, `haily`).
        #[arg(long, default_value = "mcp-client")]
        agent: String,
    },
    /// Print vault status, latest tx_id, and Arrow hot-index readiness.
    Status,
    /// Run hybrid search (FTS5 + Arrow vectors + CSR PPR RRF) from the command line.
    Search {
        query: String,
        #[arg(long)]
        domain: Option<String>,
        #[arg(long, default_value_t = 10)]
        top_k: usize,
    },
    /// Force atomic compaction of `hot_index/graph_csr.arrow` and vector indices.
    Compact,
    /// Create a compact consistent backup of `ontology/ledger.sqlite` via `VACUUM INTO`.
    Backup { dest_dir: PathBuf },
    /// Non-destructively migrate general knowledge & precomputed e5-base vectors from `haily.db` (read-only).
    MigrateFromHaily {
        #[arg(long)]
        haily_db: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
    /// Export domains and reviewed concepts as portable YAML.
    ExportConcepts {
        #[arg(long)]
        domain: Option<String>,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Import domains and concepts from a YAML dictionary file.
    ImportConcepts { file: PathBuf },
}

fn resolve_vault(opt: Option<PathBuf>) -> PathBuf {
    opt.unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

pub async fn run_cli() {
    let cli = Cli::parse();
    let vault_root = resolve_vault(cli.vault);
    let endpoint = default_endpoint(&vault_root);

    let result: Result<(), String> = match cli.command.unwrap_or(Command::Status) {
        Command::Serve {
            endpoint: custom_ep,
        } => {
            let ep = custom_ep.unwrap_or(endpoint);
            run_serve(vault_root, ep).await
        }
        Command::Mcp { agent } => run_mcp(vault_root, endpoint, agent),
        Command::Status => {
            let client = StdIpcClient::new(&endpoint, AgentPrincipal::OwnerUi);
            if let Ok(st) = client.call::<_, tangthu_types::rpc::VaultStatusDto>(
                "tangthu.status",
                &serde_json::json!({}),
            ) {
                println!("{}", serde_json::to_string_pretty(&st).unwrap_or_default());
                Ok(())
            } else {
                VaultEngine::open(&vault_root)
                    .and_then(|e| e.status(&endpoint))
                    .map(|st| {
                        println!("{}", serde_json::to_string_pretty(&st).unwrap_or_default());
                    })
                    .map_err(|e| e.to_string())
            }
        }
        Command::Search {
            query,
            domain,
            top_k,
        } => {
            let client = StdIpcClient::new(&endpoint, AgentPrincipal::OwnerUi);
            if client.is_reachable() {
                let req = tangthu_types::rpc::SearchRequest {
                    query,
                    domains: domain.into_iter().collect(),
                    top_k,
                    as_of_time_ms: None,
                };
                client
                    .call::<_, Vec<tangthu_types::rpc::SearchHitDto>>("tangthu.search", &req)
                    .map(|hits| {
                        println!("{}", serde_json::to_string_pretty(&hits).unwrap_or_default());
                    })
                    .map_err(|e| e.to_string())
            } else {
                VaultEngine::open(&vault_root)
                    .and_then(|e| {
                        let dom_set = domain.map(|d| [d].into_iter().collect());
                        let hits = e.hybrid_search(&query, dom_set.as_ref(), top_k, None)?;
                        println!("{}", serde_json::to_string_pretty(&hits).unwrap_or_default());
                        Ok(())
                    })
                    .map_err(|e| e.to_string())
            }
        }
        Command::Compact => {
            let client = StdIpcClient::new(&endpoint, AgentPrincipal::OwnerUi);
            if client.is_reachable() {
                client
                    .call::<_, serde_json::Value>("tangthu.compact", &serde_json::json!({}))
                    .map(|_| println!("Compacted hot_index via running tangthu-daemon."))
                    .map_err(|e| e.to_string())
            } else {
                VaultEngine::open(&vault_root)
                    .and_then(|mut e| e.rebuild_hot_index())
                    .map(|_| println!("Compacted and rebuilt hot_index successfully."))
                    .map_err(|e| e.to_string())
            }
        }
        Command::Backup { dest_dir } => VaultEngine::open(&vault_root)
            .and_then(|e| {
                let target = dest_dir.join("ledger.sqlite");
                e.ledger().vacuum_backup_into(&target)?;
                println!("Backed up ledger to {}", target.display());
                Ok(())
            })
            .map_err(|e| e.to_string()),
        Command::MigrateFromHaily { haily_db, dry_run } => VaultEngine::open(&vault_root)
            .and_then(|mut e| migrate_from_haily(&haily_db, &mut e, dry_run))
            .map(|rep| {
                println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
            })
            .map_err(|e| e.to_string()),
        Command::ExportConcepts { domain, output } => {
            let client = StdIpcClient::new(&endpoint, AgentPrincipal::OwnerUi);
            let resp = if client.is_reachable() {
                client
                    .call::<_, tangthu_types::rpc::ExportConceptsYamlResponse>(
                        "tangthu.export_concepts_yaml",
                        &tangthu_types::rpc::ExportConceptsYamlRequest { domain },
                    )
                    .map_err(|e| e.to_string())
            } else {
                VaultEngine::open(&vault_root)
                    .and_then(|e| e.export_concepts_yaml(domain.as_deref()))
                    .map_err(|e| e.to_string())
            };
            resp.and_then(|r| {
                if let Some(path) = output {
                    std::fs::write(&path, &r.yaml).map_err(|e| e.to_string())?;
                    println!(
                        "Exported {} domains and {} concepts to {}",
                        r.domain_count,
                        r.concept_count,
                        path.display()
                    );
                } else {
                    print!("{}", r.yaml);
                }
                Ok(())
            })
        }
        Command::ImportConcepts { file } => std::fs::read_to_string(&file)
            .map_err(|e| e.to_string())
            .and_then(|yaml| {
                let client = StdIpcClient::new(&endpoint, AgentPrincipal::OwnerUi);
                if client.is_reachable() {
                    client
                        .call::<_, tangthu_types::rpc::ImportConceptsYamlResponse>(
                            "tangthu.import_concepts_yaml",
                            &tangthu_types::rpc::ImportConceptsYamlRequest { yaml },
                        )
                        .map_err(|e| e.to_string())
                } else {
                    VaultEngine::open(&vault_root)
                        .and_then(|mut e| e.import_concepts_yaml(&yaml, "owner_ui", true))
                        .map_err(|e| e.to_string())
                }
            })
            .map(|rep| {
                println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
            }),
    };

    if let Err(err) = result {
        eprintln!("tangthu error: {err}");
        std::process::exit(1);
    }
}

async fn run_serve(vault_root: PathBuf, endpoint: String) -> Result<(), String> {
    let state = DaemonState::open(&vault_root, endpoint.clone()).map_err(|e| e.to_string())?;
    eprintln!(
        "tangthu-daemon listening on {endpoint} (vault: {})",
        vault_root.display()
    );

    // Start Layer 0 filesystem watcher (`notes/` + `library/`)
    let (fs_tx, fs_rx) = std::sync::mpsc::channel::<PathBuf>();
    let layout = tangthu_store::VaultLayout::new(&vault_root);
    let _watcher = start_vault_watcher(&layout.notes_dir(), &layout.library_dir(), fs_tx)
        .map_err(|e| e.to_string())?;

    let watcher_state = Arc::clone(&state);
    std::thread::spawn(move || {
        while let Ok(path) = fs_rx.recv() {
            let _ = watcher_state.sync_changed_path(&path);
        }
    });

    // Background idle compaction worker (every 60s or >= 2000 delta mutations)
    let compact_state = Arc::clone(&state);
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let mut compact_shutdown = shutdown_rx.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            tokio::select! {
                _ = interval.tick() => {
                    let st = Arc::clone(&compact_state);
                    let _ = tokio::task::spawn_blocking(move || st.maybe_compact(2000)).await;
                }
                _ = compact_shutdown.changed() => {
                    if *compact_shutdown.borrow() {
                        break;
                    }
                }
            }
        }
    });

    // Ctrl-C graceful shutdown
    let sig_tx = shutdown_tx.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = sig_tx.send(true);
    });

    run_ipc_server(endpoint, state, shutdown_rx)
        .await
        .map_err(|e| e.to_string())
}

fn run_mcp(vault_root: PathBuf, endpoint: String, agent: String) -> Result<(), String> {
    let principal = AgentPrincipal::Agent { name: agent };
    let client = StdIpcClient::new(&endpoint, principal.clone());
    let backend = if client.is_reachable() {
        McpBackend::RemoteIpc(client)
    } else {
        let state = DaemonState::open(&vault_root, endpoint).map_err(|e| e.to_string())?;
        McpBackend::Local(state)
    };
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    run_mcp_stdio(stdin.lock(), stdout.lock(), &backend, &principal).map_err(|e| e.to_string())
}
