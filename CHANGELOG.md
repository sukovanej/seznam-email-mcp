# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0] - 2026-12-20

### Added

- OpenTelemetry traces and metrics over OTLP/HTTP, off until `OTEL_EXPORTER_OTLP_ENDPOINT` is set. Each trace runs from the HTTP request through the tool call down to single IMAP commands and the SMTP send, and joins a client's trace when it sends `traceparent`. Spans hold counts, never addresses, subjects, search terms or folder names. Duration histograms cover HTTP requests, tool calls per tool, IMAP logins and SMTP sends.

### Removed

- The droplet provisioning: `deploy/provision.sh`, the systemd unit, the Caddy site file and the `server:provision`, `server:credentials`, `server:deploy`, `server:key` and `server:logs` tasks. The README's "Run the server" section lists what the server needs. `build:server` still builds a static Linux binary.

## [0.1.0] - 2026-12-20

### Added

- MCP server for a Seznam.cz mailbox over streamable HTTP at `/mcp`, behind a static API key sent as `Authorization: Bearer` or `X-API-Key`. The server reports itself as `seznam-mail` ("Seznam Mail").
- Tools to read and organize mail over IMAP: `list_folders`, `search_emails`, `read_email`, `get_attachment`, `mark_emails`, `move_emails`, `delete_emails` and `create_folder`.
- Tools to send over SMTP: `send_email`, `reply_email`, `forward_email`, and `save_draft`, which writes to Drafts without sending. Sent mail is also filed in Sent, with its Bcc line kept there. `reply_email` reports who the reply went to.
- Gmail-style tags stored as IMAP keywords: `list_tags`, `create_tag`, `rename_tag`, `delete_tag`, `tag_emails` and `untag_emails`, plus a `tag` filter on `search_emails` that covers every folder except Trash and Spam. Seznam can't search by keyword, so the server scans message flags itself, about 3 seconds for 18,000 messages. The tag list lives in `tags.json` in the state directory.
- Deploy tooling for a droplet: a static musl binary built with cargo-zigbuild, a hardened systemd unit with the Seznam password passed through `LoadCredential`, a Caddy site file, and mise tasks to provision, store credentials, deploy and read logs. `server:credentials` tests a new password on the droplet before installing it.
- CI that runs `mise run check` and the musl build on every push to `main` and every pull request.
- A release workflow. Pushing a tag equal to the `Cargo.toml` version publishes static Linux binaries for x86_64 and ARM, each with a `.sha256` file, and uses this changelog's section for the version as the release notes.
- This changelog.
