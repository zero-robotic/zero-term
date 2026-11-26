use std::{collections::HashMap, path::PathBuf, sync::Arc};
use zui_api::text::{TextAlign, TextLayout, TextRequest, TextService, TextStyle, TextWidth};
use zui_app::ApplicationError;
use zui_paint::{Painter, Path};
use zui_text::{ParleyText, TextLimits};
use zui_types::{Affine, Color, Rect};

fn is_symbol_family(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.contains("nerd font") || name.contains("nerd mono") || name.contains("powerline")
}

/// A terminal grid is defined by the primary font's actual fixed advance.
/// Measure without fallback so a symbol font cannot masquerade as a text font.
fn fixed_advance(service: &mut ParleyText, style: &TextStyle) -> Result<f64, ApplicationError> {
    let primary = TextStyle {
        families: vec![style.families[0].clone()],
        ..style.clone()
    };
    let sample = "MiWl0.@#";
    let layout = service.layout(TextRequest {
        text: sample,
        style: &primary,
        width: TextWidth::Unbounded,
    })?;
    let width = layout.size.width / sample.len() as f64;
    let glyphs: Vec<_> = layout.runs.iter().flat_map(|run| &run.glyphs).collect();
    if layout.missing_glyph_count() != 0
        || !width.is_finite()
        || width <= 0.0
        || glyphs.len() != sample.len()
        || glyphs
            .iter()
            .enumerate()
            .any(|(i, glyph)| (f64::from(glyph.x) - i as f64 * width).abs() > 0.01)
    {
        return Err("Choose a monospace terminal font".into());
    }
    let space = service.layout(TextRequest {
        text: " ",
        style: &primary,
        width: TextWidth::Unbounded,
    })?;
    if (space.size.width - width).abs() > 0.01 {
        return Err("Choose a monospace terminal font".into());
    }
    Ok(width)
}

fn is_cjk(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(c as u32,
        0x2e80..=0x9fff | 0xac00..=0xd7af | 0xf900..=0xfaff |
        0xfe30..=0xfe4f | 0xff01..=0xff60 | 0x20000..=0x323af)
    })
}

/// Calibrate the ideographic em once per font configuration, never per glyph.
/// Punctuation and narrow ink shapes retain their relative proportions.
fn cjk_style(
    service: &mut ParleyText,
    style: &TextStyle,
    width: f64,
) -> Result<TextStyle, ApplicationError> {
    let sample = service.layout(TextRequest {
        text: "田",
        style,
        width: TextWidth::Unbounded,
    })?;
    let mut cjk = style.clone();
    if sample.missing_glyph_count() == 0 && sample.size.width > 0.0 {
        cjk.font_size *= (2.0 * width / sample.size.width) as f32;
    }
    Ok(cjk)
}

fn grid_metrics(
    service: &mut ParleyText,
    style: &TextStyle,
    cjk: &TextStyle,
) -> Result<(f64, f64, f32), ApplicationError> {
    let width = fixed_advance(service, style)?;
    let mut ascent = 0.0_f32;
    let mut descent = 0.0_f64;
    for sample in ["Mg", "中文", "あ한"] {
        let layout = service.layout(TextRequest {
            text: sample,
            style: if is_cjk(sample) { cjk } else { style },
            width: TextWidth::Unbounded,
        })?;
        let baseline = layout.first_baseline.unwrap_or(style.font_size);
        ascent = ascent.max(baseline);
        descent = descent.max(layout.size.height - f64::from(baseline));
    }
    Ok((width, (f64::from(ascent) + descent).ceil(), ascent))
}

pub struct TextPainter {
    pub(crate) service: ParleyText,
    style: TextStyle,
    cjk_style: TextStyle,
    cell_cache: HashMap<String, TextLayout>,
    cache: HashMap<String, TextLayout>,

    baseline: f32,
    fallback_families: Vec<String>,
    pub cell_width: f64,
    pub cell_height: f64,
}
impl TextPainter {
    pub fn new() -> Result<Self, ApplicationError> {
        let mut service = ParleyText::with_system_fonts(TextLimits {
            max_font_bytes: 128 * 1024 * 1024,
            max_font_faces: 128,
            ..Default::default()
        });
        let override_font = std::env::var_os("ZERO_TERM_FONT").map(PathBuf::from);
        let paths: Vec<PathBuf> = override_font
            .clone()
            .into_iter()
            .chain(
                [
                    "/System/Library/Fonts/Menlo.ttc",
                    "/System/Library/Fonts/SFNSMono.ttf",
                    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
                    "/usr/share/fonts/truetype/liberation2/LiberationMono-Regular.ttf",
                    "C:/Windows/Fonts/consola.ttf",
                ]
                .into_iter()
                .map(PathBuf::from),
            )
            .collect();
        let path = paths
            .iter()
            .find(|p| p.is_file())
            .ok_or("No monospace font found; set ZERO_TERM_FONT to a TTF/OTF/TTC file")?;
        if override_font.as_ref().is_some_and(|p| !p.is_file()) {
            return Err("ZERO_TERM_FONT does not exist".into());
        }
        let mut families = service.register_font(Arc::from(std::fs::read(path)?))?;
        let fallback = std::env::var_os("ZERO_TERM_FALLBACK_FONT")
            .map(PathBuf::from)
            .or_else(|| {
                [
                    "/System/Library/Fonts/Hiragino Sans GB.ttc",
                    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                    "C:/Windows/Fonts/msyh.ttc",
                ]
                .iter()
                .map(PathBuf::from)
                .find(|p| p.is_file())
            });
        if let Some(path) = fallback {
            families.extend(service.register_font(Arc::from(std::fs::read(path)?))?);
        }
        // Private-use prompt icons need an explicit family chain: script fallback
        // alone cannot infer which font assigns meaning to a private-use code point.
        if let Some(path) = std::env::var_os("ZERO_TERM_SYMBOL_FONT").map(PathBuf::from) {
            let bytes = std::fs::read(&path)
                .map_err(|e| format!("ZERO_TERM_SYMBOL_FONT {}: {e}", path.display()))?;
            families.extend(service.register_font(Arc::from(bytes))?);
        }
        let mut symbols: Vec<_> = service
            .font_family_names()
            .into_iter()
            .filter(|name| is_symbol_family(name))
            .collect();
        // Prefer dedicated, monospaced symbol fonts before patched text fonts.
        symbols.sort_by_key(|name| {
            (
                !name.to_ascii_lowercase().contains("symbols nerd font mono"),
                name.clone(),
            )
        });
        for family in symbols {
            if !families.contains(&family) {
                families.push(family);
            }
        }
        families.retain(|family| !family.starts_with('.'));
        let style = TextStyle {
            families,
            font_size: 14.0,
            line_height: 1.4,
            align: TextAlign::Start,
        };
        let primary_width = fixed_advance(&mut service, &style)?;
        let cjk_style = cjk_style(&mut service, &style, primary_width)?;
        let (cell_width, cell_height, baseline) = grid_metrics(&mut service, &style, &cjk_style)?;
        Ok(Self {
            service,
            style: style.clone(),
            cjk_style,
            cell_cache: HashMap::new(),
            fallback_families: style.families.clone(),
            cache: HashMap::new(),
            baseline,
            cell_width,
            cell_height,
        })
    }
    pub fn font_families(&mut self) -> Vec<String> {
        static CATALOG: std::sync::OnceLock<Arc<std::sync::Mutex<Vec<String>>>> =
            std::sync::OnceLock::new();
        let mut names = CATALOG
            .get_or_init(|| {
                let catalog = Arc::new(std::sync::Mutex::new(Vec::new()));
                let output = Arc::clone(&catalog);
                let style = self.style.clone();
                std::thread::spawn(move || {
                    let limits = TextLimits {
                        max_font_bytes: 256 * 1024 * 1024,
                        max_font_faces: 512,
                        ..Default::default()
                    };
                    let mut probe = ParleyText::with_system_fonts(limits);
                    let mut accepted = Vec::new();
                    for (index, family) in probe.font_family_names().into_iter().enumerate() {
                        if index > 0 && index % 64 == 0 {
                            probe = ParleyText::with_system_fonts(limits);
                        }
                        if fixed_advance(
                            &mut probe,
                            &TextStyle {
                                families: vec![family.clone()],
                                ..style.clone()
                            },
                        )
                        .is_ok()
                        {
                            accepted.push(family);
                        }
                    }
                    *output.lock().unwrap() = accepted;
                });
                catalog
            })
            .lock()
            .unwrap()
            .clone();
        // A user-supplied file need not be registered with the OS.
        if !names.iter().any(|name| name == self.font_family()) {
            names.push(self.font_family().to_owned());
            names.sort();
        }
        names
    }
    pub fn font_family(&self) -> &str {
        &self.style.families[0]
    }
    pub fn font_size(&self) -> f32 {
        self.style.font_size
    }
    pub fn configure(&mut self, family: &str, size: f32) -> Result<(), ApplicationError> {
        let mut style = self.style.clone();
        style.font_size = size.clamp(8.0, 32.0);
        style.families = vec![family.to_owned()];
        for fallback in &self.fallback_families {
            if fallback != family {
                style.families.push(fallback.clone());
            }
        }
        let primary_width = fixed_advance(&mut self.service, &style)?;
        let cjk = cjk_style(&mut self.service, &style, primary_width)?;
        let (width, height, baseline) = grid_metrics(&mut self.service, &style, &cjk)?;
        self.baseline = baseline;
        self.cell_width = width;
        self.cell_height = height;
        self.style = style;
        self.cjk_style = cjk;
        self.cache.clear();
        self.cell_cache.clear();
        Ok(())
    }
    /// All terminal cells (including cursor redraws) share shaping, baseline and
    /// clipping. Column allocation comes from Alacritty, never from glyph width.
    pub fn paint_cell(
        &mut self,
        painter: &mut Painter<'_>,
        text: &str,
        origin: zui_types::Point,
        columns: u8,
        color: Color,
    ) -> Result<(), ApplicationError> {
        if !self.cell_cache.contains_key(text) {
            if self.cell_cache.len() >= 4096 {
                self.cell_cache.clear();
            }
            let style = if columns == 2 && is_cjk(text) {
                &self.cjk_style
            } else {
                &self.style
            };
            let layout = self.service.layout(TextRequest {
                text,
                style,
                width: TextWidth::Unbounded,
            })?;
            self.cell_cache.insert(text.to_owned(), layout);
        }
        let layout = &self.cell_cache[text];
        let width = self.cell_width * f64::from(columns);
        let dx = ((width - layout.size.width) / 2.0).max(0.0);
        let dy = f64::from(self.baseline - layout.first_baseline.unwrap_or(self.baseline));
        painter.with_clip(
            Path::rectangle(Rect::new(origin.x, origin.y, width, self.cell_height)),
            |p| {
                layout.paint_at(p, origin.x + dx, origin.y + dy, color);
            },
        );
        Ok(())
    }
    fn cache_layout(&mut self, text: &str) -> Result<(), ApplicationError> {
        if !self.cache.contains_key(text) {
            if self.cache.len() >= 4096 {
                self.cache.clear();
            }
            let layout = self.service.layout(TextRequest {
                text,
                style: &self.style,
                width: TextWidth::Unbounded,
            })?;
            self.cache.insert(text.to_owned(), layout);
        }
        Ok(())
    }
    pub fn paint(
        &mut self,
        painter: &mut Painter<'_>,
        text: &str,
        x: f64,
        y: f64,
        color: Color,
    ) -> Result<(), ApplicationError> {
        self.cache_layout(text)?;
        self.cache[text].paint_at(painter, x, y, color);
        Ok(())
    }
}
trait PaintAt {
    fn paint_at(&self, painter: &mut Painter<'_>, x: f64, y: f64, color: Color);
}
impl PaintAt for TextLayout {
    fn paint_at(&self, painter: &mut Painter<'_>, x: f64, y: f64, color: Color) {
        painter.with_transform(Affine::translate(x, y), |p| self.paint(p, color));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "writes a local typography comparison image"]
    fn render_typography_comparison() {
        use zui_paint::{Frame, OffscreenRenderer, Scene};
        let mut text = TextPainter::new().unwrap();
        let sample = "中文渲染与终端网格 Alacritty main 012345";
        let mut scene = Scene::new();
        let mut p = scene.painter();
        for row in 0..2 {
            let mut x = 20.0;
            let y = 20.0 + row as f64 * 55.0;
            for c in sample.chars() {
                let wide = !c.is_ascii();
                let width = text.cell_width * if wide { 2.0 } else { 1.0 };
                if row == 1 {
                    text.paint_cell(
                        &mut p,
                        &c.to_string(),
                        zui_types::Point::new(x, y),
                        if wide { 2 } else { 1 },
                        Color::WHITE,
                    )
                    .unwrap();
                } else {
                    let layout = text
                        .service
                        .layout(TextRequest {
                            text: &c.to_string(),
                            style: &text.style,
                            width: TextWidth::Unbounded,
                        })
                        .unwrap();
                    layout.paint_at(
                        &mut p,
                        x + ((width - layout.size.width) / 2.0).max(0.0),
                        y + f64::from(text.baseline - layout.first_baseline.unwrap()),
                        Color::WHITE,
                    );
                }
                x += width;
            }
        }
        let pixels = zui_render_cpu::CpuRenderer::default()
            .render(
                &scene,
                Frame {
                    extent: zui_types::Extent::new(1100, 260),
                    scale: 2.0,
                    background: Color::rgb(20, 24, 34),
                },
            )
            .unwrap();
        let mut ppm = b"P6\n1100 260\n255\n".to_vec();
        for rgba in pixels.pixels().as_chunks::<4>().0 {
            ppm.extend_from_slice(&rgba[..3]);
        }
        std::fs::write(
            std::env::temp_dir().join("zero-term-font-comparison.ppm"),
            ppm,
        )
        .unwrap();
    }
    #[test]
    #[ignore = "requires an installed Nerd Font or ZERO_TERM_SYMBOL_FONT"]
    fn prompt_icons_have_real_glyphs() {
        let mut text = TextPainter::new().unwrap();
        // Powerline branch/separator and Nerd Font folder/home private-use glyphs.
        for value in ["\u{e0a0}", "\u{e0b0}", "\u{f07b}", "\u{f015}", "中文"] {
            let layout = text
                .service
                .layout(TextRequest {
                    text: value,
                    style: &text.style,
                    width: TextWidth::Unbounded,
                })
                .unwrap();
            assert_eq!(
                layout.missing_glyph_count(),
                0,
                "missing glyph for {value:?}"
            );
        }
        let latin = text
            .service
            .layout(TextRequest {
                text: "M",
                style: &text.style,
                width: TextWidth::Unbounded,
            })
            .unwrap();
        assert!((latin.size.width - text.cell_width).abs() < 0.01);
    }

    #[test]
    fn recognizes_prompt_icon_families() {
        for name in [
            "Symbols Nerd Font Mono",
            "JetBrainsMono Nerd Font",
            "MesloLGS Nerd Font Mono",
            "DejaVu Sans Mono for Powerline",
        ] {
            assert!(is_symbol_family(name));
        }
        assert!(!is_symbol_family("Consolas"));
        assert!(!is_symbol_family("Microsoft YaHei"));
    }

    #[test]
    fn grid_rendering_preserves_size_baseline_and_column_allocation() {
        let mut text = TextPainter::new().unwrap();
        for size in [8.0, 14.0, 24.0, 32.0] {
            let family = text.font_family().to_owned();
            text.configure(&family, size).unwrap();
            for (value, columns) in [
                ("M", 1),
                ("i", 1),
                ("中", 2),
                ("文", 2),
                ("，", 2),
                ("。", 2),
                ("e\u{301}", 1),
            ] {
                let mut scene = zui_paint::Scene::new();
                text.paint_cell(
                    &mut scene.painter(),
                    value,
                    zui_types::Point::new(10.0, 20.0),
                    columns,
                    Color::WHITE,
                )
                .unwrap();
                let layout = &text.cell_cache[value];
                assert_eq!(layout.missing_glyph_count(), 0);
                assert!(layout.runs.iter().all(|run| run.font_size
                    == if is_cjk(value) {
                        text.cjk_style.font_size
                    } else {
                        size
                    }));
                if is_cjk(value) {
                    assert!((layout.size.width - 2.0 * text.cell_width).abs() < 0.1);
                }
                let expected = Affine::translate(
                    10.0 + ((f64::from(columns) * text.cell_width - layout.size.width) / 2.0)
                        .max(0.0),
                    20.0 + f64::from(text.baseline - layout.first_baseline.unwrap()),
                );
                assert!(scene.commands().iter().any(|command| matches!(command, zui_paint::Command::Glyphs { transform, .. } if *transform == expected)));
                assert!(text.cell_height >= layout.size.height - 0.01);
            }
        }
    }
    #[test]
    fn initial_and_reconfigured_grid_metrics_match() {
        let mut text = TextPainter::new().unwrap();
        let before = (text.cell_width, text.cell_height, text.baseline);
        let family = text.font_family().to_owned();
        text.configure(&family, text.font_size()).unwrap();
        assert_eq!(before, (text.cell_width, text.cell_height, text.baseline));
        for family in ["Arial", "Helvetica", "Times New Roman"] {
            if text
                .service
                .font_family_names()
                .iter()
                .any(|name| name == family)
            {
                assert!(text.configure(family, 20.0).is_err());
                assert_eq!(before, (text.cell_width, text.cell_height, text.baseline));
            }
        }
        assert!(text.configure("not a font family", 20.0).is_err());
        assert_eq!(before, (text.cell_width, text.cell_height, text.baseline));
    }
}
