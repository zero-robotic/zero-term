use std::{collections::HashMap, path::PathBuf, sync::Arc};
use zui_api::text::{TextAlign, TextLayout, TextRequest, TextService, TextStyle, TextWidth};
use zui_app::ApplicationError;
use zui_paint::Painter;
use zui_text::{ParleyText, TextLimits};
use zui_types::{Affine, Color};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CellStyle {
    pub bold: bool,
    pub italic: bool,
}
impl From<alacritty_terminal::term::cell::Flags> for CellStyle {
    fn from(flags: alacritty_terminal::term::cell::Flags) -> Self {
        use alacritty_terminal::term::cell::Flags;
        Self {
            bold: flags.contains(Flags::BOLD),
            italic: flags.contains(Flags::ITALIC),
        }
    }
}

fn parse_weight(value: &str) -> Result<u16, ApplicationError> {
    value
        .parse::<u16>()
        .ok()
        .filter(|n| (1..=1000).contains(n))
        .ok_or_else(|| "ZERO_TERM_FONT_WEIGHT must be an integer from 1 to 1000".into())
}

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

fn grid_metrics(
    service: &mut ParleyText,
    style: &TextStyle,
) -> Result<(f64, f64, f32), ApplicationError> {
    let width = fixed_advance(service, style)?;
    let mut ascent = 0.0_f32;
    let mut descent = 0.0_f64;
    // Use the same requested size for every script. ZUI supplies line metrics,
    // including leading; column allocation never changes those metrics.
    for sample in ["MgÉgj", "中文，。", "あ한", "e\u{301}"] {
        let layout = service.layout(TextRequest {
            text: sample,
            style,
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
    cache: HashMap<(String, u16, bool), TextLayout>,
    normal_weight: u16,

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
            line_height: 1.2,
            align: TextAlign::Start,
        };
        let (cell_width, cell_height, baseline) = grid_metrics(&mut service, &style)?;
        Ok(Self {
            service,
            style: style.clone(),
            fallback_families: style.families.clone(),
            cache: HashMap::new(),
            normal_weight: 400,
            baseline,
            cell_width,
            cell_height,
        })
    }
    pub fn configure_weight_from_env(&mut self) -> Result<(), ApplicationError> {
        match std::env::var("ZERO_TERM_FONT_WEIGHT") {
            Ok(value) => {
                self.normal_weight = parse_weight(&value)?;
                self.cache.clear();
            }
            Err(std::env::VarError::NotPresent) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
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
        let (width, height, baseline) = grid_metrics(&mut self.service, &style)?;
        self.baseline = baseline;
        self.cell_width = width;
        self.cell_height = height;
        self.style = style;
        self.cache.clear();
        Ok(())
    }
    /// Shape at the configured size and place the cluster at its grid origin.
    /// Alacritty owns column allocation; font advances do not resize the grid.
    /// Preserve bearings and combining-mark offsets, including ink overhang.
    /// The caller clips the terminal viewport (or the cursor recoloring area).
    pub fn paint_cell(
        &mut self,
        painter: &mut Painter<'_>,
        text: &str,
        origin: zui_types::Point,
        color: Color,
    ) -> Result<(), ApplicationError> {
        self.paint_styled_cell(painter, text, origin, color, CellStyle::default())
    }
    pub fn paint_styled_cell(
        &mut self,
        painter: &mut Painter<'_>,
        text: &str,
        origin: zui_types::Point,
        color: Color,
        attributes: CellStyle,
    ) -> Result<(), ApplicationError> {
        let weight = if attributes.bold {
            self.normal_weight.max(700)
        } else {
            self.normal_weight
        };
        let baseline = self.baseline;
        let layout = self.cached_layout(text, weight, attributes.italic)?;
        let dy = f64::from(baseline - layout.first_baseline.unwrap_or(baseline));
        layout.paint_at(painter, origin.x, origin.y + dy, color);
        Ok(())
    }
    fn cached_layout(
        &mut self,
        text: &str,
        weight: u16,
        italic: bool,
    ) -> Result<&TextLayout, ApplicationError> {
        let key = (text.to_owned(), weight, italic);
        if !self.cache.contains_key(&key) {
            if self.cache.len() >= 4096 {
                self.cache.clear();
            }
            let layout = self.service.layout_with_attributes(
                TextRequest {
                    text,
                    style: &self.style,
                    width: TextWidth::Unbounded,
                },
                weight,
                italic,
            )?;
            self.cache.insert(key.clone(), layout);
        }
        Ok(&self.cache[&key])
    }
    pub fn paint(
        &mut self,
        painter: &mut Painter<'_>,
        text: &str,
        x: f64,
        y: f64,
        color: Color,
    ) -> Result<(), ApplicationError> {
        self.cached_layout(text, 400, false)?
            .paint_at(painter, x, y, color);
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
    fn weight_configuration_rejects_invalid_values() {
        for value in ["", "0", "1001", "-1", "NaN", "400.5"] {
            assert!(parse_weight(value).is_err());
        }
        assert_eq!(parse_weight("500").unwrap(), 500);
    }

    #[test]
    fn styled_faces_are_distinct_and_keep_grid_and_cache_identity() {
        let mut text = TextPainter::new().unwrap();
        let before = (text.cell_width, text.cell_height, text.baseline);
        let mut faces = Vec::new();
        for (weight, italic) in [(400, false), (700, false), (400, true), (700, true)] {
            let layout = text.cached_layout("M", weight, italic).unwrap().clone();
            assert_eq!(layout.missing_glyph_count(), 0);
            assert!((layout.size.width - before.0).abs() < 0.01);
            faces.push((
                layout.runs[0].font.clone(),
                layout.runs[0].normalized_coords.clone(),
            ));
            // Exercise fallback fonts and combining marks in every style.
            for value in ["中文", "e\u{301}", "😀"] {
                text.cached_layout(value, weight, italic).unwrap();
            }
        }
        // Default platform fonts have genuine regular and bold faces.
        assert_ne!(
            faces[0], faces[1],
            "bold must select a distinct real face/variation"
        );
        assert_eq!(
            faces[0].0,
            text.cached_layout("M", 400, false).unwrap().runs[0].font
        );
        assert_eq!(before, (text.cell_width, text.cell_height, text.baseline));
        let family = text.font_family().to_owned();
        text.configure(&family, 18.0).unwrap();
        assert!(text.cache.is_empty());
        assert_eq!(
            text.cached_layout("M", 700, true).unwrap().runs[0].font_size,
            18.0
        );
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
    fn grid_preserves_requested_size_and_shaped_cluster_positions() {
        let mut text = TextPainter::new().unwrap();
        for size in [8.0, 14.0, 24.0, 32.0] {
            let family = text.font_family().to_owned();
            text.configure(&family, size).unwrap();
            // Includes narrow punctuation, wide characters and overhanging marks.
            for value in [
                "M",
                "i",
                "中",
                "文",
                "，",
                "。",
                "あ",
                "한",
                "e\u{301}",
                "x\u{302}\u{301}",
                "│",
                "─",
            ] {
                let shaped = text
                    .service
                    .layout(TextRequest {
                        text: value,
                        style: &text.style,
                        width: TextWidth::Unbounded,
                    })
                    .unwrap();
                let mut scene = zui_paint::Scene::new();
                text.paint_cell(
                    &mut scene.painter(),
                    value,
                    zui_types::Point::new(10.0, 20.0),
                    Color::WHITE,
                )
                .unwrap();
                assert_eq!(shaped.missing_glyph_count(), 0, "{value}");
                let commands = scene.commands();
                // No per-cell clipping, scaling, centering or extra glyphs.
                assert_eq!(commands.len(), shaped.runs.len());
                for (command, original) in commands.iter().zip(&shaped.runs) {
                    let zui_paint::Command::Glyphs { run, transform, .. } = command else {
                        panic!("unexpected clipping/drawing command")
                    };
                    assert_eq!(run.font_size, size);
                    assert_eq!(run.glyphs, original.glyphs);
                    assert_eq!(
                        *transform,
                        Affine::translate(
                            10.0,
                            20.0 + f64::from(text.baseline - shaped.first_baseline.unwrap())
                        )
                    );
                }
                assert!(text.cell_height >= shaped.size.height - 0.01);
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
