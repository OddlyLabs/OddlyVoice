//! 组合资源源与 1:1 物理像素精确矢量 Logo 缓存：
//! - 先查找 OddlyVoice 内嵌的图标与资源，再回退到 GPUI Kit 内置图标集
//! - 品牌 Logo 直接基于 GPUI 内置 `resvg` 按窗口真实 DPI 物理像素 1:1 矢量光栅化，避免 GPU 无 mipmap 缩图锯齿
use gpui_kit::{
    App, AssetSource, DevicePixels, ImageSource, ParsedSvg, RenderImage, Result, SharedString,
    SvgSize, Window, size,
};
use rust_embed::RustEmbed;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;

/// 共享托盘图标字节（避免在 tray.rs 与 assets.rs 重复内嵌同一份 PNG）
pub const TRAY_PNG: &[u8] = include_bytes!("../../../assets/icons/tray.png");

static LOGO_MARK_LIGHT_SVG: &str = include_str!("../../../assets/icons/logo-mark.svg");
static LOGO_MARK_DARK_SVG: &str = include_str!("../../../assets/icons/logo-mark-dark.svg");
#[cfg(test)]
static LOGO_COMPACT_SVG: &str = include_str!("../../../assets/icons/logo-compact.svg");

const MAX_RENDERED_LOGO_ENTRIES: usize = 30;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BlinkFrame {
    #[default]
    Open,
    Wide,
    Half,
    Narrow,
    Closed,
}

impl BlinkFrame {
    // 每帧持续时间（毫秒）。闭眼稍快，停留片刻再睁开。
    pub const CYCLE: [(Self, u64); 8] = [
        (Self::Open, 4608),
        (Self::Wide, 18),
        (Self::Half, 18),
        (Self::Narrow, 18),
        (Self::Closed, 66),
        (Self::Narrow, 24),
        (Self::Half, 24),
        (Self::Wide, 24),
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LogoVariant {
    FullLight,
    FullDark,
    #[cfg(test)]
    Compact,
}

impl LogoVariant {
    // resvg 不会播放 CSS 动画。沿用 SVG 中猫脸的倾角，只变换眼睛这一层。
    pub(crate) fn svg(self, frame: BlinkFrame) -> Cow<'static, str> {
        let source = match self {
            Self::FullLight => LOGO_MARK_LIGHT_SVG,
            Self::FullDark => LOGO_MARK_DARK_SVG,
            #[cfg(test)]
            Self::Compact => LOGO_COMPACT_SVG,
        };
        let height = match frame {
            BlinkFrame::Open => return Cow::Borrowed(source),
            BlinkFrame::Wide => "0.84",
            BlinkFrame::Half => "0.5",
            BlinkFrame::Narrow => "0.2",
            BlinkFrame::Closed => "0",
        };
        let mut svg = source.replace(
            r#"id="ov-eyes" transform="scale(1 1)""#,
            &format!(r#"id="ov-eyes" transform="scale(1 {height})""#),
        );
        if frame == BlinkFrame::Closed {
            svg = svg.replace(r#"id="ov-lids" opacity="0""#, r#"id="ov-lids" opacity="1""#);
        }
        Cow::Owned(svg)
    }

    fn fallback_png(self) -> &'static str {
        match self {
            Self::FullLight => "icons/studio.png",
            Self::FullDark => "icons/studio-dark.png",
            #[cfg(test)]
            Self::Compact => "icons/tray.png",
        }
    }
}

#[derive(Default)]
struct LogoRasterCache {
    parsed: HashMap<(LogoVariant, BlinkFrame), ParsedSvg>,
    rendered: HashMap<(LogoVariant, BlinkFrame, i32), Arc<RenderImage>>,
}

thread_local! {
    static LOGO_CACHE: RefCell<LogoRasterCache> = RefCell::new(LogoRasterCache::default());
}

/// 按窗口 DPI 光栅化品牌 Logo，并按样式、眨眼帧和物理像素尺寸缓存。
/// 返回 `(ImageSource, snapped_logical_size)`，确保逻辑尺寸 × `scale_factor` 精确等于纹理物理尺寸，彻底消除 GPU 缩图锯齿。
pub fn brand_logo(
    variant: LogoVariant,
    frame: BlinkFrame,
    logical_size: f32,
    window: &Window,
    cx: &App,
) -> (ImageSource, f32) {
    let scale = window.scale_factor().max(1.0);
    let phys_px = (logical_size * scale).round().clamp(16.0, 512.0) as i32;
    let snapped_logical = phys_px as f32 / scale;
    let rendered = LOGO_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(img) = cache.rendered.get(&(variant, frame, phys_px)) {
            return Some(img.clone());
        }
        let renderer = cx.svg_renderer();
        let parsed = match cache.parsed.entry((variant, frame)) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(v) => match renderer.parse_svg(variant.svg(frame).as_bytes()) {
                Ok(p) => v.insert(p),
                Err(_) => return None,
            },
        };
        let img = renderer
            .render_parsed(
                parsed,
                SvgSize::ExactSize(size(DevicePixels(phys_px), DevicePixels(phys_px))),
            )
            .ok()?;
        if cache.rendered.len() >= MAX_RENDERED_LOGO_ENTRIES {
            cache.rendered.clear();
        }
        cache
            .rendered
            .insert((variant, frame, phys_px), img.clone());
        Some(img)
    });

    match rendered {
        Some(img) => (ImageSource::Render(img), snapped_logical),
        None => (variant.fallback_png().into(), logical_size),
    }
}

/// 仅内嵌运行时实际会用到的回退 PNG，避免重复打包已由 `include_bytes!` 内嵌的 SVG 与未使用的静态图
#[derive(RustEmbed)]
#[folder = "../../assets"]
#[include = "icons/studio.png"]
#[include = "icons/studio-dark.png"]
#[include = "icons/tray.png"]
struct LocalAssets;

pub struct CombinedAssets;

impl AssetSource for CombinedAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path.is_empty() {
            return Ok(None);
        }
        if let Some(hash) = path.strip_prefix("plugin-svg/") {
            if let Some(svg) = oddly_core::plugin::lookup_plugin_svg(hash) {
                return Ok(Some(Cow::Owned(svg.to_vec())));
            }
            return Ok(None);
        }
        if let Some(file) = LocalAssets::get(path) {
            return Ok(Some(file.data));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items: Vec<SharedString> = LocalAssets::iter()
            .filter_map(|name| name.starts_with(path).then(|| name.into()))
            .collect();
        if let Ok(mut kit_items) = gpui_kit::assets::Assets.list(path) {
            items.append(&mut kit_items);
        }
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blink_changes_only_the_cat_eyes() {
        let renderer = gpui_kit::SvgRenderer::new(Arc::new(CombinedAssets));
        for variant in [
            LogoVariant::FullLight,
            LogoVariant::FullDark,
            LogoVariant::Compact,
        ] {
            let mut frames = Vec::new();
            for (frame, _) in &BlinkFrame::CYCLE[..5] {
                let parsed = renderer.parse_svg(variant.svg(*frame).as_bytes()).unwrap();
                let img = renderer
                    .render_parsed(
                        &parsed,
                        SvgSize::ExactSize(size(DevicePixels(192), DevicePixels(192))),
                    )
                    .unwrap();
                let bytes = img.as_bytes(0).unwrap().to_vec();
                assert!(
                    !frames.contains(&bytes),
                    "{variant:?} {frame:?} did not animate"
                );
                frames.push(bytes);
            }
            let top = if variant == LogoVariant::Compact {
                60
            } else {
                100
            };
            for frame in &frames[1..] {
                assert_eq!(&frame[..192 * top * 4], &frames[0][..192 * top * 4]);
            }
        }
    }

    #[test]
    fn embedded_brand_svgs_rasterize_cleanly_at_exact_sizes() {
        let renderer = gpui_kit::SvgRenderer::new(Arc::new(CombinedAssets));
        for variant in [
            LogoVariant::FullLight,
            LogoVariant::FullDark,
            LogoVariant::Compact,
        ] {
            let parsed = renderer
                .parse_svg(variant.svg(BlinkFrame::Open).as_bytes())
                .expect("brand svg should parse");
            for px_sz in [20, 32, 54, 96, 144] {
                let img = renderer
                    .render_parsed(
                        &parsed,
                        SvgSize::ExactSize(size(DevicePixels(px_sz), DevicePixels(px_sz))),
                    )
                    .expect("brand svg should rasterize");
                let sz = img.size(0);
                assert_eq!(sz.width.0, px_sz);
                assert_eq!(sz.height.0, px_sz);
                let bytes = img.as_bytes(0).expect("render image frame bytes");
                // 左上角圆角外必须完全透明，中心必须完全不透明
                assert_eq!(bytes[3], 0, "top-left corner should be clipped transparent");
                let center = ((px_sz as usize / 2) * px_sz as usize + (px_sz as usize / 2)) * 4;
                assert_eq!(bytes[center + 3], 255, "center should be opaque");
            }
        }
    }

    #[test]
    fn plugin_monochrome_svgs_load_and_rasterize_cleanly() {
        let assets = CombinedAssets;
        let renderer = gpui_kit::SvgRenderer::new(Arc::new(CombinedAssets));
        let mut cases: Vec<(String, String)> = oddly_core::plugin::builtin_plugins()
            .into_iter()
            .map(|p| (p.manifest.id, p.manifest.icon_svg))
            .collect();
        cases.push((
            "sample-filled-current-color".into(),
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><circle cx="12" cy="12" r="9"/></svg>"#.into(),
        ));
        cases.push((
            "sample-stroked-current-color".into(),
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3v18"/><path d="M5 12h14"/></svg>"#.into(),
        ));
        for (name, raw_svg) in cases {
            let hash = oddly_core::plugin::register_plugin_svg(&raw_svg)
                .expect("plugin svg should validate and register");
            let loaded = assets
                .load(&format!("plugin-svg/{hash}"))
                .expect("asset load")
                .expect("registered plugin svg bytes");
            assert_eq!(loaded.as_ref(), raw_svg.as_bytes());
            let parsed = renderer
                .parse_svg(&loaded)
                .unwrap_or_else(|e| panic!("{name}: parse_svg failed: {e}"));
            let img = renderer
                .render_parsed(
                    &parsed,
                    SvgSize::ExactSize(size(DevicePixels(32), DevicePixels(32))),
                )
                .unwrap_or_else(|e| panic!("{name}: render_parsed failed: {e}"));
            let bytes = img.as_bytes(0).expect("rendered bytes");
            let opaque_pixels = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 0)
                .count();
            assert!(
                opaque_pixels > 10,
                "{name}: expected non-empty rasterization, got {opaque_pixels} pixels"
            );
        }
    }
}
