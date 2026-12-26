//! The models and the program that runs them, each file pinned by address,
//! size and digest.
//!
//! The program is sherpa-onnx (Apache-2.0), from its own packages on PyPI:
//! the only official builds that cover macOS, Linux and Windows and unpack
//! with what the daemon already links. The models are sherpa-onnx's
//! conversions of OpenAI Whisper (MIT) and NVIDIA Parakeet (CC BY 4.0) on
//! Hugging Face, at a fixed revision.
//!
//! To move to a newer release, change the address, size and digest together.
//! PyPI and GitHub publish SHA-256 digests; Hugging Face publishes them for
//! large files, and a Git blob id for small ones.

/// How a downloaded file is checked.
#[derive(Clone, Debug)]
pub(super) enum FileDigest {
    /// Lowercase hex SHA-256 of the content.
    Sha256(String),
    /// Git's object id for the content, which is what Hugging Face publishes
    /// for a file outside LFS. The fixed revision already names the content;
    /// this catches damage on the way.
    GitBlob(String),
}

/// One file to download.
#[derive(Clone, Debug)]
pub(super) struct RemoteFile {
    /// Where it is.
    pub(super) url: String,
    /// What it is called on this computer.
    pub(super) name: &'static str,
    /// Its exact size.
    pub(super) size: u64,
    /// Its digest.
    pub(super) digest: FileDigest,
}

/// How a model's files are passed to the program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ModelKind {
    /// Whisper: an encoder and a decoder, and it takes a language.
    Whisper,
    /// A NeMo transducer: an encoder, a decoder and a joiner.
    NemoTransducer,
}

/// One model.
#[derive(Clone, Debug)]
pub(super) struct Model {
    pub(super) id: &'static str,
    pub(super) name: &'static str,
    pub(super) license: &'static str,
    pub(super) source: String,
    pub(super) kind: ModelKind,
    pub(super) languages: &'static [&'static str],
    pub(super) files: Vec<RemoteFile>,
}

impl Model {
    /// Bytes its files take.
    pub(super) fn size(&self) -> u64 {
        self.files.iter().map(|file| file.size).sum()
    }
}

/// The program for this computer.
#[derive(Clone, Debug)]
pub(super) struct Runtime {
    /// Folder it is kept in; a new release gets a new one.
    pub(super) version: String,
    /// The program's file name inside the archives.
    pub(super) program: &'static str,
    /// Zip archives it is unpacked from.
    pub(super) archives: Vec<RemoteFile>,
    /// The voice detector that splits a recording into spoken parts.
    pub(super) detector: RemoteFile,
}

impl Runtime {
    /// Bytes its download takes.
    pub(super) fn size(&self) -> u64 {
        self.detector.size + self.archives.iter().map(|file| file.size).sum::<u64>()
    }
}

/// Languages Whisper's multilingual models take.
const WHISPER_LANGUAGES: &[&str] = &[
    "af", "am", "ar", "as", "az", "ba", "be", "bg", "bn", "bo", "br", "bs", "ca", "cs", "cy", "da",
    "de", "el", "en", "es", "et", "eu", "fa", "fi", "fo", "fr", "gl", "gu", "ha", "haw", "he",
    "hi", "hr", "ht", "hu", "hy", "id", "is", "it", "ja", "jw", "ka", "kk", "km", "kn", "ko", "la",
    "lb", "ln", "lo", "lt", "lv", "mg", "mi", "mk", "ml", "mn", "mr", "ms", "mt", "my", "ne", "nl",
    "nn", "no", "oc", "pa", "pl", "ps", "pt", "ro", "ru", "sa", "sd", "si", "sk", "sl", "sn", "so",
    "sq", "sr", "su", "sv", "sw", "ta", "te", "tg", "th", "tk", "tl", "tr", "tt", "uk", "ur", "uz",
    "vi", "yi", "yo", "zh",
];

/// Languages Parakeet TDT 0.6B v3 understands. It always detects which.
const PARAKEET_LANGUAGES: &[&str] = &[
    "bg", "cs", "da", "de", "el", "en", "es", "et", "fi", "fr", "hr", "hu", "it", "lt", "lv", "mt",
    "nl", "pl", "pt", "ro", "ru", "sk", "sl", "sv", "uk",
];

/// The token list every multilingual Whisper size shares.
const WHISPER_TOKENS: (u64, &str) = (816_730, "a4edf0b719c10d28cd83f8c294449f99ff5d5dc0");

fn hugging_face(repository: &str, revision: &str, file: &str) -> String {
    format!("https://huggingface.co/{repository}/resolve/{revision}/{file}")
}

fn whisper(
    id: &'static str,
    name: &'static str,
    size_name: &str,
    revision: &str,
    encoder: (u64, &str),
    decoder: (u64, &str),
) -> Model {
    let repository = format!("csukuangfj/sherpa-onnx-whisper-{size_name}");
    let file = |suffix: &str| hugging_face(&repository, revision, &format!("{size_name}-{suffix}"));
    Model {
        id,
        name,
        license: "MIT",
        source: format!("https://huggingface.co/{repository}"),
        kind: ModelKind::Whisper,
        languages: WHISPER_LANGUAGES,
        files: vec![
            RemoteFile {
                url: file("encoder.int8.onnx"),
                name: "encoder.onnx",
                size: encoder.0,
                digest: FileDigest::Sha256(encoder.1.to_owned()),
            },
            RemoteFile {
                url: file("decoder.int8.onnx"),
                name: "decoder.onnx",
                size: decoder.0,
                digest: FileDigest::Sha256(decoder.1.to_owned()),
            },
            RemoteFile {
                url: file("tokens.txt"),
                name: "tokens.txt",
                size: WHISPER_TOKENS.0,
                digest: FileDigest::GitBlob(WHISPER_TOKENS.1.to_owned()),
            },
        ],
    }
}

fn parakeet() -> Model {
    const REPOSITORY: &str = "csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8";
    const REVISION: &str = "1b9656b62082e659d631466eedad15e7fa75b2e0";
    let onnx = |remote: &str, name: &'static str, size: u64, sha256: &str| RemoteFile {
        url: hugging_face(REPOSITORY, REVISION, remote),
        name,
        size,
        digest: FileDigest::Sha256(sha256.to_owned()),
    };
    Model {
        id: "parakeet-tdt-0.6b-v3",
        name: "Parakeet TDT 0.6B v3",
        license: "CC BY 4.0",
        source: format!("https://huggingface.co/{REPOSITORY}"),
        kind: ModelKind::NemoTransducer,
        languages: PARAKEET_LANGUAGES,
        files: vec![
            onnx(
                "encoder.int8.onnx",
                "encoder.onnx",
                653_312_901,
                "75746d7d8c3c386eb12e4a853f97bc821c577f2635aba078777ed3466c5dfd2f",
            ),
            onnx(
                "decoder.int8.onnx",
                "decoder.onnx",
                11_845_274,
                "0222a86147299d4dee90edf95b6d13827edb42ad8b7c9cf0b2582f030937c0b5",
            ),
            onnx(
                "joiner.int8.onnx",
                "joiner.onnx",
                6_355_277,
                "cbd02f3696e9944970111fb439d9c3fd365a80374565f13f2b9c7007d253fc98",
            ),
            RemoteFile {
                url: hugging_face(REPOSITORY, REVISION, "tokens.txt"),
                name: "tokens.txt",
                size: 93_939,
                digest: FileDigest::GitBlob("fc43e1c723e262df60b70e1919614417162d1fe2".into()),
            },
        ],
    }
}

/// Every model on offer, smallest first.
pub(super) fn models() -> Vec<Model> {
    vec![
        whisper(
            "whisper-tiny",
            "Whisper Tiny",
            "tiny",
            "65176e2deb88badc814a94058666cadccc29b61c",
            (
                12_937_772,
                "d24fb083ae3b1041fc24e97971d60e280c9342201fbb67b0ab428a8b4a51a434",
            ),
            (
                89_855_401,
                "d2fece8dd42771f1df975c6c0445770d0c292bf7547c2cae04a6c0cc57540925",
            ),
        ),
        whisper(
            "whisper-base",
            "Whisper Base",
            "base",
            "bb53ee204431c90d314c1cc08d28d23e5b7927cc",
            (
                29_120_534,
                "0b8fb1304b6109976038efff5ace81720e00386f3ff6b54ee8c75291ca0a1e11",
            ),
            (
                130_672_026,
                "9759d217388a01b3a4c7c15533201067b48ae819c4daafc8624e64b9409dc02d",
            ),
        ),
        whisper(
            "whisper-small",
            "Whisper Small",
            "small",
            "8f3c18b358db4d1f2fc1eae49d75cd20989e4309",
            (
                112_442_483,
                "4cbe7b22fa9026b843b60a68640c747de05bafb1a11b57edc0e66c232d9f33a9",
            ),
            (
                262_226_114,
                "acad50b5c782696e91b55914cc5ab4f756f1532f76e22aa6fc615f39fb69a8ee",
            ),
        ),
        parakeet(),
        whisper(
            "whisper-turbo",
            "Whisper Large v3 Turbo",
            "turbo",
            "2ca6ff69fc878651b770880507669577ac41c2ff",
            (
                674_716_297,
                "b02dcdf54f348741e93fe732b67d933c8dcb6735655f710640143081db38878b",
            ),
            (
                361_080_764,
                "20accd02388482eb3a46bd615631adfdc85e1eb2c7db9ea3f02a40ffe6b81547",
            ),
        ),
    ]
}

/// One package on PyPI's file host: path, size and SHA-256.
type Package = (&'static str, u64, &'static str);

/// The program for the computer `os` and `arch` name, or `None` where
/// sherpa-onnx has no build.
pub(super) fn runtime_for(os: &str, arch: &str) -> Option<Runtime> {
    let (libraries, programs): (Package, Package) = match (os, arch) {
        ("linux", "x86_64") => (
            (
                "eb/49/72fc824414b42d3f0729f9b6ed7f43c1c506b085b0f927f6217ebcbe6c02/sherpa_onnx_core-2.0.4-py3-none-manylinux2014_x86_64.whl",
                11_797_675,
                "085a997fd0d12f1b0dcc98c72dfeed8127be31d88399fb28122c524cb4585698",
            ),
            (
                "5f/40/d38c70d2564bc5b272c615e4d5bb1de6b14870ec7833ea5b4cfcf3f0ae69/sherpa_onnx_bin-2.0.4-py3-none-manylinux2014_x86_64.whl",
                36_862_472,
                "6d833cf1226f5686b4a885eb22c774b9ed2c5b708b37cc02fb0e8f6e4219de0e",
            ),
        ),
        ("linux", "aarch64") => (
            (
                "5a/70/2f2e7e829a55e445dd63ab1833e4fdb7853f22eb35d165dff7175356ffec/sherpa_onnx_core-2.0.4-py3-none-manylinux2014_aarch64.whl",
                14_456_127,
                "a3660eb06de68740740877fc9362ef871f2ea37f9bc4b9daf1b6309f5ede54a0",
            ),
            (
                "eb/2a/2c7bef00b1407553d2213ea07e4df44866533a6bebf686bd599f585311d6/sherpa_onnx_bin-2.0.4-py3-none-manylinux2014_aarch64.whl",
                34_916_436,
                "dfdfc0796c477b4354e8fef0a859b68394b2e95e7491d2174eb73078be5d843e",
            ),
        ),
        ("macos", "aarch64") => (
            (
                "23/9b/28d6b76762ced68a3f90328b14117edece2e833f276526b4ef24a1d1197e/sherpa_onnx_core-2.0.4-py3-none-macosx_11_0_arm64.whl",
                10_553_817,
                "e5ee190b0ec1ffb00b8bacb1b4b3aed1ad6ae4d4d16b9a4f245244cfe9c18e4a",
            ),
            (
                "4e/d9/83250c1db04525a92cc3cc2fe09de92a2f28b8e3a1d81442b3bd4e00e1da/sherpa_onnx_bin-2.0.4-py3-none-macosx_11_0_arm64.whl",
                24_253_379,
                "27c2da777f08037356a086182057995a109bdf064dcede5f502fd42cde2720f9",
            ),
        ),
        ("macos", "x86_64") => (
            (
                "45/a3/2f56430a1ee89285ff7777d340a1ea243cec3344e72d2c57b8987477fdb2/sherpa_onnx_core-2.0.4-py3-none-macosx_10_15_x86_64.whl",
                11_987_278,
                "aa987e6d3bc75b09608cb15b77d6310f5ca68e20c0ed0fd47cf973b1b3f852ca",
            ),
            (
                "17/2b/10025e23167b65bfca0ea074c349ae4f418d5271b133e889007f0916d5c0/sherpa_onnx_bin-2.0.4-py3-none-macosx_10_15_x86_64.whl",
                26_722_291,
                "bc3fc1781fd26a70b3528aee9211865d8e3b1e7e81ea182766619a895874df60",
            ),
        ),
        ("windows", "x86_64") => (
            (
                "17/1c/c257f40d17c228c627961f7d65fbb2aa4397c7393cb6779b99eeb32f9947/sherpa_onnx_core-2.0.4-py3-none-win_amd64.whl",
                18_346_926,
                "c4ae7a06bedc35b52f1278c2dbddd5d33758ae0573a11357bcf87577c8502574",
            ),
            (
                "5e/bf/f3b28c07d853841d163e5e9a4b4b8fbdf12fae46ac27709b1830ad52ab0b/sherpa_onnx_bin-2.0.4-py3-none-win_amd64.whl",
                28_743_711,
                "9e5f3b53046bcc065a6ea8bd8624b754515b2b7a43c94c66616df0c15488ba3d",
            ),
        ),
        ("windows", "aarch64") => (
            (
                "3c/de/545af9003993f8e0ba6b282c35dfe3c239e9527a8641ee48c0a28ac8da17/sherpa_onnx_core-2.0.4-py3-none-win_arm64.whl",
                17_480_540,
                "426811f4dccde002b962a422e4baa77e17f4089f3eac018621fc0d8701244d43",
            ),
            (
                "39/02/8d29ce9cc0fe1946198fe92bb2a49ce74958e8bb47ec8f1a9205bf0c8cbc/sherpa_onnx_bin-2.0.4-py3-none-win_arm64.whl",
                26_779_756,
                "39e09427a7c6d46f106fc67ec92381a6fec620d6b564151f680646ffb23f5923",
            ),
        ),
        _ => return None,
    };
    let package = |name: &'static str, (path, size, sha256): Package| RemoteFile {
        url: format!("https://files.pythonhosted.org/packages/{path}"),
        name,
        size,
        digest: FileDigest::Sha256(sha256.to_owned()),
    };
    Some(Runtime {
        version: "sherpa-onnx-2.0.4".to_owned(),
        program: if os == "windows" {
            "sherpa-onnx-vad-with-offline-asr.exe"
        } else {
            "sherpa-onnx-vad-with-offline-asr"
        },
        archives: vec![
            package("libraries.zip", libraries),
            package("programs.zip", programs),
        ],
        detector: RemoteFile {
            url:
                "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx"
                    .to_owned(),
            name: "silero_vad.onnx",
            size: 643_854,
            digest: FileDigest::Sha256(
                "9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6".to_owned(),
            ),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(file: &RemoteFile) {
        assert!(file.url.starts_with("https://"), "{}", file.url);
        assert!(file.size > 0, "{}", file.url);
        let (digest, length) = match &file.digest {
            FileDigest::Sha256(digest) => (digest, 64),
            FileDigest::GitBlob(digest) => (digest, 40),
        };
        assert_eq!(digest.len(), length, "{}", file.url);
        assert!(
            digest
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
            "{}",
            file.url
        );
    }

    #[test]
    fn every_file_is_pinned() {
        let models = models();
        for model in &models {
            assert!(model.files.iter().any(|file| file.name == "tokens.txt"));
            for file in &model.files {
                check(file);
                // A moving branch would change the content under the digest.
                assert!(!file.url.contains("/resolve/main/"), "{}", file.url);
            }
        }
        let mut ids: Vec<_> = models.iter().map(|model| model.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), models.len(), "ids are unique");
        assert!(models.is_sorted_by_key(Model::size), "smallest first");
    }

    #[test]
    fn the_desktop_systems_have_a_program_and_others_do_not() {
        for os in ["linux", "macos", "windows"] {
            for arch in ["x86_64", "aarch64"] {
                let runtime = runtime_for(os, arch).expect("a program");
                runtime.archives.iter().for_each(check);
                check(&runtime.detector);
                assert_eq!(runtime.program.ends_with(".exe"), os == "windows");
            }
        }
        assert!(runtime_for("freebsd", "x86_64").is_none());
        assert!(runtime_for("linux", "riscv64").is_none());
    }
}
