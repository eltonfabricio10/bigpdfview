#!/usr/bin/env bash
# Publica/atualiza o pacote único do BigPDFView no AUR:
#   bigpdfview  (binário pronto, sem compilar)  <- packaging/arch/
# Vai para o repositório bigpdfview do AUR, com PKGBUILD e .SRCINFO
# já atualizados (versão e sha256) pelo workflow de lançamento.
#
# Uso: scripts/publish-aur.sh <versao>
# Ambiente:
#   AUR_SSH_PRIVATE_KEY  chave privada dedicada do AUR (segredo do
#                        GitHub; nunca impressa em log). Sem ela, a
#                        publicação é pulada com aviso, sem erro.
#   AUR_REPO_URL         destino do bigpdfview
#                        (padrão: ssh://aur@aur.archlinux.org/bigpdfview.git)
#   AUR_GIT_NAME/EMAIL   autor do commit no AUR (opcional)
set -euo pipefail

version="${1:?uso: publish-aur.sh <versao>}"
root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# pacote -> pasta com PKGBUILD/.SRCINFO neste repositório
packages=(
  "bigpdfview packaging/arch ${AUR_REPO_URL:-ssh://aur@aur.archlinux.org/bigpdfview.git}"
)

# Chave/SSH só quando algum destino é o AUR de verdade (ssh://).
# Destino local (simulação em teste) não pede segredo nenhum.
needs_ssh=0
for entry in "${packages[@]}"; do
  read -r _pkg _dir repo_url <<<"$entry"
  [[ "$repo_url" == ssh://* ]] && needs_ssh=1
done

if [[ "$needs_ssh" == 1 ]]; then
  if [[ -z "${AUR_SSH_PRIVATE_KEY:-}" ]]; then
    echo "::warning::Segredo AUR_SSH_PRIVATE_KEY nao configurado; publicacao no AUR (bigpdfview) pulada. Veja packaging/arch/README.md."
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

publish_one() {
  local pkg="$1" pkg_dir="$2" repo_url="$3"
  local aur_dir="$work/$pkg"
  if ! git clone --quiet "$repo_url" "$aur_dir" 2>/dev/null; then
    # Pacote ainda inexistente: comeca vazio; o primeiro push o cria.
    git init --quiet -b master "$aur_dir"
    git -C "$aur_dir" remote add origin "$repo_url"
  fi
  # Repositório vazio clonado: garante a branch master do AUR.
  if ! git -C "$aur_dir" rev-parse --verify --quiet HEAD >/dev/null; then
    git -C "$aur_dir" symbolic-ref HEAD refs/heads/master
  fi

  cp "$root/$pkg_dir/PKGBUILD" "$aur_dir/PKGBUILD"
  cp "$root/$pkg_dir/.SRCINFO" "$aur_dir/.SRCINFO"

  git -C "$aur_dir" config user.name "${AUR_GIT_NAME:-github-actions[bot]}"
  git -C "$aur_dir" config user.email \
    "${AUR_GIT_EMAIL:-41898282+github-actions[bot]@users.noreply.github.com}"
  git -C "$aur_dir" add PKGBUILD .SRCINFO
  if git -C "$aur_dir" diff --cached --quiet; then
    echo "AUR ($pkg) ja esta na v$version; nada a publicar."
    return 0
  fi
  git -C "$aur_dir" commit --quiet -m "$pkg v$version"
  git -C "$aur_dir" push --quiet origin HEAD:master
  echo "AUR ($pkg) atualizado para a v$version."
}

# Publica o pacote único; erro aparece no fim.
status=0
for entry in "${packages[@]}"; do
  read -r pkg pkg_dir repo_url <<<"$entry"
  publish_one "$pkg" "$pkg_dir" "$repo_url" || status=1
done
exit "$status"
