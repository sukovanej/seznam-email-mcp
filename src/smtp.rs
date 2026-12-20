//! Building and sending outgoing mail.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use lettre::address::{Address, Envelope};
use lettre::message::header::ContentType;
use lettre::message::{Attachment, Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

use crate::config::MailConfig;
use crate::telemetry;

pub struct OutAttachment {
    pub filename: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

#[derive(Default)]
pub struct Outgoing {
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub text: String,
    pub html: Option<String>,
    pub attachments: Vec<OutAttachment>,
    /// Message-ID being answered, with angle brackets.
    pub in_reply_to: Option<String>,
    /// Space-separated Message-IDs of the thread.
    pub references: Option<String>,
}

/// A formatted message and its SMTP envelope. `bytes` keeps the Bcc header,
/// as a draft or the Sent copy should; `strip_bcc` removes it before sending.
#[derive(Debug)]
pub struct Built {
    pub envelope: Envelope,
    pub bytes: Vec<u8>,
}

fn mailbox(raw: &str) -> Result<Mailbox> {
    raw.trim()
        .parse()
        .map_err(|e| anyhow!("invalid address '{raw}': {e}"))
}

/// A Message-ID on the mailbox's own domain. lettre's default uses the
/// machine's host name, which would tell every recipient where this runs.
fn message_id(from: &Address) -> Result<String> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|e| anyhow!("no randomness for a Message-ID: {e}"))?;
    let hex = random.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    });
    Ok(format!("<{hex}@{}>", from.domain()))
}

pub fn build(cfg: &MailConfig, out: Outgoing) -> Result<Built> {
    let address: Address = cfg
        .email
        .parse()
        .context("SEZNAM_EMAIL is not a valid address")?;
    let no_recipients = out.to.is_empty() && out.cc.is_empty() && out.bcc.is_empty();
    let mut builder = Message::builder()
        .from(Mailbox::new(cfg.from_name.clone(), address.clone()))
        .subject(out.subject)
        .message_id(Some(message_id(&address)?))
        .date_now()
        .keep_bcc();
    if no_recipients {
        // Only drafts get here (sending needs a recipient). lettre wants an
        // envelope, so address one to ourselves; it is never used.
        builder = builder.envelope(
            Envelope::new(Some(address.clone()), vec![address])
                .context("building the draft envelope")?,
        );
    }
    for a in &out.to {
        builder = builder.to(mailbox(a)?);
    }
    for a in &out.cc {
        builder = builder.cc(mailbox(a)?);
    }
    for a in &out.bcc {
        builder = builder.bcc(mailbox(a)?);
    }
    if let Some(id) = out.in_reply_to {
        builder = builder.in_reply_to(id);
    }
    if let Some(refs) = out.references {
        builder = builder.references(refs);
    }

    let message = if out.attachments.is_empty() {
        match out.html {
            Some(html) => builder.multipart(MultiPart::alternative_plain_html(out.text, html)),
            None => builder.singlepart(SinglePart::plain(out.text)),
        }
    } else {
        let mut mixed = match out.html {
            Some(html) => {
                MultiPart::mixed().multipart(MultiPart::alternative_plain_html(out.text, html))
            }
            None => MultiPart::mixed().singlepart(SinglePart::plain(out.text)),
        };
        for a in out.attachments {
            let ct = ContentType::parse(&a.content_type)
                .map_err(|e| anyhow!("bad content type '{}': {e}", a.content_type))?;
            mixed = mixed.singlepart(Attachment::new(a.filename).body(a.data, ct));
        }
        builder.multipart(mixed)
    };
    let message = message.context("building the message")?;
    Ok(Built {
        envelope: message.envelope().clone(),
        // Format once; the Message (another full copy) drops here.
        bytes: message.formatted(),
    })
}

/// Remove the Bcc header (with its folded lines) from a formatted message
/// and return it, so it can be put back for the Sent copy.
pub fn strip_bcc(message: &mut Vec<u8>) -> Vec<u8> {
    let header_end = message
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map_or(message.len(), |p| p + 2);
    let mut start = 0;
    while start < header_end {
        let line_end = |from: usize| {
            message[from..header_end]
                .windows(2)
                .position(|w| w == b"\r\n")
                .map_or(header_end, |p| from + p + 2)
        };
        let mut end = line_end(start);
        if message[start..end]
            .to_ascii_lowercase()
            .starts_with(b"bcc:")
        {
            while end < header_end && matches!(message[end], b' ' | b'\t') {
                end = line_end(end);
            }
            return message.drain(start..end).collect();
        }
        start = end;
    }
    Vec::new()
}

/// Connecting, TLS, EHLO and AUTH together.
const TEST_TIMEOUT: Duration = Duration::from_secs(45);
/// Uploading a message of up to about 20 MB and waiting for the reply.
const SEND_TIMEOUT: Duration = Duration::from_secs(300);

/// Send formatted bytes, which must not contain a Bcc header.
///
/// lettre connects only to the first address DNS returns. For Seznam that is
/// IPv6, which a droplet without IPv6 can't reach. So resolve here, try IPv4
/// first, and pick the first address that answers a test connection before
/// sending: a failed attempt never risks sending the message twice.
#[tracing::instrument(
    target = "seznam_email_mcp::spans",
    name = "SMTP send",
    skip_all,
    fields(
        otel.kind = "client",
        server.address = %cfg.smtp_host,
        server.port = i64::from(cfg.smtp_port),
        smtp.recipients = telemetry::count(envelope.to().len()),
        smtp.message_size = telemetry::count(message.len()),
    ),
    err
)]
pub async fn send(cfg: &MailConfig, envelope: &Envelope, message: &[u8]) -> Result<()> {
    let started = Instant::now();
    let res = send_inner(cfg, envelope, message).await;
    telemetry::record_smtp_send(&cfg.smtp_host, started.elapsed(), res.is_ok());
    res
}

async fn send_inner(cfg: &MailConfig, envelope: &Envelope, message: &[u8]) -> Result<()> {
    let mut addrs: Vec<SocketAddr> =
        tokio::net::lookup_host((cfg.smtp_host.as_str(), cfg.smtp_port))
            .await
            .with_context(|| format!("looking up {}", cfg.smtp_host))?
            .collect();
    addrs.sort_by_key(SocketAddr::is_ipv6);
    let params = TlsParameters::builder(cfg.smtp_host.clone())
        .build_rustls()
        .context("setting up SMTP TLS")?;
    // 465 is TLS from the first byte; other ports (587) upgrade with STARTTLS.
    let tls = if cfg.smtp_port == 465 {
        Tls::Wrapper(params)
    } else {
        Tls::Required(params)
    };

    let mut errors = Vec::new();
    for addr in addrs {
        let transport =
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(addr.ip().to_string())
                .port(addr.port())
                .tls(tls.clone())
                .timeout(Some(Duration::from_secs(20)))
                .hello_name(ClientId::Domain("localhost".into()))
                .credentials(Credentials::new(cfg.email.clone(), cfg.password.clone()))
                .build();
        // lettre's timeout covers only the TCP connect; TLS, EHLO, AUTH and
        // DATA get their own deadline here.
        match tokio::time::timeout(TEST_TIMEOUT, transport.test_connection()).await {
            Ok(Ok(true)) => {
                return match tokio::time::timeout(
                    SEND_TIMEOUT,
                    transport.send_raw(envelope, message),
                )
                .await
                {
                    Ok(res) => res.map(drop).context("SMTP server refused the message"),
                    Err(_) => bail!(
                        "the SMTP server stopped answering during the send. The message may \
                         or may not have gone out: check the Sent folder or ask the recipient \
                         before sending it again"
                    ),
                };
            }
            Ok(Ok(false)) => errors.push(format!("{addr}: did not accept a connection")),
            // An SMTP reply (wrong password: 535) means we reached the server;
            // other addresses would only repeat it.
            Ok(Err(e)) if e.is_permanent() || e.is_transient() => {
                return Err(anyhow!("{e}"))
                    .context(format!("{} refused the login or connection", cfg.smtp_host));
            }
            Ok(Err(e)) => errors.push(format!("{addr}: {e}")),
            Err(_) => errors.push(format!(
                "{addr}: no answer within {}s",
                TEST_TIMEOUT.as_secs()
            )),
        }
    }
    if errors.is_empty() {
        bail!("{} has no addresses", cfg.smtp_host);
    }
    bail!(
        "could not connect to {}:{} ({}). If every address times out, the hosting provider \
         may block outgoing SMTP; DigitalOcean does by default for ports 25, 465 and 587",
        cfg.smtp_host,
        cfg.smtp_port,
        errors.join("; ")
    )
}
