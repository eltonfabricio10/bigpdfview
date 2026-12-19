# Pacotes Arch / AUR do BigPdfView

Dois pacotes, sem confusão:

- **`bigpdfview`** (nesta pasta): o principal, de lançamento. Compila
  da tag `vX.Y.Z` do GitHub, com sha256 do tarball gravado pelo
  workflow de lançamento. **Publicado no AUR automaticamente** a
  cada lançamento.
- **`bigpdfview-git`** (pasta `bigpdfview-git/`): compila do último
  commit do `main`, `pkgver` dinâmico e checksum `SKIP` (correto
  para fonte git). Opcional; publique só se quiser, na mão.

## Publicação automática no AUR

O workflow **Lançamento** (Actions → Lançamento → Run workflow)
termina publicando no AUR: ele clona
`ssh://aur@aur.archlinux.org/bigpdfview.git`, copia o `PKGBUILD` e
o `.SRCINFO` já atualizados com a versão e o sha256 novos, commita
e dá push. Se o pacote ainda não existir, esse primeiro push o
cria. Se nada mudou, o passo termina sem erro. A lógica fica em
`scripts/publish-aur.sh`, e a host key do AUR é conferida contra a
impressão oficial antes de conectar.

### Preparo único (uma vez só)

1. Crie sua conta no AUR: https://aur.archlinux.org/register
2. Gere um par de chaves SSH **dedicado** só para o AUR, na sua
   máquina, sem senha (o workflow não digita senha):

   ```sh
   ssh-keygen -t ed25519 -f ~/.ssh/aur_bigpdfview -N ""
   ```

3. Na conta do AUR (My Account → SSH Public Key), cole o conteúdo
   da chave **pública**: `cat ~/.ssh/aur_bigpdfview.pub`
4. No GitHub, no repositório `bigpdfview`: Settings → Secrets and
   variables → Actions → New repository secret, nome
   **`AUR_SSH_PRIVATE_KEY`**, valor = conteúdo inteiro da chave
   **privada** `~/.ssh/aur_bigpdfview`.

A chave privada vai só nesse segredo do GitHub: nunca cole em
chat, issue ou arquivo do repositório. Sem o segredo configurado,
o lançamento funciona e o passo do AUR é pulado com um aviso no
log, sem falhar o lançamento.

## Manual (reserva)

Se um dia precisar publicar na mão, com a chave cadastrada na sua
conta do AUR:

```sh
git clone ssh://aur@aur.archlinux.org/bigpdfview.git
cd bigpdfview
cp ~/caminho/do/repo/packaging/arch/PKGBUILD .
cp ~/caminho/do/repo/packaging/arch/.SRCINFO .
makepkg -si            # confere que compila e instala
git add PKGBUILD .SRCINFO
git commit -m "bigpdfview: atualizacao"
git push
```

O mesmo vale para o `bigpdfview-git`, trocando o nome do
repositório e a pasta de origem.
