//! Voz natural (Piper) baixada na primeira vez, a pedido da
//! pessoa: catálogo fixado de vozes e do motor, caminhos em
//! `~/.local/share/bigpdfview/voice/` e estado do que já está
//! no disco. Nada é baixado nem embutido no pacote; o download
//! em si mora em `voice_download` e só roda com o sim explícito.
//!
//! Motor: wheels oficiais do PyPI (piper-tts 1.9.2, GPL-3.0-or-
//! later, projeto OHF-Voice/piper1-gpl, mais dependências),
//! descompactados numa pasta própria e rodados com o `python3`
//! do sistema — sem venv e sem pip. Vozes: repositório oficial
//! `rhasspy/piper-voices` no Hugging Face, só as de cadeia de
//! licença limpa (CC0/CC-BY, com o MODEL_CARD ao lado). Japonês
//! e chinês ficam fora por ora: exigiriam extras pesados
//! (pyopenjtalk / g2pW+transformers) — aviso claro em vez de
//! voz robótica.

use std::path::{Path, PathBuf};

/// Uma voz do catálogo: arquivos oficiais e conferência
/// (tamanho + MD5 do `voices.json` oficial).
pub(crate) struct Voice {
    /// Locale gravado nas configurações ("pt_BR").
    pub locale: &'static str,
    /// Nome da voz no repositório ("pt_BR-faber-medium").
    pub id: &'static str,
    /// Pasta do idioma na URL ("pt").
    lang: &'static str,
    /// Nome do locutor na URL, já escapado ("tug%C3%A3o").
    speaker_url: &'static str,
    pub onnx_md5: &'static str,
    pub json_size: u64,
    pub json_md5: &'static str,
    pub card_size: u64,
    pub card_md5: &'static str,
}

/// Tamanho do modelo de todas as vozes do catálogo (medium).
pub(crate) const VOICE_ONNX_SIZE: u64 = 63_221_984;

pub(crate) const VOICES: [Voice; 8] = [
    Voice {
        locale: "pt_BR",
        id: "pt_BR-faber-medium",
        lang: "pt",
        speaker_url: "faber",
        onnx_md5: "9bf6f0670e3651512a786434bd0a6efe",
        json_size: 6_257,
        json_md5: "ab7990a354da6eca95f2f259f8f6464a",
        card_size: 456,
        card_md5: "2f11a9efed64d60f057228057893e649",
    },
    Voice {
        locale: "pt_PT",
        id: "pt_PT-tugão-medium",
        lang: "pt",
        speaker_url: "tug%C3%A3o",
        onnx_md5: "7d21dbef0251852d72940bd95967c76c",
        json_size: 6_280,
        json_md5: "4b09a0a27ff46c75e6a9c59add84e56a",
        card_size: 459,
        card_md5: "809429de751d5560019dc1710375eeff",
    },
    Voice {
        locale: "en_US",
        id: "en_US-joe-medium",
        lang: "en",
        speaker_url: "joe",
        onnx_md5: "8dd388e2a102cbde27ca3fba4e78f488",
        json_size: 6_284,
        json_md5: "52d70146e7b2340ff5fee410f2dc9041",
        card_size: 423,
        card_md5: "6b74715035811ff52524e22559e68f55",
    },
    Voice {
        locale: "es_ES",
        id: "es_ES-davefx-medium",
        lang: "es",
        speaker_url: "davefx",
        onnx_md5: "0e0aa6d60c4cf692f86c27ee31801e01",
        json_size: 6_175,
        json_md5: "8e9cb5395dc87dea98b87406b407c963",
        card_size: 418,
        card_md5: "77d758f38c638617a6c3609ba2357956",
    },
    Voice {
        locale: "fr_FR",
        id: "fr_FR-siwis-medium",
        lang: "fr",
        speaker_url: "siwis",
        onnx_md5: "bb8456dcd54ce8143ee62c19bf2d4b41",
        json_size: 6_369,
        json_md5: "9b6d1fac88510aa90c0cfc5a74e224fe",
        card_size: 502,
        card_md5: "e91cf50daa58d5ef95d1c8fe3caf2099",
    },
    Voice {
        locale: "de_DE",
        id: "de_DE-thorsten-medium",
        lang: "de",
        speaker_url: "thorsten",
        onnx_md5: "e2fe077168bfe802e951e717dfa85873",
        json_size: 6_455,
        json_md5: "dac4f7530c978753aeb40f214245659f",
        card_size: 427,
        card_md5: "77302e0f4569b902d16e49db4a43492d",
    },
    Voice {
        locale: "it_IT",
        id: "it_IT-paola-medium",
        lang: "it",
        speaker_url: "paola",
        onnx_md5: "a30ce2075673dad72e1b80847ba47543",
        json_size: 6_114,
        json_md5: "f1cd952cef30216fe657e162f3404512",
        card_size: 452,
        card_md5: "cbbb9bb1e0c8a6dc4058fb9ea5c5fadc",
    },
    Voice {
        locale: "ru_RU",
        id: "ru_RU-denis-medium",
        lang: "ru",
        speaker_url: "denis",
        onnx_md5: "0fdddcfaf23c01e9804bab8004e7d725",
        json_size: 6_196,
        json_md5: "f4932d114829349b68007cbf4ee5147e",
        card_size: 418,
        card_md5: "73e83feade9efaf4a342c62c0d84cae0",
    },
];

impl Voice {
    /// Nome legível no idioma da interface.
    pub(crate) fn label(&self) -> String {
        use crate::i18n::tr;
        match self.locale {
            "pt_BR" => tr("Portuguese (Brazil)"),
            "pt_PT" => tr("Portuguese (Portugal)"),
            "en_US" => tr("English (United States)"),
            "es_ES" => tr("Spanish (Spain)"),
            "fr_FR" => tr("French (France)"),
            "de_DE" => tr("German (Germany)"),
            "it_IT" => tr("Italian (Italy)"),
            _ => tr("Russian (Russia)"),
        }
    }

    /// URL oficial de um arquivo da voz ("….onnx", "….onnx.json"
    /// ou "MODEL_CARD"). O nome do arquivo na URL também vai
    /// escapado quando tem acento (tugão).
    pub(crate) fn file_url(&self, file: &str) -> String {
        format!(
            "https://huggingface.co/rhasspy/piper-voices/resolve/main/{}/{}/{}/medium/{}",
            self.lang,
            self.locale,
            self.speaker_url,
            file.replace('ã', "%C3%A3")
        )
    }

    pub(crate) fn onnx_name(&self) -> String {
        format!("{}.onnx", self.id)
    }

    pub(crate) fn json_name(&self) -> String {
        format!("{}.onnx.json", self.id)
    }

    /// Bytes do download completo da voz.
    pub(crate) fn download_size(&self) -> u64 {
        VOICE_ONNX_SIZE + self.json_size + self.card_size
    }
}

pub(crate) fn voice_by_locale(locale: &str) -> Option<&'static Voice> {
    VOICES.iter().find(|voice| voice.locale == locale)
}

/// Escolha gravada: "auto" ou locale do catálogo; qualquer
/// outra coisa volta para "auto" (arquivo antigo/adulterado
/// nunca quebra nem inventa voz).
pub(crate) fn normalize_choice(value: &str) -> String {
    let value = value.trim();
    if voice_by_locale(value).is_some() {
        value.to_string()
    } else {
        "auto".to_string()
    }
}

/// Voz que a escolha pede. `None` quando o idioma da interface
/// ainda não tem voz natural (japonês/chinês) — quem chama
/// avisa com clareza em vez de cair numa voz robótica.
pub(crate) fn resolve_voice(choice: &str, interface_language: &str) -> Option<&'static Voice> {
    let choice = normalize_choice(choice);
    if choice != "auto" {
        return voice_by_locale(&choice);
    }
    let locale = match interface_language {
        "pt_BR" | "pt" => "pt_BR",
        "pt_PT" => "pt_PT",
        "en" => "en_US",
        "es" => "es_ES",
        "fr" => "fr_FR",
        "de" => "de_DE",
        "it" => "it_IT",
        "ru" => "ru_RU",
        _ => return None,
    };
    voice_by_locale(locale)
}

/// Pasta da voz/motor. `None` sem HOME: sem saber onde é a casa
/// da pessoa, não grava em "./.local/..." (regra das
/// configurações e do cache de OCR).
pub(crate) fn voice_root() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| voice_root_for_home(Path::new(&home)))
}

pub(crate) fn voice_root_for_home(home: &Path) -> PathBuf {
    home.join(".local/share/bigpdfview/voice")
}

pub(crate) fn engine_dir(root: &Path) -> PathBuf {
    root.join("engine")
}

pub(crate) fn voice_dir(root: &Path, voice: &Voice) -> PathBuf {
    root.join("voices").join(voice.id)
}

pub(crate) fn voice_model_path(root: &Path, voice: &Voice) -> PathBuf {
    voice_dir(root, voice).join(voice.onnx_name())
}

/// Marca de motor completo: gravada na pasta temporária antes
/// da promoção, com a versão do Python para a qual os wheels
/// nativos foram baixados. Python trocou de versão menor, o
/// motor antigo não serve (onnxruntime/numpy são por versão) e
/// o programa oferece baixar de novo em vez de falhar calado.
pub(crate) const ENGINE_MARKER: &str = ".bigpdfview-engine";

pub(crate) fn engine_marker_text(python_minor: u32) -> String {
    format!("piper-tts=1.9.2\npython=3.{python_minor}\n")
}

pub(crate) fn engine_installed_for(root: &Path, python_minor: u32) -> bool {
    let dir = engine_dir(root);
    dir.join("piper_tts").is_dir()
        && std::fs::read_to_string(dir.join(ENGINE_MARKER))
            .map(|text| text == engine_marker_text(python_minor))
            .unwrap_or(false)
}

/// Motor presente, seja para qual Python for (para mostrar o
/// estado/tamanho nas Configurações).
pub(crate) fn engine_present(root: &Path) -> bool {
    engine_dir(root).join(ENGINE_MARKER).is_file()
}

pub(crate) fn voice_installed(root: &Path, voice: &Voice) -> bool {
    let dir = voice_dir(root, voice);
    std::fs::metadata(dir.join(voice.onnx_name()))
        .map(|meta| meta.len() == VOICE_ONNX_SIZE)
        .unwrap_or(false)
        && dir.join(voice.json_name()).is_file()
        && dir.join("MODEL_CARD").is_file()
}

/// Tamanho em disco de uma pasta (recursivo, só arquivos).
pub(crate) fn dir_size(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(entry.path()),
                Ok(kind) if kind.is_file() => {
                    total += entry.metadata().map(|meta| meta.len()).unwrap_or(0);
                }
                _ => {}
            }
        }
    }
    total
}

/// Apaga motor e vozes baixadas (só a pasta `voice/` inteira).
/// Devolve os bytes liberados; pasta ausente libera zero.
pub(crate) fn remove_all(root: &Path) -> u64 {
    let freed = dir_size(root);
    if std::fs::remove_dir_all(root).is_ok() {
        freed
    } else {
        0
    }
}

/// Um wheel oficial do PyPI, fixado por versão, URL, tamanho e
/// SHA-256 conferidos no JSON do PyPI.
pub(crate) struct Wheel {
    pub name: &'static str,
    pub url: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

const WHEELS_COMMON: [Wheel; 5] = [
    Wheel {
        name: "piper-tts 1.9.2",
        url: "https://files.pythonhosted.org/packages/3d/45/fc821cfc3d380a754f7056aebbaf89d3b836130466842d29870e347c8dd3/piper_tts-1.9.2-cp39-abi3-manylinux_2_17_x86_64.manylinux2014_x86_64.manylinux_2_28_x86_64.whl",
        size: 34_809_967,
        sha256: "d6a62533362dc536efba5a71723a53c12676466904bea0ffe0d9e731b2e212a5",
    },
    Wheel {
        name: "pathvalidate 3.3.1",
        url: "https://files.pythonhosted.org/packages/9a/70/875f4a23bfc4731703a5835487d0d2fb999031bd415e7d17c0ae615c18b7/pathvalidate-3.3.1-py3-none-any.whl",
        size: 24_305,
        sha256: "5263baab691f8e1af96092fa5137ee17df5bdfbd6cff1fcac4d6ef4bc2e1735f",
    },
    Wheel {
        name: "flatbuffers 26.12.11",
        url: "https://files.pythonhosted.org/packages/e6/7f/bcc7654037a71c703a330be75a85a76b0b548c8d0edbfe092a662d268724/flatbuffers-26.12.11-py3-none-any.whl",
        size: 30_962,
        sha256: "d66fbef33012bcb895eed8254f91ced8c3d5ef4ed6019ae3fe96195edd53e6b3",
    },
    Wheel {
        name: "protobuf 7.37.1",
        url: "https://files.pythonhosted.org/packages/f3/bc/b6e53029e29a62f5c1d0390027f4e05232454fa94a4dc888e99aaa7d78ae/protobuf-7.37.1-py3-none-any.whl",
        size: 181_457,
        sha256: "4bd055200f6efc2ce1a7bdfc73c9849092b2c12b3a3f6be4d39cc1d1c4a7331d",
    },
    Wheel {
        name: "packaging 26.4",
        url: "https://files.pythonhosted.org/packages/ba/7b/5504f91c9c2733f693d7759e50ede5d27119d4da7e5836c46d3b5ff81d56/packaging-26.4-py3-none-any.whl",
        size: 140_049,
        sha256: "81383611a09c1bc0b08b76e0fd5829d7c6824c65b27a6aee339da133f4233ea2",
    },
];

/// Wheels do motor para este Python; `None` fora de 3.11–3.14.
pub(crate) fn engine_wheels(python_minor: u32) -> Option<Vec<&'static Wheel>> {
    let native: &'static [Wheel; 2] = match python_minor {
        11 => &NATIVE_311,
        12 => &NATIVE_312,
        13 => &NATIVE_313,
        14 => &NATIVE_314,
        _ => return None,
    };
    let mut wheels: Vec<&'static Wheel> = WHEELS_COMMON.iter().collect();
    wheels.extend(native.iter());
    Some(wheels)
}

/// Wheels nativos por versão menor do Python 3 (onnxruntime
/// 1.32.0 e numpy 2.4.6 — o numpy 2.5.x abandonou o Python
/// 3.11, por isso a linha 2.4, que cobre 3.11–3.14).
const NATIVE_311: [Wheel; 2] = [
    Wheel {
        name: "onnxruntime 1.32.0",
        url: "https://files.pythonhosted.org/packages/1d/46/e6f356c9539d2eed44126de3421a81e217da2ad91b22dc11b379cb1e384f/onnxruntime-1.32.0-cp311-cp311-manylinux_2_28_x86_64.whl",
        size: 27_773_237,
        sha256: "5a34fc4dfeb5a7b4a74c95dcba1e773d722abda720b474edf1b0c419dc6d163d",
    },
    Wheel {
        name: "numpy 2.4.6",
        url: "https://files.pythonhosted.org/packages/02/03/74fe2a4cb3817d94d86402f2506554130a2f01414e299b5a843e5a8a957f/numpy-2.4.6-cp311-cp311-manylinux_2_27_x86_64.manylinux_2_28_x86_64.whl",
        size: 16_918_164,
        sha256: "89cd468399cfd2504718f0ba50e410dca55a170b61a02ad92bb18c8a65186e93",
    },
];

const NATIVE_312: [Wheel; 2] = [
    Wheel {
        name: "onnxruntime 1.32.0",
        url: "https://files.pythonhosted.org/packages/a3/81/55845186c20cba59f614991f4065dea148e48eeb9749893768c85ce64327/onnxruntime-1.32.0-cp312-cp312-manylinux_2_28_x86_64.whl",
        size: 27_780_211,
        sha256: "99e1074c4b2197accd5073052a465361be17b89c093b8ffb6e6bd8f986c52df8",
    },
    Wheel {
        name: "numpy 2.4.6",
        url: "https://files.pythonhosted.org/packages/99/60/14115e6364fa676c5397c2ad3004e527e9aa487abf5d0706ec81bbd08529/numpy-2.4.6-cp312-cp312-manylinux_2_27_x86_64.manylinux_2_28_x86_64.whl",
        size: 16_645_538,
        sha256: "90f9849678c75fe7afa2d348ac842c168b0a4d3d61919687216dfc547976d853",
    },
];

const NATIVE_313: [Wheel; 2] = [
    Wheel {
        name: "onnxruntime 1.32.0",
        url: "https://files.pythonhosted.org/packages/92/74/1f7c51522822e93aa91f633ebcd75688e2deebeca5901b2e6da8a8c5ad7c/onnxruntime-1.32.0-cp313-cp313-manylinux_2_28_x86_64.whl",
        size: 27_780_404,
        sha256: "02ea12a28c069ea8510093d95a7f6ff8126bfd9fc5c0d3381c03b80fb2b424ba",
    },
    Wheel {
        name: "numpy 2.4.6",
        url: "https://files.pythonhosted.org/packages/a5/9d/3584b9984ca4c047aea75214ce1a4c4c73d849bd71b604264b7f5653f8a8/numpy-2.4.6-cp313-cp313-manylinux_2_27_x86_64.manylinux_2_28_x86_64.whl",
        size: 16_633_220,
        sha256: "a7830bab239b79cda9c08c2da014761cafb48da6150e1da17ac06283f43b6089",
    },
];

const NATIVE_314: [Wheel; 2] = [
    Wheel {
        name: "onnxruntime 1.32.0",
        url: "https://files.pythonhosted.org/packages/94/b5/cd55e7f1dfcf2e5fbf3a6915a8c6b4cf81df091e81de2db40e58357ffba4/onnxruntime-1.32.0-cp314-cp314-manylinux_2_28_x86_64.whl",
        size: 27_780_528,
        sha256: "48b878f9551d465aa79ee94ecaf49a1f6b5d27f2975efa775ded374db14d0af1",
    },
    Wheel {
        name: "numpy 2.4.6",
        url: "https://files.pythonhosted.org/packages/f3/eb/ebffaa97dc55502df69584a8f0dcf07f69a3e0b3e2323670a2722db9aa39/numpy-2.4.6-cp314-cp314-manylinux_2_27_x86_64.manylinux_2_28_x86_64.whl",
        size: 16_638_245,
        sha256: "a2c306dea656c12c68f51f4cea133cbe78ca7435eb28c735eac1d3ebe73be6e8",
    },
];

pub(crate) fn engine_download_size(python_minor: u32) -> u64 {
    engine_wheels(python_minor)
        .map(|wheels| wheels.iter().map(|wheel| wheel.size).sum())
        .unwrap_or(0)
}

/// Python do sistema e versão menor, se servir (3.11–3.14,
/// x86_64). Erro já em texto claro para a pessoa, nomeando o
/// que falta — nada baixa nesse caso.
pub(crate) fn system_python() -> Result<(PathBuf, u32), String> {
    use crate::i18n::tr;
    if std::env::consts::ARCH != "x86_64" {
        return Err(tr(
            "The natural voice is not available for this computer yet.",
        ));
    }
    let Some(python) = find_program("python3") else {
        return Err(tr(
            "The natural voice needs Python, which is not installed on this computer. Install Python from your system's software store, then try again.",
        ));
    };
    let output = std::process::Command::new(&python)
        .args([
            "-c",
            "import sys; print(sys.version_info[0]); print(sys.version_info[1])",
        ])
        .output();
    let minor = output.ok().and_then(|output| {
        let text = String::from_utf8_lossy(&output.stdout);
        let mut lines = text.lines();
        let major: u32 = lines.next()?.trim().parse().ok()?;
        let minor: u32 = lines.next()?.trim().parse().ok()?;
        (major == 3).then_some(minor)
    });
    match minor {
        Some(minor @ 11..=14) => Ok((python, minor)),
        _ => Err(tr(
            "The Python on this computer is not the version the natural voice needs, so nothing was downloaded. Update Python and try again.",
        )),
    }
}

/// Programa no PATH, como a pessoa enxerga (mesmo padrão do
/// Tesseract no OCR).
pub(crate) fn find_program(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

pub(crate) fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_urls_and_sizes() {
        assert_eq!(VOICES.len(), 8);
        for voice in &VOICES {
            assert!(voice
                .file_url(&voice.onnx_name())
                .starts_with("https://huggingface.co/rhasspy/piper-voices/resolve/main/"));
            assert_eq!(voice.onnx_md5.len(), 32);
            assert!(voice.download_size() > VOICE_ONNX_SIZE);
        }
        let faber = voice_by_locale("pt_BR").unwrap();
        assert_eq!(
            faber.file_url(&faber.onnx_name()),
            "https://huggingface.co/rhasspy/piper-voices/resolve/main/pt/pt_BR/faber/medium/pt_BR-faber-medium.onnx"
        );
        let tugao = voice_by_locale("pt_PT").unwrap();
        assert_eq!(
            tugao.file_url(&tugao.onnx_name()),
            "https://huggingface.co/rhasspy/piper-voices/resolve/main/pt/pt_PT/tug%C3%A3o/medium/pt_PT-tug%C3%A3o-medium.onnx"
        );
        assert_eq!(
            tugao.file_url("MODEL_CARD"),
            "https://huggingface.co/rhasspy/piper-voices/resolve/main/pt/pt_PT/tug%C3%A3o/medium/MODEL_CARD"
        );
    }

    #[test]
    fn choice_resolution_and_unsupported_languages() {
        assert_eq!(normalize_choice("pt_PT"), "pt_PT");
        assert_eq!(normalize_choice("ja_JP"), "auto");
        assert_eq!(normalize_choice("lixo; rm"), "auto");
        assert_eq!(
            resolve_voice("auto", "pt_BR").unwrap().id,
            "pt_BR-faber-medium"
        );
        assert_eq!(
            resolve_voice("auto", "pt_PT").unwrap().id,
            "pt_PT-tugão-medium"
        );
        assert_eq!(resolve_voice("auto", "en").unwrap().locale, "en_US");
        assert_eq!(resolve_voice("de_DE", "pt_BR").unwrap().locale, "de_DE");
        // Japonês e chinês: sem voz natural por ora.
        assert!(resolve_voice("auto", "ja").is_none());
        assert!(resolve_voice("auto", "zh_CN").is_none());
    }

    #[test]
    fn wheels_per_python_version() {
        for minor in 11..=14 {
            let wheels = engine_wheels(minor).unwrap();
            assert_eq!(wheels.len(), 7);
            assert!(wheels.iter().all(|wheel| wheel.sha256.len() == 64));
            assert!(wheels
                .iter()
                .all(|wheel| wheel.url.starts_with("https://files.pythonhosted.org/")));
            let native: Vec<&str> = wheels
                .iter()
                .filter(|wheel| wheel.url.contains("onnxruntime") || wheel.url.contains("numpy"))
                .map(|wheel| wheel.url)
                .collect();
            assert!(native
                .iter()
                .all(|url| url.contains(&format!("cp3{minor}-cp3{minor}"))));
            // Motor ~76–77 MB de download, nunca absurdo.
            let total = engine_download_size(minor);
            assert!((75_000_000..82_000_000).contains(&total), "{total}");
        }
        assert!(engine_wheels(10).is_none());
        assert!(engine_wheels(15).is_none());
    }

    #[test]
    fn state_and_remove_in_temp_root() {
        let root = std::env::temp_dir().join(format!("bigpdfview-voice-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let voice = voice_by_locale("pt_BR").unwrap();
        assert!(!engine_present(&root));
        assert!(!voice_installed(&root, voice));
        // Motor completo para o Python 3.12.
        let engine = engine_dir(&root);
        std::fs::create_dir_all(engine.join("piper_tts")).unwrap();
        std::fs::write(engine.join(ENGINE_MARKER), engine_marker_text(12)).unwrap();
        std::fs::write(engine.join("piper_tts/__init__.py"), "x".repeat(100)).unwrap();
        assert!(engine_present(&root));
        assert!(engine_installed_for(&root, 12));
        assert!(!engine_installed_for(&root, 13));
        // Voz completa (modelo do tamanho exato, esparso).
        let dir = voice_dir(&root, voice);
        std::fs::create_dir_all(&dir).unwrap();
        let model = std::fs::File::create(dir.join(voice.onnx_name())).unwrap();
        model.set_len(VOICE_ONNX_SIZE).unwrap();
        std::fs::write(dir.join(voice.json_name()), "{}").unwrap();
        std::fs::write(dir.join("MODEL_CARD"), "CC0").unwrap();
        assert!(voice_installed(&root, voice));
        assert!(dir_size(&root) >= VOICE_ONNX_SIZE);
        let freed = remove_all(&root);
        assert!(freed >= VOICE_ONNX_SIZE);
        assert!(!root.exists());
        assert_eq!(remove_all(&root), 0);
    }
}
