use seznam_email_mcp::config::MailConfig;
use seznam_email_mcp::smtp::{OutAttachment, Outgoing, build, strip_bcc};

fn cfg() -> MailConfig {
    MailConfig {
        email: "jan.novak@seznam.cz".into(),
        password: "unused".into(),
        from_name: Some("Jan Novák".into()),
        imap_host: "imap.seznam.cz".into(),
        imap_port: 993,
        smtp_host: "smtp.seznam.cz".into(),
        smtp_port: 465,
        save_sent: true,
    }
}

fn formatted(out: Outgoing) -> String {
    let msg = build(&cfg(), out).expect("message builds");
    String::from_utf8(msg.bytes).expect("ASCII message")
}

#[test]
fn message_id_uses_the_mailbox_domain() {
    let raw = formatted(Outgoing {
        to: vec!["jana@example.cz".into()],
        subject: "x".into(),
        text: "x".into(),
        ..Outgoing::default()
    });
    let id = raw
        .lines()
        .find_map(|l| l.strip_prefix("Message-ID: "))
        .expect("Message-ID header");
    assert!(id.ends_with("@seznam.cz>"), "{id}");
}

#[test]
fn bcc_is_kept_for_copies_and_stripped_for_sending() {
    let mut msg = build(
        &cfg(),
        Outgoing {
            to: vec!["jana@example.cz".into()],
            bcc: vec!["Šéf Velký <boss@example.cz>".into(), "b@example.cz".into()],
            subject: "x".into(),
            text: "Bcc: not a header".into(),
            ..Outgoing::default()
        },
    )
    .expect("message builds");
    assert_eq!(msg.envelope.to().len(), 3);
    let full = String::from_utf8(msg.bytes.clone()).expect("ASCII message");
    assert!(full.contains("boss@example.cz"));

    let removed = strip_bcc(&mut msg.bytes);
    let sent = String::from_utf8(msg.bytes.clone()).expect("ASCII message");
    assert!(!sent.contains("boss@example.cz"), "{sent}");
    assert!(!sent.contains("b@example.cz"), "{sent}");
    assert!(sent.contains("To: jana@example.cz"));
    assert!(
        sent.trim_end().ends_with("Bcc: not a header"),
        "body untouched: {sent:?}"
    );
    assert!(
        String::from_utf8(removed)
            .expect("ASCII")
            .starts_with("Bcc: ")
    );
}

#[test]
fn draft_without_recipients_builds() {
    let msg = build(
        &cfg(),
        Outgoing {
            subject: "Nápad".into(),
            text: "Zatím bez adresáta.".into(),
            ..Outgoing::default()
        },
    )
    .expect("draft builds");
    let raw = String::from_utf8(msg.bytes).expect("ASCII message");
    assert!(!raw.contains("\r\nTo:"));
}

#[test]
fn plain_message_has_headers() {
    let raw = formatted(Outgoing {
        to: vec!["Jana <jana@example.cz>".into()],
        subject: "Ahoj".into(),
        text: "Hello".into(),
        ..Outgoing::default()
    });
    assert!(raw.contains("To: Jana <jana@example.cz>"));
    assert!(raw.contains("jan.novak@seznam.cz>"));
    assert!(raw.contains("Subject: Ahoj"));
    assert!(raw.contains("Message-ID: <"));
    assert!(raw.contains("Date: "));
}

#[test]
fn reply_headers_are_set() {
    let raw = formatted(Outgoing {
        to: vec!["jana@example.cz".into()],
        subject: "Re: Ahoj".into(),
        text: "Díky".into(),
        in_reply_to: Some("<abc@example.cz>".into()),
        references: Some("<root@example.cz> <abc@example.cz>".into()),
        ..Outgoing::default()
    });
    assert!(raw.contains("In-Reply-To: <abc@example.cz>"));
    assert!(raw.contains("References: <root@example.cz> <abc@example.cz>"));
}

#[test]
fn attachments_make_a_mixed_message() {
    let raw = formatted(Outgoing {
        to: vec!["jana@example.cz".into()],
        subject: "Soubor".into(),
        text: "V příloze.".into(),
        html: Some("<p>V příloze.</p>".into()),
        attachments: vec![OutAttachment {
            filename: "report.csv".into(),
            content_type: "text/csv".into(),
            data: b"a,b\n1,2\n".to_vec(),
        }],
        ..Outgoing::default()
    });
    assert!(raw.contains("multipart/mixed"));
    assert!(raw.contains("multipart/alternative"));
    assert!(raw.contains("report.csv"));
}

#[test]
fn bad_address_is_an_error() {
    let err = build(
        &cfg(),
        Outgoing {
            to: vec!["not an address".into()],
            subject: "x".into(),
            text: "x".into(),
            ..Outgoing::default()
        },
    )
    .expect_err("invalid address");
    assert!(err.to_string().contains("invalid address"));
}
