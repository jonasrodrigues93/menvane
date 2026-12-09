#![allow(
    clippy::manual_checked_ops,
    clippy::needless_borrows_for_generic_args,
    clippy::collapsible_if,
    clippy::identity_op,
    clippy::type_complexity,
    clippy::chunks_exact_to_as_chunks
)]
use menvane::{capture, config, daemon, hook, mcp, paths, protocol};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use paths::Paths;
use protocol::Request;
use std::time::Duration;

#[derive(Parser)]
#[command(name = "menvane", version, about = "Episódios de sessões de agentes de código")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Daemon,
    Mcp,
    Search {
        #[command(subcommand)]
        command: SearchCommand,
    },
    Import {
        #[arg(long, conflicts_with = "since")]
        all: bool,
        #[arg(long, conflicts_with = "all")]
        since: Option<String>,
        #[arg(long = "from", alias = "agent", value_delimiter = ',')]
        from: Vec<String>,
        #[arg(long)]
        project: Option<std::path::PathBuf>,
        #[arg(long)]
        dry_run: bool,
    },
    RebuildTurns,
    Status {
        #[arg(long)]
        json: bool,
    },
    Stop,
    Doctor,
    Ui {
        #[arg(long)]
        serve: bool,
    },
    Connect {
        agent: String,
        #[arg(long)]
        force: bool,
    },
    Disconnect {
        agent: String,
    },
    Metrics {
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        stage: Option<String>,
        #[arg(long)]
        json: bool,
    },
    #[command(hide = true)]
    Hook {
        agent: String,
        event: String,
    },
}

#[derive(Subcommand)]
enum SearchCommand {
    Episodes {
        query: String,
    },
    Episode {
        id: String,
    },
    Turn {
        id: String,
        #[arg(long)]
        start: Option<usize>,
        #[arg(long)]
        count: Option<usize>,
    },
}

fn main() {
    let cli = Cli::parse();
    let paths = Paths::from_env();
    if let Command::Hook { agent, event } = &cli.command {
        std::process::exit(hook::run(&paths, agent, event));
    }
    if let Err(error) = run(cli.command, &paths) {
        eprintln!("menvane: {error:#}");
        std::process::exit(1);
    }
}

fn run(command: Command, paths: &Paths) -> Result<()> {
    let config = config::AppConfig::load(paths)?;
    match command {
        Command::Daemon => daemon::run(paths, menvane::live::LiveConfig::new(paths)?),
        Command::Mcp => mcp::run(paths),
        Command::Search { command } => {
            let request = match command {
                SearchCommand::Episodes { query } => Request::Search { kind: "episodes".into(), query, limit: None },
                SearchCommand::Episode { id } => Request::GetEpisode { id },
                SearchCommand::Turn { id, start, count } => Request::OpenTurn { id, start, count },
            };
            let response =
                protocol::call(&paths.socket(), &request, Some(Duration::from_millis(config.delivery.timeout_ms)))?;
            if !response.ok {
                anyhow::bail!("{}", response.error.unwrap_or_default())
            }
            if let Some(text) = response
                .data
                .as_ref()
                .and_then(|d| d.as_str().or_else(|| d.get("text").and_then(|v| v.as_str())).map(String::from))
            {
                println!("{text}");
            } else {
                println!("{}", serde_json::to_string_pretty(&response.data)?);
            }
            Ok(())
        }
        Command::Import { all, since, from, project, dry_run } => {
            menvane::import::run(paths, &config, menvane::import::ImportOpts { all, since, from, project, dry_run })?;
            Ok(())
        }
        Command::RebuildTurns => {
            println!("turnos: {}", capture::reprocess_turns(paths, &config)?);
            Ok(())
        }
        Command::Status { json } => {
            let response = protocol::call(&paths.socket(), &Request::Status, Some(Duration::from_secs(2)))?;
            let data = response.data.context("resposta sem estado")?;
            if json {
                println!("{data}");
            } else {
                println!("daemon ativo (Etapa 8)");
            }
            Ok(())
        }
        Command::Stop => {
            protocol::call(&paths.socket(), &Request::Shutdown, Some(Duration::from_secs(2)))?;
            Ok(())
        }
        Command::Doctor => {
            let gateway = menvane_gateway::Gateway::new(
                config.embeddings.clone(),
                config.chat.clone(),
                config.embedding_prefixes.clone(),
            )?;
            println!("config válida; {}", if paths.socket().exists() { "socket presente" } else { "daemon parado" });
            let mut failed = false;
            let dimension = crate::capture::open_store(paths)
                .ok()
                .and_then(|store| store.last_embedding_info().ok().flatten())
                .map_or_else(|| "—".to_string(), |(_, _, dimension)| dimension.to_string());
            for (name, endpoint) in
                [("embeddings", menvane_gateway::Endpoint::Embeddings), ("chat", menvane_gateway::Endpoint::Chat)]
            {
                let check = gateway.check_connection(endpoint);
                if !check.reachable {
                    failed = true;
                    println!("{name}: erro: {}", check.error.unwrap_or_default());
                    continue;
                }
                let listed = match check.model_listed {
                    Some(true) => "listado",
                    _ => {
                        failed = true;
                        "NÃO listado"
                    }
                };
                let status = check.model_status.as_deref().map_or(String::new(), |value| {
                    format!("; estado={}", if value == "loaded" { "carregado" } else { "descarregado" })
                });
                let dim = if name == "embeddings" { format!("; dimensão={dimension}") } else { String::new() };
                println!(
                    "{name}: alcançável; modelo={} ({listed}){status}{dim}; latência={}ms",
                    check.model, check.latency_ms
                );
            }
            if failed {
                anyhow::bail!("verificação de conexão dos modelos falhou");
            }
            Ok(())
        }
        Command::Ui { serve } => {
            let url = format!("http://127.0.0.1:{}/", config.ui.port);
            println!("{url}");
            if serve {
                let gateway = menvane_gateway::Gateway::new(
                    config.embeddings.clone(),
                    config.chat.clone(),
                    config.embedding_prefixes.clone(),
                )
                .ok()
                .map(std::sync::Arc::new);
                let live = menvane::live::LiveConfig::new(paths)?;
                let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let _applier = menvane::live::spawn_applier(live.clone(), gateway.clone(), None, stop);
                let _server = menvane::web::start_live(paths.clone(), live, gateway, None, true)?;
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
            }
            Ok(())
        }
        Command::Connect { agent, force } => {
            let adapter = menvane_adapters::by_name(&agent).context("agente desconhecido")?;
            let binary = std::env::current_exe()?;
            let mcp_url = format!("http://127.0.0.1:{}/mcp", config.ui.port);
            let report = adapter
                .connect(&menvane_adapters::ConnectCtx { bin: binary, socket: paths.socket(), mcp_url }, force)?;
            println!("conectado: {}", report.path.display());
            if let Some(notes) = &report.notes {
                println!("{notes}");
            }
            Ok(())
        }
        Command::Disconnect { agent } => {
            let adapter = menvane_adapters::by_name(&agent).context("agente desconhecido")?;
            println!("{}", if adapter.disconnect()? { "desconectado" } else { "já desconectado" });
            Ok(())
        }
        Command::Metrics { since, stage, json } => {
            let since_ms = if let Some(s) = since {
                let dur = menvane_core::time::parse_duration_ms(&s)
                    .context("duração inválida para --since (ex: 30m, 2h, 7d)")?;
                Some(menvane_core::time::now_ms().saturating_sub(dur))
            } else {
                None
            };
            let store = crate::capture::open_store(paths)?;
            let report = store.metrics(since_ms, stage.as_deref())?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else if report.stages.is_empty() {
                println!("nenhuma métrica registrada no período");
            } else {
                for s in &report.stages {
                    println!("=== Stage: {} ===", s.stage);
                    println!("  Calls: {} ({} failures)", s.calls, s.failures);
                    println!(
                        "  Wall time: mean {:.1}ms, p50 {:.1}ms, p95 {:.1}ms, max {}ms",
                        s.wall_ms_mean, s.wall_ms_p50, s.wall_ms_p95, s.wall_ms_max
                    );
                    let prefill_str = s.prefill_tok_per_sec.map_or("—".to_string(), |v| format!("{v:.1} tok/s"));
                    let decode_str = s.decode_tok_per_sec.map_or("—".to_string(), |v| format!("{v:.1} tok/s"));
                    println!("  Prefill: {prefill_str}, Decode: {decode_str}");
                    let prompt_str = s.prompt_tokens_mean.map_or("—".to_string(), |v| format!("{v:.1} (mean)"));
                    let comp_str = s.completion_tokens_mean.map_or("—".to_string(), |v| format!("{v:.1} (mean)"));
                    println!("  Prompt tokens: {prompt_str}, Completion tokens: {comp_str}");
                    if let (Some(sec_ep), Some(chars_sec)) = (s.seconds_per_episode, s.input_chars_per_sec) {
                        println!("  Extract: {sec_ep:.2} s/episode, {chars_sec:.1} input chars/s");
                    }
                }
            }
            Ok(())
        }
        Command::Hook { .. } => unreachable!(),
    }
}
