//! Offline OCR integration for NewTools3000.
//!
//! Model files are managed separately from the application package. The engine
//! must be created and used on a dedicated worker thread; the wrapper is
//! intentionally !Send and !Sync until the upstream engine documents stronger
//! threading guarantees.

use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, RecvError, RecvTimeoutError};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use image::{DynamicImage, GenericImageView, ImageReader, Limits};
use newtools_core::{CoreRuntime, TaskHandle};
use ocr_rs::{OcrEngine as PaddleOcrEngine, OcrEngineConfig};
use serde::{Deserialize, Serialize};

pub mod evaluation;
pub mod model;
pub mod options;
pub use evaluation::{
    evaluate_dataset, evaluate_dataset_with_options, load_evaluation_dataset, validate_dataset, OcrEvaluationDataset,
    OcrEvaluationReport, OcrEvaluationSample, OcrEvaluationSampleResult,
};
pub use options::{OcrOptions, OcrPreprocessOptions, OcrRotation};
pub use model::{download_and_install_model_bundle, download_and_install_model_bundle_with_manager, install_model_bundle, verify_model_bundle, OcrModelArtifact, OcrModelBundleManifest};

/// Stable directory identity for the bundled PP-OCRv6 small model.
pub const PP_OCR_V6_SMALL_MODEL_ID: &str = "pp-ocr-v6-small";
/// Version directory for the currently supported PP-OCRv6 small model bundle.
pub const PP_OCR_V6_SMALL_MODEL_VERSION: &str = "1.0.0";

/// The three files required by the PP-OCRv6 small model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OcrModelFiles {
    detection: PathBuf,
    recognition: PathBuf,
    charset: PathBuf,
}

impl OcrModelFiles {
    pub fn new(
        detection: impl Into<PathBuf>,
        recognition: impl Into<PathBuf>,
        charset: impl Into<PathBuf>,
    ) -> Self {
        Self {
            detection: detection.into(),
            recognition: recognition.into(),
            charset: charset.into(),
        }
    }

    /// Build paths using the filenames documented by ocr-rs for PP-OCRv6 small.
    pub fn pp_ocr_v6_small(directory: impl AsRef<Path>) -> Self {
        let directory = directory.as_ref();
        Self::new(
            directory.join("PP-OCRv6_small_det.mnn"),
            directory.join("PP-OCRv6_small_rec.mnn"),
            directory.join("ppocr_keys_v6_small.txt"),
        )
    }

    pub fn detection(&self) -> &Path {
        &self.detection
    }

    pub fn recognition(&self) -> &Path {
        &self.recognition
    }

    pub fn charset(&self) -> &Path {
        &self.charset
    }

    /// Fail early for missing, non-file, or empty model assets.
    pub fn validate(&self) -> Result<()> {
        for (label, path) in [
            ("detection model", &self.detection),
            ("recognition model", &self.recognition),
            ("character dictionary", &self.charset),
        ] {
            let metadata = std::fs::symlink_metadata(path)
                .with_context(|| format!("OCR {label} is unavailable: {}", path.display()))?;
            ensure!(
                metadata.file_type().is_file(),
                "OCR {label} must be a regular file, not a symlink or special file: {}",
                path.display()
            );
            ensure!(metadata.len() > 0, "OCR {label} is empty: {}", path.display());
        }
        Ok(())
    }
}

#[cfg(test)]
mod model_file_tests {
    use super::*;

    #[test]
    fn ocr_document_supports_safe_text_edits_and_removal() {
        let mut document = OcrDocument {
            image_width: 100,
            image_height: 80,
            regions: vec![
                OcrTextRegion { order: 0, text: "hello".into(), confidence: 0.9, bounds: ImageRect { x: 1, y: 2, width: 10, height: 5 } },
                OcrTextRegion { order: 1, text: "world".into(), confidence: 0.8, bounds: ImageRect { x: 20, y: 2, width: 10, height: 5 } },
            ],
        };
        document.update_region_text(0, "你好").unwrap();
        assert_eq!(document.plain_text(), "你好\nworld");
        assert!(document.update_region_text(0, "  ").is_err());
        assert!(document.update_region_text(0, "bad\0text").is_err());
        assert!(document.update_region_text(0, "x".repeat(65_537)).is_err());
        let removed = document.remove_region(1).unwrap();
        assert_eq!(removed.text, "world");
        assert_eq!(document.regions.len(), 1);
        assert!(document.remove_region(1).is_err());
    }

    #[test]
    fn appends_crop_results_without_mutating_order_or_source_dimensions() {
        let mut original = OcrDocument {
            image_width: 100,
            image_height: 80,
            regions: vec![OcrTextRegion {
                order: 0,
                text: "first".into(),
                confidence: 0.9,
                bounds: ImageRect { x: 1, y: 1, width: 10, height: 5 },
            }],
        };
        let additional = OcrDocument {
            image_width: 100,
            image_height: 80,
            regions: vec![
                OcrTextRegion {
                    order: 0,
                    text: "second".into(),
                    confidence: 0.8,
                    bounds: ImageRect { x: 20, y: 1, width: 10, height: 5 },
                },
                OcrTextRegion {
                    order: 1,
                    text: "third".into(),
                    confidence: 0.7,
                    bounds: ImageRect { x: 40, y: 1, width: 10, height: 5 },
                },
            ],
        };
        assert_eq!(original.append_document(additional).unwrap(), 1);
        assert_eq!(original.plain_text(), "first\nsecond\nthird");
        assert_eq!(original.regions.iter().map(|region| region.order).collect::<Vec<_>>(), vec![0, 1, 2]);

        let before = original.clone();
        let mismatch = OcrDocument { image_width: 99, ..before.clone() };
        assert!(original.append_document(mismatch).is_err());
        assert_eq!(original, before);
    }

    #[test]
    fn reorders_regions_and_keeps_order_indices_contiguous() {
        let mut document = OcrDocument {
            image_width: 100,
            image_height: 80,
            regions: vec![
                OcrTextRegion { order: 0, text: "first".into(), confidence: 0.9, bounds: ImageRect { x: 1, y: 1, width: 10, height: 5 } },
                OcrTextRegion { order: 1, text: "second".into(), confidence: 0.8, bounds: ImageRect { x: 20, y: 1, width: 10, height: 5 } },
                OcrTextRegion { order: 2, text: "third".into(), confidence: 0.7, bounds: ImageRect { x: 40, y: 1, width: 10, height: 5 } },
            ],
        };
        document.move_region(2, 0).unwrap();
        assert_eq!(document.plain_text(), "third\nfirst\nsecond");
        assert_eq!(document.regions.iter().map(|region| region.order).collect::<Vec<_>>(), vec![0, 1, 2]);
        let before = document.clone();
        assert!(document.move_region(0, 9).is_err());
        assert_eq!(document, before);
    }

    #[test]
    fn text_edit_rejects_document_limit_overflow_without_mutating_original() {
        let mut regions = Vec::with_capacity(257);
        for order in 0..255 {
            regions.push(OcrTextRegion {
                order,
                text: "x".repeat(65_536),
                confidence: 0.9,
                bounds: ImageRect { x: 0, y: 0, width: 1, height: 1 },
            });
        }
        regions.push(OcrTextRegion {
            order: 255,
            text: "y".repeat(65_534),
            confidence: 0.9,
            bounds: ImageRect { x: 0, y: 0, width: 1, height: 1 },
        });
        regions.push(OcrTextRegion {
            order: 256,
            text: "z".into(),
            confidence: 0.9,
            bounds: ImageRect { x: 0, y: 0, width: 1, height: 1 },
        });
        let mut document = OcrDocument {
            image_width: 1,
            image_height: 1,
            regions,
        };
        document.validate().unwrap();
        let original = document.clone();

        assert!(document.update_region_text(256, "z".repeat(65_536)).is_err());
        assert_eq!(document, original);
    }

    #[test]
    fn validates_only_regular_nonempty_model_files() {
        let directory = tempfile::tempdir().unwrap();
        let detection = directory.path().join("det.mnn");
        let recognition = directory.path().join("rec.mnn");
        let charset = directory.path().join("charset.txt");
        std::fs::write(&detection, b"det").unwrap();
        std::fs::write(&recognition, b"rec").unwrap();
        std::fs::write(&charset, b"chars").unwrap();

        let files = OcrModelFiles::new(&detection, &recognition, &charset);
        assert!(files.validate().is_ok());

        std::fs::write(&detection, b"").unwrap();
        assert!(files.validate().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_model_files() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let external = directory.path().join("external.mnn");
        let detection = directory.path().join("det.mnn");
        let recognition = directory.path().join("rec.mnn");
        let charset = directory.path().join("charset.txt");
        std::fs::write(&external, b"det").unwrap();
        symlink(&external, &detection).unwrap();
        std::fs::write(&recognition, b"rec").unwrap();
        std::fs::write(&charset, b"chars").unwrap();

        let files = OcrModelFiles::new(detection, recognition, charset);
        assert!(files.validate().is_err());
    }
}

/// Rectangle in the original image's pixel coordinate space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// One recognized text line, in stable engine output order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OcrTextRegion {
    pub order: usize,
    pub text: String,
    /// Confidence in the inclusive range 0.0..=1.0.
    pub confidence: f32,
    pub bounds: ImageRect,
}


/// A completed OCR result together with the source image dimensions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OcrDocument {
    pub image_width: u32,
    pub image_height: u32,
    pub regions: Vec<OcrTextRegion>,
}

impl OcrDocument {
    /// Validate document invariants before exposing or exporting OCR results.
    ///
    /// This is also used after coordinate translation for region re-runs so
    /// malformed engine output can never escape the OCR boundary.
    pub fn validate(&self) -> Result<()> {
        ensure!(self.image_width > 0 && self.image_height > 0, "OCR document has zero image dimensions");
        ensure!(self.regions.len() <= 100_000, "OCR document contains too many text regions");

        let mut previous_order = None;
        let mut total_text_bytes = 0usize;
        for (index, region) in self.regions.iter().enumerate() {
            ensure!(!region.text.trim().is_empty(), "OCR region {index} has empty text");
            ensure!(region.text.len() <= 65_536, "OCR region {index} text exceeds the 64 KiB limit");
            total_text_bytes = total_text_bytes.saturating_add(region.text.len());
            ensure!(total_text_bytes <= 16 * 1024 * 1024, "OCR document text exceeds the 16 MiB limit");
            ensure!(!region.text.contains('\0'), "OCR region {index} text contains a NUL character");
            ensure!(
                region.confidence.is_finite() && (0.0..=1.0).contains(&region.confidence),
                "OCR region {index} has an invalid confidence value"
            );
            ensure!(
                region.bounds.width > 0 && region.bounds.height > 0
                    && region.bounds.x < self.image_width
                    && region.bounds.y < self.image_height
                    && region.bounds.width <= self.image_width - region.bounds.x
                    && region.bounds.height <= self.image_height - region.bounds.y,
                "OCR region {index} has bounds outside the source image"
            );
            if let Some(previous) = previous_order {
                ensure!(region.order > previous, "OCR region order must be strictly increasing");
            }
            previous_order = Some(region.order);
        }
        Ok(())
    }

    /// Update one recognized text region without changing its source geometry.
    pub fn update_region_text(&mut self, index: usize, text: impl Into<String>) -> Result<()> {
        let text = text.into();
        ensure!(!text.trim().is_empty(), "OCR text cannot be empty");
        ensure!(text.len() <= 65_536, "OCR text exceeds the 64 KiB limit");
        ensure!(!text.contains('\0'), "OCR text cannot contain NUL characters");
        let mut candidate = self.clone();
        let region = candidate.regions.get_mut(index).context("OCR text region does not exist")?;
        region.text = text;
        candidate.validate().context("updated OCR document is invalid")?;
        *self = candidate;
        Ok(())
    }

    /// Remove a recognized text region from the editable result document.
    pub fn remove_region(&mut self, index: usize) -> Result<OcrTextRegion> {
        ensure!(index < self.regions.len(), "OCR text region does not exist");
        let removed = self.regions.remove(index);
        for (order, region) in self.regions.iter_mut().enumerate() { region.order = order; }
        Ok(removed)
    }

    /// Move a result to another list position and normalize stable order values.
    pub fn move_region(&mut self, from: usize, to: usize) -> Result<()> {
        ensure!(from < self.regions.len(), "OCR source region does not exist");
        ensure!(to < self.regions.len(), "OCR destination region does not exist");
        if from == to { return Ok(()); }
        let mut candidate = self.clone();
        let region = candidate.regions.remove(from);
        candidate.regions.insert(to, region);
        for (order, region) in candidate.regions.iter_mut().enumerate() {
            region.order = order;
        }
        candidate.validate().context("reordered OCR document is invalid")?;
        *self = candidate;
        Ok(())
    }

    /// Append results from another crop of the same source image.
    /// Incoming coordinates must refer to the same original image.
    pub fn append_document(&mut self, mut additional: OcrDocument) -> Result<usize> {
        self.validate()?;
        additional.validate()?;
        ensure!(
            self.image_width == additional.image_width && self.image_height == additional.image_height,
            "OCR documents refer to different source image dimensions"
        );
        let start = self.regions.len();
        let mut candidate = self.clone();
        for mut region in additional.regions.drain(..) {
            region.order = candidate.regions.len();
            candidate.regions.push(region);
        }
        candidate.validate().context("appended OCR document is invalid")?;
        *self = candidate;
        Ok(start)
    }

    /// Return selected text in document order. Invalid indices are ignored and duplicates are removed.
    pub fn selected_text(&self, indices: &[usize]) -> String {
        let mut selected = indices.to_vec();
        selected.sort_unstable();
        selected.dedup();
        selected.into_iter().filter_map(|index| self.regions.get(index))
            .map(|region| region.text.as_str()).collect::<Vec<_>>().join("\n")
    }

    /// Remove multiple selected regions atomically and normalize their order.
    pub fn remove_regions(&mut self, indices: &[usize]) -> Result<Vec<OcrTextRegion>> {
        self.validate()?;
        let mut selected = indices.to_vec();
        selected.sort_unstable();
        selected.dedup();
        ensure!(selected.iter().all(|index| *index < self.regions.len()), "OCR selection contains an unknown region");
        let mut candidate = self.clone();
        let mut removed = Vec::with_capacity(selected.len());
        for index in selected.into_iter().rev() { removed.push(candidate.regions.remove(index)); }
        removed.reverse();
        for (order, region) in candidate.regions.iter_mut().enumerate() { region.order = order; }
        candidate.validate()?;
        *self = candidate;
        Ok(removed)
    }

    /// Find the topmost result region containing an original-image pixel coordinate.
    pub fn region_at(&self, x: u32, y: u32) -> Option<usize> {
        self.regions.iter().enumerate().rev().find_map(|(index, region)| {
            let bounds = region.bounds;
            (x >= bounds.x && y >= bounds.y
                && x < bounds.x.saturating_add(bounds.width)
                && y < bounds.y.saturating_add(bounds.height)).then_some(index)
        })
    }

    /// Average confidence of all recognized regions; no text returns None.
    pub fn average_confidence(&self) -> Option<f32> {
        (!self.regions.is_empty()).then(|| {
            self.regions.iter().map(|region| region.confidence).sum::<f32>() / self.regions.len() as f32
        })
    }

    /// Combine the current, possibly edited region text in display order.
    pub fn plain_text(&self) -> String {
        self.regions.iter().map(|region| region.text.as_str()).collect::<Vec<_>>().join("\n")
    }
}


/// A cancellable background OCR task.
///
/// Dropping this handle requests cancellation. The underlying native inference
/// call cannot be interrupted mid-pass, so cancellation is observed before
/// model initialization and again after inference returns.
pub struct OcrTask {
    task: TaskHandle,
    result: Receiver<std::result::Result<OcrDocument, String>>,
}

impl OcrTask {
    pub fn id(&self) -> u64 {
        self.task.id()
    }

    pub fn cancel(&self) {
        self.task.cancel();
    }

    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    pub fn recv(&self) -> std::result::Result<std::result::Result<OcrDocument, String>, RecvError> {
        self.result.recv()
    }

    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> std::result::Result<std::result::Result<OcrDocument, String>, RecvTimeoutError> {
        self.result.recv_timeout(timeout)
    }
}

/// Crop a previously detected image region and recognize it on a CoreRuntime worker.
///
/// Returned bounding boxes are translated back into the original screenshot's
/// pixel coordinate space. Image decoding, cropping, model initialization, and
/// inference never run on the GPUI thread.
pub fn spawn_ocr_region_file(
    runtime: &CoreRuntime,
    models: OcrModelFiles,
    image_path: impl Into<PathBuf>,
    bounds: ImageRect,
) -> OcrTask {
    let image_path = image_path.into();
    let (sender, receiver) = mpsc::channel();
    let task = runtime.spawn("offline-ocr-region", move |context| {
        let result = (|| -> Result<OcrDocument> {
            ensure!(!context.is_cancelled(), "OCR task cancelled");
            context.report_progress(0.05, "正在读取待识别区域");
            let image = load_ocr_image(&image_path)?;
            let (image_width, image_height) = image.dimensions();
            validate_region_bounds(bounds, image_width, image_height)?;
            let crop = image.crop_imm(bounds.x, bounds.y, bounds.width, bounds.height);

            ensure!(!context.is_cancelled(), "OCR task cancelled");
            context.report_progress(0.2, "正在加载离线识别模型");
            let engine = OcrEngine::load(&models)?;

            ensure!(!context.is_cancelled(), "OCR task cancelled");
            context.report_progress(0.5, "正在重新识别区域");
            let mut regions = engine.recognize(&crop)?;
            for region in &mut regions {
                region.bounds.x = region.bounds.x.saturating_add(bounds.x);
                region.bounds.y = region.bounds.y.saturating_add(bounds.y);
            }
            ensure!(!context.is_cancelled(), "OCR task cancelled");
            let document = OcrDocument { image_width, image_height, regions };
            document.validate()?;
            Ok(document)
        })()
        .map_err(|error| error.to_string());

        match &result {
            Ok(document) => match serde_json::to_string(document) {
                Ok(payload) => context.report_progress(1.0, format!("ocr-result:{payload}")),
                Err(error) => context.report_progress(1.0, format!("ocr-error:无法序列化识别结果：{error}")),
            },
            Err(error) => context.report_progress(1.0, format!("ocr-error:{error}")),
        }
        let _ = sender.send(result);
    });
    OcrTask { task, result: receiver }
}

/// Decode an image, load the model, and recognize text on a CoreRuntime worker.
///
/// No image decoding, model initialization, or inference runs on the GPUI
/// thread. The result is delivered separately from lifecycle/progress events.
pub fn spawn_ocr_file(
    runtime: &CoreRuntime,
    models: OcrModelFiles,
    image_path: impl Into<PathBuf>,
) -> OcrTask {
    let image_path = image_path.into();
    let (sender, receiver) = mpsc::channel();
    let task = runtime.spawn("offline-ocr", move |context| {
        let result = (|| -> Result<OcrDocument> {
            ensure!(!context.is_cancelled(), "OCR task cancelled");
            context.report_progress(0.05, "正在读取图片");
            let image = load_ocr_image(&image_path)?;

            ensure!(!context.is_cancelled(), "OCR task cancelled");
            context.report_progress(0.2, "正在加载离线识别模型");
            let engine = OcrEngine::load(&models)?;

            ensure!(!context.is_cancelled(), "OCR task cancelled");
            context.report_progress(0.5, "正在识别文字");
            let (image_width, image_height) = image.dimensions();
            let regions = engine.recognize(&image)?;

            ensure!(!context.is_cancelled(), "OCR task cancelled");
            let document = OcrDocument { image_width, image_height, regions };
            document.validate()?;
            Ok(document)
        })()
        .map_err(|error| error.to_string());

        match &result {
            Ok(document) => match serde_json::to_string(document) {
                Ok(payload) => context.report_progress(1.0, format!("ocr-result:{payload}")),
                Err(error) => context.report_progress(1.0, format!("ocr-error:无法序列化识别结果：{error}")),
            },
            Err(error) => context.report_progress(1.0, format!("ocr-error:{error}")),
        }
        let _ = sender.send(result);
    });

    OcrTask { task, result: receiver }
}

/// Spawn OCR using explicit rotation and preprocessing settings.
pub fn spawn_ocr_file_with_options(runtime: &CoreRuntime, models: OcrModelFiles, image_path: impl Into<PathBuf>, options: OcrOptions) -> OcrTask {
    let image_path = image_path.into();
    let (sender, receiver) = mpsc::channel();
    let task = runtime.spawn("offline-ocr-configured", move |context| {
        let result = (|| -> Result<OcrDocument> {
            options.validate()?;
            ensure!(!context.is_cancelled(), "OCR task cancelled");
            context.report_progress(0.05, "正在读取图片");
            let image = load_ocr_image(&image_path)?;
            ensure!(!context.is_cancelled(), "OCR task cancelled");
            context.report_progress(0.2, "正在加载离线识别模型");
            let engine = OcrEngine::load(&models)?;
            ensure!(!context.is_cancelled(), "OCR task cancelled");
            context.report_progress(0.4, "正在预处理图片");
            let (image_width, image_height) = image.dimensions();
            let prepared = options::PreparedOcrImage::new(&image, &options)?;
            context.report_progress(0.55, "正在识别文字");
            let mut regions = engine.recognize_prepared(&prepared.image)?;
            prepared.restore_regions(&mut regions);
            ensure!(!context.is_cancelled(), "OCR task cancelled");
            let document = OcrDocument { image_width, image_height, regions };
            document.validate()?;
            Ok(document)
        })().map_err(|error| error.to_string());
        match &result {
            Ok(document) => if let Ok(payload) = serde_json::to_string(document) { context.report_progress(1.0, format!("ocr-result:{payload}")); },
            Err(error) => context.report_progress(1.0, format!("ocr-error:{error}")),
        }
        let _ = sender.send(result);
    });
    OcrTask { task, result: receiver }
}

/// Spawn recognition for a crop while preserving original-image coordinates.
pub fn spawn_ocr_region_file_with_options(runtime: &CoreRuntime, models: OcrModelFiles, image_path: impl Into<PathBuf>, bounds: ImageRect, options: OcrOptions) -> OcrTask {
    let image_path = image_path.into();
    let (sender, receiver) = mpsc::channel();
    let task = runtime.spawn("offline-ocr-region-configured", move |context| {
        let result = (|| -> Result<OcrDocument> {
            options.validate()?;
            ensure!(!context.is_cancelled(), "OCR task cancelled");
            context.report_progress(0.05, "正在读取待识别区域");
            let image = load_ocr_image(&image_path)?;
            let (image_width, image_height) = image.dimensions();
            validate_region_bounds(bounds, image_width, image_height)?;
            let crop = image.crop_imm(bounds.x, bounds.y, bounds.width, bounds.height);
            ensure!(!context.is_cancelled(), "OCR task cancelled");
            context.report_progress(0.2, "正在加载离线识别模型");
            let engine = OcrEngine::load(&models)?;
            ensure!(!context.is_cancelled(), "OCR task cancelled");
            context.report_progress(0.4, "正在预处理图片");
            let prepared = options::PreparedOcrImage::new(&crop, &options)?;
            context.report_progress(0.55, "正在重新识别区域");
            let mut regions = engine.recognize_prepared(&prepared.image)?;
            prepared.restore_regions(&mut regions);
            for region in &mut regions { region.bounds.x = region.bounds.x.saturating_add(bounds.x); region.bounds.y = region.bounds.y.saturating_add(bounds.y); }
            ensure!(!context.is_cancelled(), "OCR task cancelled");
            let document = OcrDocument { image_width, image_height, regions };
            document.validate()?;
            Ok(document)
        })().map_err(|error| error.to_string());
        match &result {
            Ok(document) => if let Ok(payload) = serde_json::to_string(document) { context.report_progress(1.0, format!("ocr-result:{payload}")); },
            Err(error) => context.report_progress(1.0, format!("ocr-error:{error}")),
        }
        let _ = sender.send(result);
    });
    OcrTask { task, result: receiver }
}

/// A loaded PP-OCR engine.
///
/// Construct this inside a dedicated background worker and serialize calls to
/// recognize. It deliberately cannot be sent between threads or shared across
/// threads until upstream thread-safety guarantees are established.
pub struct OcrEngine {
    inner: PaddleOcrEngine,
    _thread_affinity: PhantomData<Rc<()>>,
}

impl OcrEngine {
    /// Load a model set. This performs native model initialization and must not
    /// be called from a GPUI render/update callback.
    pub fn load(models: &OcrModelFiles) -> Result<Self> {
        models.validate()?;
        let config = OcrEngineConfig::new()
            .with_threads(1)
            .with_parallel(false);
        let inner = PaddleOcrEngine::new(
            models.detection(),
            models.recognition(),
            models.charset(),
            Some(config),
        )
        .context("failed to initialize the offline OCR engine")?;

        Ok(Self {
            inner,
            _thread_affinity: PhantomData,
        })
    }

    /// Recognize with explicit rotation and preprocessing settings; map boxes to source coordinates.
    pub fn recognize_with_options(&self, image: &DynamicImage, options: &OcrOptions) -> Result<Vec<OcrTextRegion>> {
        let prepared = options::PreparedOcrImage::new(image, options)?;
        let mut regions = self.recognize_prepared(&prepared.image)?;
        prepared.restore_regions(&mut regions);
        Ok(regions)
    }

    /// Recognize text while keeping bounding boxes in original image pixels.
    pub fn recognize(&self, image: &DynamicImage) -> Result<Vec<OcrTextRegion>> {
        self.recognize_with_options(image, &OcrOptions::default())
    }

    fn recognize_prepared(&self, image: &DynamicImage) -> Result<Vec<OcrTextRegion>> {
        let (image_width, image_height) = image.dimensions();
        ensure!(
            image_width > 0 && image_height > 0,
            "OCR input image has zero dimensions"
        );

        let results = self
            .inner
            .recognize(image)
            .context("offline OCR recognition failed")?;

        let mut output = Vec::with_capacity(results.len());
        for (order, result) in results.into_iter().enumerate() {
            if result.text.trim().is_empty() || !result.confidence.is_finite() {
                continue;
            }

            let rect = result.bbox.rect;
            let Some(bounds) = clip_rect(
                rect.left(),
                rect.top(),
                rect.width(),
                rect.height(),
                image_width,
                image_height,
            ) else {
                continue;
            };

            output.push(OcrTextRegion {
                order,
                text: result.text,
                confidence: result.confidence.clamp(0.0, 1.0),
                bounds,
            });
        }

        Ok(output)
    }
}

const MAX_OCR_IMAGE_DIMENSION: u32 = 16_384;
const MAX_OCR_IMAGE_PIXELS: u64 = 50_000_000;
const MAX_OCR_IMAGE_DECODE_BYTES: u64 = 512 * 1024 * 1024;

/// Decode local OCR input with explicit dimension and allocation limits.
/// Dimensions are inspected before pixel data is decoded to avoid oversized
/// compressed images exhausting memory on the worker thread.
fn load_ocr_image(path: &Path) -> Result<DynamicImage> {
    let metadata_reader = ImageReader::open(path)
        .with_context(|| format!("无法打开 OCR 图片：{}", path.display()))?
        .with_guessed_format()
        .with_context(|| format!("无法识别 OCR 图片格式：{}", path.display()))?;
    let (width, height) = metadata_reader
        .into_dimensions()
        .with_context(|| format!("无法读取 OCR 图片尺寸：{}", path.display()))?;
    ensure!(
        width > 0 && height > 0
            && width <= MAX_OCR_IMAGE_DIMENSION
            && height <= MAX_OCR_IMAGE_DIMENSION,
        "OCR 图片尺寸超出限制（最大边长 {} 像素）",
        MAX_OCR_IMAGE_DIMENSION
    );
    ensure!(
        u64::from(width) * u64::from(height) <= MAX_OCR_IMAGE_PIXELS,
        "OCR 图片像素总数超出限制（最多 {} 像素）",
        MAX_OCR_IMAGE_PIXELS
    );

    let mut reader = ImageReader::open(path)
        .with_context(|| format!("无法打开 OCR 图片：{}", path.display()))?
        .with_guessed_format()
        .with_context(|| format!("无法识别 OCR 图片格式：{}", path.display()))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_OCR_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_OCR_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_OCR_IMAGE_DECODE_BYTES);
    reader.limits(limits);
    reader
        .decode()
        .with_context(|| format!("无法解码 OCR 图片：{}", path.display()))
}

fn validate_region_bounds(bounds: ImageRect, image_width: u32, image_height: u32) -> Result<()> {
    ensure!(bounds.width > 0 && bounds.height > 0, "OCR region must have a non-zero area");
    ensure!(
        bounds.x < image_width && bounds.y < image_height
            && bounds.width <= image_width - bounds.x
            && bounds.height <= image_height - bounds.y,
        "OCR region is outside the source image"
    );
    Ok(())
}

fn clip_rect(
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    image_width: u32,
    image_height: u32,
) -> Option<ImageRect> {
    if width == 0 || height == 0 || image_width == 0 || image_height == 0 {
        return None;
    }

    let x0 = i64::from(left).clamp(0, i64::from(image_width));
    let y0 = i64::from(top).clamp(0, i64::from(image_height));
    let x1 = (i64::from(left) + i64::from(width)).clamp(0, i64::from(image_width));
    let y1 = (i64::from(top) + i64::from(height)).clamp(0, i64::from(image_height));

    if x1 <= x0 || y1 <= y0 {
        return None;
    }

    Some(ImageRect {
        x: x0 as u32,
        y: y0 as u32,
        width: (x1 - x0) as u32,
        height: (y1 - y0) as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_selection_preserves_order_and_removes_atomically() {
        let mut document = OcrDocument {
            image_width: 100,
            image_height: 100,
            regions: (0..4).map(|order| OcrTextRegion {
                order,
                text: format!("line {order}"),
                confidence: 0.8 + order as f32 * 0.02,
                bounds: ImageRect { x: 5, y: order as u32 * 10, width: 40, height: 8 },
            }).collect(),
        };
        assert_eq!(document.selected_text(&[3, 1, 1, 99]), "line 1\nline 3");
        assert_eq!(document.region_at(10, 12), Some(1));
        assert_eq!(document.region_at(99, 99), None);
        assert!((document.average_confidence().unwrap() - 0.83).abs() < 0.001);

        let before = document.clone();
        assert!(document.remove_regions(&[1, 8]).is_err());
        assert_eq!(document, before);

        let removed = document.remove_regions(&[3, 1, 1]).unwrap();
        assert_eq!(removed.iter().map(|region| region.text.as_str()).collect::<Vec<_>>(), vec!["line 1", "line 3"]);
        assert_eq!(document.plain_text(), "line 0\nline 2");
        assert_eq!(document.regions.iter().map(|region| region.order).collect::<Vec<_>>(), vec![0, 1]);
        assert!(document.validate().is_ok());
    }

    #[test]
    fn document_json_roundtrip_preserves_cjk_text_order_and_geometry() {
        let document = OcrDocument {
            image_width: 640,
            image_height: 480,
            regions: vec![
                OcrTextRegion {
                    order: 0,
                    text: "日本語 OCR".into(),
                    confidence: 0.91,
                    bounds: ImageRect { x: 12, y: 24, width: 120, height: 32 },
                },
                OcrTextRegion {
                    order: 1,
                    text: "简体中文 English".into(),
                    confidence: 0.87,
                    bounds: ImageRect { x: 16, y: 72, width: 180, height: 36 },
                },
                OcrTextRegion {
                    order: 2,
                    text: "繁體中文".into(),
                    confidence: 0.82,
                    bounds: ImageRect { x: 20, y: 128, width: 96, height: 30 },
                },
            ],
        };

        document.validate().unwrap();
        let encoded = serde_json::to_vec(&document).unwrap();
        let decoded: OcrDocument = serde_json::from_slice(&encoded).unwrap();
        decoded.validate().unwrap();
        assert_eq!(decoded, document);
        assert_eq!(decoded.plain_text(), "日本語 OCR\n简体中文 English\n繁體中文");
    }

    #[test]
    fn removing_region_reindexes_remaining_results_for_validation() {
        let mut document = OcrDocument {
            image_width: 100,
            image_height: 100,
            regions: (0..3).map(|order| OcrTextRegion {
                order,
                text: format!("line {order}"),
                confidence: 0.9,
                bounds: ImageRect { x: 1, y: 1 + order as u32 * 10, width: 20, height: 5 },
            }).collect(),
        };
        document.remove_region(1).unwrap();
        assert_eq!(document.regions.iter().map(|region| region.order).collect::<Vec<_>>(), vec![0, 1]);
        assert!(document.validate().is_ok());
    }

    #[test]
    fn document_validation_accepts_valid_regions_and_empty_result() {
        let document = OcrDocument {
            image_width: 100,
            image_height: 80,
            regions: vec![OcrTextRegion {
                order: 2,
                text: "你好".into(),
                confidence: 0.95,
                bounds: ImageRect { x: 90, y: 70, width: 10, height: 10 },
            }],
        };
        assert!(document.validate().is_ok());
        assert!(OcrDocument { image_width: 1, image_height: 1, regions: vec![] }.validate().is_ok());
    }

    #[test]
    fn document_validation_rejects_excessive_total_text_size() {
        let document = OcrDocument {
            image_width: 1,
            image_height: 1,
            regions: (0..257).map(|order| OcrTextRegion {
                order,
                text: "x".repeat(65_536),
                confidence: 0.5,
                bounds: ImageRect { x: 0, y: 0, width: 1, height: 1 },
            }).collect(),
        };
        assert!(document.validate().is_err());
    }

    #[test]
    fn document_validation_rejects_invalid_dimensions_confidence_bounds_and_order() {
        let valid = OcrTextRegion {
            order: 0,
            text: "text".into(),
            confidence: 0.5,
            bounds: ImageRect { x: 1, y: 1, width: 5, height: 5 },
        };
        let make = |region: OcrTextRegion| OcrDocument {
            image_width: 10, image_height: 10, regions: vec![region],
        };

        let mut invalid = make(valid.clone());
        invalid.image_width = 0;
        assert!(invalid.validate().is_err());

        let mut invalid_region = valid.clone();
        invalid_region.confidence = f32::NAN;
        assert!(make(invalid_region).validate().is_err());

        let mut invalid_region = valid.clone();
        invalid_region.confidence = 1.01;
        assert!(make(invalid_region).validate().is_err());

        let mut invalid_region = valid.clone();
        invalid_region.bounds = ImageRect { x: 9, y: 9, width: 2, height: 1 };
        assert!(make(invalid_region).validate().is_err());

        let mut invalid_region = valid.clone();
        invalid_region.text = "bad\0text".into();
        assert!(make(invalid_region).validate().is_err());

        let mut second = valid.clone();
        second.order = 0;
        let mut invalid = make(valid);
        invalid.regions.push(second);
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn region_bounds_accept_exact_image_edges() {
        assert!(validate_region_bounds(
            ImageRect { x: 90, y: 70, width: 10, height: 10 }, 100, 80
        ).is_ok());
        assert!(validate_region_bounds(
            ImageRect { x: 0, y: 0, width: 100, height: 80 }, 100, 80
        ).is_ok());
    }

    #[test]
    fn region_bounds_reject_empty_and_out_of_image_rectangles() {
        assert!(validate_region_bounds(ImageRect::default(), 100, 80).is_err());
        assert!(validate_region_bounds(
            ImageRect { x: 99, y: 0, width: 2, height: 1 }, 100, 80
        ).is_err());
        assert!(validate_region_bounds(
            ImageRect { x: 0, y: 79, width: 1, height: 2 }, 100, 80
        ).is_err());
    }

    #[test]
    fn rejects_oversized_image_dimensions_before_decoding_pixels() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("oversized.png");
        image::RgbImage::new(MAX_OCR_IMAGE_DIMENSION + 1, 1)
            .save(&path)
            .unwrap();

        let error = load_ocr_image(&path).unwrap_err();
        assert!(error.to_string().contains("尺寸超出限制"));
    }

    #[test]
    fn clips_negative_origin_to_image_bounds() {
        assert_eq!(
            clip_rect(-5, -3, 12, 9, 100, 80),
            Some(ImageRect {
                x: 0,
                y: 0,
                width: 7,
                height: 6,
            })
        );
    }

    #[test]
    fn clips_right_and_bottom_edges() {
        assert_eq!(
            clip_rect(95, 77, 20, 20, 100, 80),
            Some(ImageRect {
                x: 95,
                y: 77,
                width: 5,
                height: 3,
            })
        );
    }

    #[test]
    fn rejects_rectangles_outside_image_and_zero_area() {
        assert_eq!(clip_rect(101, 0, 4, 4, 100, 80), None);
        assert_eq!(clip_rect(0, 81, 4, 4, 100, 80), None);
        assert_eq!(clip_rect(0, 0, 0, 4, 100, 80), None);
        assert_eq!(clip_rect(0, 0, 4, 0, 100, 80), None);
    }

    #[test]
    fn rectangle_arithmetic_does_not_overflow() {
        assert_eq!(
            clip_rect(i32::MAX, i32::MAX, u32::MAX, u32::MAX, 100, 80),
            None
        );
    }

    #[test]
    fn pp_ocr_v6_small_uses_documented_asset_names() {
        let files = OcrModelFiles::pp_ocr_v6_small("models");
        assert_eq!(files.detection(), Path::new("models/PP-OCRv6_small_det.mnn"));
        assert_eq!(files.recognition(), Path::new("models/PP-OCRv6_small_rec.mnn"));
        assert_eq!(files.charset(), Path::new("models/ppocr_keys_v6_small.txt"));
    }

    #[test]
    fn model_validation_rejects_missing_or_empty_files() {
        let directory = tempfile::tempdir().unwrap();
        let detection = directory.path().join("det.mnn");
        let recognition = directory.path().join("rec.mnn");
        let charset = directory.path().join("charset.txt");
        std::fs::write(&detection, b"det").unwrap();
        std::fs::write(&recognition, b"rec").unwrap();
        std::fs::write(&charset, b"").unwrap();

        let files = OcrModelFiles::new(&detection, &recognition, &charset);
        assert!(files.validate().is_err());

        std::fs::write(&charset, b"keys").unwrap();
        assert!(files.validate().is_ok());
    }
    #[test]
    fn background_task_reports_missing_models_instead_of_fake_success() {
        let directory = tempfile::tempdir().unwrap();
        let image_path = directory.path().join("source.png");
        DynamicImage::new_rgba8(4, 4).save(&image_path).unwrap();

        let runtime = CoreRuntime::new();
        let task = spawn_ocr_file(
            &runtime,
            OcrModelFiles::pp_ocr_v6_small(directory.path().join("models")),
            image_path,
        );
        let result = task.recv_timeout(Duration::from_secs(10)).unwrap();
        let error = result.unwrap_err();
        assert!(error.contains("OCR detection model is unavailable"));
    }

}
