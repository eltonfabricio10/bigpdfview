#!/usr/bin/env bash
# Compila o release otimizado e monta o tarball binário completo e
# instalável do lançamento:
#
#   bigpdfview-<versão>-linux-<arch>.tar.gz
#   └── bigpdfview-<versão>-linux-<arch>/
#       ├── bin/bigpdfview            (stripado)
#       ├── share/applications/io.bigpdfview.BigPDFView.desktop
#       ├── share/icons/hicolor/…     (PNG 16–512 gerados do SVG + SVG)
#       ├── share/locale/<idioma>/LC_MESSAGES/bigpdfview.mo
#       ├── share/licenses/bigpdfview/LICENSE
#       ├── share/doc/bigpdfview/README.md
#       └── install.sh                (DESTDIR/PREFIX, sem compilar)
#
# É esse tarball que o GitHub Release anexa (com o .sha256 ao lado)
# e que o pacote bigpdfview do AUR baixa e instala sem compilar.
# Destino: $DIST_DIR (padrão: dist/ na raiz do repo).
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIST_DIR="${DIST_DIR:-$ROOT_DIR/dist}"
# Resolve relative destinations against the caller's working directory, not ROOT_DIR.
mkdir -p "$DIST_DIR"
DIST_DIR="$(cd "$DIST_DIR" && pwd)"
TARGET_DIR="$ROOT_DIR/target"
ARCH="$(uname -m)"
VERSION="$(sed -n 's/^version = "\([0-9][^"]*\)"/\1/p' "$ROOT_DIR/Cargo.toml" | head -1)"
if [[ -z "$VERSION" ]]; then
  echo "Não achei a versão no Cargo.toml." >&2
  exit 1
fi
BUNDLE="bigpdfview-$VERSION-linux-$ARCH"
STAGE_DIR="$DIST_DIR/$BUNDLE"
ARCHIVE_PATH="$DIST_DIR/$BUNDLE.tar.gz"

cd "$ROOT_DIR"

# Ícones PNG são gerados do SVG na hora de empacotar (não ficam
# versionados no repo). Prefere o rsvg-convert; sem ele, usa o
# gdk-pixbuf-thumbnailer (precisa do loader SVG do librsvg). Sem
# nenhum dos dois, para antes de compilar, com erro claro.
ICON_SVG="$ROOT_DIR/data/icons/hicolor/scalable/apps/io.bigpdfview.BigPDFView.svg"
if command -v rsvg-convert >/dev/null 2>&1; then
  gerar_icone_png() {
    rsvg-convert --width "$1" --height "$1" --output "$2" "$ICON_SVG"
  }
elif command -v gdk-pixbuf-thumbnailer >/dev/null 2>&1; then
  gerar_icone_png() {
    gdk-pixbuf-thumbnailer --size "$1" "$ICON_SVG" "$2"
  }
else
  echo "Erro: não achei rasterizador de SVG para gerar os ícones PNG." >&2
  echo "Instale o rsvg-convert (pacote librsvg2-bin no Debian/Ubuntu, librsvg no Arch)" >&2
  echo "ou o gdk-pixbuf-thumbnailer com o loader SVG do librsvg, e rode de novo." >&2
  exit 1
fi

cargo build --locked --release --bin bigpdfview --target-dir "$TARGET_DIR"

# Árvore de instalação limpa a cada rodada (nada de arquivo velho).
rm -rf "$STAGE_DIR"
mkdir -p "$STAGE_DIR/bin" \
  "$STAGE_DIR/share/applications" \
  "$STAGE_DIR/share/licenses/bigpdfview" \
  "$STAGE_DIR/share/doc/bigpdfview"

install -m755 "$TARGET_DIR/release/bigpdfview" "$STAGE_DIR/bin/bigpdfview"
# O profile release já stripa (strip = true no Cargo.toml); o strip
# explícito garante o binário enxuto mesmo se o profile mudar.
if [[ "$(head -c 4 "$STAGE_DIR/bin/bigpdfview")" == $'\x7fELF' ]] \
   && command -v strip >/dev/null; then
  strip --strip-unneeded "$STAGE_DIR/bin/bigpdfview"
fi

install -m644 data/io.bigpdfview.BigPDFView.desktop \
  "$STAGE_DIR/share/applications/io.bigpdfview.BigPDFView.desktop"
for size in 16 24 32 48 64 128 256 512; do
  icone_png="$STAGE_DIR/share/icons/hicolor/${size}x${size}/apps/io.bigpdfview.BigPDFView.png"
  mkdir -p "$(dirname "$icone_png")"
  gerar_icone_png "$size" "$icone_png"
  chmod 644 "$icone_png"
done
install -Dm644 data/icons/hicolor/scalable/apps/io.bigpdfview.BigPDFView.svg \
  "$STAGE_DIR/share/icons/hicolor/scalable/apps/io.bigpdfview.BigPDFView.svg"

# Traduções compiladas (.po -> .mo), instaláveis em /usr/share/locale.
python3 "$ROOT_DIR/scripts/compile-translations.py" "$STAGE_DIR/share/locale"

install -m644 LICENSE "$STAGE_DIR/share/licenses/bigpdfview/LICENSE"
install -m644 README.md "$STAGE_DIR/share/doc/bigpdfview/README.md"
install -m755 scripts/install-binary.sh "$STAGE_DIR/install.sh"

# Tar ordenado e sem dono/grupo da máquina que compilou.
tar --sort=name --owner=0 --group=0 --numeric-owner \
  -cf - -C "$DIST_DIR" "$BUNDLE" | gzip -n > "$ARCHIVE_PATH"
# sha256 publicado ao lado do tarball no GitHub Release (conferível
# com `sha256sum -c`) e gravado no PKGBUILD do bigpdfview.
(cd "$DIST_DIR" && sha256sum "$BUNDLE.tar.gz" > "$BUNDLE.tar.gz.sha256")

echo "Release bundle created at $ARCHIVE_PATH"
cat "$ARCHIVE_PATH.sha256"
