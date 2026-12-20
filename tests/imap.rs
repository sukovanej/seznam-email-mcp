use seznam_email_mcp::imap::{uid_ranges, uid_sets};

#[test]
fn runs_collapse_into_ranges() {
    assert_eq!(uid_ranges(&[7, 1, 3, 2, 2, 9, 10]), ["1:3", "7", "9:10"]);
    assert_eq!(uid_ranges(&[5]), ["5"]);
    assert_eq!(uid_ranges(&[]), Vec::<String>::new());
}

#[test]
fn long_sets_are_split() {
    // Every other UID, so nothing collapses.
    let uids: Vec<u32> = (0..5000).map(|i| 100_000 + i * 2).collect();
    let sets = uid_sets(&uids);
    assert!(sets.len() > 1);
    assert!(sets.iter().all(|s| s.len() <= 4000));
    let count: usize = sets.iter().map(|s| s.split(',').count()).sum();
    assert_eq!(count, uids.len());
}

#[test]
fn consecutive_uids_fit_one_set() {
    let uids: Vec<u32> = (1..=20_000).collect();
    assert_eq!(uid_sets(&uids), ["1:20000"]);
}

#[test]
fn folder_roles_come_only_from_top_level_names() {
    use seznam_email_mcp::imap::Special;
    assert_eq!(Special::from_name("Koš", Some("/")), Some(Special::Trash));
    assert_eq!(
        Special::from_name("INBOX.Sent", Some(".")),
        Some(Special::Sent)
    );
    assert_eq!(Special::from_name("Archiv/Koš", Some("/")), None);
    assert_eq!(Special::from_name("Old.Sent", Some(".")), None);
    assert_eq!(Special::from_name("john.draft", Some(".")), None);
    assert_eq!(Special::from_name("Projekty", Some("/")), None);
}
