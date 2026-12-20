//! Command line: `serve`, `gen-key` and `check`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use axum::Router;
use axum::middleware;
use axum::routing::get;
use clap::{Parser, Subcommand};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use seznam_email_mcp::auth::{self, ApiKey};
use seznam_email_mcp::config::MailConfig;
use seznam_email_mcp::imap;
use seznam_email_mcp::tags::TagStore;
use seznam_email_mcp::telemetry;
use seznam_email_mcp::tools::MailTools;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serve the MCP endpoint at /mcp.
    Serve(ServeArgs),
    /// Print a new random API key.
    GenKey,
    /// Log in to IMAP and list folders, to check the credentials.
    Check(MailArgs),
}

#[derive(clap::Args)]
struct MailArgs {
    /// Full Seznam address, e.g. jan.novak@seznam.cz.
    #[arg(long, env = "SEZNAM_EMAIL")]
    email: String,
    /// Mailbox password, or an application password with two-factor login.
    #[arg(long, env = "SEZNAM_PASSWORD", hide_env_values = true)]
    password: Option<String>,
    /// File holding the password, e.g. a systemd credential. Used when
    /// `SEZNAM_PASSWORD` is not set.
    #[arg(long, env = "SEZNAM_PASSWORD_FILE")]
    password_file: Option<PathBuf>,
    /// Display name on outgoing mail.
    #[arg(long, env = "SEZNAM_FROM_NAME")]
    from_name: Option<String>,
    #[arg(long, env = "SEZNAM_IMAP_HOST", default_value = "imap.seznam.cz")]
    imap_host: String,
    #[arg(long, env = "SEZNAM_IMAP_PORT", default_value_t = 993)]
    imap_port: u16,
    #[arg(long, env = "SEZNAM_SMTP_HOST", default_value = "smtp.seznam.cz")]
    smtp_host: String,
    #[arg(long, env = "SEZNAM_SMTP_PORT", default_value_t = 465)]
    smtp_port: u16,
    /// Append a copy of each sent message to the Sent folder.
    #[arg(long, env = "SEZNAM_SAVE_SENT", default_value_t = true, action = clap::ArgAction::Set)]
    save_sent: bool,
}

impl MailArgs {
    fn into_config(self) -> Result<MailConfig> {
        let password = match (self.password, &self.password_file) {
            (Some(p), _) => p,
            (None, Some(path)) => std::fs::read_to_string(path)
                .with_context(|| format!("reading the password from {}", path.display()))?
                .trim_end_matches(['\r', '\n'])
                .to_string(),
            (None, None) => bail!("set SEZNAM_PASSWORD or SEZNAM_PASSWORD_FILE"),
        };
        if password.is_empty() {
            bail!("the Seznam password is empty");
        }
        Ok(MailConfig {
            email: self.email,
            password,
            from_name: self.from_name,
            imap_host: self.imap_host,
            imap_port: self.imap_port,
            smtp_host: self.smtp_host,
            smtp_port: self.smtp_port,
            save_sent: self.save_sent,
        })
    }
}

#[derive(clap::Args)]
struct ServeArgs {
    #[command(flatten)]
    mail: MailArgs,
    /// Key MCP clients must send as `Authorization: Bearer <key>` or `X-API-Key`.
    #[arg(long, env = "MCP_API_KEY", hide_env_values = true)]
    api_key: String,
    /// Address to listen on. Keep it on loopback behind Caddy.
    #[arg(long, env = "LISTEN", default_value = "127.0.0.1:8790")]
    listen: SocketAddr,
    /// Public host names Caddy serves this on, comma-separated. The MCP
    /// endpoint rejects other Host headers besides loopback.
    #[arg(long, env = "PUBLIC_HOST", value_delimiter = ',')]
    public_host: Vec<String>,
    /// Directory for the tag list (`tags.json`). systemd's `StateDirectory=`
    /// sets `STATE_DIRECTORY`.
    #[arg(long, env = "STATE_DIRECTORY", default_value = ".")]
    state_dir: PathBuf,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    // Before the runtime starts and after it ends: the OTLP exporters use a
    // blocking HTTP client that panics on a runtime thread.
    let telemetry = telemetry::init("info,rmcp=warn")?;
    let result = tokio::runtime::Runtime::new()
        .context("starting the async runtime")?
        .block_on(run(cli));
    telemetry.shutdown();
    result
}

async fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::GenKey => {
            #[expect(clippy::print_stdout, reason = "the key is the command's output")]
            {
                println!("{}", auth::generate_key());
            }
            Ok(())
        }
        Command::Check(mail) => check(mail.into_config()?).await,
        Command::Serve(args) => serve(args).await,
    }
}

async fn check(cfg: MailConfig) -> Result<()> {
    let mut imap = imap::Imap::connect(&cfg).await?;
    let folders = imap.folders().await;
    imap.logout().await;
    for f in folders? {
        let role = f.special.map_or_default(|s| format!(" [{}]", s.label()));
        tracing::info!("folder: {}{role}", f.name);
    }
    tracing::info!("IMAP login works for {}", cfg.email);
    Ok(())
}

async fn serve(args: ServeArgs) -> Result<()> {
    let api_key = ApiKey::new(&args.api_key).map_err(|e| anyhow!(e))?;
    let cfg = Arc::new(args.mail.into_config()?);
    let tags = Arc::new(TagStore::load(args.state_dir.join("tags.json"))?);
    tracing::info!(?cfg, "starting");

    let shutdown = CancellationToken::new();
    let mut hosts = vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
    ];
    hosts.extend(args.public_host.iter().map(|h| h.trim().to_string()));

    let mcp_cfg = cfg.clone();
    let mcp_service: StreamableHttpService<MailTools, LocalSessionManager> =
        StreamableHttpService::new(
            move || Ok(MailTools::new(mcp_cfg.clone(), tags.clone())),
            Arc::default(),
            StreamableHttpServerConfig::default()
                .with_allowed_hosts(hosts)
                // Base64 attachments in send_email can be large. 20 MB of
                // base64 is about 15 MB of files; with the copies a send
                // makes, that stays well under the unit's MemoryMax.
                .with_max_request_body_bytes(20 * 1024 * 1024)
                .with_cancellation_token(shutdown.child_token()),
        );
    let mcp = Router::new()
        .route_service("/mcp", mcp_service)
        .route_layer(middleware::from_fn_with_state(
            api_key,
            auth::require_api_key,
        ));
    let app = Router::new()
        .route("/health", get(|| async { "ok" }))
        .merge(mcp)
        .layer(middleware::from_fn(telemetry::trace_http));

    let listener = TcpListener::bind(args.listen)
        .await
        .with_context(|| format!("binding {}", args.listen))?;
    tracing::info!("listening on http://{}/mcp", args.listen);

    let token = shutdown.clone();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            wait_for_signal().await;
            tracing::info!("shutting down");
            token.cancel();
        })
        .await
        .context("HTTP server")
}

async fn wait_for_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("installing SIGTERM handler");
        tokio::select! {
            _ = ctrl_c => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = ctrl_c.await;
    }
}
