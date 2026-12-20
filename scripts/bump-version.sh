#!/usr/bin/env bash
# Sobe a versão do BigPDFView sem editar número na mão.
#
# Uso:
#   scripts/bump-version.sh patch|minor|major [--dry-run] [--check]
#
# Atualiza Cargo.toml, Cargo.lock e o PKGBUILD/.SRCINFO do pacote
# único de lançamento (bigpdfview, binário pronto): pkgver, pkgrel=1,
# sha256 volta a SKIP até o workflow gravar o do tarball binário. Não commita nem cria tag: quem
# faz isso é o workflow de lançamento (ou você, na mão, depois).
# Exige árvore limpa (fora --dry-run) para não misturar o bump com
# trabalho em andamento.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

usage() {
  echo "Uso: $0 patch|minor|major [--dry-run] [--check]" >&2
  exit 2
}

bump="${1:-}"
case "$bump" in
  patch|minor|major) shift ;;
  -h|--help) usage ;;
  *) usage ;;
esac

dry_run=0
check=0
for arg in "$@"; do
  case "$arg" in
    --dry-run) dry_run=1 ;;
    --check) check=1 ;;
    *) usage ;;
  esac
done

current="$(sed -n 's/^version = "\([0-9]*\.[0-9]*\.[0-9]*\)"/\1/p' Cargo.toml | head -1)"
if [ -z "$current" ]; then
  echo "Não achei a versão no Cargo.toml." >&2
  exit 1
fi
IFS=. read -r major minor patch <<<"$current"
case "$bump" in
  major) major=$((major + 1)); minor=0; patch=0 ;;
  minor) minor=$((minor + 1)); patch=0 ;;
  patch) patch=$((patch + 1)) ;;
esac
next="$major.$minor.$patch"

echo "Versão: $current -> $next ($bump)"

if [ "$dry_run" = 1 ]; then
  echo "[dry-run] Atualizaria Cargo.toml, Cargo.lock e o PKGBUILD/.SRCINFO do pacote único."
  echo "[dry-run] Tag do lançamento seria v$next."
  exit 0
fi

if [ -n "$(git status --porcelain)" ]; then
  echo "Árvore suja: commite ou guarde o trabalho antes do bump." >&2
  exit 1
fi

if [ "$check" = 1 ]; then
  cargo fmt --check
  cargo clippy --locked --all-targets -- -D warnings
  cargo test --locked
fi

# Cargo.toml: só a versão do pacote (primeira ocorrência).
sed -i "0,/^version = \"$current\"/s//version = \"$next\"/" Cargo.toml
# Cargo.lock: a entrada do próprio bigpdfview.
python3 - "$current" "$next" <<'PY'
import re, sys
current, nxt = sys.argv[1], sys.argv[2]
text = open("Cargo.lock").read()
text = re.sub(
    r'(name = "bigpdfview"\nversion = )"' + re.escape(current) + r'"',
    r'\g<1>"' + nxt + r'"',
    text,
    count=1,
)
open("Cargo.lock", "w").write(text)
PY
# PKGBUILD + .SRCINFO do pacote único de lançamento. As trocas de
# versão na linha source cobrem o formato do binário pronto:
#   bigpdfview-<v>.tar.gz::…/v<v>/bigpdfview-<v>-linux-x86_64.tar.gz
for pkg_dir in packaging/arch; do
  sed -i "s/^pkgver=.*/pkgver=$next/; s/^pkgrel=.*/pkgrel=1/; s/^sha256sums=.*/sha256sums=('SKIP')/" \
    "$pkg_dir/PKGBUILD"
  sed -i "s/^\tpkgver = .*/\tpkgver = $next/; s/^\tpkgrel = .*/\tpkgrel = 1/; s/^\tsha256sums = .*/\tsha256sums = SKIP/; s/-$current\.tar\.gz/-$next.tar.gz/; s|/v$current\.tar\.gz|/v$next.tar.gz|; s|/v$current/|/v$next/|; s/bigpdfview-$current-linux/bigpdfview-$next-linux/" \
    "$pkg_dir/.SRCINFO"
done

echo "Pronto: versão $next gravada. Próximos passos (workflow faz):"
echo "  git commit -am \"Lançamento v$next\" && git tag v$next"
