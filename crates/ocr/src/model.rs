//! Verified, transactional installation of offline OCR model bundles.
//!
//! Network transport is injected by the caller so the application can route
//! downloads through its configured download engine. This module owns manifest
//! validation, streaming SHA-256 verification, staging, and atomic installation.

use std::cell::RefCell;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use reqwest::blocking::Response;

use crate::OcrModelFiles;
use newtools_download::{DownloadManager, DownloadStatus};

const MAX_MODEL_ARTIFACT_BYTES: u64 = 1024 * 1024 * 1024;
const COPY_BUFFER_BYTES: usize = 64 * 1024;

/// A single immutable model asset with a pinned HTTPS source and SHA-256.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrModelArtifact {
    pub file_name: String,
    pub source_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    pub sha256: String,
}

impl OcrModelArtifact {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.file_name.is_empty()
                && self.file_name != "."
                && self.file_name != ".."
                && !self.file_name.ends_with('.')
                && self.file_name.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
                }),
            "invalid OCR model filename: {}",
            self.file_name
        );
        validate_windows_device_name(&self.file_name)
            .with_context(|| format!("invalid OCR model filename: {}", self.file_name))?;
        validate_source_url(&self.source_url)
            .with_context(|| format!("invalid OCR model source URL: {}", self.source_url))?;
        if let Some(size_bytes) = self.size_bytes {
            ensure!(
                size_bytes > 0 && size_bytes <= MAX_MODEL_ARTIFACT_BYTES,
                "OCR model asset size is outside the supported range"
            );
        }
        ensure!(
            self.sha256.len() == 64 && self.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "OCR model SHA-256 must contain exactly 64 hexadecimal characters"
        );
        Ok(())
    }
}

/// Validate a model source as an absolute HTTPS URL without embedded credentials
/// or a fragment. The injected transport is also responsible for rejecting any
/// redirect that changes the scheme away from HTTPS.
fn validate_source_url(value: &str) -> Result<()> {
    // The WHATWG URL parser intentionally repairs some malformed URLs (for
    // example, "https:///host" can be interpreted as "https://host").
    // Validate the raw authority first so a missing authority cannot be
    // silently repaired into a different destination.
    let (scheme, remainder) = value
        .split_once("://")
        .context("URL must include an explicit scheme and authority")?;
    ensure!(scheme.eq_ignore_ascii_case("https"), "OCR model URL must use HTTPS");
    ensure!(
        !value.chars().any(|character| character.is_whitespace() || character == '\\'),
        "OCR model URL must not contain whitespace or backslashes"
    );
    let authority = remainder.split(['/', '?', '#']).next().unwrap_or_default();
    ensure!(!authority.is_empty(), "OCR model URL must contain a host");
    ensure!(
        !authority.contains('@'),
        "OCR model URL must not contain embedded credentials"
    );

    let parsed = url::Url::parse(value).context("URL is not a valid absolute URL")?;
    ensure!(parsed.scheme() == "https", "OCR model URL must use HTTPS");
    ensure!(parsed.host_str().is_some(), "OCR model URL must contain a host");
    ensure!(
        parsed.username().is_empty() && parsed.password().is_none(),
        "OCR model URL must not contain embedded credentials"
    );
    ensure!(parsed.fragment().is_none(), "OCR model URL must not contain a fragment");
    Ok(())
}

/// A versioned detector/recognizer/charset bundle.
///
/// URLs and SHA-256 digests are mandatory. Exact byte lengths are optional
/// when the upstream registry does not publish trustworthy metadata; every
/// transfer is still capped by MAX_MODEL_ARTIFACT_BYTES.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrModelBundleManifest {
    pub id: String,
    pub version: String,
    pub detection: OcrModelArtifact,
    pub recognition: OcrModelArtifact,
    pub charset: OcrModelArtifact,
}

impl OcrModelBundleManifest {
    pub fn validate(&self) -> Result<()> {
        validate_component("model id", &self.id)?;
        validate_version_component(&self.version)?;
        self.detection.validate()?;
        self.recognition.validate()?;
        self.charset.validate()?;

        if self.id == crate::PP_OCR_V6_SMALL_MODEL_ID
            && self.version == crate::PP_OCR_V6_SMALL_MODEL_VERSION
        {
            ensure!(
                self.detection.file_name == "PP-OCRv6_small_det.mnn",
                "PP-OCRv6 small detection asset must use the runtime filename PP-OCRv6_small_det.mnn"
            );
            ensure!(
                self.recognition.file_name == "PP-OCRv6_small_rec.mnn",
                "PP-OCRv6 small recognition asset must use the runtime filename PP-OCRv6_small_rec.mnn"
            );
            ensure!(
                self.charset.file_name == "ppocr_keys_v6_small.txt",
                "PP-OCRv6 small charset asset must use the runtime filename ppocr_keys_v6_small.txt"
            );
        }

        let names = [
            self.detection.file_name.as_str(),
            self.recognition.file_name.as_str(),
            self.charset.file_name.as_str(),
        ];
        ensure!(
            !names[0].eq_ignore_ascii_case(names[1])
                && !names[0].eq_ignore_ascii_case(names[2])
                && !names[1].eq_ignore_ascii_case(names[2]),
            "OCR model bundle contains duplicate filenames (case-insensitive)"
        );
        Ok(())
    }

    pub fn install_directory(&self, model_root: impl AsRef<Path>) -> PathBuf {
        model_root.as_ref().join(&self.id).join(&self.version)
    }

    fn artifacts(&self) -> [&OcrModelArtifact; 3] {
        [&self.detection, &self.recognition, &self.charset]
    }

    fn files_at(&self, directory: &Path) -> OcrModelFiles {
        OcrModelFiles::new(
            directory.join(&self.detection.file_name),
            directory.join(&self.recognition.file_name),
            directory.join(&self.charset.file_name),
        )
    }
}

fn validate_component(label: &str, value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value != "."
            && value != ".."
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "invalid OCR {label}: {value}"
    );
    validate_windows_device_name(value)
        .with_context(|| format!("invalid OCR {label}: {value}"))?;
    Ok(())
}

fn validate_version_component(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value != "."
            && value != ".."
            && !value.ends_with('.')
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'+')),
        "invalid OCR model version: {value}"
    );
    validate_windows_device_name(value)
        .with_context(|| format!("invalid OCR model version: {value}"))?;
    Ok(())
}

/// Windows reserves device names even when they have an extension. Reject
/// them in every manifest path component so bundles behave consistently on
/// Windows, macOS, and Linux.
fn validate_windows_device_name(value: &str) -> Result<()> {
    let stem = value.split('.').next().unwrap_or(value);
    let upper = stem.to_ascii_uppercase();
    ensure!(
        !matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            && !["COM", "LPT"].iter().any(|prefix| {
                upper.strip_prefix(prefix).is_some_and(|suffix| {
                    matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
                })
            }),
        "path component uses a reserved Windows device name"
    );
    Ok(())
}

/// Require an existing path component to be a real directory without mutating it.
fn require_real_directory(path: &Path, label: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("{label} is missing: {}", path.display()))?;
    ensure!(
        metadata.file_type().is_dir(),
        "{label} must be a real directory, not a symlink or special file: {}",
        path.display()
    );
    Ok(())
}

/// Ensure a model path component is a real directory rather than a symlink.
fn ensure_real_directory(path: &Path, label: &str) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.file_type().is_dir(),
                "{label} must be a real directory, not a symlink or special file: {}",
                path.display()
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match fs::create_dir(path) {
                Ok(()) => {}
                Err(create_error) if create_error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(create_error) => {
                    return Err(create_error).with_context(|| {
                        format!("failed to create {label}: {}", path.display())
                    });
                }
            }
            let metadata = fs::symlink_metadata(path)
                .with_context(|| format!("failed to inspect {label}: {}", path.display()))?;
            ensure!(
                metadata.file_type().is_dir(),
                "{label} must be a real directory, not a symlink or special file: {}",
                path.display()
            );
        }
        Err(error) => {
            return Err(error).with_context(|| format!("failed to inspect {label}: {}", path.display()));
        }
    }
    Ok(())
}

/// Verify all three installed assets against their manifest metadata.
pub fn verify_model_bundle(
    manifest: &OcrModelBundleManifest,
    model_root: impl AsRef<Path>,
) -> Result<OcrModelFiles> {
    manifest.validate()?;
    let model_directory = model_root.as_ref().join(&manifest.id);
    require_real_directory(&model_directory, "OCR model identity directory")?;
    let directory = manifest.install_directory(model_root);
    let directory_metadata = fs::symlink_metadata(&directory).with_context(|| {
        format!("OCR model bundle is not installed: {}", directory.display())
    })?;
    ensure!(
        directory_metadata.file_type().is_dir(),
        "OCR model bundle path must be a real directory, not a symlink: {}",
        directory.display()
    );

    for artifact in manifest.artifacts() {
        verify_artifact_file(&directory.join(&artifact.file_name), artifact)?;
    }

    Ok(manifest.files_at(&directory))
}

/// Install a bundle transactionally.
///
/// The transport callback opens each artifact (for example, by delegating to
/// FluxDown and returning a reader over its completed temporary file). No
/// network stack is embedded here. Files are streamed into a staging directory,
/// size-limited and SHA-256 checked before the directory is atomically renamed
/// into its versioned location. Cancellation or any error removes the staging
/// directory and leaves no partially installed bundle.
pub fn install_model_bundle<R, OpenArtifact, IsCancelled>(
    manifest: &OcrModelBundleManifest,
    model_root: impl AsRef<Path>,
    mut open_artifact: OpenArtifact,
    mut is_cancelled: IsCancelled,
) -> Result<OcrModelFiles>
where
    R: Read,
    OpenArtifact: FnMut(&OcrModelArtifact) -> Result<R>,
    IsCancelled: FnMut() -> bool,
{
    manifest.validate()?;
    let root = model_root.as_ref();
    let destination = manifest.install_directory(root);

    if destination.exists() {
        return verify_model_bundle(manifest, root)
            .context("an OCR model bundle already exists but failed verification");
    }

    fs::create_dir_all(root)
        .with_context(|| format!("failed to create OCR model root: {}", root.display()))?;
    let parent = root.join(&manifest.id);
    ensure_real_directory(&parent, "OCR model identity directory")?;

    let staging = tempfile::Builder::new()
        .prefix(".ocr-model-stage-")
        .tempdir_in(parent)
        .context("failed to create OCR model staging directory")?;

    for artifact in manifest.artifacts() {
        ensure!(!is_cancelled(), "OCR model installation cancelled");
        let reader = open_artifact(artifact)
            .with_context(|| format!("failed to open OCR model asset {}", artifact.file_name))?;
        let staged_path = staging.path().join(&artifact.file_name);
        write_verified_artifact(reader, &staged_path, artifact, &mut is_cancelled)?;
    }

    ensure!(!is_cancelled(), "OCR model installation cancelled");
    match fs::rename(staging.path(), &destination) {
        Ok(()) => Ok(manifest.files_at(&destination)),
        Err(error) if destination.exists() => {
            // Another installer may have won the race after our initial
            // existence check. Reuse its bundle only after full verification.
            verify_model_bundle(manifest, root).with_context(|| {
                format!(
                    "another installer created an invalid OCR model bundle at {} (original rename error: {error})",
                    destination.display()
                )
            })
        }
        Err(error) => Err(error).with_context(|| {
            format!(
                "failed to atomically install OCR model bundle at {}",
                destination.display()
            )
        }),
    }
}


/// Download a manifest-pinned bundle through the application's persistent download manager.
///
/// Each artifact is queued and transferred by the shared download engine, then
/// streamed through the same size/SHA-256 verifier before the model directory is
/// atomically installed. Temporary download records and files are removed after
/// success, failure, or cancellation.
pub fn download_and_install_model_bundle_with_manager<IsCancelled, Progress>(
    manifest: &OcrModelBundleManifest,
    model_root: impl AsRef<Path>,
    manager: &DownloadManager,
    is_cancelled: IsCancelled,
    progress: Progress,
) -> Result<OcrModelFiles>
where
    IsCancelled: FnMut() -> bool,
    Progress: FnMut(f32, &str),
{
    manifest.validate()?;
    let declared_sizes = manifest.artifacts().iter().map(|artifact| artifact.size_bytes).collect::<Option<Vec<_>>>();
    let total_bytes = declared_sizes.as_ref().map(|sizes| sizes.iter().sum::<u64>());
    let artifact_count = manifest.artifacts().len() as f32;

    let download_directory = tempfile::tempdir().context("failed to create temporary OCR download directory")?;
    let cancelled = RefCell::new(is_cancelled);
    let progress = RefCell::new(progress);
    let mut download_records: Vec<(i64, PathBuf)> = Vec::new();
    let mut completed_bytes = 0_u64;
    let mut artifact_index = 0usize;

    let result = install_model_bundle(
        manifest,
        model_root,
        |artifact| {
            let current_artifact_index = artifact_index;
            ensure!(!(cancelled.borrow_mut())(), "OCR model installation cancelled");
            let queued = manager.enqueue(&artifact.source_url, download_directory.path())
                .with_context(|| format!("failed to queue OCR model asset {}", artifact.file_name))?;
            download_records.push((queued.id, queued.destination.clone()));

            let downloaded = manager.run_limited(
                queued.id,
                MAX_MODEL_ARTIFACT_BYTES,
                || (cancelled.borrow_mut())(),
                |state| {
                    let fraction = if let Some(total) = total_bytes {
                        let current = completed_bytes.saturating_add(state.downloaded_bytes).min(total);
                        (current as f64 / total as f64) as f32
                    } else {
                        (current_artifact_index as f32 + state.fraction().unwrap_or(0.0)) / artifact_count
                    };
                    (progress.borrow_mut())(fraction.clamp(0.0, 1.0), &artifact.file_name);
                },
            ).with_context(|| format!("failed to download OCR model asset {}", artifact.file_name))?;

            ensure!(
                downloaded.status == DownloadStatus::Completed,
                "OCR model asset {} did not complete (status: {:?})",
                artifact.file_name,
                downloaded.status
            );
            if let Some(size_bytes) = artifact.size_bytes {
                completed_bytes = completed_bytes.saturating_add(size_bytes);
            }
            artifact_index += 1;
            let fraction = total_bytes
                .map(|total| (completed_bytes as f64 / total as f64) as f32)
                .unwrap_or(artifact_index as f32 / artifact_count);
            (progress.borrow_mut())(fraction.clamp(0.0, 1.0), &artifact.file_name);
            File::open(&downloaded.destination)
                .with_context(|| format!("failed to open downloaded OCR asset {}", artifact.file_name))
        },
        || (cancelled.borrow_mut())(),
    );

    for (id, destination) in download_records {
        let _ = manager.delete(id, true);
        let _ = fs::remove_file(destination);
    }

    result
}

/// Download a manifest-pinned bundle over HTTPS and install it transactionally.
/// Every artifact is size- and SHA-256-verified by install_model_bundle.
/// Redirects are allowed only when the destination remains HTTPS.
pub fn download_and_install_model_bundle<IsCancelled>(
    manifest: &OcrModelBundleManifest,
    model_root: impl AsRef<Path>,
    mut is_cancelled: IsCancelled,
) -> Result<OcrModelFiles>
where
    IsCancelled: FnMut() -> bool,
{
    manifest.validate()?;
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(180))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 || attempt.url().scheme() != "https" {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
        .user_agent(concat!("NewTools3000/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("failed to initialize HTTPS transport for OCR models")?;

    install_model_bundle(
        manifest,
        model_root,
        |artifact| {
            let response: Response = client.get(&artifact.source_url).send()
                .with_context(|| format!("failed to download OCR model asset {}", artifact.file_name))?
                .error_for_status()
                .with_context(|| format!("OCR model server returned an error for {}", artifact.file_name))?;
            if let (Some(expected), Some(length)) = (artifact.size_bytes, response.content_length()) {
                ensure!(length == expected, "OCR model asset {} has an unexpected Content-Length", artifact.file_name);
            }
            Ok(response)
        },
        &mut is_cancelled,
    )
}

fn write_verified_artifact<R, IsCancelled>(
    mut reader: R,
    destination: &Path,
    artifact: &OcrModelArtifact,
    is_cancelled: &mut IsCancelled,
) -> Result<()>
where
    R: Read,
    IsCancelled: FnMut() -> bool,
{
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .with_context(|| format!("failed to create staged model file: {}", destination.display()))?;
    let mut hasher = Sha256::new();
    let mut copied = 0_u64;
    let mut buffer = [0_u8; COPY_BUFFER_BYTES];

    loop {
        ensure!(!is_cancelled(), "OCR model installation cancelled");
        let count = reader
            .read(&mut buffer)
            .with_context(|| format!("failed to read OCR model asset {}", artifact.file_name))?;
        if count == 0 {
            break;
        }

        copied = copied
            .checked_add(count as u64)
            .context("OCR model asset size overflow")?;
        let maximum_size = artifact.size_bytes.unwrap_or(MAX_MODEL_ARTIFACT_BYTES);
        ensure!(
            copied <= maximum_size,
            "OCR model asset {} exceeds its allowed size",
            artifact.file_name
        );

        output.write_all(&buffer[..count])?;
        hasher.update(&buffer[..count]);
    }

    if let Some(expected_size) = artifact.size_bytes {
        ensure!(
            copied == expected_size,
            "OCR model asset {} has an unexpected size: expected {}, received {}",
            artifact.file_name,
            expected_size,
            copied
        );
    }
    let actual_hash = format!("{:x}", hasher.finalize());
    ensure!(
        actual_hash.eq_ignore_ascii_case(&artifact.sha256),
        "OCR model asset {} failed SHA-256 verification",
        artifact.file_name
    );

    output.flush()?;
    output.sync_all()?;
    Ok(())
}

fn verify_artifact_file(path: &Path, artifact: &OcrModelArtifact) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("OCR model asset is missing: {}", path.display()))?;
    ensure!(
        metadata.file_type().is_file(),
        "OCR model asset must be a regular file, not a symlink or special file: {}",
        path.display()
    );
    ensure!(
        metadata.len() <= MAX_MODEL_ARTIFACT_BYTES,
        "OCR model asset {} exceeds the supported size limit",
        artifact.file_name
    );
    if let Some(expected_size) = artifact.size_bytes {
        ensure!(
            metadata.len() == expected_size,
            "OCR model asset {} has an unexpected installed size",
            artifact.file_name
        );
    }

    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; COPY_BUFFER_BYTES];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }

    let actual_hash = format!("{:x}", hasher.finalize());
    ensure!(
        actual_hash.eq_ignore_ascii_case(&artifact.sha256),
        "OCR model asset {} failed SHA-256 verification",
        artifact.file_name
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn artifact(file_name: &str, bytes: &[u8]) -> OcrModelArtifact {
        let digest = Sha256::digest(bytes);
        OcrModelArtifact {
            file_name: file_name.to_owned(),
            source_url: format!("https://models.example.invalid/{file_name}"),
            size_bytes: Some(bytes.len() as u64),
            sha256: format!("{digest:x}"),
        }
    }

    fn manifest() -> OcrModelBundleManifest {
        OcrModelBundleManifest {
            id: crate::PP_OCR_V6_SMALL_MODEL_ID.into(),
            version: crate::PP_OCR_V6_SMALL_MODEL_VERSION.into(),
            detection: artifact("PP-OCRv6_small_det.mnn", b"detection-model"),
            recognition: artifact("PP-OCRv6_small_rec.mnn", b"recognition-model"),
            charset: artifact("ppocr_keys_v6_small.txt", b"character-dictionary"),
        }
    }

    fn content_for(artifact: &OcrModelArtifact) -> &'static [u8] {
        match artifact.file_name.as_str() {
            "PP-OCRv6_small_det.mnn" => b"detection-model",
            "PP-OCRv6_small_rec.mnn" => b"recognition-model",
            "ppocr_keys_v6_small.txt" => b"character-dictionary",
            _ => unreachable!(),
        }
    }

    #[test]
    fn pp_ocr_v6_small_manifest_uses_the_application_model_identity() {
        let value = manifest();
        assert_eq!(value.id, crate::PP_OCR_V6_SMALL_MODEL_ID);
        assert_eq!(value.version, crate::PP_OCR_V6_SMALL_MODEL_VERSION);
        assert_eq!(
            value.install_directory("models/ocr"),
            std::path::Path::new("models/ocr")
                .join(crate::PP_OCR_V6_SMALL_MODEL_ID)
                .join(crate::PP_OCR_V6_SMALL_MODEL_VERSION)
        );
    }

    #[test]
    fn validates_manifest_and_rejects_path_traversal() {
        let mut value = manifest();
        assert!(value.validate().is_ok());
        value.id = "../escape".into();
        assert!(value.validate().is_err());

        value = manifest();
        value.version = "../escape".into();
        assert!(value.validate().is_err());

        value = manifest();
        value.version = "1.0.0+build.7".into();
        assert!(value.validate().is_ok());

        value = manifest();
        value.detection.file_name = "CON.mnn".into();
        assert!(value.validate().is_err());

        value = manifest();
        value.recognition.file_name = "det.MNN".into();
        assert!(value.validate().is_err());

        value = manifest();
        value.charset.file_name = "charset.".into();
        assert!(value.validate().is_err());

        value = manifest();
        value.id = "NUL".into();
        assert!(value.validate().is_err());

        value = manifest();
        value.version = "1.0.0.".into();
        assert!(value.validate().is_err());

        value = manifest();
        value.detection.file_name = "det.mnn".into();
        assert!(value.validate().is_err());

        value = manifest();
        value.recognition.file_name = "recognition.mnn".into();
        assert!(value.validate().is_err());

        value = manifest();
        value.charset.file_name = "charset.txt".into();
        assert!(value.validate().is_err());
    }

    #[test]
    fn verification_of_missing_bundle_does_not_create_directories() {
        let directory = tempfile::tempdir().unwrap();
        let value = manifest();
        assert!(verify_model_bundle(&value, directory.path()).is_err());
        assert!(!directory.path().join(&value.id).exists());
    }

    #[test]
    fn installs_and_verifies_hash_pinned_bundle_without_declared_sizes() {
        let directory = tempfile::tempdir().unwrap();
        let mut value = manifest();
        value.detection.size_bytes = None;
        value.recognition.size_bytes = None;
        value.charset.size_bytes = None;

        let files = install_model_bundle(
            &value,
            directory.path(),
            |item| Ok(Cursor::new(content_for(item))),
            || false,
        ).unwrap();

        assert!(verify_model_bundle(&value, directory.path()).is_ok());
        assert_eq!(fs::read(files.detection()).unwrap(), b"detection-model");
    }

    #[test]
    fn checked_in_pp_ocrv6_small_manifest_is_valid_and_hash_pinned() {
        let manifest: OcrModelBundleManifest = serde_json::from_str(include_str!(
            "../../../docs/PP_OCRV6_SMALL_MANIFEST.json"
        )).unwrap();

        manifest.validate().unwrap();
        assert_eq!(manifest.detection.size_bytes, None);
        assert_eq!(manifest.recognition.size_bytes, None);
        assert_eq!(manifest.charset.size_bytes, Some(74_947));
        assert_eq!(
            manifest.detection.sha256,
            "a41bcf051c24b67c46172005915f8b8f6a0272cb30b11bf9f16cca4231d21ee1"
        );
        assert_eq!(
            manifest.recognition.sha256,
            "3ed704bdc5495002225237444384437617777bd962fa048d5d09d1444b98564b"
        );
    }

    #[test]
    fn installs_and_verifies_a_complete_bundle() {
        let directory = tempfile::tempdir().unwrap();
        let value = manifest();
        let files = install_model_bundle(
            &value,
            directory.path(),
            |item| Ok(Cursor::new(content_for(item))),
            || false,
        )
        .unwrap();

        assert!(files.validate().is_ok());
        let verified = verify_model_bundle(&value, directory.path()).unwrap();
        assert_eq!(files, verified);
        assert_eq!(fs::read(files.detection()).unwrap(), b"detection-model");
    }

    #[test]
    fn checksum_failure_leaves_no_partial_installation() {
        let directory = tempfile::tempdir().unwrap();
        let mut value = manifest();
        value.recognition.sha256 = "0".repeat(64);

        assert!(
            install_model_bundle(
                &value,
                directory.path(),
                |item| Ok(Cursor::new(content_for(item))),
                || false,
            )
            .is_err()
        );
        assert!(!value.install_directory(directory.path()).exists());
    }

    #[test]
    fn cancellation_leaves_no_partial_installation() {
        let directory = tempfile::tempdir().unwrap();
        let value = manifest();
        assert!(
            install_model_bundle(
                &value,
                directory.path(),
                |item| Ok(Cursor::new(content_for(item))),
                || true,
            )
            .is_err()
        );
        assert!(!value.install_directory(directory.path()).exists());
    }

    #[test]
    fn concurrent_installers_leave_one_verified_bundle() {
        use std::sync::{Arc, Barrier};

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        let rendezvous = Arc::new(Barrier::new(2));
        let handles = (0..2)
            .map(|_| {
                let root = root.clone();
                let rendezvous = Arc::clone(&rendezvous);
                std::thread::spawn(move || {
                    let value = manifest();
                    install_model_bundle(
                        &value,
                        &root,
                        |item| {
                            if item.file_name == "ppocr_keys_v6_small.txt" {
                                rendezvous.wait();
                            }
                            Ok(Cursor::new(content_for(item)))
                        },
                        || false,
                    )
                })
            })
            .collect::<Vec<_>>();

        for handle in handles {
            assert!(handle.join().unwrap().is_ok());
        }

        let value = manifest();
        assert!(verify_model_bundle(&value, &root).is_ok());
        let version_directory = value.install_directory(&root);
        assert_eq!(
            fs::read_dir(version_directory).unwrap().count(),
            3,
            "concurrent installation must not leave staging files in the bundle"
        );
    }

    #[test]
    fn reuses_an_existing_verified_bundle() {
        let directory = tempfile::tempdir().unwrap();
        let value = manifest();
        let first = install_model_bundle(
            &value,
            directory.path(),
            |item| Ok(Cursor::new(content_for(item))),
            || false,
        )
        .unwrap();
        let second = install_model_bundle(
            &value,
            directory.path(),
            |item| Ok(Cursor::new(content_for(item))),
            || false,
        )
        .unwrap();
        assert_eq!(first, second);
    }

    #[cfg(unix)]
    #[test]
    fn installation_and_verification_reject_symlinked_model_identity_directory() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let value = manifest();
        let external_model_directory = outside.path().join(&value.version);
        fs::create_dir_all(&external_model_directory).unwrap();
        let identity_directory = directory.path().join(&value.id);
        symlink(outside.path(), &identity_directory).unwrap();

        assert!(verify_model_bundle(&value, directory.path()).is_err());
        assert!(
            install_model_bundle(
                &value,
                directory.path(),
                |item| Ok(Cursor::new(content_for(item))),
                || false,
            )
            .is_err()
        );
        assert!(!external_model_directory.join("PP-OCRv6_small_det.mnn").exists());
    }

    #[cfg(unix)]
    #[test]
    fn verification_rejects_symlinked_bundle_and_model_files() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let value = manifest();
        let installed = install_model_bundle(
            &value,
            directory.path(),
            |item| Ok(Cursor::new(content_for(item))),
            || false,
        )
        .unwrap();
        let outside = directory.path().join("outside.mnn");
        fs::write(&outside, b"detection-model").unwrap();

        let detection = installed.detection().to_path_buf();
        fs::remove_file(&detection).unwrap();
        symlink(&outside, &detection).unwrap();
        assert!(verify_model_bundle(&value, directory.path()).is_err());

        fs::remove_file(&detection).unwrap();
        fs::write(&detection, b"detection-model").unwrap();
        let bundle = value.install_directory(directory.path());
        let moved = directory.path().join("real-bundle");
        fs::rename(&bundle, &moved).unwrap();
        symlink(&moved, &bundle).unwrap();
        assert!(verify_model_bundle(&value, directory.path()).is_err());
    }

    #[test]
    fn rejects_invalid_or_unsafe_model_source_urls() {
        for url in [
            "http://models.example.invalid/det.mnn",
            "https:///det.mnn",
            "https://?query=missing-host",
            "https:// models.example.invalid/det.mnn",
            "https://models.example.invalid\\@attacker.invalid/det.mnn",
            "https://@models.example.invalid/det.mnn",
            "https://user:secret@models.example.invalid/det.mnn",
            "https://models.example.invalid/det.mnn#fragment",
            "not a URL",
        ] {
            let mut value = manifest();
            value.detection.source_url = url.to_owned();
            assert!(value.validate().is_err(), "accepted unsafe URL: {url}");
        }

        let mut value = manifest();
        value.detection.source_url =
            "https://models.example.invalid/path/det.mnn?revision=v3".to_owned();
        assert!(value.validate().is_ok());

        value = manifest();
        value.charset.sha256 = "not-a-digest".into();
        assert!(value.validate().is_err());
    }
}
