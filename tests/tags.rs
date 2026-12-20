#![allow(clippy::unwrap_used)]

use seznam_email_mcp::tags::{self, TagStore};

fn is_atom(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| {
            ('!'..='~').contains(&c) && !matches!(c, '(' | ')' | '{' | '%' | '*' | '"' | '\\' | ']')
        })
}

#[test]
fn plain_names_stay_readable() {
    assert_eq!(tags::keyword("Invoices"), "Invoices");
    assert_eq!(tags::keyword("work-2026"), "work-2026");
}

#[test]
fn keywords_are_atoms_and_round_trip() {
    for name in [
        "Čeká na odpověď",
        "a & b",
        "50% (maybe)",
        "back\\slash \"quoted\" [x]",
        "$dollar",
        "emoji 📬",
    ] {
        let kw = tags::keyword(name);
        assert!(is_atom(&kw), "{name:?} -> {kw:?} is not an atom");
        assert_eq!(tags::name_of(&kw), name);
    }
}

#[test]
fn client_keywords_and_system_flags_are_not_tags() {
    assert!(!tags::is_tag("$Forwarded"));
    assert!(!tags::is_tag("NonJunk"));
    assert!(!tags::is_tag("\\Seen"));
    assert!(tags::is_tag("Invoices"));
    assert!(tags::is_tag("$label1"));
}

#[test]
fn validate_trims_and_rejects_bad_names() {
    assert_eq!(tags::validate("  Work ").unwrap(), "Work");
    assert!(tags::validate("   ").is_err());
    assert!(tags::validate("a\nb").is_err());
    assert!(tags::validate(&"x".repeat(61)).is_err());
}

#[tokio::test]
async fn store_persists_across_loads() {
    let dir = std::env::temp_dir().join(format!("seznam-tags-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tags.json");
    let _ = std::fs::remove_file(&path);

    let store = TagStore::load(path.clone()).unwrap();
    assert!(store.add("Work").await.unwrap());
    assert!(!store.add("Work").await.unwrap());
    assert!(store.add("Faktury").await.unwrap());
    assert_eq!(store.find("work").await.as_deref(), Some("Work"));

    store.rename("Work", "Práce").await.unwrap();
    assert!(store.remove("Faktury").await.unwrap());
    assert!(!store.remove("Faktury").await.unwrap());

    let reloaded = TagStore::load(path).unwrap();
    let names: Vec<_> = reloaded.names().await.into_iter().collect();
    assert_eq!(names, ["Práce"]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn client_keyword_names_are_rejected() {
    for name in ["Junk", "nonjunk", "$Forwarded", "$Phishing"] {
        assert!(tags::validate(name).is_err(), "{name} should be refused");
    }
}

#[test]
fn decoded_names_never_contain_line_breaks() {
    // "a\r\nb" encoded as modified UTF-7, as another client might store it.
    let kw = tags::keyword("a\r\nb");
    assert!(!tags::name_of(&kw).contains(['\r', '\n']));
}

#[test]
fn line_separators_are_rejected_in_names() {
    assert!(tags::validate("a\u{2028}tags: x").is_err());
    assert!(tags::validate("a\u{202e}b").is_err());
}

#[test]
fn matches_finds_other_spellings() {
    let kw = tags::keyword("Work");
    assert!(tags::matches("Work", "Work", &kw));
    assert!(tags::matches("work", "Work", &kw));
    // A keyword that doesn't round-trip through our encoding.
    assert!(tags::matches(
        "foo&bar",
        "foo&bar",
        &tags::keyword("foo&bar")
    ));
    assert!(!tags::matches("Workshop", "Work", &kw));
}
