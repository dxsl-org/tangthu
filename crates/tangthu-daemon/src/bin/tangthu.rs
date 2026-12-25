//! `tangthu` CLI binary entrypoint (serves IPC daemon, MCP stdio, search, compact, backup, YAML dictionary, and Haily migration).

#![forbid(unsafe_code)]

#[tokio::main]
async fn main() {
    tangthu_daemon::cli::run_cli().await;
}
