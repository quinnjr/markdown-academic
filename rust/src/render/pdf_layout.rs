//! Page layout and PDF output behind the PDF renderer.
//!
//! The renderer only needs left-aligned paragraphs, vertical space and page
//! breaks in one embedded font, so this module lays those out itself and
//! writes the file with `pdf-writer`.

use crate::error::{RenderError, Result};
use pdf_writer::types::{CidFontType, FontFlags, SystemInfo, UnicodeCmap};
use pdf_writer::{Content, Finish, Name, Pdf, Rect, Ref, Str, TextStr};
use skrifa::charmap::Charmap;
use skrifa::instance::{LocationRef, Size};
use skrifa::metrics::{GlyphMetrics, Metrics};
use skrifa::{FontRef, GlyphId, MetadataProvider, Tag};
use std::collections::{BTreeMap, HashMap};

const FONT_NAME: Name = Name(b"LiberationSerif");
const FONT_RESOURCE: Name = Name(b"F1");
const SYSTEM_INFO: SystemInfo = SystemInfo {
    registry: Str(b"Adobe"),
    ordering: Str(b"Identity"),
    supplement: 0,
};

/// Converts millimeters to points.
fn mm_to_pt(mm: f64) -> f32 {
    (mm * 72.0 / 25.4) as f32
}

/// Page geometry and text size for a document.
pub(super) struct Layout {
    /// Page width in millimeters.
    pub page_width: f64,
    /// Page height in millimeters.
    pub page_height: f64,
    /// Margin on all four sides in millimeters.
    pub margin: f64,
    /// Font size in points.
    pub font_size: u8,
    /// Line height as a multiple of the font's own.
    pub line_spacing: f64,
}

/// A TrueType font, measured in fractions of an em.
struct Font<'a> {
    data: &'a [u8],
    charmap: Charmap<'a>,
    glyph_metrics: GlyphMetrics<'a>,
    metrics: Metrics,
    kerning: HashMap<(u16, u16), i16>,
}

impl<'a> Font<'a> {
    fn new(data: &'a [u8]) -> Result<Self> {
        let font = FontRef::new(data)
            .map_err(|e| RenderError::Template(format!("Could not read font: {}", e)))?;
        let kerning = font
            .table_data(Tag::new(b"kern"))
            .map(|table| parse_kerning(table.as_bytes()))
            .unwrap_or_default();

        Ok(Self {
            data,
            charmap: font.charmap(),
            glyph_metrics: font.glyph_metrics(Size::unscaled(), LocationRef::default()),
            metrics: font.metrics(Size::unscaled(), LocationRef::default()),
            kerning,
        })
    }

    fn em(&self, units: f32) -> f32 {
        units / f32::from(self.metrics.units_per_em)
    }

    /// Height from the lowest descender to the highest ascender.
    fn glyph_height(&self) -> f32 {
        self.em(self.metrics.ascent - self.metrics.descent)
    }

    fn line_height(&self) -> f32 {
        self.glyph_height() + self.em(self.metrics.leading)
    }

    fn advance(&self, glyph: u16) -> f32 {
        let units = self.glyph_metrics.advance_width(GlyphId::from(glyph));
        self.em(units.unwrap_or_default())
    }

    /// The glyph for a character, or glyph 0 ("missing") if the font has none.
    fn glyph(&self, c: char) -> u16 {
        self.charmap
            .map(c)
            .and_then(|glyph| u16::try_from(glyph.to_u32()).ok())
            .unwrap_or(0)
    }

    /// The glyphs of `text`, each with the kerning to insert before it.
    fn shape(&self, text: &str) -> Vec<(u16, f32)> {
        let mut previous = None;
        text.chars()
            .map(|c| {
                let glyph = self.glyph(c);
                let kerning = previous
                    .and_then(|p| self.kerning.get(&(p, glyph)))
                    .map_or(0.0, |units| self.em(f32::from(*units)));
                previous = Some(glyph);
                (glyph, kerning)
            })
            .collect()
    }

    fn text_width(&self, text: &str) -> f32 {
        self.shape(text)
            .into_iter()
            .map(|(glyph, kerning)| self.advance(glyph) + kerning)
            .sum()
    }

    /// Breaks `text` at spaces into lines of words that fit `width`.
    ///
    /// A word keeps its trailing space. A word wider than a whole line is
    /// broken wherever it has to be, so that no text is lost.
    fn wrap<'t>(&self, text: &'t str, width: f32) -> Vec<Vec<&'t str>> {
        let mut lines = Vec::new();
        let mut line = Vec::new();
        let mut used = 0.0;

        for word in text.split_inclusive(' ') {
            let mut word = word;
            let mut word_width = self.text_width(word);
            if used + word_width > width && !line.is_empty() {
                lines.push(std::mem::take(&mut line));
                used = 0.0;
            }
            while word_width > width {
                let (head, tail) = word.split_at(self.fitting_prefix(word, width));
                if tail.is_empty() {
                    break;
                }
                lines.push(vec![head]);
                word = tail;
                word_width = self.text_width(word);
            }
            line.push(word);
            used += word_width;
        }

        // An empty paragraph still takes up a line.
        if !line.is_empty() || lines.is_empty() {
            lines.push(line);
        }
        lines
    }

    /// The length in bytes of the longest prefix of `word` that fits `width`,
    /// but at least one character.
    fn fitting_prefix(&self, word: &str, width: f32) -> usize {
        let mut used = 0.0;
        for (i, ((start, _), (glyph, kerning))) in
            word.char_indices().zip(self.shape(word)).enumerate()
        {
            used += self.advance(glyph) + kerning;
            if used > width && i > 0 {
                return start;
            }
        }
        word.len()
    }
}

/// Reads the pairs of a `kern` table whose first subtable is horizontal and in
/// format 0, the only kind in common use. Any other table gives no kerning.
fn parse_kerning(table: &[u8]) -> HashMap<(u16, u16), i16> {
    const PAIRS_START: usize = 18;
    const PAIR_LEN: usize = 6;

    let read = |at: usize| {
        let bytes = table.get(at..at + 2)?;
        Some(u16::from_be_bytes([bytes[0], bytes[1]]))
    };
    let table_count = read(2).unwrap_or(0);
    let coverage = read(8);
    if table_count == 0 || coverage != Some(1) {
        return HashMap::new();
    }

    let pair_count = usize::from(read(10).unwrap_or(0));
    (0..pair_count)
        .map_while(|i| {
            let at = PAIRS_START + i * PAIR_LEN;
            Some(((read(at)?, read(at + 2)?), read(at + 4)? as i16))
        })
        .collect()
}

/// A PDF document that is filled from top to bottom.
pub(super) struct PdfDocument<'a> {
    font: Font<'a>,
    font_size: f32,
    page_width: f32,
    page_height: f32,
    margin: f32,
    line_height: f32,
    glyph_height: f32,
    /// Distance from the top margin to the next line.
    y: f32,
    page: Content,
    finished_pages: Vec<Vec<u8>>,
    /// Every glyph in use, with a character it stands for.
    glyphs: BTreeMap<u16, char>,
}

impl<'a> PdfDocument<'a> {
    pub(super) fn new(font_data: &'a [u8], layout: &Layout) -> Result<Self> {
        let font = Font::new(font_data)?;
        let font_size = f32::from(layout.font_size);
        let document = Self {
            font_size,
            page_width: mm_to_pt(layout.page_width),
            page_height: mm_to_pt(layout.page_height),
            margin: mm_to_pt(layout.margin),
            line_height: font.line_height() * font_size * layout.line_spacing as f32,
            glyph_height: font.glyph_height() * font_size,
            y: 0.0,
            page: Content::new(),
            finished_pages: Vec::new(),
            glyphs: BTreeMap::new(),
            font,
        };

        if document.text_width() <= 0.0 || document.text_height() < document.glyph_height {
            return Err(RenderError::Template(
                "The page margins leave no room for a line of text".to_string(),
            )
            .into());
        }
        Ok(document)
    }

    fn text_width(&self) -> f32 {
        self.page_width - 2.0 * self.margin
    }

    fn text_height(&self) -> f32 {
        self.page_height - 2.0 * self.margin
    }

    /// Adds a left-aligned paragraph.
    pub(super) fn paragraph(&mut self, text: impl AsRef<str>) {
        let lines = self
            .font
            .wrap(text.as_ref(), self.text_width() / self.font_size);
        for line in lines {
            if self.y + self.glyph_height > self.text_height() {
                self.page_break();
            }
            self.draw_line(&line);
            self.y += self.line_height;
        }
    }

    /// Adds vertical space, measured in lines. Space that does not fit on the
    /// page is dropped.
    pub(super) fn space(&mut self, lines: f32) {
        if self.y >= self.text_height() {
            self.page_break();
        }
        self.y += self.line_height * lines;
    }

    /// Continues on a new page.
    pub(super) fn page_break(&mut self) {
        let page = std::mem::replace(&mut self.page, Content::new());
        self.finished_pages.push(page.finish().to_vec());
        self.y = 0.0;
    }

    fn draw_line(&mut self, words: &[&str]) {
        let baseline = self.page_height - self.margin - self.y - self.glyph_height;

        self.page.begin_text();
        self.page.set_font(FONT_RESOURCE, self.font_size);
        self.page.next_line(self.margin, baseline);
        for word in words {
            let mut positioned = self.page.show_positioned();
            let mut items = positioned.items();
            let mut run = Vec::new();
            for (c, (glyph, kerning)) in word.chars().zip(self.font.shape(word)) {
                if kerning != 0.0 {
                    items.show(Str(&run));
                    run.clear();
                    // In thousandths of an em, and positive moves left.
                    items.adjust(-kerning * 1000.0);
                }
                run.extend(glyph.to_be_bytes());
                self.glyphs.entry(glyph).or_insert(c);
            }
            items.show(Str(&run));
        }
        self.page.end_text();
    }

    /// Writes the document and returns the bytes of the file.
    pub(super) fn finish(mut self, title: &str) -> Vec<u8> {
        self.page_break();

        let mut next_ref = Ref::new(1);
        let catalog_ref = next_ref.bump();
        let page_tree_ref = next_ref.bump();
        let info_ref = next_ref.bump();
        let font_ref = next_ref.bump();
        let page_refs: Vec<(Ref, Ref)> = self
            .finished_pages
            .iter()
            .map(|_| (next_ref.bump(), next_ref.bump()))
            .collect();

        let mut pdf = Pdf::new();
        pdf.catalog(catalog_ref).pages(page_tree_ref);
        pdf.document_info(info_ref).title(TextStr(title));
        pdf.pages(page_tree_ref)
            .kids(page_refs.iter().map(|(page_ref, _)| *page_ref))
            .count(page_refs.len() as i32);

        for (content, (page_ref, content_ref)) in self.finished_pages.iter().zip(&page_refs) {
            let mut page = pdf.page(*page_ref);
            page.parent(page_tree_ref);
            page.media_box(Rect::new(0.0, 0.0, self.page_width, self.page_height));
            page.contents(*content_ref);
            page.resources().fonts().pair(FONT_RESOURCE, font_ref);
            page.finish();
            pdf.stream(*content_ref, content);
        }

        self.write_font(&mut pdf, font_ref, next_ref);
        pdf.finish()
    }

    /// Embeds the font, addressed by glyph index, with a map back to text so
    /// that the document can be searched and copied from.
    fn write_font(&self, pdf: &mut Pdf, font_ref: Ref, mut next_ref: Ref) {
        let cid_font_ref = next_ref.bump();
        let descriptor_ref = next_ref.bump();
        let file_ref = next_ref.bump();
        let unicode_ref = next_ref.bump();
        let per_mille = |units: f32| self.font.em(units) * 1000.0;
        let metrics = &self.font.metrics;

        pdf.type0_font(font_ref)
            .base_font(FONT_NAME)
            .encoding_predefined(Name(b"Identity-H"))
            .descendant_font(cid_font_ref)
            .to_unicode(unicode_ref);

        let mut cid_font = pdf.cid_font(cid_font_ref);
        cid_font
            .subtype(CidFontType::Type2)
            .base_font(FONT_NAME)
            .system_info(SYSTEM_INFO)
            .font_descriptor(descriptor_ref)
            .cid_to_gid_map_predefined(Name(b"Identity"));
        let mut widths = cid_font.widths();
        for glyph in self.glyphs.keys() {
            widths.consecutive(*glyph, [self.font.advance(*glyph) * 1000.0]);
        }
        widths.finish();
        cid_font.finish();

        let bounds = metrics.bounds.unwrap_or_default();
        pdf.font_descriptor(descriptor_ref)
            .name(FONT_NAME)
            .flags(FontFlags::SERIF | FontFlags::NON_SYMBOLIC)
            .bbox(Rect::new(
                per_mille(bounds.x_min),
                per_mille(bounds.y_min),
                per_mille(bounds.x_max),
                per_mille(bounds.y_max),
            ))
            .italic_angle(metrics.italic_angle)
            .ascent(per_mille(metrics.ascent))
            .descent(per_mille(metrics.descent))
            .cap_height(per_mille(metrics.cap_height.unwrap_or(metrics.ascent)))
            .stem_v(80.0)
            .font_file2(file_ref);

        pdf.stream(file_ref, self.font.data)
            .pair(Name(b"Length1"), self.font.data.len() as i32);

        let mut unicode = UnicodeCmap::new(Name(b"Custom"), SYSTEM_INFO);
        for (glyph, c) in &self.glyphs {
            unicode.pair(*glyph, *c);
        }
        pdf.cmap(unicode_ref, &unicode.finish());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `kern` table with the given coverage and pairs.
    fn kern_table(coverage: u16, pairs: &[(u16, u16, i16)]) -> Vec<u8> {
        let header = [0, 1, 0, 0, coverage, pairs.len() as u16, 0, 0, 0];
        let mut table: Vec<u8> = header.iter().flat_map(|v| v.to_be_bytes()).collect();
        for (left, right, value) in pairs {
            table.extend(left.to_be_bytes());
            table.extend(right.to_be_bytes());
            table.extend(value.to_be_bytes());
        }
        table
    }

    #[test]
    fn test_parse_kerning_reads_signed_pairs() {
        let kerning = parse_kerning(&kern_table(1, &[(3, 4, -152), (5, 6, 20)]));
        assert_eq!(kerning.len(), 2);
        assert_eq!(kerning.get(&(3, 4)), Some(&-152));
        assert_eq!(kerning.get(&(5, 6)), Some(&20));
        assert_eq!(kerning.get(&(4, 3)), None);
    }

    #[test]
    fn test_parse_kerning_ignores_other_tables() {
        // Vertical kerning, and a table that ends too early.
        assert!(parse_kerning(&kern_table(0, &[(3, 4, -152)])).is_empty());
        assert!(parse_kerning(&[0, 0, 0, 1]).is_empty());

        let mut truncated = kern_table(1, &[(3, 4, -152), (5, 6, 20)]);
        truncated.pop();
        assert_eq!(parse_kerning(&truncated).len(), 1);
    }

    #[test]
    fn test_invalid_font_is_an_error() {
        let layout = Layout {
            page_width: 210.0,
            page_height: 297.0,
            margin: 25.0,
            font_size: 11,
            line_spacing: 1.5,
        };
        assert!(PdfDocument::new(b"not a font", &layout).is_err());
    }
}
