//! Icon resolution, decoding, rasterization, and bounded caching.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::hash::Hash;
use std::io::{BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// Maximum number of entries retained in each [`IconCache`] partition.
pub const MAX_CACHED_ICONS: usize = 256;

const MAX_ICON_DIMENSION: u32 = 4096;
const MAX_DECODED_BYTES: usize = 32 * 1024 * 1024;
const MAX_SVG_FILE_BYTES: u64 = 4 * 1024 * 1024;
const STANDARD_THEME_SIZES: &[u32] = &[16, 22, 24, 32, 48, 64, 128, 256];

/// Rasterized icon stored as straight (unpremultiplied) `RGBA8888` pixels.
///
/// `pixels.len()` is always `width * height * 4`. Keeping pixels unpremultiplied lets the
/// renderer apply premultiplication and state opacity cleanly (per `HANDOFF.md` §1:
/// stopped 45%, starting 65%, disabled 30%) without double-premultiplication artifacts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RasterIcon {
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<[u8]>,
}

const fn valid_target_size(target_size: u32) -> bool {
    target_size > 0 && target_size <= MAX_ICON_DIMENSION
}

fn resize_rgba_bilinear(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Option<Vec<u8>> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return None;
    }
    let expected = (src_w as usize)
        .checked_mul(src_h as usize)?
        .checked_mul(4)?;
    if src.len() != expected {
        return None;
    }
    if src_w == dst_w && src_h == dst_h {
        return Some(src.to_vec());
    }

    let out_len = (dst_w as usize)
        .checked_mul(dst_h as usize)?
        .checked_mul(4)?;
    let mut dst = vec![0u8; out_len];
    let scale_x = src_w as f32 / dst_w as f32;
    let scale_y = src_h as f32 / dst_h as f32;
    let max_x = (src_w - 1) as f32;
    let max_y = (src_h - 1) as f32;
    let src_w_usize = src_w as usize;
    let dst_w_usize = dst_w as usize;

    for dy in 0..dst_h {
        let sy = ((dy as f32 + 0.5) * scale_y - 0.5).clamp(0.0, max_y);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min((src_h - 1) as usize);
        let fy = sy - y0 as f32;
        let wy0 = 1.0 - fy;
        let wy1 = fy;

        for dx in 0..dst_w {
            let sx = ((dx as f32 + 0.5) * scale_x - 0.5).clamp(0.0, max_x);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min((src_w - 1) as usize);
            let fx = sx - x0 as f32;
            let wx0 = 1.0 - fx;
            let wx1 = fx;

            let samples = [
                ((y0 * src_w_usize + x0) * 4, wx0 * wy0),
                ((y0 * src_w_usize + x1) * 4, wx1 * wy0),
                ((y1 * src_w_usize + x0) * 4, wx0 * wy1),
                ((y1 * src_w_usize + x1) * 4, wx1 * wy1),
            ];

            // Interpolate in premultiplied space so transparent neighbors do not bleed dark fringes.
            let mut pr = 0.0f32;
            let mut pg = 0.0f32;
            let mut pb = 0.0f32;
            let mut pa = 0.0f32;
            for (idx, w) in samples {
                let a = f32::from(src[idx + 3]) / 255.0;
                let wa = w * a;
                pr += f32::from(src[idx]) * wa;
                pg += f32::from(src[idx + 1]) * wa;
                pb += f32::from(src[idx + 2]) * wa;
                pa += wa;
            }

            let out_idx = (dy as usize * dst_w_usize + dx as usize) * 4;
            let out_a = (pa * 255.0).round().clamp(0.0, 255.0) as u8;
            if out_a == 0 {
                dst[out_idx..out_idx + 4].copy_from_slice(&[0, 0, 0, 0]);
            } else {
                dst[out_idx] = (pr / pa).round().clamp(0.0, 255.0) as u8;
                dst[out_idx + 1] = (pg / pa).round().clamp(0.0, 255.0) as u8;
                dst[out_idx + 2] = (pb / pa).round().clamp(0.0, 255.0) as u8;
                dst[out_idx + 3] = out_a;
            }
        }
    }

    Some(dst)
}

fn finish_rgba_icon(
    src_rgba: Vec<u8>,
    src_w: u32,
    src_h: u32,
    target_size: u32,
) -> Option<RasterIcon> {
    if !valid_target_size(target_size) {
        return None;
    }
    let pixels = if src_w == target_size && src_h == target_size {
        let expected = (src_w as usize)
            .checked_mul(src_h as usize)?
            .checked_mul(4)?;
        if src_rgba.len() != expected {
            return None;
        }
        src_rgba
    } else {
        resize_rgba_bilinear(&src_rgba, src_w, src_h, target_size, target_size)?
    };
    Some(RasterIcon {
        width: target_size,
        height: target_size,
        pixels: Arc::from(pixels),
    })
}

/// Decode a network-byte-order SNI `IconPixmap` (`[A, R, G, B]`) into straight `RGBA8888`
/// scaled to `target_size × target_size`.
#[must_use]
pub fn decode_sni_argb32(
    width: i32,
    height: i32,
    data: &[u8],
    target_size: u32,
) -> Option<RasterIcon> {
    let src_w = u32::try_from(width).ok().filter(|&w| w > 0)?;
    let src_h = u32::try_from(height).ok().filter(|&h| h > 0)?;
    if !valid_target_size(target_size) {
        return None;
    }
    let expected = (src_w as usize)
        .checked_mul(src_h as usize)?
        .checked_mul(4)?;
    if expected > MAX_DECODED_BYTES || data.len() != expected {
        return None;
    }

    let mut rgba = Vec::with_capacity(expected);
    for &[a, r, g, b] in data.as_chunks::<4>().0 {
        rgba.extend_from_slice(&[r, g, b, a]);
    }
    finish_rgba_icon(rgba, src_w, src_h, target_size)
}

fn valid_sni_dimensions(width: i32, height: i32, data: &[u8]) -> Option<(u32, u32)> {
    let w = u32::try_from(width).ok().filter(|&v| v > 0)?;
    let h = u32::try_from(height).ok().filter(|&v| v > 0)?;
    let expected = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    (expected <= MAX_DECODED_BYTES && data.len() == expected).then_some((w, h))
}

/// Select the smallest SNI pixmap whose dimensions are at least `target_size` (or the largest
/// available if all are smaller), then decode and scale it.
#[must_use]
pub fn select_best_sni_pixmap(
    pixmaps: &[(i32, i32, Vec<u8>)],
    target_size: u32,
) -> Option<RasterIcon> {
    if !valid_target_size(target_size) {
        return None;
    }

    let mut best_ge: Option<(u32, u32, usize)> = None;
    let mut best_lt: Option<(u32, u32, usize)> = None;

    for (idx, (width, height, data)) in pixmaps.iter().enumerate() {
        let Some((w, h)) = valid_sni_dimensions(*width, *height, data) else {
            continue;
        };
        let key = (w.min(h), w.max(h));
        if key.0 >= target_size {
            if best_ge.is_none_or(|(bw, bh, _)| key < (bw, bh)) {
                best_ge = Some((key.0, key.1, idx));
            }
        } else if best_lt.is_none_or(|(bw, bh, _)| key > (bw, bh)) {
            best_lt = Some((key.0, key.1, idx));
        }
    }

    let (_, _, idx) = best_ge.or(best_lt)?;
    let (width, height, data) = &pixmaps[idx];
    decode_sni_argb32(*width, *height, data, target_size)
}

/// Decode a PNG icon from disk into straight `RGBA8888`, scaled to `target_size × target_size`.
#[must_use]
pub fn load_png_icon(path: &Path, target_size: u32) -> Option<RasterIcon> {
    if !valid_target_size(target_size) {
        return None;
    }

    let file = File::open(path).ok()?;
    let mut decoder = png::Decoder::new_with_limits(
        BufReader::new(file),
        png::Limits {
            bytes: MAX_DECODED_BYTES,
        },
    );
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let buf_size = reader.output_buffer_size()?;
    if buf_size > MAX_DECODED_BYTES {
        return None;
    }

    let mut buf = vec![0u8; buf_size];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.bit_depth != png::BitDepth::Eight || info.width == 0 || info.height == 0 {
        return None;
    }

    let raw = &buf[..info.buffer_size()];
    let pixel_count = (info.width as usize).checked_mul(info.height as usize)?;
    let rgba_len = pixel_count.checked_mul(4)?;

    let rgba = match info.color_type {
        png::ColorType::Rgba => {
            if raw.len() != rgba_len {
                return None;
            }
            raw.to_vec()
        }
        png::ColorType::Rgb => {
            if raw.len() != pixel_count.checked_mul(3)? {
                return None;
            }
            let mut out = Vec::with_capacity(rgba_len);
            for &[r, g, b] in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[r, g, b, u8::MAX]);
            }
            out
        }
        png::ColorType::Grayscale => {
            if raw.len() != pixel_count {
                return None;
            }
            let mut out = Vec::with_capacity(rgba_len);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, u8::MAX]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            if raw.len() != pixel_count.checked_mul(2)? {
                return None;
            }
            let mut out = Vec::with_capacity(rgba_len);
            for &[g, a] in raw.as_chunks::<2>().0 {
                out.extend_from_slice(&[g, g, g, a]);
            }
            out
        }
        png::ColorType::Indexed => return None,
    };

    finish_rgba_icon(rgba, info.width, info.height, target_size)
}

/// Parse and rasterize an SVG icon from disk into straight (unpremultiplied) `RGBA8888`
/// at `target_size × target_size`.
#[must_use]
pub fn load_svg_icon(path: &Path, target_size: u32) -> Option<RasterIcon> {
    if !valid_target_size(target_size) {
        return None;
    }

    let file = File::open(path).ok()?;
    let mut data = Vec::new();
    file.take(MAX_SVG_FILE_BYTES + 1)
        .read_to_end(&mut data)
        .ok()?;
    if (data.len() as u64) > MAX_SVG_FILE_BYTES {
        return None;
    }

    let options = resvg::usvg::Options::default();
    let tree =
        resvg::usvg::Tree::from_data(&data, &options, &resvg::usvg::Resolvers::default()).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(target_size, target_size)?;

    let tree_size = tree.size();
    let target = target_size as f32;
    let scale = (target / tree_size.width()).min(target / tree_size.height());
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let tx = (target - tree_size.width() * scale) * 0.5;
    let ty = (target - tree_size.height() * scale) * 0.5;
    let transform = tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, tx, ty);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    // `tiny_skia::Pixmap` stores premultiplied RGBA; convert back to straight RGBA8888.
    let mut rgba = Vec::with_capacity(pixmap.data().len());
    for px in pixmap.pixels() {
        let a = px.alpha();
        if a == 0 {
            rgba.extend_from_slice(&[0, 0, 0, 0]);
        } else if a == u8::MAX {
            rgba.extend_from_slice(&[px.red(), px.green(), px.blue(), a]);
        } else {
            let c = px.demultiply();
            rgba.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
        }
    }

    Some(RasterIcon {
        width: target_size,
        height: target_size,
        pixels: Arc::from(rgba),
    })
}

fn load_icon_file(path: &Path, target_size: u32) -> Option<RasterIcon> {
    if !path.is_file() {
        return None;
    }
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("png") {
        load_png_icon(path, target_size)
    } else if ext.eq_ignore_ascii_case("svg") || ext.eq_ignore_ascii_case("svgz") {
        load_svg_icon(path, target_size)
    } else {
        None
    }
}

fn has_supported_icon_ext(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("png")
                || ext.eq_ignore_ascii_case("svg")
                || ext.eq_ignore_ascii_case("svgz")
        })
}

fn strip_supported_icon_ext(name: &str) -> &str {
    if let Some((stem, ext)) = name.rsplit_once('.')
        && !stem.is_empty()
        && (ext.eq_ignore_ascii_case("png")
            || ext.eq_ignore_ascii_case("svg")
            || ext.eq_ignore_ascii_case("svgz"))
    {
        return stem;
    }
    name
}

fn search_theme_tree(root: &Path, stem: &str, target_size: u32) -> Option<RasterIcon> {
    for category in ["apps", "status"] {
        let exact = root.join(format!("{target_size}x{target_size}/{category}/{stem}.png"));
        if let Some(icon) = load_icon_file(&exact, target_size) {
            return Some(icon);
        }
    }

    for category in ["apps", "status"] {
        for ext in ["svg", "svgz"] {
            let scalable = root.join(format!("scalable/{category}/{stem}.{ext}"));
            if let Some(icon) = load_icon_file(&scalable, target_size) {
                return Some(icon);
            }
        }
    }

    let sizes_ge = STANDARD_THEME_SIZES
        .iter()
        .copied()
        .filter(|&s| s > target_size);
    let sizes_lt = STANDARD_THEME_SIZES
        .iter()
        .copied()
        .rev()
        .filter(|&s| s < target_size);

    for size in sizes_ge.chain(sizes_lt) {
        for category in ["apps", "status"] {
            let candidate = root.join(format!("{size}x{size}/{category}/{stem}.png"));
            if let Some(icon) = load_icon_file(&candidate, target_size) {
                return Some(icon);
            }
        }
    }

    None
}

fn resolve_in_theme_path(theme_path: &Path, name: &str, target_size: u32) -> Option<RasterIcon> {
    if !theme_path.is_dir() {
        return None;
    }

    if has_supported_icon_ext(name)
        && let Some(icon) = load_icon_file(&theme_path.join(name), target_size)
    {
        return Some(icon);
    }

    let stem = strip_supported_icon_ext(name);
    for ext in ["png", "svg", "svgz"] {
        if let Some(icon) = load_icon_file(&theme_path.join(format!("{stem}.{ext}")), target_size) {
            return Some(icon);
        }
    }

    if let Some(icon) = search_theme_tree(theme_path, stem, target_size) {
        return Some(icon);
    }

    let hicolor = theme_path.join("hicolor");
    if hicolor.is_dir() {
        return search_theme_tree(&hicolor, stem, target_size);
    }

    None
}

fn resolve_freedesktop(name: &str, target_size: u32) -> Option<RasterIcon> {
    let size_u16 = u16::try_from(target_size).unwrap_or(u16::MAX);
    let stem = strip_supported_icon_ext(name);

    if let Some(path) = freedesktop_icons::lookup(stem)
        .with_size(size_u16)
        .with_cache()
        .find()
        && let Some(icon) = load_icon_file(&path, target_size)
    {
        return Some(icon);
    }

    // Fallback: prefer SVG if default lookup hit an unsupported format (e.g. `.xpm`) or missed.
    if let Some(path) = freedesktop_icons::lookup(stem)
        .with_size(size_u16)
        .with_theme("hicolor")
        .force_svg()
        .find()
        && let Some(icon) = load_icon_file(&path, target_size)
    {
        return Some(icon);
    }

    None
}

fn resolve_uncached(name: &str, theme_path: Option<&Path>, target_size: u32) -> Option<RasterIcon> {
    let as_path = Path::new(name);
    if as_path.is_absolute() {
        return load_icon_file(as_path, target_size);
    }
    if as_path.components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return None;
    }

    if let Some(dir) = theme_path
        && let Some(icon) = resolve_in_theme_path(dir, name, target_size)
    {
        return Some(icon);
    }

    resolve_freedesktop(name, target_size)
}

#[derive(Debug)]
struct BoundedCache<K, V> {
    map: HashMap<K, V>,
    order: VecDeque<K>,
    max_entries: usize,
}

impl<K: Eq + Hash + Clone, V> BoundedCache<K, V> {
    fn new(max_entries: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            max_entries,
        }
    }

    fn get(&self, key: &K) -> Option<&V> {
        self.map.get(key)
    }

    fn insert(&mut self, key: K, value: V) {
        if self.max_entries == 0 {
            return;
        }
        if let Some(existing) = self.map.get_mut(&key) {
            *existing = value;
            return;
        }
        while self.map.len() >= self.max_entries {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            } else {
                self.map.clear();
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, value);
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }
}

type ResolveKey = (String, Option<PathBuf>, u32);
type SnapshotKey = (String, u32);

/// Bounded icon cache for resolved freedesktop/file icons and `XEmbed` `GetImage` snapshots.
#[derive(Debug)]
pub struct IconCache {
    resolved: BoundedCache<ResolveKey, Option<RasterIcon>>,
    snapshots: BoundedCache<SnapshotKey, RasterIcon>,
}

impl Default for IconCache {
    fn default() -> Self {
        Self::new()
    }
}

impl IconCache {
    /// Create an empty cache bounded to [`MAX_CACHED_ICONS`] entries per partition.
    #[must_use]
    pub fn new() -> Self {
        Self {
            resolved: BoundedCache::new(MAX_CACHED_ICONS),
            snapshots: BoundedCache::new(MAX_CACHED_ICONS),
        }
    }

    /// Resolve and rasterize an icon by absolute path, SNI `theme_path`, or freedesktop lookup.
    pub fn resolve(
        &mut self,
        name: &str,
        theme_path: Option<&Path>,
        target_size: u32,
    ) -> Option<RasterIcon> {
        let name = name.trim();
        if name.is_empty() || !valid_target_size(target_size) {
            return None;
        }

        let key = (
            name.to_owned(),
            theme_path.map(Path::to_path_buf),
            target_size,
        );
        if let Some(cached) = self.resolved.get(&key) {
            return cached.clone();
        }

        let icon = resolve_uncached(name, theme_path, target_size);
        self.resolved.insert(key, icon.clone());
        icon
    }

    /// Store an `XEmbed` `GetImage` raster snapshot (used when native children are parked in Customize Mode).
    pub fn insert_snapshot(&mut self, key: &str, size: u32, icon: RasterIcon) {
        self.snapshots.insert((key.to_owned(), size), icon);
    }

    /// Retrieve a previously cached `XEmbed` `GetImage` snapshot.
    #[must_use]
    pub fn get_snapshot(&self, key: &str, size: u32) -> Option<RasterIcon> {
        self.snapshots.get(&(key.to_owned(), size)).cloned()
    }

    /// Drop all cached resolved icons and snapshots (called on theme or scale reload).
    pub fn clear(&mut self) {
        self.resolved.clear();
        self.snapshots.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::io::BufWriter;

    use tempfile::tempdir;

    use super::*;

    fn write_test_png(path: &Path, width: u32, height: u32, color: png::ColorType, data: &[u8]) {
        let file = File::create(path).unwrap();
        let mut encoder = png::Encoder::new(BufWriter::new(file), width, height);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(data).unwrap();
    }

    fn solid_argb_pixmap(size: i32, argb: [u8; 4]) -> (i32, i32, Vec<u8>) {
        let count = (size as usize) * (size as usize);
        let mut data = Vec::with_capacity(count * 4);
        for _ in 0..count {
            data.extend_from_slice(&argb);
        }
        (size, size, data)
    }

    #[test]
    fn decodes_sni_argb32_pixmap_to_rgba_and_scales() {
        // 2x2 ARGB32: alpha=0x80, R=0x11, G=0x22, B=0x33
        let (_, _, data) = solid_argb_pixmap(2, [0x80, 0x11, 0x22, 0x33]);

        // Exact size copy
        let exact = decode_sni_argb32(2, 2, &data, 2).unwrap();
        assert_eq!(exact.width, 2);
        assert_eq!(exact.height, 2);
        assert_eq!(exact.pixels.len(), 2 * 2 * 4);
        for &px in exact.pixels.as_chunks::<4>().0 {
            assert_eq!(px, [0x11, 0x22, 0x33, 0x80]);
        }

        // Scaled to 16x16
        let scaled = decode_sni_argb32(2, 2, &data, 16).unwrap();
        assert_eq!(scaled.width, 16);
        assert_eq!(scaled.height, 16);
        assert_eq!(scaled.pixels.len(), 16 * 16 * 4);
        for &px in scaled.pixels.as_chunks::<4>().0 {
            assert_eq!(px, [0x11, 0x22, 0x33, 0x80]);
        }
    }

    #[test]
    fn rejects_mismatched_and_nonpositive_sni_pixmap_dimensions() {
        let valid_1x1 = [0xff, 0x10, 0x20, 0x30];
        assert!(decode_sni_argb32(0, 1, &[], 16).is_none());
        assert!(decode_sni_argb32(1, 0, &[], 16).is_none());
        assert!(decode_sni_argb32(-2, 2, &valid_1x1, 16).is_none());
        assert!(decode_sni_argb32(2, -2, &valid_1x1, 16).is_none());
        assert!(decode_sni_argb32(1, 1, &valid_1x1, 0).is_none());
        assert!(decode_sni_argb32(2, 2, &valid_1x1, 16).is_none());
        assert!(decode_sni_argb32(i32::MAX, i32::MAX, &valid_1x1, 16).is_none());
    }

    #[test]
    fn select_best_sni_pixmap_picks_smallest_at_least_target() {
        let pixmaps = vec![
            solid_argb_pixmap(16, [0xff, 255, 0, 0]), // red (too small for 20)
            solid_argb_pixmap(48, [0xff, 0, 0, 255]), // blue (larger than needed)
            solid_argb_pixmap(24, [0xff, 0, 255, 0]), // green (smallest >= 20)
            (20, 20, vec![0; 4]),                     // invalid byte length, must be skipped
        ];

        let chosen = select_best_sni_pixmap(&pixmaps, 20).unwrap();
        assert_eq!(chosen.width, 20);
        assert_eq!(chosen.height, 20);
        assert_eq!(&chosen.pixels[0..4], &[0, 255, 0, 255]);

        // When all valid pixmaps are smaller than target, pick the largest available.
        let small_only = vec![
            solid_argb_pixmap(8, [0xff, 255, 0, 0]),
            solid_argb_pixmap(16, [0xff, 0, 128, 255]),
        ];
        let largest = select_best_sni_pixmap(&small_only, 32).unwrap();
        assert_eq!(largest.width, 32);
        assert_eq!(&largest.pixels[0..4], &[0, 128, 255, 255]);

        assert!(select_best_sni_pixmap(&[], 20).is_none());
    }

    #[test]
    fn loads_svg_and_png_icons_from_disk_and_caches() {
        let dir = tempdir().unwrap();
        let svg_path = dir.path().join("sample.svg");
        let png_path = dir.path().join("sample.png");

        fs::write(
            &svg_path,
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16">
                <rect x="0" y="0" width="16" height="16" fill="#ff0000" fill-opacity="0.5"/>
            </svg>"##,
        )
        .unwrap();

        // 2x2 solid green RGB PNG
        write_test_png(
            &png_path,
            2,
            2,
            png::ColorType::Rgb,
            &[0, 200, 50, 0, 200, 50, 0, 200, 50, 0, 200, 50],
        );

        let mut cache = IconCache::new();

        let svg_icon = cache
            .resolve(svg_path.to_str().unwrap(), None, 20)
            .expect("svg icon should resolve");
        assert_eq!(svg_icon.width, 20);
        assert_eq!(svg_icon.height, 20);
        assert_eq!(svg_icon.pixels.len(), 20 * 20 * 4);
        // Verify unpremultiplied straight RGBA (R stays ~255 even at 50% alpha).
        let center = (10 * 20 + 10) * 4;
        assert!(svg_icon.pixels[center] >= 250);
        assert_eq!(svg_icon.pixels[center + 1], 0);
        assert_eq!(svg_icon.pixels[center + 2], 0);
        assert!((126..=130).contains(&svg_icon.pixels[center + 3]));

        let png_icon = cache
            .resolve(png_path.to_str().unwrap(), None, 20)
            .expect("png icon should resolve");
        assert_eq!(png_icon.width, 20);
        assert_eq!(png_icon.height, 20);
        assert_eq!(png_icon.pixels.len(), 20 * 20 * 4);
        assert_eq!(&png_icon.pixels[0..4], &[0, 200, 50, 255]);

        // Remove source files on disk and confirm both still hit the cache.
        fs::remove_file(&svg_path).unwrap();
        fs::remove_file(&png_path).unwrap();
        let cached_svg = cache
            .resolve(svg_path.to_str().unwrap(), None, 20)
            .expect("svg should come from cache");
        let cached_png = cache
            .resolve(png_path.to_str().unwrap(), None, 20)
            .expect("png should come from cache");
        assert_eq!(cached_svg, svg_icon);
        assert_eq!(cached_png, png_icon);

        cache.clear();
        assert!(
            cache
                .resolve(svg_path.to_str().unwrap(), None, 20)
                .is_none()
        );
    }

    #[test]
    fn loads_grayscale_indexed_and_theme_path_icons() {
        let dir = tempdir().unwrap();

        // Direct <theme_path>/<name>.png (GrayscaleAlpha)
        let direct_png = dir.path().join("direct-app.png");
        write_test_png(
            &direct_png,
            1,
            1,
            png::ColorType::GrayscaleAlpha,
            &[180, 120],
        );

        // <theme_path>/scalable/apps/<name>.svg
        let scalable_dir = dir.path().join("scalable/apps");
        fs::create_dir_all(&scalable_dir).unwrap();
        fs::write(
            scalable_dir.join("vector-app.svg"),
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10" width="10" height="10">
                <rect width="10" height="10" fill="#0080ff"/>
            </svg>"##,
        )
        .unwrap();

        // <theme_path>/24x24/apps/<name>.png (Indexed palette)
        let sized_dir = dir.path().join("24x24/apps");
        fs::create_dir_all(&sized_dir).unwrap();
        {
            let file = File::create(sized_dir.join("paletted-app.png")).unwrap();
            let mut encoder = png::Encoder::new(BufWriter::new(file), 1, 1);
            encoder.set_color(png::ColorType::Indexed);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_palette(vec![0x12, 0x34, 0x56]);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[0]).unwrap();
        }

        let mut cache = IconCache::new();
        let direct = cache
            .resolve("direct-app", Some(dir.path()), 16)
            .expect("direct theme_path png");
        assert_eq!(&direct.pixels[0..4], &[180, 180, 180, 120]);

        let vec_icon = cache
            .resolve("vector-app", Some(dir.path()), 16)
            .expect("scalable theme_path svg");
        assert_eq!(&vec_icon.pixels[0..4], &[0, 0x80, 0xff, 255]);

        let pal_icon = cache
            .resolve("paletted-app", Some(dir.path()), 24)
            .expect("sized theme_path indexed png");
        assert_eq!(&pal_icon.pixels[0..4], &[0x12, 0x34, 0x56, 255]);
    }

    #[test]
    fn cache_evicts_oldest_and_stores_snapshots() {
        let mut cache = IconCache::new();
        let make_icon = |r: u8| RasterIcon {
            width: 1,
            height: 1,
            pixels: Arc::from([r, 0, 0, 255]),
        };

        for i in 0..=MAX_CACHED_ICONS {
            cache.insert_snapshot(&format!("app-{i}"), 16, make_icon((i % 255) as u8));
        }

        // Oldest entry ("app-0") must have been evicted; newest stays present.
        assert!(cache.get_snapshot("app-0", 16).is_none());
        assert!(
            cache
                .get_snapshot(&format!("app-{MAX_CACHED_ICONS}"), 16)
                .is_some()
        );

        cache.clear();
        assert!(
            cache
                .get_snapshot(&format!("app-{MAX_CACHED_ICONS}"), 16)
                .is_none()
        );
    }
}
