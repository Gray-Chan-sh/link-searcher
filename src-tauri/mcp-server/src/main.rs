mod api;
mod cli;
mod config;
mod expand;
mod format;
mod rrf;
mod tls;
mod tools;

use std::sync::Arc;

use anyhow::Context;
use clap::Parser;
use rmcp::transport::stdio;
use rmcp::ServiceExt;

use crate::api::Api;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args = cli::Args::parse();

    env_logger::Builder::new()
        .parse_filters(&args.log_level)
        .target(env_logger::Target::Stderr)
        .init();

    match run(args).await {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(e) => {
            // stderr only: stdout is the MCP protocol stream.
            eprintln!("[link-searcher-mcp] {e}");
            std::process::exit(1);
        }
    }
}

async fn run(args: cli::Args) -> anyhow::Result<bool> {
    let cfg = config::load().map_err(anyhow::Error::msg)?;
    let data_dir = config::resolved_data_dir(&cfg);

    #[cfg(debug_assertions)]
    let allow_legacy = args.dev_legacy_token;
    #[cfg(not(debug_assertions))]
    let allow_legacy = false;

    let env_web = std::env::var("LS_WEB_API_TOKEN").ok();
    let (token, source) = cli::pick_token(
        args.token.clone(),
        cfg.mcp_api_token.clone(),
        cfg.web_api_token.clone(),
        env_web,
        allow_legacy,
    )
    .map_err(anyhow::Error::msg)?;
    // Never log the token itself (or its length).
    log::info!("[MCP] token loaded from {source}");

    let raw_base = args
        .base_url
        .clone()
        .unwrap_or_else(|| "https://127.0.0.1:8443".to_string());
    let base = cli::strict_base_url(&raw_base).map_err(anyhow::Error::msg)?;

    #[cfg(debug_assertions)]
    let insecure_tls = args.dev_insecure_tls;
    #[cfg(not(debug_assertions))]
    let insecure_tls = false;

    let tls_config = if insecure_tls {
        log::warn!("[MCP] DEV ONLY: TLS certificate verification is disabled");
        None
    } else {
        let cert = config::tls_cert_path(&data_dir);
        Some(
            tls::pinned_config(&cert)
                .map_err(|e| {
                    anyhow::anyhow!(
                        "TLS 证书不可用（{}）：{e}；请先启动一次 Link-Searcher 生成证书",
                        cert.display()
                    )
                })?,
        )
    };

    let agent = api::build_agent(insecure_tls, tls_config);
    let api = Arc::new(api::Api::new(base, token, agent));

    if args.selftest {
        return run_selftest(&api, args.json).await;
    }

    let server = tools::LsServer::new(api);
    let service = server
        .serve(stdio())
        .await
        .context("failed to start MCP stdio service")?;
    service.waiting().await.context("MCP service ended with error")?;
    Ok(true)
}

async fn run_selftest(api: &Api, json: bool) -> anyhow::Result<bool> {
    let mut checks: Vec<(String, bool, String)> = Vec::new();

    match api.version() {
        Ok(v) => {
            let api_version = v.get("api_version").and_then(|x| x.as_u64());
            match api_version {
                Some(n) if n >= 1 => {
                    checks.push(("api_version".into(), true, format!("v{n}")));
                }
                Some(n) => {
                    checks.push((
                        "api_version".into(),
                        false,
                        format!("版本不兼容（{n} < 1），请升级 Link-Searcher"),
                    ));
                }
                None => {
                    // Legacy main app (P0 target): warn but continue.
                    checks.push((
                        "api_version".into(),
                        true,
                        "缺失（旧版本主程序；按 legacy 继续）".into(),
                    ));
                }
            }
        }
        Err(e) => checks.push(("api_version".into(), false, e.to_string())),
    }

    match api.index_status() {
        Ok(v) => {
            let total = v.get("total").and_then(|x| x.as_u64()).unwrap_or(0);
            let indexed = v.get("indexed").and_then(|x| x.as_u64()).unwrap_or(0);
            checks.push(("index_status".into(), true, format!("{indexed}/{total} 已索引")));
        }
        Err(e) => checks.push(("index_status".into(), false, e.to_string())),
    }

    let probe = api::SearchQuery {
        query: "测试".to_string(),
        limit: 1,
        page: 1,
        semantic: false,
        fuzzy: false,
        sort: "score".to_string(),
        sort_order: "desc".to_string(),
    };
    match api.search(&probe) {
        Ok(r) => checks.push(("search".into(), true, format!("{} 条候选", r.total))),
        Err(e) => checks.push(("search".into(), false, e.to_string())),
    }

    let ok = checks.iter().all(|(_, ok, _)| *ok);
    if json {
        let value = serde_json::json!({
            "ok": ok,
            "checks": checks.iter().map(|(name, ok, detail)| serde_json::json!({
                "name": name, "ok": ok, "detail": detail
            })).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string(&value)?);
    } else {
        for (name, ok, detail) in &checks {
            println!("[{}] {name}: {detail}", if *ok { "OK" } else { "FAIL" });
        }
    }
    Ok(ok)
}
