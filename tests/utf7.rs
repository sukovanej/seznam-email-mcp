use seznam_email_mcp::utf7::{decode, encode};

#[test]
fn rfc3501_example_round_trips() {
    let wire = "~peter/mail/&U,BTFw-/&ZeVnLIqe-";
    let text = "~peter/mail/台北/日本語";
    assert_eq!(decode(wire), text);
    assert_eq!(encode(text), wire);
}

#[test]
fn czech_names_round_trip() {
    for name in ["Účty", "Odeslané", "Koš", "Práce/Faktury 2026", "ěščřžýáíé"] {
        let wire = encode(name);
        assert!(wire.is_ascii(), "{wire} is not ASCII");
        assert_eq!(decode(&wire), name);
    }
}

#[test]
fn ampersand_is_escaped() {
    assert_eq!(encode("A&B"), "A&-B");
    assert_eq!(decode("A&-B"), "A&B");
}

#[test]
fn ascii_passes_through() {
    assert_eq!(encode("INBOX"), "INBOX");
    assert_eq!(decode("INBOX"), "INBOX");
}

#[test]
fn malformed_input_is_returned_unchanged() {
    assert_eq!(decode("broken&abc"), "broken&abc");
}
