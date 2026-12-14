use std::{
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use xcap::{Monitor, Window};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WindowInfo {
    pub id: u32,
    pub title: String,
    pub app_name: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct CaptureOutput {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub monitor_name: String,
}

pub fn list_capturable_windows() -> Result<Vec<WindowInfo>> {
    let mut result = Vec::new();
    for window in Window::all().context("无法枚举应用窗口")? {
        if window.is_minimized().unwrap_or(true) {
            continue;
        }
        let width = window.width().unwrap_or(0);
        let height = window.height().unwrap_or(0);
        if width == 0 || height == 0 {
            continue;
        }
        let title = window.title().unwrap_or_default().trim().to_owned();
        if title.is_empty() {
            continue;
        }
        result.push(WindowInfo {
            id: window.id().context("无法读取窗口标识")?,
            title,
            app_name: window.app_name().unwrap_or_default(),
            width,
            height,
        });
    }
    Ok(result)
}

pub fn capture_window_by_id(window_id: u32) -> Result<CaptureOutput> {
    let window = Window::all()
        .context("无法枚举应用窗口")?
        .into_iter()
        .find(|window| window.id().ok() == Some(window_id))
        .context("目标窗口已关闭或不再可用，请刷新窗口列表")?;
    if window.is_minimized().unwrap_or(true) {
        bail!("目标窗口已最小化，无法截图");
    }
    let title = window.title().unwrap_or_else(|_| "Application Window".to_owned());
    let image = window.capture_image().context("窗口截图失败。窗口可能已关闭或系统拒绝捕获")?;
    save_capture(image, title)
}

pub fn capture_primary_screen() -> Result<CaptureOutput> {
    let monitor = primary_monitor()?;
    let image = monitor.capture_image().context(
        "截图失败。请检查系统屏幕录制权限，以及当前桌面会话是否支持屏幕捕获",
    )?;
    let monitor_name = monitor.name().unwrap_or_else(|_| "Primary Display".to_owned());
    save_capture(image, monitor_name)
}

pub fn capture_primary_region(x: u32, y: u32, width: u32, height: u32) -> Result<CaptureOutput> {
    if width == 0 || height == 0 {
        bail!("截图区域宽度和高度必须大于 0");
    }
    let monitor = primary_monitor()?;
    let monitor_width = monitor.width().context("无法读取主显示器宽度")?;
    let monitor_height = monitor.height().context("无法读取主显示器高度")?;
    validate_region(x, y, width, height, monitor_width, monitor_height)?;

    let image = monitor.capture_region(x, y, width, height)
        .context("区域截图失败。请检查系统屏幕录制权限和桌面会话")?;
    let monitor_name = monitor.name().unwrap_or_else(|_| "Primary Display".to_owned());
    save_capture(image, monitor_name)
}

fn primary_monitor() -> Result<Monitor> {
    let monitors = Monitor::all().context("无法枚举显示器")?;
    if monitors.is_empty() { bail!("系统没有可用的显示器"); }
    monitors.iter()
        .find(|monitor| monitor.is_primary().unwrap_or(false))
        .or_else(|| monitors.first())
        .cloned()
        .context("没有可用的显示器")
}

fn save_capture(image: image::RgbaImage, monitor_name: String) -> Result<CaptureOutput> {
    let width = image.width();
    let height = image.height();
    let base_dir = dirs::picture_dir().or_else(dirs::data_local_dir)
        .context("无法确定截图保存目录")?;
    let output_dir = base_dir.join("NewTools3000").join("Captures");
    std::fs::create_dir_all(&output_dir)
        .with_context(|| format!("无法创建截图目录：{}", output_dir.display()))?;
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)
        .context("系统时间早于 Unix Epoch")?.as_nanos();
    let path = output_dir.join(format!("screenshot-{timestamp}.png"));
    image.save(&path).with_context(|| format!("无法保存截图：{}", path.display()))?;
    Ok(CaptureOutput { path, width, height, monitor_name })
}

fn validate_region(x: u32, y: u32, width: u32, height: u32, screen_width: u32, screen_height: u32) -> Result<()> {
    if width == 0 || height == 0 { bail!("截图区域宽度和高度必须大于 0"); }
    let right = x.checked_add(width).context("截图区域横向坐标溢出")?;
    let bottom = y.checked_add(height).context("截图区域纵向坐标溢出")?;
    if right > screen_width || bottom > screen_height {
        bail!(
            "截图区域超出主显示器范围：显示器 {}×{}，请求区域 ({}, {}) {}×{}",
            screen_width, screen_height, x, y, width, height
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::validate_region;

    #[test]
    fn accepts_region_inside_screen_bounds() {
        assert!(validate_region(100, 80, 640, 360, 1920, 1080).is_ok());
    }

    #[test]
    fn rejects_zero_sized_region() {
        assert!(validate_region(0, 0, 0, 360, 1920, 1080).is_err());
        assert!(validate_region(0, 0, 640, 0, 1920, 1080).is_err());
    }

    #[test]
    fn rejects_region_outside_screen_bounds() {
        assert!(validate_region(1800, 0, 200, 100, 1920, 1080).is_err());
        assert!(validate_region(0, 1000, 100, 100, 1920, 1080).is_err());
    }
}
