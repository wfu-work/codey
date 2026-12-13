//! Local and remote file loading, preview cache management, and byte-size formatting.

use super::*;

pub(crate) fn device_display_name(device: &str) -> String {
    crate::ssh::name_of(device).unwrap_or_else(|| crate::remote::name_of(device))
}

pub(crate) fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        t("Reveal in Finder")
    } else if cfg!(target_os = "windows") {
        t("Reveal in File Explorer")
    } else {
        t("Show in File Manager")
    }
}

pub(super) fn default_downloads_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let downloads = PathBuf::from(home).join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
    }
    std::env::temp_dir()
}

pub(super) fn preview_cache_dir() -> PathBuf {
    let dir = std::env::temp_dir().join("codey-preview");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub(super) fn cache_key(machine: Option<&str>, path: &Path, suffix: &str) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    machine.hash(&mut hasher);
    path.hash(&mut hasher);
    suffix.hash(&mut hasher);
    let hash = hasher.finish();
    let stem = path
        .file_stem()
        .map(|s| {
            s.to_string_lossy()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
                .take(32)
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "file".to_string());
    preview_cache_dir().join(format!("{stem}-{hash:016x}.{suffix}"))
}

pub(super) fn cached_remote_raw_path(machine: Option<&str>, path: &Path) -> Option<PathBuf> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("bin");
    Some(cache_key(machine, path, ext))
}

pub(super) fn load_file_data(
    machine: Option<&str>,
    path: &Path,
    kind: FileKind,
    dark: bool,
) -> Result<LoadedData, SharedString> {
    match machine {
        None => load_local_file_data(path, kind, dark),
        Some(device) => load_remote_file_data(device, path, kind, dark),
    }
}

pub(super) fn load_local_file_data(path: &Path, kind: FileKind, dark: bool) -> Result<LoadedData, SharedString> {
    let meta = std::fs::metadata(path).map_err(|e| SharedString::from(e.to_string()))?;
    if !meta.is_file() {
        return Err(t("Not a file").into());
    }
    let size = meta.len();
    let modified_at = meta.modified().ok();
    match kind {
        FileKind::Binary => Ok(LoadedData::Binary { size, modified_at }),
        FileKind::Image => {
            if size > MAX_BINARY_PREVIEW_BYTES {
                return Err(too_large(size));
            }
            let dims = image::image_dimensions(path).ok().filter(|&(w, h)| w > 0 && h > 0);
            Ok(LoadedData::Image {
                display_path: path.to_path_buf(),
                size,
                modified_at,
                dims,
            })
        }
        FileKind::Pdf => {
            if size > MAX_BINARY_PREVIEW_BYTES {
                return Err(too_large(size));
            }
            Ok(LoadedData::Pdf {
                display_path: path.to_path_buf(),
                size,
                modified_at,
            })
        }
        FileKind::Markdown | FileKind::Html | FileKind::Svg | FileKind::Csv | FileKind::Text => {
            if size > MAX_TEXT_BYTES {
                return Err(too_large(size));
            }
            let bytes = std::fs::read(path).map_err(|e| SharedString::from(e.to_string()))?;
            if bytes.iter().take(8192).any(|&b| b == 0) {
                return Ok(LoadedData::Binary { size, modified_at });
            }
            let Ok(text) = String::from_utf8(bytes) else {
                return Ok(LoadedData::Binary { size, modified_at });
            };
            let webview_file = match kind {
                FileKind::Html => Some(path.to_path_buf()),
                FileKind::Svg => write_svg_preview_html(None, path, &text, dark).ok(),
                _ => None,
            };
            Ok(LoadedData::Text {
                text,
                size,
                modified_at,
                webview_file,
            })
        }
    }
}

pub(super) fn load_remote_file_data(
    machine: &str,
    path: &Path,
    kind: FileKind,
    dark: bool,
) -> Result<LoadedData, SharedString> {
    let probed_size = try_remote_file_size(machine, path);
    match kind {
        FileKind::Binary => {
            let size = match probed_size {
                Some(size) => size,
                None => read_remote_bytes(machine, path, MAX_BINARY_PREVIEW_BYTES)?.len() as u64,
            };
            Ok(LoadedData::Binary {
                size,
                modified_at: None,
            })
        }
        FileKind::Image => {
            if let Some(size) = probed_size
                && size > MAX_BINARY_PREVIEW_BYTES
            {
                return Err(too_large(size));
            }
            let bytes = read_remote_bytes(machine, path, MAX_BINARY_PREVIEW_BYTES)?;
            let size = probed_size.unwrap_or(bytes.len() as u64);
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("png");
            let cached = cache_key(Some(machine), path, ext);
            std::fs::write(&cached, &bytes).map_err(|e| SharedString::from(e.to_string()))?;
            let dims = image::image_dimensions(&cached).ok().filter(|&(w, h)| w > 0 && h > 0);
            Ok(LoadedData::Image {
                display_path: cached,
                size,
                modified_at: None,
                dims,
            })
        }
        FileKind::Pdf => {
            if let Some(size) = probed_size
                && size > MAX_BINARY_PREVIEW_BYTES
            {
                return Err(too_large(size));
            }
            let bytes = read_remote_bytes(machine, path, MAX_BINARY_PREVIEW_BYTES)?;
            let size = probed_size.unwrap_or(bytes.len() as u64);
            let cached = cache_key(Some(machine), path, "pdf");
            std::fs::write(&cached, &bytes).map_err(|e| SharedString::from(e.to_string()))?;
            Ok(LoadedData::Pdf {
                display_path: cached,
                size,
                modified_at: None,
            })
        }
        FileKind::Markdown | FileKind::Html | FileKind::Svg | FileKind::Csv | FileKind::Text => {
            if let Some(size) = probed_size
                && size > MAX_TEXT_BYTES
            {
                return Err(too_large(size));
            }
            let bytes = read_remote_bytes(machine, path, MAX_TEXT_BYTES)?;
            let size = probed_size.unwrap_or(bytes.len() as u64);
            if bytes.iter().take(8192).any(|&b| b == 0) {
                return Ok(LoadedData::Binary {
                    size,
                    modified_at: None,
                });
            }
            let Ok(text) = String::from_utf8(bytes) else {
                return Ok(LoadedData::Binary {
                    size,
                    modified_at: None,
                });
            };
            let webview_file = match kind {
                FileKind::Html => {
                    let cached = cache_key(Some(machine), path, "html");
                    std::fs::write(&cached, text.as_bytes()).ok().map(|()| cached)
                }
                FileKind::Svg => {
                    let raw_cached = cache_key(Some(machine), path, "svg");
                    let _ = std::fs::write(&raw_cached, text.as_bytes());
                    write_svg_preview_html(Some(machine), path, &text, dark).ok()
                }
                _ => None,
            };
            Ok(LoadedData::Text {
                text,
                size,
                modified_at: None,
                webview_file,
            })
        }
    }
}

/// Probe remote file size via cross-platform `fs.stat` (falling back to `wc -c`
/// on older POSIX remotes). Returns `None` if unavailable, falling back to `fs.read`.
pub(super) fn try_remote_file_size(machine: &str, path: &Path) -> Option<u64> {
    if let Ok(stat) = crate::exec::call_sync(machine, "fs.stat", serde_json::json!({ "path": path }))
        && let Some(size) = stat["size"].as_u64()
    {
        return Some(size);
    }
    let dir = crate::paths::remote_parent(path).unwrap_or_else(|| PathBuf::from("/"));
    let name = path.to_string_lossy();
    let out = crate::exec::run(Some(machine), &dir, &["wc", "-c", &name], &[]).ok()?;
    if !out.ok() {
        return None;
    }
    out.stdout.split_whitespace().next()?.parse().ok()
}

/// Fetch a remote image (up to 8 MB) into the local preview cache so chat
/// bubbles can display remote generated images (such as QR codes) inline.
pub(crate) fn fetch_remote_image_to_cache(machine: &str, path: &Path) -> Option<PathBuf> {
    const MAX_INLINE_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
    let bytes = read_remote_bytes(machine, path, MAX_INLINE_IMAGE_BYTES).ok()?;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("png");
    let cached = cache_key(Some(machine), path, ext);
    std::fs::write(&cached, &bytes).ok()?;
    image::image_dimensions(&cached).ok().filter(|&(w, h)| w > 0 && h > 0)?;
    Some(cached)
}

pub(super) fn save_remote_text(machine: &str, path: &Path, text: &str) -> Result<(), String> {
    use base64::Engine as _;
    let content = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    crate::exec::call(
        machine,
        "fs.write",
        serde_json::json!({ "path": path, "content_base64": content }),
    )
    .map(|_| ())
}

pub(super) fn read_remote_bytes(machine: &str, path: &Path, max_bytes: u64) -> Result<Vec<u8>, SharedString> {
    use base64::Engine as _;
    if let Some(size) = try_remote_file_size(machine, path)
        && size > max_bytes
    {
        return Err(too_large(size));
    }
    let file = crate::exec::call(machine, "fs.read", serde_json::json!({ "path": path }))
        .map_err(SharedString::from)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(file["content_base64"].as_str().unwrap_or_default())
        .map_err(|err| SharedString::from(err.to_string()))?;
    if bytes.len() as u64 > max_bytes {
        return Err(too_large(bytes.len() as u64));
    }
    Ok(bytes)
}

pub(super) fn too_large(bytes: u64) -> SharedString {
    let mb = (bytes / 1024 / 1024).max(1);
    tf("File is too large to open ({size} MB)", &[("size", mb.to_string())]).into()
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}
