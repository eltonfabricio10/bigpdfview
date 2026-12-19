//! Compila os ícones Tabler embutidos (icons/) num GResource, para o
//! programa não depender do tema de ícones do sistema nem mostrar
//! ícones repetidos/quebrados.

fn main() {
    glib_build_tools::compile_resources(
        &["icons"],
        "icons/gpdfview.gresource.xml",
        "gpdfview.gresource",
    );
}
