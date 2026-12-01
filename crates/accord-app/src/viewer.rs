//! The in-app document viewer: PDFs rasterised with `hayro` (pure Rust, the same on every
//! platform), Markdown rendered as rich text, and text / code files with syntax colours.

/// What the viewer can show for a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocKind {
    Pdf,
    Markdown,
    /// Plain text or source code; `lang` picks the highlighting.
    Text { lang: Option<String> },
}

/// The largest text file shown inline.
pub const MAX_TEXT: usize = 512 * 1024;
/// Pages rendered at most.
pub const MAX_PAGES: usize = 50;

/// Which viewer (if any) suits a file, by its name and MIME type.
pub fn kind_for(name: &str, mime: Option<&str>) -> Option<DocKind> {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    let lang = |l: &str| Some(DocKind::Text { lang: Some(l.to_owned()) });
    match ext.as_str() {
        "pdf" => return Some(DocKind::Pdf),
        "md" | "markdown" => return Some(DocKind::Markdown),
        "txt" | "log" | "csv" | "tsv" | "ini" | "conf" | "cfg" | "env" => return Some(DocKind::Text { lang: None }),
        "rs" => return lang("rust"),
        "py" => return lang("python"),
        "js" | "mjs" | "cjs" => return lang("javascript"),
        "ts" | "tsx" => return lang("typescript"),
        "json" => return lang("json"),
        "toml" => return lang("toml"),
        "yaml" | "yml" => return lang("yaml"),
        "sh" | "bash" | "zsh" => return lang("bash"),
        "c" | "h" => return lang("c"),
        "cpp" | "cc" | "hpp" | "cxx" => return lang("cpp"),
        "java" => return lang("java"),
        "kt" | "kts" => return lang("kotlin"),
        "go" => return lang("go"),
        "html" | "htm" | "xml" | "svg" => return lang("html"),
        "css" => return lang("css"),
        "sql" => return lang("sql"),
        _ => {}
    }
    match mime {
        Some("application/pdf") => Some(DocKind::Pdf),
        Some("text/markdown") => Some(DocKind::Markdown),
        Some("application/json") => lang("json"),
        Some(m) if m.starts_with("text/") => Some(DocKind::Text { lang: None }),
        _ => None,
    }
}

/// UTF-8 text of a file, if it is text and not too large.
pub fn text_of(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > MAX_TEXT {
        return Err("This file is too large to preview".into());
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| "This file isn't text".into())
}

/// One rendered page, as BGRA (what GPUI's `RenderImage` takes).
pub struct Page {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Render up to [`MAX_PAGES`] pages of a PDF at `scale` (1.0 = 72 dpi).
pub fn render_pdf(bytes: Vec<u8>, scale: f32) -> Result<Vec<Page>, String> {
    use hayro::{
        hayro_interpret::InterpreterSettings, hayro_syntax::Pdf, vello_cpu::color::palette::css::WHITE,
        PixmapSettings, RenderCache, RenderSettings,
    };
    let pdf = Pdf::new(bytes).map_err(|e| format!("Couldn't read this PDF ({e:?})"))?;
    let cache = RenderCache::new();
    let interpreter = InterpreterSettings::default();
    let render = RenderSettings::default();
    let pixmap = PixmapSettings { x_scale: scale, y_scale: scale, bg_color: WHITE };
    let mut out = Vec::new();
    for page in pdf.pages().iter().take(MAX_PAGES) {
        let pm = hayro::render(page, &cache, &interpreter, &render, &pixmap);
        let (w, h) = (u32::from(pm.width()), u32::from(pm.height()));
        // Opaque (white background), so premultiplied RGBA is plain RGBA: swap to BGRA.
        let mut bgra = pm.data_as_u8_slice().to_vec();
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        out.push(Page { width: w, height: h, bgra });
    }
    if out.is_empty() {
        return Err("This PDF has no pages".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-page PDF with a black square (built by hand, with a correct xref table).
    fn tiny_pdf() -> Vec<u8> {
        let content = "0 0 0 rg 10 10 50 50 re f";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).bytes());
        }
        let xref = pdf.len();
        pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
        for off in offsets {
            pdf.extend(format!("{off:010} 00000 n \n").bytes());
        }
        pdf.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).bytes());
        pdf
    }

    #[test]
    fn renders_pdf_pages() {
        let pages = render_pdf(tiny_pdf(), 1.0).unwrap();
        assert_eq!(pages.len(), 1);
        let p = &pages[0];
        assert_eq!((p.width, p.height), (100, 100));
        let dark = p.bgra.chunks(4).filter(|px| px[0] < 50 && px[1] < 50 && px[2] < 50).count();
        assert!(dark > 2000, "the square is drawn: {dark}");
        assert!(render_pdf(b"not a pdf".to_vec(), 1.0).is_err());
    }

    #[test]
    fn kinds() {
        assert_eq!(kind_for("a.PDF", None), Some(DocKind::Pdf));
        assert_eq!(kind_for("notes.md", None), Some(DocKind::Markdown));
        assert_eq!(kind_for("main.rs", None), Some(DocKind::Text { lang: Some("rust".into()) }));
        assert_eq!(kind_for("data", Some("application/json")), Some(DocKind::Text { lang: Some("json".into()) }));
        assert_eq!(kind_for("photo.jpg", Some("image/jpeg")), None);
        assert!(text_of(&[0xff, 0xfe]).is_err());
        assert_eq!(text_of(b"hi").unwrap(), "hi");
    }
}
