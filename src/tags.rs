//! Gmail-style tags, stored on messages as IMAP keywords.
//!
//! Seznam keeps custom keywords on messages but its SEARCH rejects them, so
//! the tools scan message flags and filter themselves. Seznam also remembers
//! every keyword ever used and offers no way to forget one, so the list of
//! tags lives in a small JSON file instead. That file also lets a tag exist
//! before any message carries it.

use std::collections::BTreeSet;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, MutexGuard};

use crate::{text, utf7};

const MAX_NAME_CHARS: usize = 60;

/// Keywords that mail clients set for their own bookkeeping, not tags.
const CLIENT_KEYWORDS: &[&str] = &[
    "$forwarded",
    "$mdnsent",
    "$junk",
    "$notjunk",
    "junk",
    "nonjunk",
    "$phishing",
    "$submitpending",
    "$submitted",
];

/// Check a tag name and return it trimmed.
pub fn validate(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        bail!("tag name is empty");
    }
    if name.chars().count() > MAX_NAME_CHARS {
        bail!("tag name is longer than {MAX_NAME_CHARS} characters");
    }
    if name.chars().any(text::is_line_breaking) {
        bail!("tag name may not contain control, line-separator or invisible characters");
    }
    if !is_tag(&keyword(name)) {
        bail!(
            "'{name}' is a keyword mail clients use for themselves (like Junk or $Forwarded); \
             pick another name"
        );
    }
    Ok(name.to_string())
}

/// The IMAP keyword that carries a tag.
pub fn keyword(name: &str) -> String {
    utf7::encode_keyword(name)
}

/// Whether a raw IMAP flag is a tag (not a system flag or client keyword).
pub fn is_tag(raw: &str) -> bool {
    !raw.starts_with('\\') && !CLIENT_KEYWORDS.contains(&raw.to_ascii_lowercase().as_str())
}

/// The tag name a keyword stands for. Line-breaking characters, which
/// another mail app could have encoded into a keyword, become spaces.
pub fn name_of(keyword: &str) -> String {
    text::one_line(&utf7::decode(keyword))
}

/// Whether raw keyword `raw` carries the tag `name`, whose own keyword is
/// `keyword`: exactly, or by decoded name without regard to case. The
/// second form finds keywords another app spelled differently, or ones that
/// don't round-trip through our encoding.
pub fn matches(raw: &str, name: &str, keyword: &str) -> bool {
    raw == keyword || name_of(raw).to_lowercase() == name.to_lowercase()
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TagFile {
    tags: BTreeSet<String>,
}

/// The known tag names, kept in a JSON file.
#[derive(Debug)]
pub struct TagStore {
    path: PathBuf,
    tags: Mutex<BTreeSet<String>>,
    /// Held for a whole tag operation (mailbox changes plus file), so two
    /// MCP sessions can't interleave, say, a rename with a tagging.
    ops: Mutex<()>,
}

impl TagStore {
    /// Read the file; a missing file means no tags yet. A file that doesn't
    /// parse is set aside as `.corrupt` rather than stopping the server.
    pub fn load(path: PathBuf) -> Result<Self> {
        let tags = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<TagFile>(&bytes) {
                Ok(file) => file.tags,
                Err(e) => {
                    let aside = path.with_extension("json.corrupt");
                    tracing::warn!(
                        "{} doesn't parse ({e}); moved it to {} and starting with no tags",
                        path.display(),
                        aside.display()
                    );
                    std::fs::rename(&path, &aside)
                        .with_context(|| format!("moving aside {}", path.display()))?;
                    BTreeSet::new()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeSet::new(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        Ok(Self {
            path,
            tags: Mutex::new(tags),
            ops: Mutex::new(()),
        })
    }

    /// Take the lock for one tag operation.
    pub async fn lock_ops(&self) -> MutexGuard<'_, ()> {
        self.ops.lock().await
    }

    pub async fn names(&self) -> BTreeSet<String> {
        self.tags.lock().await.clone()
    }

    /// The stored spelling of a tag, matched without regard to case.
    pub async fn find(&self, name: &str) -> Option<String> {
        let lower = name.to_lowercase();
        self.tags
            .lock()
            .await
            .iter()
            .find(|t| t.to_lowercase() == lower)
            .cloned()
    }

    /// Add a tag; returns false if it was already there.
    pub async fn add(&self, name: &str) -> Result<bool> {
        self.update(|tags| tags.insert(name.to_string())).await
    }

    /// Remove a tag; returns false if it wasn't there.
    pub async fn remove(&self, name: &str) -> Result<bool> {
        self.update(|tags| tags.remove(name)).await
    }

    pub async fn rename(&self, old: &str, new: &str) -> Result<()> {
        self.update(|tags| {
            tags.remove(old);
            tags.insert(new.to_string());
            true
        })
        .await
        .map(drop)
    }

    /// Apply `change` to a copy and keep it only once the new file is in
    /// place, so memory and file agree. `change` returns whether it changed
    /// anything. The write is synchronous on purpose: with no await between
    /// the rename and the swap, a cancelled tool call can't leave the file
    /// ahead of memory. The file is small, so this blocks only briefly.
    async fn update(&self, change: impl FnOnce(&mut BTreeSet<String>) -> bool) -> Result<bool> {
        let mut tags = self.tags.lock().await;
        let mut next = tags.clone();
        if !change(&mut next) {
            return Ok(false);
        }
        self.save(&next)?;
        *tags = next;
        Ok(true)
    }

    /// Write a temporary file, flush it to disk and rename it over the old
    /// one, so a crash or power cut leaves either the old file or the new.
    /// Once the rename is done the new file counts as saved; a failed
    /// directory flush after that is only logged.
    fn save(&self, tags: &BTreeSet<String>) -> Result<()> {
        use std::io::Write as _;
        let json = serde_json::to_vec_pretty(&TagFile { tags: tags.clone() })?;
        let tmp = self.path.with_extension("json.tmp");
        let mut file =
            std::fs::File::create(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
        file.write_all(&json)?;
        file.sync_all()?;
        std::fs::rename(&tmp, &self.path)
            .with_context(|| format!("replacing {}", self.path.display()))?;
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty())
            && let Err(e) = std::fs::File::open(dir).and_then(|d| d.sync_all())
        {
            tracing::warn!("flushing {}: {e}", dir.display());
        }
        Ok(())
    }
}
