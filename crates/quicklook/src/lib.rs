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
const MAX_OFFICE_XML_BYTES: u64 = 2 * 1024 * 1024;
const MAX_OFFICE_TOTAL_BYTES: u64 = 8 * 1024 * 1024;
const MAX_OFFICE_PARTS: usize = 12;
const MAX_PREVIEW_TEXT: usize = 256 * 1024;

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

fn xml_node_text(node: roxmltree::Node<'_, '_>) -> String {
    node.descendants()
        .filter(|child| child.is_text())
        .filter_map(|child| child.text())
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("")
}

fn read_office_part(
    archive: &mut zip::ZipArchive<File>,
    name: &str,
    total_read: &mut u64,
) -> Result<Option<String>> {
    let Ok(mut entry) = archive.by_name(name) else {
        return Ok(None);
    };
    if entry.size() > MAX_OFFICE_XML_BYTES {
        bail!("Office 文档内部 XML 条目超过 2 MiB 限制：{name}");
    }
    if total_read.saturating_add(entry.size()) > MAX_OFFICE_TOTAL_BYTES {
        bail!("Office 文档预览读取量超过 8 MiB 限制");
    }
    let mut bytes = Vec::with_capacity(entry.size() as usize);
    entry.take(MAX_OFFICE_XML_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_OFFICE_XML_BYTES {
        bail!("Office 文档内部 XML 解压后超过大小限制：{name}");
    }
    *total_read += bytes.len() as u64;
    Ok(Some(String::from_utf8(bytes).context("Office XML 不是有效 UTF-8")?))
}

fn append_preview(output: &mut String, value: &str, truncated: &mut bool) {
    if output.len() >= MAX_PREVIEW_TEXT {
        *truncated = true;
        return;
    }
    let remaining = MAX_PREVIEW_TEXT - output.len();
    if value.len() > remaining {
        let mut end = remaining;
        while !value.is_char_boundary(end) { end -= 1; }
        output.push_str(&value[..end]);
        *truncated = true;
    } else {
        output.push_str(value);
    }
}

fn office_paragraphs(xml: &str) -> Result<Vec<String>> {
    let document = roxmltree::Document::parse(xml).context("Office XML 结构无效")?;
    Ok(document.descendants()
        .filter(|node| node.is_element() && node.tag_name().name() == "p")
        .map(xml_node_text)
        .filter(|text| !text.is_empty())
        .collect())
}

fn office_preview(path: &Path, document: &mut PreviewDocument) -> Result<()> {
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    if !matches!(ext.as_str(), "docx" | "xlsx" | "pptx") {
        document.kind_label = "旧版 / OpenDocument Office 文件".to_owned();
        document.detail = "当前预览器支持 DOCX、XLSX、PPTX；旧版二进制 Office 与 OpenDocument 格式暂只识别类型。".to_owned();
        return Ok(());
    }

    let file = File::open(path)?;
    let mut archive = zip::ZipArchive::new(file).context("无法读取 Office ZIP 容器")?;
    let mut total_read = 0_u64;
    let mut output = String::new();
    let mut truncated = false;
    let mut parts_read = 0_usize;

    match ext.as_str() {
        "docx" => {
            document.kind_label = "Word 文档（DOCX）".to_owned();
            if let Some(xml) = read_office_part(&mut archive, "word/document.xml", &mut total_read)? {
                for paragraph in office_paragraphs(&xml)? {
                    append_preview(&mut output, &paragraph, &mut truncated);
                    append_preview(&mut output, "\n", &mut truncated);
                }
                parts_read += 1;
            }
        }
        "pptx" => {
            document.kind_label = "PowerPoint 演示文稿（PPTX）".to_owned();
            let mut slides = archive.file_names()
                .filter(|name| name.starts_with("ppt/slides/slide") && name.ends_with(".xml"))
                .map(str::to_owned)
                .collect::<Vec<_>>();
            slides.sort_by_key(|name| {
                name.trim_start_matches("ppt/slides/slide")
                    .trim_end_matches(".xml")
                    .parse::<u32>()
                    .unwrap_or(u32::MAX)
            });
            if slides.len() > MAX_OFFICE_PARTS { truncated = true; }
            for name in slides.into_iter().take(MAX_OFFICE_PARTS) {
                if let Some(xml) = read_office_part(&mut archive, &name, &mut total_read)? {
                    for paragraph in office_paragraphs(&xml)? {
                        append_preview(&mut output, &paragraph, &mut truncated);
                        append_preview(&mut output, "\n", &mut truncated);
                    }
                    parts_read += 1;
                }
                if output.len() >= MAX_PREVIEW_TEXT { truncated = true; break; }
            }
        }
        "xlsx" => {
            document.kind_label = "Excel 工作簿（XLSX）".to_owned();
            let shared_strings = read_office_part(&mut archive, "xl/sharedStrings.xml", &mut total_read)?
                .map(|xml| {
                    let parsed = roxmltree::Document::parse(&xml).context("Excel sharedStrings.xml 无效")?;
                    Ok::<Vec<String>, anyhow::Error>(parsed.descendants()
                        .filter(|node| node.is_element() && node.tag_name().name() == "si")
                        .map(xml_node_text)
                        .collect())
                }).transpose()?.unwrap_or_default();
            let mut sheets = archive.file_names()
                .filter(|name| name.starts_with("xl/worksheets/sheet") && name.ends_with(".xml"))
                .map(str::to_owned)
                .collect::<Vec<_>>();
            sheets.sort_by_key(|name| {
                name.trim_start_matches("xl/worksheets/sheet")
                    .trim_end_matches(".xml")
                    .parse::<u32>()
                    .unwrap_or(u32::MAX)
            });
            if sheets.len() > MAX_OFFICE_PARTS { truncated = true; }
            for name in sheets.into_iter().take(MAX_OFFICE_PARTS) {
                let Some(xml) = read_office_part(&mut archive, &name, &mut total_read)? else { continue };
                let parsed = roxmltree::Document::parse(&xml).context("Excel 工作表 XML 无效")?;
                for cell in parsed.descendants().filter(|node| node.is_element() && node.tag_name().name() == "c") {
                    let address = cell.attribute("r").unwrap_or("单元格");
                    let value_node = cell.children().find(|node| node.is_element() && node.tag_name().name() == "v");
                    let inline_node = cell.children().find(|node| node.is_element() && node.tag_name().name() == "is");
                    let raw = value_node.map(xml_node_text).or_else(|| inline_node.map(xml_node_text)).unwrap_or_default();
                    let value = if cell.attribute("t") == Some("s") {
                        raw.parse::<usize>().ok().and_then(|index| shared_strings.get(index)).cloned().unwrap_or(raw)
                    } else {
                        raw
                    };
                    if !value.is_empty() {
                        append_preview(&mut output, &format!("{address}: {value}\n"), &mut truncated);
                    }
                    if output.len() >= MAX_PREVIEW_TEXT { truncated = true; break; }
                }
                parts_read += 1;
                if output.len() >= MAX_PREVIEW_TEXT { break; }
            }
        }
        _ => unreachable!(),
    }

    document.truncated |= truncated;
    document.text = (!output.is_empty()).then_some(output);
    document.detail = format!(
        "只读解析文档正文；读取 {parts_read} 个内容部件、解压读取 {}；单个 XML 最大 2 MiB、总量最大 8 MiB、文本最大 256 KiB。不执行宏、不写入文件。",
        human_size(total_read)
    );
    if document.text.is_none() {
        document.detail.push_str(" 未找到可预览的正文内容。");
    }
    Ok(())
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
        FileKind::Office => office_preview(&path, &mut document)?,
        other => {
            document.kind_label = match other {
                FileKind::Pdf => "PDF 文档",
                FileKind::Media => "音视频文件",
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
        assert_eq!(classify(Path::new("report.docx")), FileKind::Office);
        assert_eq!(classify(Path::new("unknown.bin")), FileKind::Unknown);
    }

    #[test]
    fn human_size_formats_units() {
        assert_eq!(human_size(12), "12 B");
        assert_eq!(human_size(1024), "1.0 KiB");
    }

    #[test]
    fn extracts_word_paragraphs() {
        let xml = r#"<document><body><p><r><t>Hello</t></r></p><p><r><t>World</t></r></p></body></document>"#;
        assert_eq!(office_paragraphs(xml).unwrap(), vec!["Hello", "World"]);
    }
}
