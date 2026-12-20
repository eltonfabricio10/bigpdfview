//! Arquivos temporários seguros: nome imprevisível, criação
//! exclusiva (`create_new`, nunca segue link simbólico plantado) e
//! permissão restrita (0600 no Unix). Página escaneada em
//! temporário é documento da pessoa: outro usuário local não lê,
//! outra aba não mistura e nome adivinhável não sobrescreve nada.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Sufixo imprevisível: bytes do sistema operacional quando
/// disponíveis, com processo + contador como reserva. Nunca é só
/// pid/página — nome previsível em pasta compartilhada é o defeito
/// que este módulo fecha.
fn random_suffix() -> String {
    let mut bytes = [0u8; 12];
    let from_os = File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .is_ok();
    if from_os {
        return bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    }
    let counter = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{}-{counter}-{nanos:x}", std::process::id())
}

fn create_new_private(path: &Path) -> io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// Cria um arquivo temporário privado em `dir` com nome
/// `{prefix}{aleatório}{extension}` e devolve caminho + arquivo já
/// aberto para escrita. Colisão de nome tenta outro nome; link
/// simbólico plantado no caminho sorteado também é colisão
/// (`create_new` recusa), nunca é seguido.
pub(crate) fn create_private_temp(
    dir: &Path,
    prefix: &str,
    extension: &str,
) -> io::Result<(PathBuf, File)> {
    let mut last_error = None;
    for _ in 0..128 {
        let path = dir.join(format!("{prefix}{}{extension}", random_suffix()));
        match create_new_private(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                last_error = Some(error);
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            crate::i18n::tr("could not reserve a temporary file"),
        )
    }))
}

/// Pasta temporária privada (0700 no Unix) para um trabalho só —
/// o OCR guarda PNG e saídas do Tesseract aqui dentro. Apaga tudo
/// ao sair de escopo, inclusive em erro ou cancelamento.
pub(crate) struct PrivateTempDir {
    path: PathBuf,
}

impl PrivateTempDir {
    pub(crate) fn create(prefix: &str) -> io::Result<Self> {
        let base = std::env::temp_dir();
        let mut last_error = None;
        for _ in 0..128 {
            let path = base.join(format!("{prefix}{}", random_suffix()));
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    last_error = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        Err(last_error.unwrap_or_else(|| {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                crate::i18n::tr("could not reserve a temporary folder"),
            )
        }))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::{create_private_temp, PrivateTempDir};

    #[test]
    fn private_temp_is_unique_restricted_and_never_follows_symlink() {
        let dir = PrivateTempDir::create("bigpdfview-test-temp-").expect("temp dir");
        let (first, _file) =
            create_private_temp(dir.path(), "pagina-", ".png").expect("first temp");
        let (second, _file) =
            create_private_temp(dir.path(), "pagina-", ".png").expect("second temp");
        assert_ne!(first, second, "cada execução tem seu temporário");
        assert!(first.file_name().unwrap().to_string_lossy().len() > 20);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&first).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "temporário só do dono");
            let dir_mode = std::fs::metadata(dir.path()).unwrap().permissions().mode();
            assert_eq!(dir_mode & 0o777, 0o700, "pasta só do dono");
            // Link plantado com o nome que seria usado não é seguido:
            // create_new recusa e o alvo fica intacto.
            let target = dir.path().join("alvo.txt");
            std::fs::write(&target, b"intacto").unwrap();
            let link = dir.path().join("plantado.png");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let error = super::create_new_private(&link).expect_err("symlink recusado");
            assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
            assert_eq!(std::fs::read(&target).unwrap(), b"intacto");
        }
        let path = dir.path().to_path_buf();
        drop(dir);
        assert!(!path.exists(), "pasta temporária some ao terminar");
    }
}
