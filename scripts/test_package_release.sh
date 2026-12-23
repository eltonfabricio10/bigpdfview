#!/usr/bin/env bash
# Simulação do empacotamento binário sem compilar de verdade: cargo
# dublê, fixture mínima (desktop, ícones, po) e conferência do
# layout do tarball, do .sha256 e da instalação em DESTDIR.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK_DIR="$(mktemp -d)"
trap 'rm -rf -- "$WORK_DIR"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

# An isolated fixture avoids touching the project's target/dist or invoking Cargo.
PROJECT="$WORK_DIR/project with spaces"
mkdir -p "$PROJECT/scripts" "$PROJECT/data/icons/hicolor/scalable/apps" \
  "$PROJECT/po" "$WORK_DIR/bin" "$WORK_DIR/caller"
cp "$ROOT_DIR/scripts/package_release.sh" "$PROJECT/scripts/"
cp "$ROOT_DIR/scripts/install-binary.sh" "$PROJECT/scripts/"
cp "$ROOT_DIR/scripts/compile-translations.py" "$PROJECT/scripts/"
printf '[package]\nname = "bigpdfview"\nversion = "9.9.9"\n' > "$PROJECT/Cargo.toml"
printf 'fixture readme\n' > "$PROJECT/README.md"
printf 'fixture license\n' > "$PROJECT/LICENSE"
printf '[Desktop Entry]\nName=BigPDFView\n' \
  > "$PROJECT/data/io.bigpdfview.BigPDFView.desktop"
# Sem PNG versionado: o package_release gera os PNG do SVG, então a
# fixture só tem o SVG (válido, quadrado) e um rsvg-convert dublê
# logo abaixo — o teste não depende de rasterizador na máquina.
printf '<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512" viewBox="0 0 512 512"><rect width="512" height="512" fill="#ff0000"/></svg>\n' \
  > "$PROJECT/data/icons/hicolor/scalable/apps/io.bigpdfview.BigPDFView.svg"
printf 'pt_BR es\n' > "$PROJECT/po/LINGUAS"
for lang in pt_BR es; do
  printf 'msgid ""\nmsgstr "Content-Type: text/plain; charset=UTF-8\\n"\n\nmsgid "Open"\nmsgstr "Abrir"\n' \
    > "$PROJECT/po/$lang.po"
done

cat > "$WORK_DIR/bin/cargo" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
[[ "$PWD" == "$EXPECTED_ROOT" ]] || exit 20
[[ "$#" == 7 ]] || exit 21
[[ "$1" == build && "$2" == --locked && "$3" == --release ]] || exit 22
[[ "$4" == --bin && "$5" == bigpdfview && "$6" == --target-dir ]] || exit 23
[[ "$7" == "$EXPECTED_ROOT/target" ]] || exit 24
printf '%s\n' "$@" > "$CARGO_CALL_LOG"
# A failed build must not package even a stale executable.
if [[ "${MOCK_CARGO_FAIL:-0}" == 1 ]]; then exit 42; fi
mkdir -p "$7/release"
printf 'mock executable\n' > "$7/release/bigpdfview"
chmod +x "$7/release/bigpdfview"
MOCK
chmod +x "$WORK_DIR/bin/cargo"

cat > "$WORK_DIR/bin/rsvg-convert" <<'MOCK'
#!/usr/bin/env bash
# Dublê do rsvg-convert: confere os argumentos que o
# package_release passa e grava um PNG de mentira com o tamanho
# pedido, para o teste conferir que cada tamanho foi gerado.
set -euo pipefail
width="" height="" output="" input=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --width) width="$2"; shift 2 ;;
    --height) height="$2"; shift 2 ;;
    --output) output="$2"; shift 2 ;;
    *) input="$1"; shift ;;
  esac
done
[[ -n "$width" && "$width" == "$height" && -n "$output" && -f "$input" ]] || exit 31
printf 'png %sx%s\n' "$width" "$height" > "$output"
MOCK
chmod +x "$WORK_DIR/bin/rsvg-convert"
export PATH="$WORK_DIR/bin:$PATH"
export EXPECTED_ROOT="$PROJECT"
export CARGO_CALL_LOG="$WORK_DIR/cargo-call.log"
# Deliberately conflicting: the script must use its explicit target directory.
export CARGO_TARGET_DIR="$WORK_DIR/wrong target"
cd "$WORK_DIR/caller"

BUNDLE="bigpdfview-9.9.9-linux-$(uname -m)"

check_bundle() {
    local destination="$1"
    local archive="$destination/$BUNDLE.tar.gz"
    [[ -f "$archive" ]] || fail "archive missing: $archive"
    (cd "$destination" && sha256sum -c "$BUNDLE.tar.gz.sha256" >/dev/null) \
      || fail "sha256 does not check: $archive"
    local listing
    listing="$(tar -tzf "$archive")"
    for entry in \
      "$BUNDLE/bin/bigpdfview" \
      "$BUNDLE/install.sh" \
      "$BUNDLE/share/applications/io.bigpdfview.BigPDFView.desktop" \
      "$BUNDLE/share/icons/hicolor/16x16/apps/io.bigpdfview.BigPDFView.png" \
      "$BUNDLE/share/icons/hicolor/24x24/apps/io.bigpdfview.BigPDFView.png" \
      "$BUNDLE/share/icons/hicolor/32x32/apps/io.bigpdfview.BigPDFView.png" \
      "$BUNDLE/share/icons/hicolor/48x48/apps/io.bigpdfview.BigPDFView.png" \
      "$BUNDLE/share/icons/hicolor/64x64/apps/io.bigpdfview.BigPDFView.png" \
      "$BUNDLE/share/icons/hicolor/128x128/apps/io.bigpdfview.BigPDFView.png" \
      "$BUNDLE/share/icons/hicolor/256x256/apps/io.bigpdfview.BigPDFView.png" \
      "$BUNDLE/share/icons/hicolor/512x512/apps/io.bigpdfview.BigPDFView.png" \
      "$BUNDLE/share/icons/hicolor/scalable/apps/io.bigpdfview.BigPDFView.svg" \
      "$BUNDLE/share/locale/pt_BR/LC_MESSAGES/bigpdfview.mo" \
      "$BUNDLE/share/locale/es/LC_MESSAGES/bigpdfview.mo" \
      "$BUNDLE/share/licenses/bigpdfview/LICENSE" \
      "$BUNDLE/share/doc/bigpdfview/README.md"; do
      grep -qx "$entry" <<<"$listing" || fail "missing in archive: $entry"
    done
    rm -rf "$WORK_DIR/extracted"
    mkdir -p "$WORK_DIR/extracted"
    tar -xzf "$archive" -C "$WORK_DIR/extracted"
    [[ -x "$WORK_DIR/extracted/$BUNDLE/bin/bigpdfview" ]] \
      || fail "binary not executable"
    cmp "$PROJECT/target/release/bigpdfview" \
      "$WORK_DIR/extracted/$BUNDLE/bin/bigpdfview"
    # Instalação simulada em DESTDIR, sem compilar.
    rm -rf "$WORK_DIR/destdir"
    DESTDIR="$WORK_DIR/destdir" \
      "$WORK_DIR/extracted/$BUNDLE/install.sh" >/dev/null
    [[ -x "$WORK_DIR/destdir/usr/bin/bigpdfview" ]] \
      || fail "DESTDIR: binary missing/not executable"
    [[ -f "$WORK_DIR/destdir/usr/share/applications/io.bigpdfview.BigPDFView.desktop" ]] \
      || fail "DESTDIR: .desktop missing"
    [[ -f "$WORK_DIR/destdir/usr/share/icons/hicolor/scalable/apps/io.bigpdfview.BigPDFView.svg" ]] \
      || fail "DESTDIR: icon missing"
    # PNG gerado do SVG pelo dublê, no tamanho pedido.
    grep -qx 'png 512x512' \
      "$WORK_DIR/extracted/$BUNDLE/share/icons/hicolor/512x512/apps/io.bigpdfview.BigPDFView.png" \
      || fail "generated 512 PNG has wrong content"
    grep -qx 'png 16x16' \
      "$WORK_DIR/extracted/$BUNDLE/share/icons/hicolor/16x16/apps/io.bigpdfview.BigPDFView.png" \
      || fail "generated 16 PNG has wrong content"
    [[ -f "$WORK_DIR/destdir/usr/share/locale/pt_BR/LC_MESSAGES/bigpdfview.mo" ]] \
      || fail "DESTDIR: .mo missing"
    [[ -f "$WORK_DIR/destdir/usr/share/licenses/bigpdfview/LICENSE" ]] \
      || fail "DESTDIR: license missing"
}

DIST_DIR='relative output/release' bash "$PROJECT/scripts/package_release.sh" >/dev/null
check_bundle "$WORK_DIR/caller/relative output/release"
[[ ! -e "$PROJECT/relative output" ]] || fail "relative destination resolved after cd"
[[ ! -e "$CARGO_TARGET_DIR" ]] || fail "CARGO_TARGET_DIR overrode explicit target"
echo 'PASS: relative destination, spaces, --locked, explicit target-dir, layout, sha256, DESTDIR install'

DIST_DIR="$WORK_DIR/absolute output" bash "$PROJECT/scripts/package_release.sh" >/dev/null
check_bundle "$WORK_DIR/absolute output"
echo 'PASS: absolute destination'

# Do not let an inherited DIST_DIR prevent testing the default.
env -u DIST_DIR bash "$PROJECT/scripts/package_release.sh" >/dev/null
check_bundle "$PROJECT/dist"
echo 'PASS: default destination'

if MOCK_CARGO_FAIL=1 DIST_DIR="$WORK_DIR/failed output" bash "$PROJECT/scripts/package_release.sh" >/dev/null 2>&1; then
    fail 'failed Cargo build reported success'
fi
[[ ! -e "$WORK_DIR/failed output/$BUNDLE.tar.gz" ]] || fail 'archive produced after failure'
echo 'PASS: failed build stops packaging (even with a stale binary)'
