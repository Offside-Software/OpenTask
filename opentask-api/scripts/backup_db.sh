#!/usr/bin/env bash
set -euo pipefail

# Manual database backup script for OpenTask (Linux / macOS / Docker)
# Exports the `opentask` schema to `opentask-api/backup/opentask_backup_<timestamp>.sql`.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
API_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
ROOT_DIR="$(cd "$API_DIR/.." && pwd)"
BACKUP_DIR="${BACKUP_DIR:-$API_DIR/backup}"

# Load .env if present and POSTGRESQL_DATABASE_URL is not already set
if [[ -z "${POSTGRESQL_DATABASE_URL:-}" ]]; then
  for env_file in "$API_DIR/.env" "$ROOT_DIR/.env"; do
    if [[ -f "$env_file" ]]; then
      set -a
      # shellcheck disable=SC1090
      source <(grep -E '^[A-Za-z_][A-Za-z0-9_]*=' "$env_file" | grep -v '^GH_APP_PRIVATE_KEY=')
      set +a
    fi
  done
fi

if [[ -z "${POSTGRESQL_DATABASE_URL:-}" ]]; then
  USER="${POSTGRESQL_USERNAME:-postgres}"
  PASS="${POSTGRESQL_PASSWORD:-}"
  HOST="${POSTGRESQL_HOST:-localhost}"
  PORT="${POSTGRESQL_PORT:-5432}"
  DB="${POSTGRESQL_DATABASE:-postgres}"
  if [[ -n "$PASS" ]]; then
    POSTGRESQL_DATABASE_URL="postgresql://${USER}:${PASS}@${HOST}:${PORT}/${DB}"
  else
    POSTGRESQL_DATABASE_URL="postgresql://${USER}@${HOST}:${PORT}/${DB}"
  fi
fi

mkdir -p "$BACKUP_DIR"
TIMESTAMP="$(date -u +%Y%m%d_%H%M%S)"
OUT_FILE="$BACKUP_DIR/opentask_backup_${TIMESTAMP}.sql"
TMP_FILE="${OUT_FILE}.tmp"

echo "Backing up opentask schema to $OUT_FILE ..."
pg_dump "$POSTGRESQL_DATABASE_URL" \
  --schema=opentask \
  --no-owner \
  --no-privileges \
  --format=plain \
  --file="$TMP_FILE"

mv "$TMP_FILE" "$OUT_FILE"
echo "Backup complete: $OUT_FILE ($(wc -c < "$OUT_FILE") bytes)"
