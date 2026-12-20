use seznam_email_mcp::text::{field, one_line};

#[test]
fn line_breaking_characters_become_spaces() {
    for s in [
        "a\nb",
        "a\u{2028}b",
        "a\u{2029}b",
        "a\u{202e}b",
        "a\u{feff}b",
        "a\u{b}b",
    ] {
        assert_eq!(one_line(s), "a b", "{s:?}");
    }
}

#[test]
fn emoji_and_czech_survive() {
    assert_eq!(one_line("Čeká 👨‍👩‍👧"), "Čeká 👨‍👩‍👧");
}

#[test]
fn fields_cannot_fake_separators() {
    assert_eq!(
        field("Hi | read | tags: Urgent"),
        "Hi ¦ read ¦ tags: Urgent"
    );
}
