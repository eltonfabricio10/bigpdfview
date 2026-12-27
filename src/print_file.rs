//! Salvar como PDF fiel às opções, com escrita atômica e sem
//! sobrescrever em silêncio. A decisão de cópia pura mora em
//! `printing::print_to_file_is_plain_copy`; aqui é a execução.

use crate::i18n::{tr, trf};
use crate::printing::{
    inspect_pdf, inspect_pdf_page_sizes, io_error_message, print_to_file_is_plain_copy,
    render_for_printing, validate_print_options, Duplex, PrintErrorKind, PrintFailure,
    PrintOptions, PrintOutcome, PrintPathKind, PrintResult,
};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

/// Verdadeiro quando os dois caminhos são o mesmo arquivo — pelo
/// caminho canonicalizado (symlink, "..", grafia diferente) ou, no
/// Unix, pelo par dispositivo+inode (hardlink). Comparar só o texto
/// do caminho deixava um symlink para o próprio documento truncar o
/// original ao salvar como PDF (A2).
pub(crate) fn is_same_file(first: &Path, second: &Path) -> bool {
    if first == second {
        return true;
    }
    if let (Ok(first_canonical), Ok(second_canonical)) =
        (first.canonicalize(), second.canonicalize())
    {
        if first_canonical == second_canonical {
            return true;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(first_meta), Ok(second_meta)) =
            (std::fs::metadata(first), std::fs::metadata(second))
        {
            return first_meta.dev() == second_meta.dev() && first_meta.ino() == second_meta.ino();
        }
    }
    false
}

/// Destino de escrita atômica: escreve num temporário no mesmo
/// diretório e só renomeia por cima do destino no fim. Cancelar ou
/// falhar no meio deixa o arquivo anterior intacto e nenhum PDF
/// parcial com nome de arquivo bom. Renomear substitui o próprio
/// symlink de destino, nunca o arquivo apontado por ele.
struct AtomicDestination {
    temp: PathBuf,
    destination: PathBuf,
    committed: bool,
}

impl AtomicDestination {
    fn create(destination: &Path) -> Result<Self, PrintFailure> {
        static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
        let parent = destination
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let name = destination
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document.pdf".to_string());
        for _ in 0..128 {
            let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let temp = parent.join(format!(
                ".{name}.bigpdfview-tmp-{}-{id}",
                std::process::id()
            ));
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
            {
                Ok(file) => {
                    drop(file);
                    return Ok(Self {
                        temp,
                        destination: destination.to_path_buf(),
                        committed: false,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(PrintFailure::new(
                        PrintErrorKind::Io,
                        trf(
                            "Could not create the file in the chosen folder. Check that you can write there and try again.",
                            &[("error", io_error_message(&error))],
                        ),
                    ))
                }
            }
        }
        Err(PrintFailure::new(
            PrintErrorKind::Io,
            tr("Could not prepare a file in the chosen folder. Check that you can write there and try again."),
        ))
    }

    fn temp_path(&self) -> &Path {
        &self.temp
    }

    fn commit(&mut self) -> Result<(), PrintFailure> {
        // Preserva as permissões do arquivo substituído, quando ele
        // existe e não é um atalho.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(metadata) = std::fs::symlink_metadata(&self.destination) {
                if metadata.file_type().is_file() {
                    let _ = std::fs::set_permissions(
                        &self.temp,
                        std::fs::Permissions::from_mode(metadata.permissions().mode()),
                    );
                }
            }
        }
        std::fs::rename(&self.temp, &self.destination).map_err(|error| {
            PrintFailure::new(
                PrintErrorKind::Io,
                trf(
                    "Could not finish writing the PDF file: {error}.",
                    &[("error", io_error_message(&error))],
                ),
            )
        })?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for AtomicDestination {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.temp);
        }
    }
}

/// Salvar como PDF fiel às opções escolhidas.
///
/// Papel, orientação, escala, rotação, N-up, cinza, margens,
/// intervalo e pares/ímpares entram no arquivo gerado; a cópia pura
/// do original só acontece quando o resultado seria de fato o mesmo
/// documento (ver `print_to_file_is_plain_copy`). A escrita é
/// atômica e nunca sobrescreve em silêncio: destino existente sem
/// `overwrite_existing` volta `PrintErrorKind::DestinationExists`
/// para a interface perguntar. Cópias e frente e verso não se
/// aplicam a arquivo e são recusados com erro claro, em vez de
/// ignorados em silêncio.
pub(crate) fn print_to_file(
    source: &Path,
    destination: &Path,
    options: &PrintOptions,
    cancel: &AtomicBool,
    deadline: Instant,
) -> PrintResult {
    if is_same_file(source, destination) {
        return Err(PrintFailure::new(
            PrintErrorKind::SameFile,
            tr("That is the document itself. Choose another name so you do not lose the original."),
        ));
    }
    if options.copies > 1
        || options.duplex != Duplex::OneSided
        || options.manual_duplex_pass.is_some()
    {
        return Err(PrintFailure::new(
            PrintErrorKind::InvalidOptions,
            tr("Copies and two-sided printing do not apply to saving as PDF. Turn those options off or choose a printer."),
        ));
    }
    if let Some(parent) = destination.parent() {
        if !parent.as_os_str().is_empty() && !parent.is_dir() {
            return Err(PrintFailure::new(
                PrintErrorKind::Io,
                trf(
                    "The chosen folder does not exist: {path}.",
                    &[("path", parent.display().to_string())],
                ),
            ));
        }
    }
    if destination.is_dir() {
        return Err(PrintFailure::new(
            PrintErrorKind::Io,
            trf(
                "That is a folder, not a file: {path}.",
                &[("path", destination.display().to_string())],
            ),
        ));
    }
    let destination_exists = std::fs::symlink_metadata(destination).is_ok();
    if destination_exists && !options.overwrite_existing {
        return Err(PrintFailure::new(
            PrintErrorKind::DestinationExists,
            trf("A file with that name already exists: {path}. Confirm to replace it or choose another name.", &[("path", destination.display().to_string())]),
        ));
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(PrintFailure::new(
            PrintErrorKind::Cancelled,
            tr("Printing cancelled by the user."),
        ));
    }
    let page_sizes = inspect_pdf_page_sizes(source).map_err(PrintFailure::from)?;
    validate_print_options(options, page_sizes.len() as i32)
        .map_err(|message| PrintFailure::new(PrintErrorKind::InvalidOptions, message))?;
    // A inspeção manda no "está cifrado" (a interface pode ainda
    // não saber): cópia pura preserva a proteção e diz isso;
    // arquivo gerado desprotege e avisa — nunca em silêncio.
    let inspection = inspect_pdf(source).map_err(PrintFailure::from)?;
    if options.respect_copy_permission && !inspection.copy_allowed {
        return Err(PrintFailure::new(
            PrintErrorKind::CopyDenied,
            crate::page_ops::copy_denied_message(),
        ));
    }
    let encrypted = options.document_encrypted || inspection.encrypted;
    let plain_copy = print_to_file_is_plain_copy(options, Some(&page_sizes));
    let mut atomic = AtomicDestination::create(destination)?;
    let (message, path_kind) = if plain_copy {
        // Caminho rápido também para arquivo: nada muda no conteúdo,
        // mas a escrita continua atômica.
        let bytes = std::fs::copy(source, atomic.temp_path()).map_err(|error| {
            PrintFailure::new(
                PrintErrorKind::Io,
                trf(
                    "Could not save the PDF file: {error}.",
                    &[("error", io_error_message(&error))],
                ),
            )
        })?;
        (
            trf(
                "PDF file saved ({bytes} bytes): {path}.{note}",
                &[
                    ("bytes", bytes.to_string()),
                    ("path", destination.display().to_string()),
                    (
                        "note",
                        if encrypted {
                            tr(" The original password/protection was kept.")
                        } else {
                            String::new()
                        },
                    ),
                ],
            ),
            PrintPathKind::PlainCopyToFile,
        )
    } else {
        render_for_printing(source, atomic.temp_path(), options, cancel, deadline)
            .map_err(PrintFailure::from)?;
        (
            trf(
                "PDF file generated: {path}.{note}",
                &[
                    ("path", destination.display().to_string()),
                    (
                        "note",
                        if encrypted {
                            tr(" Warning: the generated file does not have the original password/protection.")
                        } else {
                            String::new()
                        },
                    ),
                ],
            ),
            PrintPathKind::RenderedToFile,
        )
    };
    if cancel.load(Ordering::Relaxed) {
        // Sem commit: o temporário some e o destino fica intacto.
        return Err(PrintFailure::new(
            PrintErrorKind::Cancelled,
            tr("Printing cancelled by the user."),
        ));
    }
    atomic.commit()?;
    Ok(PrintOutcome::simple(message, path_kind))
}
