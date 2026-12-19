#!/usr/bin/env bash
# Publica/atualiza o pacote bigpdfview no AUR a partir de
# packaging/arch/PKGBUILD e packaging/arch/.SRCINFO.
#
# Uso: scripts/publish-aur.sh <versao>
# Ambiente:
#   AUR_SSH_PRIVATE_KEY  chave privada dedicada do AUR (segredo do
#                        GitHub; nunca impressa em log)
#   AUR_REPO_URL         destino (padrao: ssh://aur@aur.archlinux.org/bigpdfview.git)
#   AUR_GIT_NAME/EMAIL   autor do commit no AUR (opcional)
set -euo pipefail

version="${1:?uso: publish-aur.sh <versao>}"
repo_url="${AUR_REPO_URL:-ssh://aur@aur.archlinux.org/bigpdfview.git}"
root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

if [[ "$repo_url" == ssh://* ]]; then
  if [[ -z "${AUR_SSH_PRIVATE_KEY:-}" ]]; then
    echo "::warning::Segredo AUR_SSH_PRIVATE_KEY nao configurado; publicacao no AUR pulada. Veja packaging/arch/README.md."
    exit 0
  fi
  key="$work/aur_key"
  printf '%s\n' "$AUR_SSH_PRIVATE_KEY" > "$key"
  chmod 600 "$key"
  # Host key do AUR conferida contra a impressao oficial publicada
  # (Ed25519), nunca aceita cegamente.
  ssh-keyscan -t ed25519 aur.archlinux.org > "$work/known_hosts" 2>/dev/null
  fingerprint="$(ssh-keygen -lf "$work/known_hosts" | awk '{print $2}')"
  expected="SHA256:RFzBCUItH9LZS0cKB5UE6ceAYhBD5C8GeOBip8Z11+4"
  if [[ "$fingerprint" != "$expected" ]]; then
    echo "Host key do AUR nao confere: $fingerprint" >&2
    exit 1
  fi
  export GIT_SSH_COMMAND="ssh -i $key -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=$work/known_hosts"
fi

aur_dir="$work/bigpdfview"
if ! git clone --quiet "$repo_url" "$aur_dir" 2>/dev/null; then
  # Pacote ainda inexistente: comeca vazio; o primeiro push o cria.
  git init --quiet -b master "$aur_dir"
  git -C "$aur_dir" remote add origin "$repo_url"
fi

cp "$root/packaging/arch/PKGBUILD" "$aur_dir/PKGBUILD"
cp "$root/packaging/arch/.SRCINFO" "$aur_dir/.SRCINFO"

cd "$aur_dir"
git config user.name "${AUR_GIT_NAME:-github-actions[bot]}"
git config user.email "${AUR_GIT_EMAIL:-41898282+github-actions[bot]@users.noreply.github.com}"
git add PKGBUILD .SRCINFO
if git diff --cached --quiet; then
  echo "AUR ja esta na v$version; nada a publicar."
  exit 0
fi
git commit --quiet -m "bigpdfview v$version"
git push --quiet origin HEAD:master
echo "AUR atualizado para a v$version."
