#!/usr/bin/env bash
set -euo pipefail

REPO_DIR="$(cd "$(dirname "$0")/.." && pwd)"
APP_PATH="${1:-$HOME/Applications/VortexMac.app}"

exec "$REPO_DIR/scripts/build-app.sh" "$APP_PATH"
