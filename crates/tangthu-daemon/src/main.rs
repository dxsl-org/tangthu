//! `tangthu-daemon` binary entrypoint.

#![forbid(unsafe_code)]

#[tokio::main]
async fn main() {
    tangthu_daemon::cli::run_cli().await;
}
