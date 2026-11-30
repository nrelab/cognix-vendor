#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CONSUMER_ROOT="$(cd "$REPO_ROOT/.." && pwd)"

usage() {
  cat >&2 <<'EOF'
Usage: sync.sh [--dry-run] [--source-dir DIR]

Sync the consumer workspace (default: $SOURCE_DIR or /workspaces/cognix-dev)
into this repository, then re-vendor the warpdotdev git dependencies it uses.
EOF
}

dry_run=()
source_dir="${SOURCE_DIR:-}"
while [ $# -gt 0 ]; do
  case "$1" in
    --dry-run) dry_run=(--dry-run) ;;
    --source-dir) shift; source_dir="${1:?--source-dir requires a value}" ;;
    --source-dir=*) source_dir="${1#--source-dir=}" ;;
    -h|--help) usage; exit 0 ;;
    *) echo "unknown argument: $1" >&2; usage; exit 2 ;;
  esac
  shift
done
source_dir="${source_dir:-/workspaces/cognix-dev}"

command -v rsync >/dev/null 2>&1 || { echo "rsync is required" >&2; exit 1; }
[ -d "$source_dir" ] || { echo "source directory not found: $source_dir" >&2; exit 1; }

rsync -a --delete "${dry_run[@]}" \
  --exclude='.git/' \
  --exclude='target/' \
  --exclude='scripts/' \
  "$source_dir/" "$CONSUMER_ROOT/"

# vendor_used.py needs tomllib (Python >= 3.11); fall back to newer interpreters.
PYTHON="${PYTHON:-python3}"
if ! "$PYTHON" -c 'import tomllib' >/dev/null 2>&1; then
  for candidate in python3.13 python3.12 python3.11; do
    if command -v "$candidate" >/dev/null 2>&1 \
      && "$candidate" -c 'import tomllib' >/dev/null 2>&1; then
      PYTHON="$candidate"
      break
    fi
  done
fi
"$PYTHON" -c 'import tomllib' >/dev/null 2>&1 || {
  echo "python with tomllib (>=3.11) is required; set PYTHON to override" >&2
  exit 1
}
"$PYTHON" "$REPO_ROOT/scripts/vendor_used.py" \
  --source-dir "$source_dir" \
  --vendor-dir "$REPO_ROOT" \
  --consumer-root "$CONSUMER_ROOT" \
  "${dry_run[@]}"

echo "Synced $source_dir -> $CONSUMER_ROOT"
