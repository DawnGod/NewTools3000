//! Reproducible, offline OCR evaluation against a user-owned image dataset.
//!
//! The dataset manifest stores references to local images and expected text only.
//! No image or transcript is uploaded. Character error rate is the primary metric;
//! word error rate uses whitespace-delimited tokens and is most meaningful for
//! languages that conventionally separate words with spaces.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::{OcrEngine, OcrModelFiles, OcrOptions, load_ocr_image};

const DATASET_VERSION: u32 = 1;
const MAX_SAMPLES: usize = 1_000;
const MAX_REFERENCE_CHARS: usize = 32_768;
const MAX_REPORT_TEXT_BYTES: usize = 64 * 1024 * 1024;
const MAX_EDIT_CELLS: usize = 16 * 1024 * 1024;

/// JSON manifest describing a local OCR evaluation corpus.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrEvaluationDataset {
    pub version: u32,
    pub samples: Vec<OcrEvaluationSample>,
}

/// One image and its manually verified reference transcription.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrEvaluationSample {
    /// Stable identifier unique within the dataset.
    pub id: String,
    /// Local image path; relative paths are resolved against the manifest directory.
    pub image_path: PathBuf,
    /// Ground-truth text in reading order. Newlines are significant for CER.
    pub expected_text: String,
}

/// Per-image measurements. Timings include image decoding and OCR inference,
/// but exclude model initialization and metric calculation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OcrEvaluationSampleResult {
    pub id: String,
    pub image_path: PathBuf,
    pub expected_text: String,
    pub recognized_text: String,
    pub region_count: usize,
    pub average_confidence: Option<f32>,
    pub elapsed_ms: u128,
    pub character_errors: usize,
    pub reference_characters: usize,
    pub character_error_rate: f64,
    pub word_errors: usize,
    pub reference_words: usize,
    pub word_error_rate: f64,
    pub exact_match: bool,
}

/// Aggregate report suitable for JSON export and comparisons between settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OcrEvaluationReport {
    pub dataset_version: u32,
    /// Exact preprocessing and rotation settings used for this report.
    pub options: OcrOptions,
    pub sample_count: usize,
    pub exact_match_count: usize,
    pub exact_match_rate: f64,
    pub character_errors: usize,
    pub reference_characters: usize,
    pub character_error_rate: f64,
    pub word_errors: usize,
    pub reference_words: usize,
    pub word_error_rate: f64,
    pub total_inference_ms: u128,
    pub average_inference_ms: f64,
    pub total_regions: usize,
    pub average_confidence: Option<f64>,
    pub samples: Vec<OcrEvaluationSampleResult>,
}

/// Evaluate a manifest using one loaded model instance and sequential inference.
///
/// The model is initialized once and reused across samples to reflect the
/// application's serialized single-engine policy. This function is synchronous
/// and must be called on a worker thread, never from a GPUI render/update callback.
pub fn evaluate_dataset(
    models: &OcrModelFiles,
    manifest_path: impl AsRef<Path>,
) -> Result<OcrEvaluationReport> {
    evaluate_dataset_with_options(models, manifest_path, &OcrOptions::default())
}

/// Evaluate the same dataset with explicit, recorded preprocessing settings.
pub fn evaluate_dataset_with_options(
    models: &OcrModelFiles,
    manifest_path: impl AsRef<Path>,
    options: &OcrOptions,
) -> Result<OcrEvaluationReport> {
    options.validate()?;
    let dataset = load_evaluation_dataset(manifest_path)?;
    let engine = OcrEngine::load(models).context("failed to initialize OCR evaluation engine")?;
    let mut samples = Vec::with_capacity(dataset.samples.len());
    let mut total_inference_ms = 0_u128;
    let mut total_character_errors = 0_usize;
    let mut total_reference_characters = 0_usize;
    let mut total_word_errors = 0_usize;
    let mut total_reference_words = 0_usize;
    let mut total_regions = 0_usize;
    let mut confidence_sum = 0.0_f64;
    let mut confidence_count = 0_usize;
    let mut exact_match_count = 0_usize;
    let mut report_text_bytes = 0_usize;

    for sample in &dataset.samples {
        let image_path = sample.image_path.clone();
        let started = Instant::now();
        let image = load_ocr_image(&image_path)
            .with_context(|| format!("failed to load OCR evaluation image '{}'", sample.id))?;
        let regions = engine.recognize_with_options(&image, options)
            .with_context(|| format!("OCR failed for evaluation sample '{}'", sample.id))?;
        let elapsed_ms = started.elapsed().as_millis();
        let recognized_text = regions.iter().map(|region| region.text.as_str()).collect::<Vec<_>>().join("\n");
        report_text_bytes = report_text_bytes.saturating_add(recognized_text.len());
        ensure!(
            report_text_bytes <= MAX_REPORT_TEXT_BYTES,
            "OCR evaluation output text exceeds the 64 MiB report limit"
        );
        let (character_errors, reference_characters, character_error_rate) =
            error_rate(sample.expected_text.chars(), recognized_text.chars())?;
        let (word_errors, reference_words, word_error_rate) =
            error_rate(sample.expected_text.split_whitespace(), recognized_text.split_whitespace())?;
        let exact_match = sample.expected_text == recognized_text;
        let average_confidence = if regions.is_empty() {
            None
        } else {
            Some(regions.iter().map(|region| f64::from(region.confidence)).sum::<f64>() / regions.len() as f64)
        };

        total_inference_ms = total_inference_ms.saturating_add(elapsed_ms);
        total_character_errors = total_character_errors.saturating_add(character_errors);
        total_reference_characters = total_reference_characters.saturating_add(reference_characters);
        total_word_errors = total_word_errors.saturating_add(word_errors);
        total_reference_words = total_reference_words.saturating_add(reference_words);
        total_regions = total_regions.saturating_add(regions.len());
        confidence_sum += regions.iter().map(|region| f64::from(region.confidence)).sum::<f64>();
        confidence_count = confidence_count.saturating_add(regions.len());
        if exact_match {
            exact_match_count += 1;
        }

        samples.push(OcrEvaluationSampleResult {
            id: sample.id.clone(),
            image_path,
            expected_text: sample.expected_text.clone(),
            recognized_text,
            region_count: regions.len(),
            average_confidence: average_confidence.map(|value| value as f32),
            elapsed_ms,
            character_errors,
            reference_characters,
            character_error_rate,
            word_errors,
            reference_words,
            word_error_rate,
            exact_match,
        });
    }

    let sample_count = samples.len();
    Ok(OcrEvaluationReport {
        dataset_version: dataset.version,
        options: options.clone(),
        sample_count,
        exact_match_count,
        exact_match_rate: ratio(exact_match_count, sample_count),
        character_errors: total_character_errors,
        reference_characters: total_reference_characters,
        character_error_rate: ratio(total_character_errors, total_reference_characters),
        word_errors: total_word_errors,
        reference_words: total_reference_words,
        word_error_rate: ratio(total_word_errors, total_reference_words),
        total_inference_ms,
        average_inference_ms: if sample_count == 0 { 0.0 } else { total_inference_ms as f64 / sample_count as f64 },
        total_regions,
        average_confidence: if confidence_count == 0 { None } else { Some(confidence_sum / confidence_count as f64) },
        samples,
    })
}

/// Validate a dataset before model initialization or image access.
/// Load and validate a dataset manifest and resolve every image to a regular local file.
/// This preflight check does not initialize or download an OCR model.
pub fn load_evaluation_dataset(manifest_path: impl AsRef<Path>) -> Result<OcrEvaluationDataset> {
    let manifest_path = manifest_path.as_ref();
    let manifest_bytes = std::fs::read(manifest_path)
        .with_context(|| format!("failed to read OCR evaluation manifest: {}", manifest_path.display()))?;
    ensure!(manifest_bytes.len() <= 16 * 1024 * 1024, "OCR evaluation manifest exceeds 16 MiB");
    let mut dataset: OcrEvaluationDataset = serde_json::from_slice(&manifest_bytes)
        .context("OCR evaluation manifest is not valid JSON")?;
    validate_dataset(&dataset)?;
    let base_directory = manifest_path.parent().unwrap_or_else(|| Path::new("."));
    for sample in &mut dataset.samples {
        sample.image_path = resolve_sample_path(base_directory, &sample.image_path)
            .with_context(|| format!("invalid image path for OCR evaluation sample '{}'", sample.id))?;
    }
    Ok(dataset)
}

pub fn validate_dataset(dataset: &OcrEvaluationDataset) -> Result<()> {
    ensure!(dataset.version == DATASET_VERSION, "unsupported OCR evaluation dataset version: {}", dataset.version);
    ensure!(!dataset.samples.is_empty(), "OCR evaluation dataset must contain at least one sample");
    ensure!(dataset.samples.len() <= MAX_SAMPLES, "OCR evaluation dataset exceeds {MAX_SAMPLES} samples");
    let mut ids = HashSet::with_capacity(dataset.samples.len());
    for sample in &dataset.samples {
        ensure!(!sample.id.trim().is_empty() && sample.id.len() <= 128, "OCR evaluation sample ID must contain 1–128 bytes");
        ensure!(ids.insert(sample.id.as_str()), "duplicate OCR evaluation sample ID: {}", sample.id);
        ensure!(!sample.image_path.as_os_str().is_empty(), "OCR evaluation sample '{}' has an empty image path", sample.id);
        ensure!(sample.expected_text.chars().count() <= MAX_REFERENCE_CHARS, "OCR evaluation reference for '{}' exceeds {MAX_REFERENCE_CHARS} characters", sample.id);
        ensure!(!sample.expected_text.contains('\0'), "OCR evaluation reference for '{}' contains a NUL character", sample.id);
    }
    Ok(())
}

fn resolve_sample_path(base: &Path, path: &Path) -> Result<PathBuf> {
    let joined = if path.is_absolute() { path.to_path_buf() } else { base.join(path) };
    let metadata = std::fs::symlink_metadata(&joined)
        .with_context(|| format!("OCR evaluation image does not exist: {}", joined.display()))?;
    ensure!(metadata.file_type().is_file(), "OCR evaluation image must be a regular file, not a symlink or special file: {}", joined.display());
    let canonical = joined.canonicalize()
        .with_context(|| format!("failed to resolve OCR evaluation image: {}", joined.display()))?;
    Ok(canonical)
}

fn ratio(errors: usize, reference_units: usize) -> f64 {
    if reference_units == 0 {
        if errors == 0 { 0.0 } else { 1.0 }
    } else {
        errors as f64 / reference_units as f64
    }
}

fn error_rate<T: Eq>(reference: impl IntoIterator<Item = T>, actual: impl IntoIterator<Item = T>) -> Result<(usize, usize, f64)> {
    let reference = reference.into_iter().collect::<Vec<_>>();
    let actual = actual.into_iter().collect::<Vec<_>>();
    ensure!(
        reference.len().saturating_mul(actual.len()) <= MAX_EDIT_CELLS,
        "OCR evaluation text is too long for bounded edit-distance calculation"
    );
    let distance = levenshtein(&reference, &actual);
    let count = reference.len();
    Ok((distance, count, ratio(distance, count)))
}

fn levenshtein<T: Eq>(left: &[T], right: &[T]) -> usize {
    if left.is_empty() { return right.len(); }
    if right.is_empty() { return left.len(); }
    let (shorter, longer) = if left.len() <= right.len() { (left, right) } else { (right, left) };
    let mut previous = (0..=shorter.len()).collect::<Vec<_>>();
    let mut current = vec![0; shorter.len() + 1];
    for (row, long_item) in longer.iter().enumerate() {
        current[0] = row + 1;
        for (column, short_item) in shorter.iter().enumerate() {
            let substitution = previous[column] + if long_item == short_item { 0 } else { 1 };
            current[column + 1] = (previous[column + 1] + 1).min(current[column] + 1).min(substitution);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[shorter.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_manifest_and_resolves_relative_image_paths() {
        let directory = tempfile::tempdir().unwrap();
        let image_path = directory.path().join("sample.png");
        let manifest_path = directory.path().join("dataset.json");
        std::fs::write(&image_path, b"placeholder image bytes").unwrap();
        let dataset = OcrEvaluationDataset {
            version: 1,
            samples: vec![OcrEvaluationSample {
                id: "sample-1".to_owned(),
                image_path: PathBuf::from("sample.png"),
                expected_text: "hello".to_owned(),
            }],
        };
        std::fs::write(&manifest_path, serde_json::to_vec(&dataset).unwrap()).unwrap();

        let loaded = load_evaluation_dataset(&manifest_path).unwrap();
        assert_eq!(loaded.samples[0].image_path, image_path.canonicalize().unwrap());
    }

    #[test]
    fn manifest_preflight_rejects_missing_images() {
        let directory = tempfile::tempdir().unwrap();
        let manifest_path = directory.path().join("dataset.json");
        let dataset = OcrEvaluationDataset {
            version: 1,
            samples: vec![OcrEvaluationSample {
                id: "missing".to_owned(),
                image_path: PathBuf::from("missing.png"),
                expected_text: "hello".to_owned(),
            }],
        };
        std::fs::write(&manifest_path, serde_json::to_vec(&dataset).unwrap()).unwrap();
        assert!(load_evaluation_dataset(&manifest_path).is_err());
    }

    #[test]
    fn levenshtein_handles_insertions_deletions_and_unicode() {
        assert_eq!(levenshtein(&"kitten".chars().collect::<Vec<_>>(), &"sitting".chars().collect::<Vec<_>>()), 3);
        assert_eq!(levenshtein(&"你好世界".chars().collect::<Vec<_>>(), &"你好世".chars().collect::<Vec<_>>()), 1);
        assert_eq!(levenshtein(&[1, 2, 3], &[1, 3]), 1);
    }

    #[test]
    fn dataset_validation_rejects_duplicate_ids_and_invalid_versions() {
        let sample = OcrEvaluationSample { id: "same".into(), image_path: "a.png".into(), expected_text: "文字".into() };
        let duplicate = OcrEvaluationDataset { version: 1, samples: vec![sample.clone(), sample] };
        assert!(validate_dataset(&duplicate).is_err());
        let wrong_version = OcrEvaluationDataset { version: 2, samples: Vec::new() };
        assert!(validate_dataset(&wrong_version).is_err());
    }

    #[test]
    fn cer_counts_unicode_scalar_values_and_wer_uses_whitespace_tokens() {
        let (errors, count, cer) = error_rate("你好 world".chars(), "你好 word".chars()).unwrap();
        assert_eq!(errors, 1);
        assert_eq!(count, 8);
        assert!((cer - 0.125).abs() < f64::EPSILON);

        let (errors, count, wer) = error_rate("hello world".split_whitespace(), "hello there".split_whitespace()).unwrap();
        assert_eq!(errors, 1);
        assert_eq!(count, 2);
        assert_eq!(wer, 0.5);
    }

    #[test]
    fn empty_reference_has_defined_error_rate() {
        assert_eq!(ratio(0, 0), 0.0);
        assert_eq!(ratio(2, 0), 1.0);
    }

    #[test]
    fn dataset_validation_enforces_sample_and_reference_limits() {
        let too_long = OcrEvaluationSample {
            id: "one".into(),
            image_path: "a.png".into(),
            expected_text: "x".repeat(MAX_REFERENCE_CHARS + 1),
        };
        assert!(validate_dataset(&OcrEvaluationDataset { version: 1, samples: vec![too_long] }).is_err());
        let too_many = OcrEvaluationDataset {
            version: 1,
            samples: (0..=MAX_SAMPLES).map(|index| OcrEvaluationSample {
                id: format!("sample-{index}"),
                image_path: "a.png".into(),
                expected_text: String::new(),
            }).collect(),
        };
        assert!(validate_dataset(&too_many).is_err());
    }

    #[test]
    fn edit_distance_rejects_excessive_work_before_allocating_matrix() {
        let left = vec!['a'; 4_097];
        let right = vec!['b'; 4_097];
        assert!(error_rate(left, right).is_err());
    }
}
