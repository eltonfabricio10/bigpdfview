# Pacotes Arch / AUR do BigPdfView

Dois pacotes, sem confusão:

- **`bigpdfview`** (nesta pasta): o principal, de lançamento. Compila
  da tag `vX.Y.Z` do GitHub, com sha256 do tarball gravado pelo
  workflow de lançamento.
- **`bigpdfview-git`** (pasta `bigpdfview-git/`): compila do último
  commit do `main`, `pkgver` dinâmico e checksum `SKIP` (correto
  para fonte git). Opcional; publique só se quiser.

## Publicar no AUR (primeira vez)

Na sua conta do AUR (com a chave SSH cadastrada lá):

```sh
git clone ssh://aur@aur.archlinux.org/bigpdfview.git
cd bigpdfview
cp ~/caminho/do/repo/packaging/arch/PKGBUILD .
makepkg --printsrcinfo > .SRCINFO
makepkg -si            # confere que compila e instala
git add PKGBUILD .SRCINFO
git commit -m "bigpdfview: pacote inicial"
git push
```

O mesmo vale para o `bigpdfview-git`, trocando o nome do repositório
e a pasta de origem.

## Atualizar a cada lançamento

1. Rode o lançamento no GitHub (Actions → Lançamento). Ele sobe a
   versão, tagueia e grava o sha256 novo no PKGBUILD/`.SRCINFO`
   deste repositório.
2. Copie os dois arquivos atualizados para o clone do AUR,
   regenere o `.SRCINFO` com `makepkg --printsrcinfo > .SRCINFO`
   (confere a consistência), teste com `makepkg -si`, commit e
   push no AUR.

Antes do primeiro lançamento não há tag nem tarball: o PKGBUILD
fica com `sha256sums=('SKIP')` de propósito. O workflow grava o
sha256 real assim que a primeira tag existir — não publique no AUR
antes disso, ou o pacote apontaria para uma tag inexistente.
