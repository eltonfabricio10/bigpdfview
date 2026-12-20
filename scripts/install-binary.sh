#!/usr/bin/env bash
# Instala o tarball binário do BigPDFView sem compilar nada.
# Vai dentro do tarball do lançamento, ao lado de bin/ e share/.
#
# Uso: ./install.sh            (instala em /usr; use sudo se precisar)
#      PREFIX=/usr/local ./install.sh
#      DESTDIR=/tmp/stage ./install.sh   (simulação/empacotamento)
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
dest="${DESTDIR:-}${PREFIX:-/usr}"

install -Dm755 "$here/bin/bigpdfview" "$dest/bin/bigpdfview"
install -Dm644 "$here/share/applications/io.bigpdfview.BigPDFView.desktop" \
  "$dest/share/applications/io.bigpdfview.BigPDFView.desktop"
for icon in "$here"/share/icons/hicolor/*/apps/io.bigpdfview.BigPDFView.*; do
  size="$(basename "$(dirname "$(dirname "$icon")")")"
  install -Dm644 "$icon" \
    "$dest/share/icons/hicolor/$size/apps/$(basename "$icon")"
done
for mo in "$here"/share/locale/*/LC_MESSAGES/bigpdfview.mo; do
  lang="$(basename "$(dirname "$(dirname "$mo")")")"
  install -Dm644 "$mo" "$dest/share/locale/$lang/LC_MESSAGES/bigpdfview.mo"
done
install -Dm644 "$here/share/licenses/bigpdfview/LICENSE" \
  "$dest/share/licenses/bigpdfview/LICENSE"
install -Dm644 "$here/share/doc/bigpdfview/README.md" \
  "$dest/share/doc/bigpdfview/README.md"

echo "BigPDFView instalado em $dest/bin/bigpdfview"
