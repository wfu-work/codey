//! Desktop GPUI image caching and color helpers layered on `codey_common::bot_avatars`.

pub use codey_common::bot_avatars::*;

#[cfg(feature = "app")]
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

#[cfg(feature = "app")]
use gpui_kit::{Hsla, Image, ImageFormat, Rgba};

#[cfg(feature = "app")]
pub fn hsla_to_hex(color: Hsla) -> String {
    let rgba: Rgba = color.into();
    let r = (rgba.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (rgba.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (rgba.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Cached GPUI SVG image for a mascot shape + foreground color + style.
#[cfg(feature = "app")]
pub fn image(shape: &AvatarShape, color: &ThemeColor, style: AvatarStyle) -> Arc<Image> {
    type AvatarCacheKey = (&'static str, &'static str, AvatarStyle);
    type AvatarCache = OnceLock<Mutex<HashMap<AvatarCacheKey, Arc<Image>>>>;
    static CACHE: AvatarCache = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let key = (shape.id, color.id, style);
    if let Some(img) = cache.lock().unwrap().get(&key) {
        return img.clone();
    }
    let svg = render_svg(shape, color, &key.2);
    let img = Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes()));
    cache.lock().unwrap().insert(key, img.clone());
    img
}
