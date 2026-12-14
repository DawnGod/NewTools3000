use std::{
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use xcap::Monitor;

#[derive(Debug, Clone)]
pub struct CaptureOutput {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub monitor_name: String,
}

pub fn capture_primary_screen() -> Result<CaptureOutput> {
    let monitors = Monitor::all().context("无法枚举显示器")?;
    if monitors.is_empty() {
        bail!("系统没有可用的显示器");
    }

    let monitor = monitors
        .iter()
        .find(|monitor| monitor.is_primary().unwrap_or(false))
        .or_else(|| monitors.first())
        .context("没有可用的显示器")?;

    let image = monitor.capture_image().context(
        "截图失败。请检查系统屏幕录制权限，以及当前桌面会话是否支持屏幕捕获",
    )?;
    let width = image.width();
    let height = image.height();
    let monitor_name = monitor
        .friendly_name()
        .unwrap_or_else(|_| "Primary Display".to_owned());

    let base_dir = dirs::picture_dir()
        .or_else(dirs::data_local_dir)
        .context("无法确定截图保存目录")?;
    let output_dir = base_dir.join("NewTools3000").join("Captures");
    std::fs::create_dir_all(&output_dir)
        .with_context(|| format!("无法创建截图目录：{}", output_dir.display()))?;

    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("系统时间早于 Unix Epoch")?
        .as_millis();
    let path = output_dir.join(format!("screenshot-{timestamp}.png"));
    image
        .save(&path)
        .with_context(|| format!("无法保存截图：{}", path.display()))?;

    Ok(CaptureOutput {
        path,
        width,
        height,
        monitor_name,
    })
}
