use std::collections::HashMap;
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use fontdue::{Font, FontSettings};
use tiny_skia::Pixmap;

static FONT_CACHE: OnceLock<Mutex<HashMap<String, Option<Font>>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<String, Option<Font>>> {
    FONT_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn font_key(family: &str, weight: u16, italic: bool) -> String {
    format!("{}:{}:{}", family, weight, italic)
}

fn try_font_from_bytes(bytes: &[u8], collection_index: u32) -> Option<Font> {
    let settings = FontSettings {
        collection_index,
        ..FontSettings::default()
    };
    Font::from_bytes(bytes, settings).ok()
}

fn load_font(family: &str, weight: u16, italic: bool) -> Option<Font> {
    let bold = weight >= 600;

    let style = match (bold, italic) {
        (true, true) => "Bold Italic",
        (true, false) => "Bold",
        (false, true) => "Italic",
        (false, false) => "Regular",
    };

    let pattern = format!("{family}:style={style}");

    let output = Command::new("fc-match")
        .args(["-f", "%{file}\n%{index}", &pattern])
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let result = String::from_utf8(output.stdout).ok()?;
    let mut lines = result.lines();

    let path = lines.next()?.trim();
    if path.is_empty() {
        return None;
    }

    let raw_index = lines
        .next()
        .and_then(|index| index.trim().parse::<u32>().ok())
        .unwrap_or(0);

    // Fontconfig a veces codifica instancias variables en valores altos (p. ej. 0x70000).
    let collection_index = if raw_index >= 0x10000 { 0 } else { raw_index };

    let bytes = std::fs::read(path).ok()?;

    if let Some(font) = try_font_from_bytes(&bytes, collection_index) {
        return Some(font);
    }

    if collection_index != 0 {
        if let Some(font) = try_font_from_bytes(&bytes, 0) {
            eprintln!(
                "[revelation:font] Fallback a índice 0 para {} (reportaba {})",
                path, raw_index
            );
            return Some(font);
        }
    }

    eprintln!(
        "[revelation:font] No se pudo cargar {} (índice {})",
        path, raw_index
    );
    None
}

/// Ejecuta una operación utilizando la fuente solicitada.
fn with_font<R>(family: &str, weight: u16, italic: bool, f: impl FnOnce(&Font) -> R) -> Option<R> {
    let key = font_key(family, weight, italic);

    let mut fonts = cache().lock().ok()?;

    let entry = fonts
        .entry(key)
        .or_insert_with(|| load_font(family, weight, italic));

    entry.as_ref().map(f)
}

/// Altura de línea de la fuente.
fn vertical(font: &Font, size: f32) -> (f32, f32) {
    match font.horizontal_line_metrics(size) {
        Some(metrics) => (metrics.ascent, metrics.ascent - metrics.descent),
        None => (size * 0.8, size * 1.2),
    }
}

/// Mide un texto con sus propiedades tipográficas.
pub fn measure_styled(
    text: &str,
    size: f32,
    family: &str,
    weight: u16,
    italic: bool,
    letter_spacing: f32,
) -> (f32, f32) {
    with_font(family, weight, italic, |font| {
        let chars: Vec<char> = text.chars().collect();

        let mut width: f32 = chars
            .iter()
            .map(|ch| font.metrics(*ch, size).advance_width)
            .sum();

        if chars.len() > 1 {
            width += letter_spacing * (chars.len() - 1) as f32;
        }

        (width, vertical(font, size).1)
    })
    .unwrap_or((0.0, 0.0))
}

/// Dibuja un texto con fuente, peso, cursiva y espaciado personalizados.
#[allow(clippy::too_many_arguments)]
pub fn draw_text_styled(
    pm: &mut Pixmap,
    text: &str,
    size: f32,
    color: [u8; 4],
    x: f32,
    y: f32,
    family: &str,
    weight: u16,
    italic: bool,
    letter_spacing: f32,
) {
    with_font(family, weight, italic, |font| {
        let (ascent, _) = vertical(font, size);
        let baseline = y + ascent;

        let mut pen_x = x;

        for ch in text.chars() {
            let (metrics, coverage) = font.rasterize(ch, size);

            let gx = (pen_x + metrics.xmin as f32).round() as i32;

            let gy = (baseline - metrics.height as f32 - metrics.ymin as f32).round() as i32;

            blend_glyph(pm, &coverage, metrics.width, metrics.height, gx, gy, color);

            pen_x += metrics.advance_width + letter_spacing;
        }
    });
}

/// Compatibilidad con el sistema anterior.
pub fn measure(text: &str, size: f32) -> (f32, f32) {
    measure_styled(text, size, "sans-serif", 400, false, 0.0)
}

/// Compatibilidad con el sistema anterior.
pub fn draw_text(pm: &mut Pixmap, text: &str, size: f32, color: [u8; 4], x: f32, y: f32) {
    draw_text_styled(pm, text, size, color, x, y, "sans-serif", 400, false, 0.0);
}

/// Mezcla un glifo sobre el pixmap RGBA premultiplicado.
fn blend_glyph(
    pm: &mut Pixmap,
    coverage: &[u8],
    gw: usize,
    gh: usize,
    gx: i32,
    gy: i32,
    color: [u8; 4],
) {
    let pw = pm.width() as i32;
    let ph = pm.height() as i32;

    let data = pm.data_mut();

    for row in 0..gh {
        for col in 0..gw {
            let px = gx + col as i32;
            let py = gy + row as i32;

            if px < 0 || py < 0 || px >= pw || py >= ph {
                continue;
            }

            let coverage = coverage[row * gw + col] as u32;

            if coverage == 0 {
                continue;
            }

            let alpha = coverage * color[3] as u32 / 255;
            let inverse = 255 - alpha;

            let index = ((py * pw + px) * 4) as usize;

            for channel in 0..3 {
                let source = color[channel] as u32 * alpha / 255;

                data[index + channel] =
                    (source + data[index + channel] as u32 * inverse / 255) as u8;
            }

            data[index + 3] = (alpha + data[index + 3] as u32 * inverse / 255) as u8;
        }
    }
}