/// Mailbox credentials and servers.
#[derive(Clone)]
pub struct MailConfig {
    pub email: String,
    pub password: String,
    /// Display name on outgoing mail.
    pub from_name: Option<String>,
    pub imap_host: String,
    pub imap_port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
    /// Append a copy of each sent message to the Sent folder.
    pub save_sent: bool,
}

impl std::fmt::Debug for MailConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MailConfig")
            .field("email", &self.email)
            .field(
                "imap",
                &format_args!("{}:{}", self.imap_host, self.imap_port),
            )
            .field(
                "smtp",
                &format_args!("{}:{}", self.smtp_host, self.smtp_port),
            )
            .field("save_sent", &self.save_sent)
            .finish_non_exhaustive()
    }
}
