use anyhow::{Context, Result, bail};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const MAX_TEXT_BYTES: u64 = 256 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 300;
const MAX_IMAGE_DIMENSION: u32 = 8192;
const MAX_IMAGE_PIXELS: u64 = 16 * 1024 * 1024;
const MAX_IMAGE_DECODE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ArchiveEntry {
    pub path: String,
    pub is_directory: bool,
    pub size_label: String,
}

#[derive(Debug, Clone)]
pub struct PreviewImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct PreviewDocument {
    pub path: String,
    pub file_name: String,
    pub kind_label: String,
    pub size_label: String,
    pub modified_label: String,
    pub detail: String,
    pub text: Option<String>,
    pub archive_entries: Vec<ArchiveEntry>,
    pub image: Option<PreviewImage>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Text,
    Zip,
    Image,
    Pdf,
    Media,
    Office,
    Unknown,
}

fn classify(path: &Path) -> FileKind {
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "txt" | "md" | "markdown" | "json" | "toml" | "yaml" | "yml" | "xml" | "csv" | "log" | "ini" | "rs" | "c" | "h" | "cpp" | "hpp" | "cs" | "py" | "js" | "ts" | "html" | "css" | "sql" | "sh" | "ps1" => FileKind::Text,
        "zip" => FileKind::Zip,
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "ico" => FileKind::Image,
        "pdf" => FileKind::Pdf,
        "mp3" | "wav" | "flac" | "aac" | "mp4" | "mkv" | "mov" | "avi" | "webm" => FileKind::Media,
        "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp" => FileKind::Office,
        _ => FileKind::Unknown,
    }
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{value:.1} {}", UNITS[unit]) }
}

pub fn inspect_file(path: PathBuf) -> Result<PreviewDocument> {
    let metadata = std::fs::metadata(&path).with_context(|| format!("无法读取文件元数据：{}", path.display()))?;
    if !metadata.is_file() {
        bail!("所选路径不是普通文件");
    }
    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("未知文件").to_owned();
    let kind = classify(&path);
    let modified_label = metadata.modified().ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| format!("Unix {}", duration.as_secs()))
        .unwrap_or_else(|| "未知".to_owned());
    let mut document = PreviewDocument {
        path: path.display().to_string(),
        file_name,
        kind_label: String::new(),
        size_label: human_size(metadata.len()),
        modified_label,
        detail: String::new(),
        text: None,
        archive_entries: Vec::new(),
        image: None,
        truncated: false,
    };

    match kind {
        FileKind::Text => {
            let file = File::open(&path)?;
            let mut bytes = Vec::new();
            file.take(MAX_TEXT_BYTES + 1).read_to_end(&mut bytes)?;
            document.truncated = bytes.len() as u64 > MAX_TEXT_BYTES;
            bytes.truncate(MAX_TEXT_BYTES as usize);
            match String::from_utf8(bytes) {
                Ok(text) => {
                    document.kind_label = "UTF-8 文本".to_owned();
                    document.detail = "以只读方式读取文本前 256 KiB；不会执行脚本或解释内容。".to_owned();
                    document.text = Some(text);
                }
                Err(_) => {
                    document.kind_label = "文本扩展名 / 非 UTF-8 编码".to_owned();
                    document.detail = "文件内容不是有效 UTF-8，暂不进行有损转码。".to_owned();
                }
            }
        }
        FileKind::Zip => {
            let file = File::open(&path)?;
            let mut archive = zip::ZipArchive::new(file).context("无法解析 ZIP 中央目录")?;
            let total = archive.len();
            let count = total.min(MAX_ARCHIVE_ENTRIES);
            for index in 0..count {
                let entry = archive.by_index(index).with_context(|| format!("无法读取 ZIP 条目 {index}"))?;
                document.archive_entries.push(ArchiveEntry {
                    path: entry.name().to_owned(),
                    is_directory: entry.is_dir(),
                    size_label: human_size(entry.size()),
                });
            }
            document.truncated = total > count;
            document.kind_label = "ZIP 压缩包".to_owned();
            document.detail = format!("共 {total} 个条目；仅读取目录元数据，不解压、不写入磁盘。");
        }
        FileKind::Image => {
            let mut reader = image::ImageReader::open(&path).context("无法打开图片文件")?;
            reader = reader.with_guessed_format().context("无法识别图片格式")?;
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
            limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
            limits.max_alloc = Some(MAX_IMAGE_DECODE_BYTES);
            reader.limits(limits);
            let decoded = reader.decode().context("图片解码失败或超出安全尺寸限制")?;
            let (width, height) = (decoded.width(), decoded.height());
            if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
                bail!("图片像素数量超过 1600 万，已拒绝解码结果");
            }
            let rgba = decoded.to_rgba8().into_raw();
            document.kind_label = "图片预览".to_owned();
            document.detail = format!("{width} × {height} 像素；限制最大边长 8192、总像素 1600 万。");
            document.image = Some(PreviewImage { width, height, rgba });
        }
        other => {
            document.kind_label = match other {
                FileKind::Pdf => "PDF 文档",
                FileKind::Media => "音视频文件",
                FileKind::Office => "Office 文档",
                FileKind::Unknown => "未知 / 其他文件",
                _ => unreachable!(),
            }.to_owned();
            document.detail = "已识别文件类型与元数据；该格式的内容解码器尚未接入。".to_owned();
        }
    }
    Ok(document)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_common_preview_types() {
        assert_eq!(classify(Path::new("notes.md")), FileKind::Text);
        assert_eq!(classify(Path::new("bundle.zip")), FileKind::Zip);
        assert_eq!(classify(Path::new("photo.webp")), FileKind::Image);
        assert_eq!(classify(Path::new("vector.svg")), FileKind::Unknown);
        assert_eq!(classify(Path::new("report.pdf")), FileKind::Pdf);
        assert_eq!(classify(Path::new("unknown.bin")), FileKind::Unknown);
    }

    #[test]
    fn human_size_formats_units() {
        assert_eq!(human_size(12), "12 B");
        assert_eq!(human_size(1024), "1.0 KiB");
    }
}
