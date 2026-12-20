#!/usr/bin/env bash
# Runs on the droplet as root. Idempotent: run it again to reinstall config.
# `mise run server:provision` uploads this folder and the binary to $STAGE,
# then runs this script.
#
# Needs a running Caddy whose /etc/caddy/Caddyfile imports
# /etc/caddy/sites/*.caddy (the obsidian-agent provisioner sets that up).
# Adds one site file, validates the whole config and reloads gracefully.
#
# Usage: provision.sh <public-host>
set -euo pipefail

PUBLIC_HOST="${1:?usage: provision.sh <public-host>}"
STAGE="$(cd "$(dirname "$0")" && pwd)"
NAME=seznam-email-mcp
CONF_DIR=/etc/$NAME
ENV_FILE=$CONF_DIR/$NAME.env
PASSWORD_FILE=$CONF_DIR/password
SITE_FILE=/etc/caddy/sites/$NAME.caddy
PORT=8790

log() { printf '==> %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[[ $EUID -eq 0 ]] || die "run as root"
[[ $PUBLIC_HOST =~ ^[A-Za-z0-9.-]+$ ]] || die "'$PUBLIC_HOST' is not a host name"
command -v caddy >/dev/null || die "Caddy is not installed; provision obsidian-agent first or install Caddy"
systemctl is-active --quiet caddy || die "caddy.service is not running"
grep -qE '^\s*import\s+/etc/caddy/sites/\*(\.caddy)?\s*$' /etc/caddy/Caddyfile \
  || die "/etc/caddy/Caddyfile doesn't import /etc/caddy/sites/*.caddy; add that line, then run this again"

log "user and folders"
id "$NAME" >/dev/null 2>&1 || useradd --system --no-create-home --shell /usr/sbin/nologin "$NAME"
install -d -m 0750 -o root -g "$NAME" "$CONF_DIR"

log "binary"
install -m 0755 "$STAGE/$NAME" /usr/local/bin/$NAME
$NAME --version

log "config"
new_key=false
if [[ ! -f $ENV_FILE ]]; then
  (
    umask 077
    echo "MCP_API_KEY=$($NAME gen-key)"
    echo "SEZNAM_EMAIL="
    echo "# SEZNAM_FROM_NAME=Your Name"
    echo "# Set to false if Seznam already files SMTP mail in Sent and you see duplicates."
    echo "SEZNAM_SAVE_SENT=true"
    echo "# OpenTelemetry traces and metrics over OTLP/HTTP; off while unset."
    echo "# OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318"
    echo "# OTEL_EXPORTER_OTLP_HEADERS=authorization=Bearer%20<token>"
  ) >"$ENV_FILE"
  new_key=true
fi
# Rewrite the host line, keep everything else.
sed -i '/^PUBLIC_HOST=/d' "$ENV_FILE"
echo "PUBLIC_HOST=${PUBLIC_HOST}" >>"$ENV_FILE"
chown root:"$NAME" "$ENV_FILE"
chmod 0640 "$ENV_FILE"
[[ -f $PASSWORD_FILE ]] || install -m 0600 -o root -g root /dev/null "$PASSWORD_FILE"

log "service"
install -m 0644 "$STAGE/$NAME.service" /etc/systemd/system/$NAME.service
systemctl daemon-reload
systemctl enable --quiet "$NAME"

have_credentials=true
grep -qE '^SEZNAM_EMAIL=.+' "$ENV_FILE" || have_credentials=false
[[ -s $PASSWORD_FILE ]] || have_credentials=false
if $have_credentials; then
  systemctl restart "$NAME"
  for _ in $(seq 1 20); do
    curl -fsS "http://127.0.0.1:$PORT/health" >/dev/null 2>&1 && break
    sleep 0.5
  done
  curl -fsS "http://127.0.0.1:$PORT/health" >/dev/null || die "$NAME did not come up; see journalctl -u $NAME"
else
  systemctl stop "$NAME" 2>/dev/null || true
  log "no Seznam credentials yet; the service starts after: mise run server:credentials"
fi

log "caddy site ${PUBLIC_HOST}"
previous_site="$(mktemp)"
had_site=false
if [[ -f $SITE_FILE ]]; then
  cp "$SITE_FILE" "$previous_site"
  had_site=true
fi
sed "s/__PUBLIC_HOST__/${PUBLIC_HOST}/g" "$STAGE/site.caddy" >"$SITE_FILE"
chmod 0644 "$SITE_FILE"
# Validate the whole config, other sites included, before touching Caddy.
if ! out="$(caddy validate --config /etc/caddy/Caddyfile --adapter caddyfile 2>&1)"; then
  if $had_site; then cp "$previous_site" "$SITE_FILE"; else rm -f "$SITE_FILE"; fi
  echo "$out" | tail -20 >&2
  die "Caddy config is invalid; the site file was rolled back and Caddy left untouched"
fi
rm -f "$previous_site"
# Graceful: other sites keep serving.
systemctl reload caddy
systemctl is-active --quiet caddy || die "caddy is not running; see journalctl -u caddy"

log "done: https://${PUBLIC_HOST}/mcp"
if $new_key; then
  echo "A new API key was generated. Read it with: mise run server:key"
fi
