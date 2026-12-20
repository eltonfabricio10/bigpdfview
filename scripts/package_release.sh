#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIST_DIR="${DIST_DIR:-$ROOT_DIR/dist}"
# Resolve relative destinations against the caller's working directory, not ROOT_DIR.
mkdir -p "$DIST_DIR"
DIST_DIR="$(cd "$DIST_DIR" && pwd)"
TARGET_DIR="$ROOT_DIR/target"
ARCH="$(uname -m)"
ARCHIVE_PATH="$DIST_DIR/bigpdfview-linux-$ARCH.tar.gz"

cd "$ROOT_DIR"

cargo build --locked --release --bin bigpdfview --target-dir "$TARGET_DIR"

cp "$TARGET_DIR/release/bigpdfview" "$DIST_DIR/bigpdfview"
# Traduções compiladas (.po -> .mo), instaláveis em /usr/share/locale.
python3 "$ROOT_DIR/scripts/compile-translations.py" "$DIST_DIR/locale"
cp "$ROOT_DIR/README.md" "$DIST_DIR/README.md"
cp "$ROOT_DIR/LICENSE" "$DIST_DIR/LICENSE"

tar -czf "$ARCHIVE_PATH" -C "$DIST_DIR" bigpdfview README.md LICENSE locale

echo "Release bundle created at $ARCHIVE_PATH"
