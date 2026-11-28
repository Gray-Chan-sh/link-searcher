mod api;
mod cli;
mod config;
mod format;
mod tools;

use std::sync::Arc;

use anyhow::Context;
use clap::Parser;
use rmcp::transport::stdio;
use rmcp::ServiceExt;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args = cli::Args::parse();

    env_logger::Builder::new()
        .parse_filters(&args.log_level)
        .target(env_logger::Target::Stderr)
        .init();

    if let Err(e) = run(args).await {
        // stderr only: stdout is the MCP protocol stream.
        eprintln!("[link-searcher-mcp] {e}");
        std::process::exit(1);
    }
}

async fn run(args: cli::Args) -> anyhow::Result<()> {
    let cfg = config::load().map_err(anyhow::Error::msg)?;

    #[cfg(debug_assertions)]
    let allow_legacy = args.dev_legacy_token;
    #[cfg(not(debug_assertions))]
    let allow_legacy = false;

    let env_web = std::env::var("LS_WEB_API_TOKEN").ok();
    let (token, source) = cli::pick_token(
        args.token,
        cfg.mcp_api_token,
        cfg.web_api_token,
        env_web,
        allow_legacy,
    )
    .map_err(anyhow::Error::msg)?;
    // Never log the token itself (or its length).
    log::info!("[MCP] token loaded from {source}");

    let raw_base = args
        .base_url
        .unwrap_or_else(|| "https://127.0.0.1:8443".to_string());
    let base = cli::strict_base_url(&raw_base).map_err(anyhow::Error::msg)?;

    #[cfg(debug_assertions)]
    let insecure_tls = args.dev_insecure_tls;
    #[cfg(not(debug_assertions))]
    let insecure_tls = false;

    if insecure_tls {
        log::warn!("[MCP] DEV ONLY: TLS certificate verification is disabled");
    }

    let api = Arc::new(api::Api::new(base, token, insecure_tls));
    let server = tools::LsServer::new(api);

    let service = server
        .serve(stdio())
        .await
        .context("failed to start MCP stdio service")?;
    service.waiting().await.context("MCP service ended with error")?;
    Ok(())
}
