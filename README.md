# seznam-email-mcp

An MCP server for a Seznam.cz mailbox, written in Rust. It reads and organizes mail over IMAP (`imap.seznam.cz:993`), sends over SMTP (`smtp.seznam.cz:465`), and serves MCP over streamable HTTP at `/mcp` behind a static API key. It runs on a droplet as a systemd service, with Caddy handling TLS in front.

## Tools

| Tool | What it does |
| --- | --- |
| `list_folders` | Folders with message and unread counts, and which one is Sent, Trash, Drafts or Spam |
| `search_emails` | Search a folder by sender, recipient, subject, text, date range, unread, flagged or tag. A tag search covers every folder except Trash and Spam. Newest first, with paging |
| `read_email` | Headers, flags, tags, attachment list and plain-text body. Leaves the message unread unless `mark_read` is set |
| `get_attachment` | One attachment, returned as an image, text, or a base64 blob (15 MB limit) |
| `mark_emails` | Read/unread, flagged/unflagged |
| `move_emails` | Move to another folder |
| `delete_emails` | Move to Trash, or delete for good with `permanent: true` |
| `create_folder` | New folder; `Work/Invoices` makes a subfolder |
| `send_email` | New message with optional HTML and base64 attachments (about 15 MB in total per request) |
| `reply_email` | Reply or reply-all in the same thread, quoting the original, and mark the original answered |
| `forward_email` | Forward with the original attached as `.eml`, so its attachments come along |
| `save_draft` | Put a message in Drafts without sending it |
| `list_tags` | Tags with how many messages carry each, and in which folders |
| `create_tag` | New tag with no messages yet |
| `rename_tag` | Rename a tag on every message in every folder |
| `delete_tag` | Remove a tag from every message and from the tag list. The messages stay |
| `tag_emails` | Add tags to messages, creating new tags on first use |
| `untag_emails` | Remove tags from messages |

Messages are addressed by folder plus UID. Every tool call opens its own IMAP connection and logs out afterwards. That costs a few hundred milliseconds per call, and in exchange there's no idle connection to keep alive.

## Tags

Tags work like Gmail labels: a message can have several, and tagging doesn't move it. They are stored on each message as IMAP keywords. Names can have spaces and Czech letters; `Čeká na odpověď` is stored as the keyword `&AQw-ek&AOEAIA-na&ACA-odpov&ARsBDw-`, the same modified UTF-7 that folder names use.

Seznam saves keywords but its IMAP search rejects them ("Unknown flag-keyword"). So tag searches and `list_tags` read the flags of every message and filter on the server side. That takes about 3 seconds for 18,000 messages. When a tag search also has other criteria, Seznam's own search narrows the result.

Seznam also keeps every keyword it has ever seen in each folder's `FLAGS` list, and IMAP has no command to forget one. So the tag list lives in `tags.json` in the state directory (`/var/lib/seznam-email-mcp` on the droplet). `list_tags` shows the tags from that file, plus any keyword another mail app put on a message.

Mail apps that support IMAP keywords, like Thunderbird, see the tags too. Seznam's web interface doesn't show them.

Sent messages are also appended to the Sent folder. If Seznam starts filing SMTP mail there by itself and you see duplicates, set `SEZNAM_SAVE_SENT=false`.

## Seznam account setup

The username is your full address. With two-factor login on, your normal password won't work over IMAP. Create an application password in the Seznam account settings under two-factor login ("Heslo pro aplikace") and use that.

If the login still fails, check whether IMAP access needs to be turned on in your mailbox settings. Some older accounts had a separate switch for it.

## Run locally

```bash
cargo build --release
```

```bash
export SEZNAM_EMAIL=you@seznam.cz
read -rs SEZNAM_PASSWORD && export SEZNAM_PASSWORD
./target/release/seznam-email-mcp check
```

`check` logs in and lists your folders. To serve:

```bash
export MCP_API_KEY=$(./target/release/seznam-email-mcp gen-key)
./target/release/seznam-email-mcp serve
```

It listens on `127.0.0.1:8790` by default.

## Deploy to the droplet

The deploy scripts expect Caddy to be running already, with `/etc/caddy/Caddyfile` importing `/etc/caddy/sites/*.caddy`. That's how the obsidian-agent provisioner leaves the server. This project adds one site file and reloads Caddy gracefully, so other sites keep serving.

1. Point a DNS A record, e.g. `mail-mcp.example.com`, at the droplet.
2. `mise install` sets up the pinned Rust, zig and cargo-zigbuild.
3. Create `mise.local.toml` (git ignores it):

   ```toml
   [env]
   SZ_SSH = "root@203.0.113.10"
   SZ_PUBLIC_HOST = "mail-mcp.example.com"
   ```

   The SSH user needs to be root or have passwordless sudo.
4. Provision. This builds a static musl binary and installs the `seznam-email-mcp` user, `/etc/seznam-email-mcp/`, the systemd unit and the Caddy site. It also generates an API key.

   ```bash
   mise run server:provision
   ```

5. Store your Seznam credentials. The task prompts on your machine and pipes the password over SSH to the droplet. There it tests the IMAP login first and only then installs the password as `/etc/seznam-email-mcp/password` (root-only), so a rejected password never replaces a working one. It never lands in your shell history or in the environment file. The service gets it through systemd `LoadCredential`.

   ```bash
   mise run server:credentials
   ```

6. Get the API key:

   ```bash
   mise run server:key
   ```

Later releases ship with `mise run server:deploy`, which installs the binary and the systemd unit. Logs come from `mise run server:logs`.

## Connect a client

Claude Code:

```bash
claude mcp add --transport http seznam https://mail-mcp.example.com/mcp --header "Authorization: Bearer <key>"
```

In `.mcp.json`:

```json
{
  "mcpServers": {
    "seznam": {
      "type": "http",
      "url": "https://mail-mcp.example.com/mcp",
      "headers": { "Authorization": "Bearer <key>" }
    }
  }
}
```

The server also accepts the key as `X-API-Key: <key>`. A missing or wrong key gets a plain 401. The server has no OAuth routes, so clients never start an OAuth flow against it.

## Configuration

| Variable | Default | |
| --- | --- | --- |
| `SEZNAM_EMAIL` | required | Full address |
| `SEZNAM_PASSWORD` | | Password or application password |
| `SEZNAM_PASSWORD_FILE` | | Read the password from this file instead (the systemd unit uses this) |
| `SEZNAM_FROM_NAME` | | Display name on outgoing mail |
| `SEZNAM_SAVE_SENT` | `true` | Append sent mail to the Sent folder |
| `SEZNAM_IMAP_HOST` / `_PORT` | `imap.seznam.cz` / `993` | |
| `SEZNAM_SMTP_HOST` / `_PORT` | `smtp.seznam.cz` / `465` | |
| `MCP_API_KEY` | required for `serve` | At least 32 characters; `gen-key` makes 64 hex |
| `LISTEN` | `127.0.0.1:8790` | |
| `STATE_DIRECTORY` | `.` | Where `tags.json` lives. systemd sets it from `StateDirectory=` |
| `PUBLIC_HOST` | | Host names Caddy serves, comma-separated. `/mcp` rejects any other `Host` header except loopback (DNS rebinding protection) |
| `RUST_LOG` | `info,rmcp=warn` | |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | | OTLP/HTTP endpoint for traces and metrics, e.g. `http://127.0.0.1:4318`. Export is off while unset. See [Observability](#observability) |

## Observability

The server exports OpenTelemetry traces and metrics over OTLP/HTTP (protobuf). Nothing is exported until you set an endpoint, so a default install sends no data anywhere. To turn it on, add this to `/etc/seznam-email-mcp/seznam-email-mcp.env` and restart the service:

```bash
OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318
```

The SDK appends `/v1/traces` and `/v1/metrics` to that address. The build has no gRPC exporter, so point it at a collector's HTTP port (4318), not 4317. If the exporter can't be set up, say the URL doesn't parse, the server logs an error and runs without that signal. Other standard variables work too:

| Variable | |
| --- | --- |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` / `_METRICS_ENDPOINT` | Turn on one signal, at a full URL |
| `OTEL_TRACES_EXPORTER=none` / `OTEL_METRICS_EXPORTER=none` | Turn one signal off |
| `OTEL_SDK_DISABLED=true` | Turn both off |
| `OTEL_EXPORTER_OTLP_HEADERS` | Auth for a hosted backend, e.g. `authorization=Bearer%20<token>` |
| `OTEL_SERVICE_NAME` | Defaults to `seznam-email-mcp` |
| `OTEL_RESOURCE_ATTRIBUTES` | Extra resource attributes, e.g. `deployment.environment.name=prod` |
| `OTEL_TRACES_SAMPLER` / `_ARG` | Sampling. Default keeps every trace |
| `OTEL_METRIC_EXPORT_INTERVAL` | Milliseconds between metric exports. Default 60000 |

Each trace starts at the HTTP request. A tool call looks like this:

```
POST /mcp
└─ tools/call search_emails
   ├─ IMAP connect
   ├─ IMAP SELECT
   ├─ IMAP UID SEARCH
   └─ IMAP UID FETCH
```

`send_email`, `reply_email` and `forward_email` add an `SMTP send` span, and an `IMAP APPEND` span for the Sent copy. A client that sends a W3C `traceparent` header gets these spans in its own trace. A failed span carries the error message as its status, the same text the tool returns. Spans don't record addresses, subjects, search terms or folder names, only counts like `imap.uids` and `smtp.recipients`.

Metrics, all histograms in seconds:

| Metric | Attributes |
| --- | --- |
| `http.server.request.duration` | `http.request.method`, `http.route`, `http.response.status_code` |
| `mcp.server.operation.duration` | `gen_ai.tool.name`, `mcp.method.name`, `error.type` (`tool_error` when the tool failed) |
| `seznam.imap.connect.duration` | `server.address`, `error.type` on failure |
| `seznam.smtp.send.duration` | `server.address`, `error.type` on failure |

Spans don't show up in the stderr log, which keeps its usual format.

## Things to know

- Email content is written by whoever sent it. The server's instructions tell the model to treat it as data and to confirm with you before sending, but your MCP client's tool approval prompts are the real safeguard. Keep them on for `send_email`, `reply_email`, `forward_email` and `delete_emails`.
- Searches with Czech diacritics send `CHARSET UTF-8`. I haven't verified that against Seznam's server yet. If a search like `from: "Šťastný"` returns nothing, search without the diacritics.
- DigitalOcean blocks outgoing SMTP (ports 25, 465 and 587) on new droplets, so sending fails with a timeout while reading works. Ask their support to lift the block for the droplet, or run the server somewhere that allows SMTP. `nc -vz smtp.seznam.cz 465` from the droplet shows whether it's open.
- Folder roles come from the IMAP SPECIAL-USE flags, with a fallback on names like `Sent`, `Odeslané`, `Trash`, `Koš`.
- With the API key, anyone can read and send your mail. Treat it like the mailbox password, and rotate it by editing `/etc/seznam-email-mcp/seznam-email-mcp.env` and restarting the service.

## Development

```bash
mise run check
```

That runs the format check, clippy with warnings as errors, shellcheck, and the tests.

Note every user-visible change under `## [Unreleased]` in [CHANGELOG.md](CHANGELOG.md), in the same pull request.

## Releases

Each [release](https://github.com/sukovanej/seznam-email-mcp/releases) has a static Linux binary for x86_64 and for ARM (`seznam-email-mcp-<target>`), each with a `.sha256` file. To cut one:

1. In `CHANGELOG.md`, rename `## [Unreleased]` to `## [0.2.0] - YYYY-MM-DD` and start a new empty `## [Unreleased]` above it.
2. Set `version = "0.2.0"` in `Cargo.toml` and run `cargo check` so `Cargo.lock` follows.
3. Merge that, then tag the merge commit and push the tag:

   ```bash
   git tag 0.2.0 && git push origin 0.2.0
   ```

The release workflow checks that the tag matches `Cargo.toml`, builds both binaries, runs each one, and publishes them with that version's changelog section as the notes. A tag with a hyphen, like `0.2.0-rc.1`, becomes a prerelease.

## License

MIT. See [LICENSE](LICENSE).
