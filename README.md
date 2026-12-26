# BigPDFView

<p align="center"><img src="data/icons/hicolor/scalable/apps/io.bigpdfview.BigPDFView.svg" alt="BigPDFView" width="256"></p>

**Um leitor de PDF que não demora para enviar o documento para
imprimir com as configurações desejadas.**

Esse é o objetivo principal do BigPDFView: abrir, conferir e imprimir
rápido, do jeito que você configurou — frente e verso, ímpares e
pares em duplex manual (você vira a pilha na mão entre uma passada e
outra), várias páginas por folha, escala, margens e o resto. A
leitura fluida existe para servir a isso.

Escrito em Rust com GTK4/libadwaita e Poppler, para Linux.

## O que ele faz

- **Impressão fiel**: envia o PDF original direto ao CUPS quando as
  opções permitem (sem rasterizar o documento inteiro); quando
  precisa compor folhas (várias páginas por folha, duplex manual),
  compõe folha a folha com prévia. Duplex manual guiado: imprime as
  ímpares, espera você virar a pilha e imprime as pares na ordem
  certa. Lembra as opções por impressora.
- **Leitura**: abas (lembra a última aba e reabre o último
  documento, se você quiser), página única, contínuo e duas
  páginas, zoom com ajustar à largura/página, rotação, busca no
  documento inteiro com destaque, links clicáveis.
- **Uso diário**: copiar texto selecionado e selecionar tudo —
  respeitando sempre a permissão do PDF (se o documento proíbe
  copiar, o programa não copia, nem ao extrair páginas ou salvar
  página como imagem). PDF com senha abre pedindo a senha.
- **OCR opcional**: documento só-imagem (escaneado) é detectado e o
  programa oferece reconhecer o texto da página com o Tesseract do
  sistema, para copiar e buscar. Sem Tesseract instalado, o resto
  funciona igual.
- **Painéis**: miniaturas completas (pequenas/médias/grandes, com
  botões − e + ao lado do título), sumário do PDF e detalhes do
  documento.
- **Tela inicial**: documentos recentes num espaço centralizado com
  rolagem, até 50 por padrão (configurável em Seleção →
  Configurações, de 1 a 200).
- **Menu do seu jeito**: hambúrguer ou barra de menu clássica logo
  abaixo da barra de título, com a mesma ordem nos dois modos
  (Arquivo: Abrir, Imprimir, Recentes; Configurações no Seleção).
  Atalhos configuráveis, tema claro/escuro/seguir o sistema.
- Ícones [Tabler](https://tabler.io/icons) (MIT) embutidos,
  exibidos no tamanho nativo da grade (24px) para ficarem nítidos.

Fora de escopo, de propósito: anotações, formulários, SyncTeX,
DjVu/PostScript. Para isso já existem programas bons; aqui o foco é
imprimir bem e rápido.

## Instalação

### Arch Linux (AUR) — recomendado, sem compilar

O binário é compilado no GitHub a cada lançamento; no AUR você só
baixa e instala, sem compilar nada na sua máquina:

```sh
yay -S bigpdfview    # binário pronto (x86_64) — ou paru
```

É um pacote só, publicado/atualizado automaticamente a cada
lançamento. O PKGBUILD fica em `packaging/arch/` deste repositório;
para instalar na mão, entre nessa pasta e rode `makepkg -si`.
Quem preferir compilar do fonte faz pelo clone (seção abaixo).

Fora do Arch, o mesmo binário pronto está no GitHub Release de cada
versão: baixe `bigpdfview-<versão>-linux-x86_64.tar.gz` (e confira
com o `.sha256` ao lado), descompacte e rode `./install.sh` dentro
da pasta (instala em `/usr`; `PREFIX`/`DESTDIR` ajustam o destino).
Ele precisa de GTK4, libadwaita, Poppler (glib), Cairo e CUPS
instalados — são as dependências de execução, sem Rust.

### Compilar do fonte

Requisitos: Rust (cargo) recente; GTK4 e libadwaita
(desenvolvimento); Poppler (glib) e Cairo; CUPS (`lp`/`lpstat`)
para imprimir; Tesseract opcional, só para o OCR.

No Arch: `pacman -S rust gtk4 libadwaita poppler-glib cairo cups`
(e `tesseract tesseract-data-por` para OCR em português).
No Debian/Ubuntu: `apt install cargo rustc libgtk-4-dev
libadwaita-1-dev libpoppler-glib-dev libcairo2-dev pkg-config cups`.

```sh
cargo build --release --locked --bin bigpdfview
./target/release/bigpdfview documento.pdf
```

Desenvolvimento: `cargo run -- documento.pdf`. Testes:
`cargo test --locked`. Formatação e lint: `cargo fmt --check` e
`cargo clippy --all-targets -- -D warnings`.

## Lançamento (mantenedor)

A versão sobe sozinha, sem editar número na mão:

1. No GitHub, aba **Actions → Lançamento → Run workflow**, escolha
   `patch`, `minor` ou `major`.
2. O workflow roda `scripts/bump-version.sh`, que atualiza a versão
   no `Cargo.toml`, no `Cargo.lock` e no PKGBUILD/`.SRCINFO` do
   pacote único `bigpdfview`; commita, cria a tag `vX.Y.Z` e
   **compila o binário no próprio GitHub**
   (`scripts/package_release.sh`: release otimizado e stripado,
   .desktop, ícones, traduções .mo dos 9 idiomas e licença, num
   tarball instalável com `install.sh`).
3. Grava o sha256 do tarball binário no PKGBUILD, commita, cria o
   GitHub Release com o tarball binário e o arquivo `.sha256` ao
   lado, e publica o pacote no AUR automaticamente (preparo único
   da chave em `packaging/arch/README.md`). Sem o segredo da chave,
   o passo do AUR é pulado com aviso, sem falhar o lançamento.

O mesmo script de bump roda local: `./scripts/bump-version.sh patch`
(`--dry-run` só mostra o que faria; `--check` roda
fmt/clippy/testes antes). Ele exige a árvore limpa.

Nota honesta sobre o binário: ele é compilado no runner do GitHub
(Ubuntu, x86_64) e linka com o GTK4/libadwaita/Poppler/Cairo do
sistema onde instala — no Arch atual isso é compatível; em sistema
muito antigo, prefira compilar do fonte pelo clone.

## Estrutura do código

Módulos pequenos, um assunto por arquivo, em `src/`: janela e menu
(`window`, `window_parts`, `main_menu`), construção da aba
(`tab_build`), renderização e pintura (`rendering`, `page_paint`,
`page_texture`), serviço Poppler único em thread própria
(`poppler_service`, `service_work`, `service_jobs`, `service_queue`,
`document_store`), impressão (`print_dialog*`, `print_plan`,
`print_args`, `printing`, `print_flow`, `print_file`), painéis
(`sidebar`), configurações e sessão (`dialogs`, `session`), OCR
(`ocr`, `ocr_ui`) e o estado do visualizador (`viewer_state`,
`app`). O controlador de cada aba separa chrome da janela, serviços
compartilhados, widgets da aba e estado/canais em estruturas
próprias.

## Traduções

O original da interface é em inglês e as traduções vivem em `po/`
(formato gettext): português brasileiro e europeu, espanhol,
francês, alemão, italiano, russo, chinês simplificado e japonês.
São traduções iniciais, revisáveis pela comunidade — correções são
bem-vindas. O programa segue o idioma do sistema e cai no inglês
quando não há tradução.

Para traduzir um idioma novo ou atualizar um existente:

1. Rode `scripts/update-translations.py` para sincronizar o
   `po/bigpdfview.pot` e os `po/*.po` com as strings do código.
2. Edite o `po/<idioma>.po` (Poedit ou editor de texto), sem deixar
   entrada vazia nem marcador `{nome}` divergente.
3. Confira com `scripts/update-translations.py --check`.
4. Idioma novo: crie o `po/<idioma>.po` a partir do `.pot` e
   acrescente o código dele em `po/LINGUAS`.

## Licença

GPL-2.0-or-later. Veja [LICENSE](LICENSE). Ícones Tabler sob licença
MIT, com atribuição em cada arquivo SVG.
