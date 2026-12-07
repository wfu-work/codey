//! Desktop GPUI image-paste helper layered on `codey_core::threads`.

pub use codey_core::threads::*;

#[cfg(feature = "app")]
use std::path::PathBuf;

/// Save an image pasted into the composer under `~/.codey/images`.
/// Formats agents may not read (TIFF, BMP, …) are converted to PNG.
#[cfg(feature = "app")]
pub fn save_pasted_image(image: &gpui_kit::Image) -> Option<PathBuf> {
    use gpui_kit::ImageFormat;
    let (bytes, ext) = match image.format {
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::Webp => {
            (image.bytes.clone(), image.format.extension())
        }
        _ => {
            let decoded = image::load_from_memory(&image.bytes).ok()?;
            let mut png = std::io::Cursor::new(Vec::new());
            decoded.write_to(&mut png, image::ImageFormat::Png).ok()?;
            (png.into_inner(), "png")
        }
    };
    let dir = images_dir()?;
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("paste-{}.{ext}", uuid::Uuid::new_v4()));
    std::fs::write(&path, bytes).ok()?;
    Some(path)
}

