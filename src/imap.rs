//! IMAP access to the Seznam mailbox.
//!
//! Every tool call opens its own connection and logs out at the end. A login
//! costs a few hundred milliseconds, and in exchange there is no idle
//! connection to keep alive or recover after Seznam drops it.

use std::collections::HashSet;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use async_imap::Session;
use async_imap::types::{Fetch, Flag, NameAttribute};
use chrono::{DateTime, FixedOffset};
use futures::TryStreamExt;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_io_timeout::TimeoutStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{self, ClientConfig, RootCertStore};

use crate::config::MailConfig;
use crate::{tags, telemetry, utf7};

type Stream = Pin<Box<TimeoutStream<TcpStream>>>;
type ImapSession = Session<TlsStream<Stream>>;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a read or write may stall. Applies to every IMAP command, so a
/// server that stops answering fails the tool call instead of hanging it.
/// Long fetches keep data flowing and don't trip it.
const IO_TIMEOUT: Duration = Duration::from_secs(60);

/// Folder roles from the SPECIAL-USE extension, with name fallbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Special {
    Sent,
    Trash,
    Drafts,
    Junk,
    Archive,
}

impl Special {
    pub fn label(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Trash => "trash",
            Self::Drafts => "drafts",
            Self::Junk => "spam",
            Self::Archive => "archive",
        }
    }

    /// Guess the role from a folder name. Only top-level folders (or direct
    /// children of INBOX, as some servers nest everything there) count, so
    /// a user folder like `Archiv/Koš` is never taken for the Trash.
    pub fn from_name(name: &str, delimiter: Option<&str>) -> Option<Self> {
        let lower = name.to_lowercase();
        let top = match delimiter.filter(|d| !d.is_empty()) {
            Some(d) => {
                let rest = lower.strip_prefix(&format!("inbox{d}")).unwrap_or(&lower);
                if rest.contains(d) {
                    return None;
                }
                rest
            }
            None => &lower,
        };
        match top {
            "sent" | "sent items" | "sent mail" | "odeslané" | "odeslane" | "odeslaná pošta" => {
                Some(Self::Sent)
            }
            "trash" | "deleted" | "deleted items" | "koš" | "kos" => Some(Self::Trash),
            "drafts" | "draft" | "koncepty" | "rozepsané" | "rozepsane" => Some(Self::Drafts),
            "spam" | "junk" | "nevyžádaná pošta" => Some(Self::Junk),
            "archive" | "archiv" => Some(Self::Archive),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Folder {
    /// Human-readable name (decoded from modified UTF-7).
    pub name: String,
    pub special: Option<Special>,
    pub selectable: bool,
}

#[derive(Debug, Clone)]
pub struct FetchedHeader {
    pub uid: u32,
    pub flags: Vec<String>,
    /// Tag names, decoded from their keywords.
    pub tags: Vec<String>,
    pub size: Option<u32>,
    pub header: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct RawMessage {
    pub body: Vec<u8>,
    pub flags: Vec<String>,
    pub tags: Vec<String>,
}

/// One message from a flag scan.
#[derive(Debug, Clone)]
pub struct ScanRow {
    pub uid: u32,
    pub date: Option<DateTime<FixedOffset>>,
    /// Raw tag keywords, as stored on the server.
    pub keywords: Vec<String>,
}

/// Criteria for `search`. Empty criteria match every message.
#[derive(Debug, Default)]
pub struct Search {
    pub from: Option<String>,
    pub to: Option<String>,
    pub subject: Option<String>,
    pub text: Option<String>,
    /// IMAP date, e.g. `1-Dec-2026`.
    pub since: Option<String>,
    pub before: Option<String>,
    pub unread_only: bool,
    pub flagged_only: bool,
}

impl Search {
    /// True when nothing narrows the search down.
    pub fn is_empty(&self) -> bool {
        [&self.from, &self.to, &self.subject, &self.text]
            .iter()
            .all(|v| v.as_deref().is_none_or(str::is_empty))
            && self.since.is_none()
            && self.before.is_none()
            && !self.unread_only
            && !self.flagged_only
    }

    fn to_imap(&self) -> Result<String> {
        let mut parts = Vec::new();
        let mut utf8 = false;
        let mut add = |key: &str, value: &Option<String>| -> Result<()> {
            if let Some(v) = value.as_deref().filter(|v| !v.is_empty()) {
                utf8 |= !v.is_ascii();
                parts.push(format!("{key} {}", quote(v)?));
            }
            Ok(())
        };
        add("FROM", &self.from)?;
        add("TO", &self.to)?;
        add("SUBJECT", &self.subject)?;
        add("TEXT", &self.text)?;
        if let Some(d) = &self.since {
            parts.push(format!("SINCE {d}"));
        }
        if let Some(d) = &self.before {
            parts.push(format!("BEFORE {d}"));
        }
        if self.unread_only {
            parts.push("UNSEEN".into());
        }
        if self.flagged_only {
            parts.push("FLAGGED".into());
        }
        parts.push("NOT DELETED".into());
        let query = parts.join(" ");
        Ok(if utf8 {
            format!("CHARSET UTF-8 {query}")
        } else {
            query
        })
    }
}

/// An IMAP quoted string.
fn quote(s: &str) -> Result<String> {
    if s.contains(['\r', '\n']) {
        bail!("search text may not contain line breaks");
    }
    Ok(format!(
        "\"{}\"",
        s.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

/// Longest UID set put in one command. Servers cap command lines, often
/// somewhere between 8 and 64 KB.
const MAX_UID_SET_LEN: usize = 4000;

/// Sorted, deduplicated UIDs as IMAP set items, runs collapsed:
/// `[1, 2, 3, 7]` gives `["1:3", "7"]`.
pub fn uid_ranges(uids: &[u32]) -> Vec<String> {
    let mut sorted = uids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut out = Vec::new();
    let mut iter = sorted.into_iter().peekable();
    while let Some(start) = iter.next() {
        let mut end = start;
        while iter.peek() == Some(&(end + 1)) {
            end += 1;
            iter.next();
        }
        out.push(if start == end {
            start.to_string()
        } else {
            format!("{start}:{end}")
        });
    }
    out
}

/// UID sets of at most `MAX_UID_SET_LEN` characters each.
pub fn uid_sets(uids: &[u32]) -> Vec<String> {
    let mut sets = Vec::new();
    let mut current = String::new();
    for item in uid_ranges(uids) {
        if !current.is_empty() && current.len() + 1 + item.len() > MAX_UID_SET_LEN {
            sets.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(',');
        }
        current.push_str(&item);
    }
    if !current.is_empty() {
        sets.push(current);
    }
    sets
}

fn uid_set(uids: &[u32]) -> Result<String> {
    if uids.is_empty() {
        bail!("no message UIDs given");
    }
    Ok(uid_ranges(uids).join(","))
}

fn flag_name(flag: &Flag<'_>) -> String {
    match flag {
        Flag::Seen => "seen".into(),
        Flag::Answered => "answered".into(),
        Flag::Flagged => "flagged".into(),
        Flag::Deleted => "deleted".into(),
        Flag::Draft => "draft".into(),
        Flag::Recent => "recent".into(),
        Flag::MayCreate => "may-create".into(),
        Flag::Custom(c) => c.to_string(),
    }
}

/// System flags and client keywords by name, and tags decoded, apart.
fn split_flags(f: &Fetch) -> (Vec<String>, Vec<String>) {
    let mut flags = Vec::new();
    let mut found = Vec::new();
    for flag in f.flags() {
        match &flag {
            Flag::Custom(c) if tags::is_tag(c) => found.push(tags::name_of(c)),
            _ => flags.push(flag_name(&flag)),
        }
    }
    (flags, found)
}

fn tls_connector() -> TlsConnector {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("aws-lc-rs supports the default TLS versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

pub struct Imap {
    session: ImapSession,
}

impl Imap {
    /// Connect, start TLS and log in.
    #[tracing::instrument(
        target = "seznam_email_mcp::spans",
        name = "IMAP connect",
        skip_all,
        fields(otel.kind = "client", server.address = %cfg.imap_host, server.port = i64::from(cfg.imap_port)),
        err
    )]
    pub async fn connect(cfg: &MailConfig) -> Result<Self> {
        let started = Instant::now();
        let res = Self::open(cfg).await;
        telemetry::record_imap_connect(&cfg.imap_host, started.elapsed(), res.is_ok());
        res
    }

    async fn open(cfg: &MailConfig) -> Result<Self> {
        let addr = format!("{}:{}", cfg.imap_host, cfg.imap_port);
        let tcp = timeout(
            CONNECT_TIMEOUT,
            TcpStream::connect((cfg.imap_host.as_str(), cfg.imap_port)),
        )
        .await
        .map_err(|_| anyhow!("timed out connecting to {addr}"))?
        .with_context(|| format!("connecting to {addr}"))?;
        let mut stream = TimeoutStream::new(tcp);
        stream.set_read_timeout(Some(IO_TIMEOUT));
        stream.set_write_timeout(Some(IO_TIMEOUT));
        let name = ServerName::try_from(cfg.imap_host.clone())
            .map_err(|e| anyhow!("bad IMAP host name: {e}"))?;
        let tls = tls_connector()
            .connect(name, Box::pin(stream))
            .await
            .context("TLS handshake with the IMAP server")?;
        let mut client = async_imap::Client::new(tls);
        client
            .read_response()
            .await
            .context("reading the IMAP greeting")?
            .ok_or_else(|| anyhow!("IMAP server closed the connection before greeting"))?;
        let session = client
            .login(&cfg.email, &cfg.password)
            .await
            .map_err(|(e, _)| {
                anyhow!(
                    "IMAP login failed: {e}. Check SEZNAM_EMAIL and SEZNAM_PASSWORD; with \
                     two-factor login on, use an application password"
                )
            })?;
        Ok(Self { session })
    }

    pub async fn logout(mut self) {
        if let Err(e) = self.session.logout().await {
            tracing::debug!("IMAP logout: {e}");
        }
    }

    #[tracing::instrument(target = "seznam_email_mcp::spans", name = "IMAP LIST", skip_all, fields(otel.kind = "client"), err)]
    pub async fn folders(&mut self) -> Result<Vec<Folder>> {
        let names: Vec<_> = self
            .session
            .list(Some(""), Some("*"))
            .await?
            .try_collect()
            .await?;
        let mut folders: Vec<Folder> = names
            .iter()
            .map(|n| {
                let attrs = n.attributes();
                Folder {
                    name: utf7::decode(n.name()),
                    special: attrs.iter().find_map(|a| match a {
                        NameAttribute::Sent => Some(Special::Sent),
                        NameAttribute::Trash => Some(Special::Trash),
                        NameAttribute::Drafts => Some(Special::Drafts),
                        NameAttribute::Junk => Some(Special::Junk),
                        NameAttribute::Archive => Some(Special::Archive),
                        _ => None,
                    }),
                    selectable: !attrs.iter().any(|a| matches!(a, NameAttribute::NoSelect)),
                }
            })
            .collect();
        // A role the server marks with SPECIAL-USE beats any name guess.
        let marked: Vec<Special> = folders.iter().filter_map(|f| f.special).collect();
        for (folder, n) in folders.iter_mut().zip(&names) {
            if folder.special.is_none() {
                folder.special = Special::from_name(&folder.name, n.delimiter())
                    .filter(|role| !marked.contains(role));
            }
        }
        Ok(folders)
    }

    /// Name of the folder with the given role, if the mailbox has one.
    pub async fn special(&mut self, role: Special) -> Result<Option<String>> {
        Ok(self
            .folders()
            .await?
            .into_iter()
            .find(|f| f.special == Some(role))
            .map(|f| f.name))
    }

    /// Message and unread counts without selecting the folder.
    #[tracing::instrument(target = "seznam_email_mcp::spans", name = "IMAP STATUS", skip_all, fields(otel.kind = "client"), err)]
    pub async fn counts(&mut self, folder: &str) -> Result<(u32, Option<u32>)> {
        let mb = self
            .session
            .status(utf7::encode(folder), "(MESSAGES UNSEEN)")
            .await?;
        Ok((mb.exists, mb.unseen))
    }

    /// Select a folder; returns how many messages it holds.
    #[tracing::instrument(target = "seznam_email_mcp::spans", name = "IMAP SELECT", skip_all, fields(otel.kind = "client", imap.messages = tracing::field::Empty), err)]
    pub async fn select(&mut self, folder: &str) -> Result<u32> {
        let mb = self
            .session
            .select(utf7::encode(folder))
            .await
            .with_context(|| format!("opening folder '{folder}'"))?;
        tracing::Span::current().record("imap.messages", i64::from(mb.exists));
        Ok(mb.exists)
    }

    /// UID, arrival date and tag keywords of every message in the selected
    /// folder that isn't marked deleted. Pass the count `select` returned.
    #[tracing::instrument(target = "seznam_email_mcp::spans", name = "IMAP UID FETCH", skip_all, fields(otel.kind = "client", imap.messages = i64::from(exists)), err)]
    pub async fn scan(&mut self, exists: u32) -> Result<Vec<ScanRow>> {
        if exists == 0 {
            return Ok(Vec::new());
        }
        // Convert each response as it arrives: async-imap keeps the whole
        // read buffer (4 KB or more) alive for as long as a Fetch lives, so
        // collecting the Fetches first costs megabytes per thousand messages.
        let mut stream = self
            .session
            .uid_fetch("1:*", "(UID FLAGS INTERNALDATE)")
            .await?;
        let mut rows = Vec::with_capacity(exists as usize);
        while let Some(f) = stream.try_next().await? {
            if f.flags().any(|fl| matches!(fl, Flag::Deleted)) {
                continue;
            }
            let Some(uid) = f.uid else { continue };
            rows.push(ScanRow {
                uid,
                date: f.internal_date(),
                keywords: f
                    .flags()
                    .filter_map(|fl| match fl {
                        Flag::Custom(c) if tags::is_tag(&c) => Some(c.into_owned()),
                        _ => None,
                    })
                    .collect(),
            });
        }
        Ok(rows)
    }

    /// Every custom keyword on the given messages, as the server spells it.
    pub async fn keywords_of(&mut self, uids: &[u32]) -> Result<Vec<String>> {
        let mut found = Vec::new();
        for f in self.fetch(uids, "(UID FLAGS)").await? {
            for flag in f.flags() {
                if let Flag::Custom(c) = flag
                    && !found.iter().any(|k: &String| *k == c)
                {
                    found.push(c.into_owned());
                }
            }
        }
        Ok(found)
    }

    /// UIDs matching `search` in the selected folder, newest first.
    #[tracing::instrument(target = "seznam_email_mcp::spans", name = "IMAP UID SEARCH", skip_all, fields(otel.kind = "client", imap.uids = tracing::field::Empty), err)]
    pub async fn search(&mut self, search: &Search) -> Result<Vec<u32>> {
        let found: HashSet<u32> = self.session.uid_search(search.to_imap()?).await?;
        let mut uids: Vec<u32> = found.into_iter().collect();
        uids.sort_unstable_by(|a, b| b.cmp(a));
        tracing::Span::current().record("imap.uids", telemetry::count(uids.len()));
        Ok(uids)
    }

    #[tracing::instrument(target = "seznam_email_mcp::spans", name = "IMAP UID FETCH", skip_all, fields(otel.kind = "client", imap.uids = telemetry::count(uids.len())), err)]
    async fn fetch(&mut self, uids: &[u32], query: &str) -> Result<Vec<Fetch>> {
        Ok(self
            .session
            .uid_fetch(uid_set(uids)?, query)
            .await?
            .try_collect()
            .await?)
    }

    /// Headers, flags and size, without marking anything read.
    pub async fn headers(&mut self, uids: &[u32]) -> Result<Vec<FetchedHeader>> {
        let fetched = self
            .fetch(uids, "(UID FLAGS RFC822.SIZE BODY.PEEK[HEADER])")
            .await?;
        Ok(fetched
            .iter()
            .filter_map(|f| {
                let (flags, tags) = split_flags(f);
                Some(FetchedHeader {
                    uid: f.uid?,
                    flags,
                    tags,
                    size: f.size,
                    header: f.header().unwrap_or_default().to_vec(),
                })
            })
            .collect())
    }

    /// The full raw message and its flags, without marking it read.
    pub async fn raw(&mut self, uid: u32) -> Result<RawMessage> {
        let fetched = self.fetch(&[uid], "(UID FLAGS BODY.PEEK[])").await?;
        let f = fetched
            .iter()
            .find(|f| f.uid == Some(uid))
            .ok_or_else(|| anyhow!("no message with UID {uid} in this folder"))?;
        let body = f
            .body()
            .ok_or_else(|| anyhow!("server returned no body for UID {uid}"))?;
        let (flags, tags) = split_flags(f);
        Ok(RawMessage {
            body: body.to_vec(),
            flags,
            tags,
        })
    }

    /// `op` is `+` or `-`; `flags` like `\Seen \Flagged`.
    /// Split into several commands when the UID set is long.
    #[tracing::instrument(target = "seznam_email_mcp::spans", name = "IMAP UID STORE", skip_all, fields(otel.kind = "client", imap.uids = telemetry::count(uids.len())), err)]
    pub async fn store_flags(&mut self, uids: &[u32], op: char, flags: &str) -> Result<()> {
        if uids.is_empty() {
            bail!("no message UIDs given");
        }
        for set in uid_sets(uids) {
            let _: Vec<_> = self
                .session
                .uid_store(set, format!("{op}FLAGS.SILENT ({flags})"))
                .await?
                .try_collect()
                .await?;
        }
        Ok(())
    }

    /// Move messages out of the selected folder, in batches when the UID
    /// set is long. Falls back to copy and expunge on servers without MOVE.
    #[tracing::instrument(target = "seznam_email_mcp::spans", name = "IMAP UID MOVE", skip_all, fields(otel.kind = "client", imap.uids = telemetry::count(uids.len())), err)]
    pub async fn move_to(&mut self, uids: &[u32], dest: &str) -> Result<()> {
        if uids.is_empty() {
            bail!("no message UIDs given");
        }
        let dest = utf7::encode(dest);
        for set in uid_sets(uids) {
            if self.session.uid_mv(&set, &dest).await.is_ok() {
                continue;
            }
            self.session
                .uid_copy(&set, &dest)
                .await
                .context("copying messages")?;
            self.expunge_set(&set).await?;
        }
        Ok(())
    }

    /// Delete messages in the selected folder for good.
    #[tracing::instrument(target = "seznam_email_mcp::spans", name = "IMAP UID EXPUNGE", skip_all, fields(otel.kind = "client", imap.uids = telemetry::count(uids.len())), err)]
    pub async fn expunge(&mut self, uids: &[u32]) -> Result<()> {
        if uids.is_empty() {
            bail!("no message UIDs given");
        }
        for set in uid_sets(uids) {
            self.expunge_set(&set).await?;
        }
        Ok(())
    }

    async fn expunge_set(&mut self, set: &str) -> Result<()> {
        let _: Vec<_> = self
            .session
            .uid_store(set, "+FLAGS.SILENT (\\Deleted)")
            .await?
            .try_collect()
            .await?;
        let _: Vec<_> = self.session.uid_expunge(set).await?.try_collect().await?;
        Ok(())
    }

    #[tracing::instrument(target = "seznam_email_mcp::spans", name = "IMAP APPEND", skip_all, fields(otel.kind = "client", imap.message_size = telemetry::count(message.len())), err)]
    pub async fn append(&mut self, folder: &str, flags: &str, message: &[u8]) -> Result<()> {
        self.session
            .append(utf7::encode(folder), Some(flags), None, message)
            .await
            .with_context(|| format!("saving the message to '{folder}'"))?;
        Ok(())
    }

    #[tracing::instrument(target = "seznam_email_mcp::spans", name = "IMAP CREATE", skip_all, fields(otel.kind = "client"), err)]
    pub async fn create(&mut self, folder: &str) -> Result<()> {
        self.session
            .create(utf7::encode(folder))
            .await
            .with_context(|| format!("creating folder '{folder}'"))?;
        Ok(())
    }
}
