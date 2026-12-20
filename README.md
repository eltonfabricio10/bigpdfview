# BigPdfView

<p align="center"><img src="assets/bigpdfview-logo.png" alt="BigPdfView" width="256"></p>

**Um leitor de PDF que não demora para enviar o documento para
imprimir com as configurações desejadas.**

Esse é o objetivo principal do BigPdfView: abrir, conferir e imprimir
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
  rolagem, até 50 por padrão (configurável em Editar →
  Configurações, de 1 a 200).
- **Menu do seu jeito**: hambúrguer ou barra de menu clássica logo
  abaixo da barra de título, com a mesma ordem nos dois modos
  (Arquivo: Abrir, Imprimir, Recentes; Configurações no Editar).
  Atalhos configuráveis, tema claro/escuro/seguir o sistema.
- Ícones [Tabler](https://tabler.io/icons) (MIT) embutidos,
  exibidos no tamanho nativo da grade (24px) para ficarem nítidos.

Fora de escopo, de propósito: anotações, formulários, SyncTeX,
DjVu/PostScript. Para isso já existem programas bons; aqui o foco é
imprimir bem e rápido.

## Instalação

### Arch Linux (AUR)

Quando o pacote estiver publicado no AUR:

```sh
yay -S bigpdfview        # ou paru, ou makepkg manual
```

Enquanto isso, o PKGBUILD pronto fica em `packaging/arch/` deste
repositório (e a variante `bigpdfview-git`, que compila do último
commit, em `packaging/arch/bigpdfview-git/`). Para instalar na mão:

```sh
cd packaging/arch
makepkg -si
```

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
   no `Cargo.toml`, no `Cargo.lock`, no PKGBUILD e no `.SRCINFO`;
   commita, cria a tag `vX.Y.Z`, calcula o sha256 do tarball da tag
   e grava no PKGBUILD/`.SRCINFO`, compila o binário, cria o
   GitHub Release com o pacote e publica no AUR automaticamente
   (preparo único da chave em `packaging/arch/README.md`).

O mesmo script roda local: `./scripts/bump-version.sh patch`
(`--dry-run` só mostra o que faria; `--check` roda
fmt/clippy/testes antes). Ele exige a árvore limpa.

Nota honesta sobre o artefato do Release: é o binário compilado no
runner do GitHub (Ubuntu), útil para quem tem GTK4/libadwaita/
Poppler compatíveis; a forma recomendada de instalar continua sendo
o pacote da distribuição (AUR) ou compilar do fonte.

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
