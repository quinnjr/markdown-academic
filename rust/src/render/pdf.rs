//! PDF renderer for markdown-academic documents.
//!
//! This module provides PDF generation capabilities using the `pdf-writer` crate.
//! Enable with the `pdf` feature flag.

#![cfg(feature = "pdf")]

use crate::ast::{Block, CitationStyle, EnvironmentKind, FootnoteKind, Inline, ResolvedDocument};
use crate::error::{RenderError, Result};
use crate::render::pdf_layout::{Layout, PdfDocument};
use std::path::Path;

/// Where Linux distributions install the Liberation fonts.
const FONT_PATHS: [&str; 3] = [
    "/usr/share/fonts/liberation/LiberationSerif-Regular.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSerif-Regular.ttf",
    "/usr/share/fonts/TTF/LiberationSerif-Regular.ttf",
];

/// Configuration for PDF rendering.
#[derive(Debug, Clone)]
pub struct PdfConfig {
    /// Document title (appears in PDF metadata and optionally as title page).
    pub title: Option<String>,
    /// Document author(s).
    pub authors: Vec<String>,
    /// Paper size: "letter" or "a4".
    pub paper_size: PaperSize,
    /// Font size in points for body text.
    pub font_size: u8,
    /// Line height multiplier.
    pub line_height: f64,
    /// Page margins in millimeters.
    pub margins: PageMargins,
    /// Whether to include a title page.
    pub title_page: bool,
    /// Whether to include page numbers.
    pub page_numbers: bool,
    /// Whether to include table of contents.
    pub include_toc: bool,
}

impl Default for PdfConfig {
    fn default() -> Self {
        Self {
            title: None,
            authors: Vec::new(),
            paper_size: PaperSize::Letter,
            font_size: 11,
            line_height: 1.5,
            margins: PageMargins::default(),
            title_page: false,
            page_numbers: true,
            include_toc: true,
        }
    }
}

/// Paper size options.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PaperSize {
    #[default]
    Letter,
    A4,
}

impl PaperSize {
    fn dimensions(&self) -> (f64, f64) {
        match self {
            PaperSize::Letter => (215.9, 279.4), // 8.5" x 11" in mm
            PaperSize::A4 => (210.0, 297.0),
        }
    }
}

/// Page margins in millimeters.
#[derive(Debug, Clone, Copy)]
pub struct PageMargins {
    pub top: f64,
    pub bottom: f64,
    pub left: f64,
    pub right: f64,
}

impl Default for PageMargins {
    fn default() -> Self {
        Self {
            top: 25.4, // 1 inch
            bottom: 25.4,
            left: 25.4,
            right: 25.4,
        }
    }
}

/// Render a resolved document to PDF bytes.
pub fn render_pdf(doc: &ResolvedDocument, config: &PdfConfig) -> Result<Vec<u8>> {
    let renderer = PdfRenderer::new(doc, config)?;
    renderer.render()
}

/// Render a resolved document to a PDF file.
pub fn render_pdf_to_file(
    doc: &ResolvedDocument,
    config: &PdfConfig,
    path: impl AsRef<Path>,
) -> Result<()> {
    let bytes = render_pdf(doc, config)?;
    std::fs::write(path, bytes).map_err(|e| RenderError::Template(e.to_string()))?;
    Ok(())
}

fn load_font() -> Result<Vec<u8>> {
    FONT_PATHS
        .iter()
        .find_map(|path| std::fs::read(path).ok())
        .ok_or_else(|| {
            RenderError::Template(
                "Could not load fonts. Please install Liberation fonts.".to_string(),
            )
            .into()
        })
}

struct PdfRenderer<'a> {
    doc: &'a ResolvedDocument,
    config: &'a PdfConfig,
    footnotes: Vec<(u32, String)>,
    footnote_counter: u32,
}

impl<'a> PdfRenderer<'a> {
    fn new(doc: &'a ResolvedDocument, config: &'a PdfConfig) -> Result<Self> {
        Ok(Self {
            doc,
            config,
            footnotes: Vec::new(),
            footnote_counter: 0,
        })
    }

    fn render(mut self) -> Result<Vec<u8>> {
        let font_data = load_font()?;
        let (page_width, page_height) = self.config.paper_size.dimensions();
        let mut pdf = PdfDocument::new(
            &font_data,
            &Layout {
                page_width,
                page_height,
                // The top margin applies to all sides, in whole millimeters.
                margin: self.config.margins.top.trunc(),
                font_size: self.config.font_size,
                line_spacing: self.config.line_height,
            },
        )?;

        // Title page
        if self.config.title_page {
            self.render_title_page(&mut pdf)?;
        }

        // Table of contents
        if self.config.include_toc && self.has_toc_placeholder() {
            self.render_toc(&mut pdf)?;
        }

        // Main content
        for block in &self.doc.document.blocks {
            self.render_block(&mut pdf, block)?;
        }

        // Footnotes section
        if !self.footnotes.is_empty() {
            self.render_footnotes_section(&mut pdf)?;
        }

        // Bibliography
        if !self.doc.citations.is_empty() {
            self.render_bibliography(&mut pdf)?;
        }

        Ok(pdf.finish(self.config.title.as_deref().unwrap_or_default()))
    }

    fn has_toc_placeholder(&self) -> bool {
        self.doc
            .document
            .blocks
            .iter()
            .any(|b| matches!(b, Block::TableOfContents))
    }

    fn render_title_page(&self, pdf: &mut PdfDocument<'_>) -> Result<()> {
        let title = self
            .config
            .title
            .clone()
            .or_else(|| self.doc.document.metadata.title.clone())
            .unwrap_or_else(|| "Untitled Document".to_string());

        pdf.space(3.0);
        pdf.paragraph(title);
        pdf.space(1.0);

        let authors = if !self.config.authors.is_empty() {
            self.config.authors.clone()
        } else {
            self.doc.document.metadata.authors.clone()
        };

        if !authors.is_empty() {
            pdf.paragraph(authors.join(", "));
        }

        if let Some(ref date) = self.doc.document.metadata.date {
            pdf.space(0.5);
            pdf.paragraph(date);
        }

        pdf.page_break();
        Ok(())
    }

    fn render_toc(&mut self, pdf: &mut PdfDocument<'_>) -> Result<()> {
        pdf.paragraph("Table of Contents");
        pdf.space(0.5);

        for block in &self.doc.document.blocks.clone() {
            if let Block::Heading {
                level,
                content,
                label,
            } = block
            {
                let text = self.inlines_to_string(content);
                let prefix = if let Some(lbl) = label {
                    if let Some(num) = self.doc.section_numbers.get(lbl) {
                        format!("{}  ", num)
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                };

                let indent = "  ".repeat((*level as usize).saturating_sub(1));
                pdf.paragraph(format!("{}{}{}", indent, prefix, text));
            }
        }

        pdf.space(1.0);
        Ok(())
    }

    fn render_block(&mut self, pdf: &mut PdfDocument<'_>, block: &Block) -> Result<()> {
        match block {
            Block::Paragraph(inlines) => {
                let text = self.inlines_to_string(inlines);
                pdf.paragraph(text);
                pdf.space(0.3);
            }
            Block::Heading {
                level,
                content,
                label,
            } => {
                pdf.space(0.5);

                let text = self.inlines_to_string(content);
                let mut full_text = String::new();

                if let Some(lbl) = label {
                    if let Some(num) = self.doc.section_numbers.get(lbl) {
                        full_text.push_str(&format!("{} ", num));
                    }
                }
                full_text.push_str(&text);

                // Add heading markers based on level
                let marker = match level {
                    1 => "# ",
                    2 => "## ",
                    3 => "### ",
                    _ => "",
                };

                pdf.paragraph(format!("{}{}", marker, full_text));
                pdf.space(0.3);
            }
            Block::CodeBlock { content, .. } => {
                pdf.space(0.2);
                for line in content.lines() {
                    pdf.paragraph(format!("  {}", line));
                }
                pdf.space(0.3);
            }
            Block::BlockQuote(blocks) => {
                pdf.space(0.2);
                for inner in blocks {
                    if let Block::Paragraph(inlines) = inner {
                        let text = self.inlines_to_string(inlines);
                        pdf.paragraph(format!("  > {}", text));
                    } else {
                        self.render_block(pdf, inner)?;
                    }
                }
                pdf.space(0.3);
            }
            Block::List {
                ordered,
                start,
                items,
            } => {
                pdf.space(0.2);
                let start_num = start.unwrap_or(1);

                for (i, item) in items.iter().enumerate() {
                    let marker = if *ordered {
                        format!("{}. ", start_num + i as u32)
                    } else {
                        "* ".to_string()
                    };

                    let marker = if let Some(checked) = item.checked {
                        if checked {
                            "[x] ".to_string()
                        } else {
                            "[ ] ".to_string()
                        }
                    } else {
                        marker
                    };

                    for (j, inner_block) in item.content.iter().enumerate() {
                        if j == 0 {
                            if let Block::Paragraph(inlines) = inner_block {
                                let text = self.inlines_to_string(inlines);
                                pdf.paragraph(format!("  {}{}", marker, text));
                            }
                        } else if let Block::Paragraph(inlines) = inner_block {
                            let text = self.inlines_to_string(inlines);
                            pdf.paragraph(format!("    {}", text));
                        }
                    }
                }
                pdf.space(0.3);
            }
            Block::ThematicBreak => {
                pdf.space(0.3);
                pdf.paragraph("---");
                pdf.space(0.3);
            }
            Block::DisplayMath { content, label } => {
                pdf.space(0.3);

                let mut display_text = content.clone();
                if let Some(lbl) = label {
                    if let Some(num) = self.doc.env_numbers.get(lbl) {
                        display_text.push_str(&format!("  ({})", num));
                    }
                }

                pdf.paragraph(display_text);
                pdf.space(0.3);
            }
            Block::Environment {
                kind,
                label,
                content,
                caption,
            } => {
                self.render_environment(pdf, kind, label.as_deref(), content, caption.as_deref())?;
            }
            Block::TableOfContents => {
                // Already rendered at the beginning
            }
            Block::Table {
                headers,
                rows,
                label,
                caption,
                ..
            } => {
                self.render_table(pdf, headers, rows, label.as_deref(), caption.as_deref())?;
            }
            Block::RawHtml(_) => {
                // Skip raw HTML in PDF
            }
            Block::DescriptionList(items) => {
                pdf.space(0.2);
                for item in items {
                    let term = self.inlines_to_string(&item.term);
                    pdf.paragraph(format!("{}:", term));
                    for inner_block in &item.description {
                        if let Block::Paragraph(inlines) = inner_block {
                            let text = self.inlines_to_string(inlines);
                            pdf.paragraph(format!("    {}", text));
                        }
                    }
                }
                pdf.space(0.3);
            }
            Block::PageBreak => {
                pdf.page_break();
            }
            Block::Abstract(blocks) => {
                pdf.paragraph("Abstract");
                pdf.space(0.3);
                for inner_block in blocks {
                    self.render_block(pdf, inner_block)?;
                }
                pdf.space(0.5);
            }
            Block::AppendixMarker => {
                pdf.page_break();
                pdf.paragraph("Appendices");
                pdf.space(0.5);
            }
        }

        Ok(())
    }

    fn render_environment(
        &mut self,
        pdf: &mut PdfDocument<'_>,
        kind: &EnvironmentKind,
        label: Option<&str>,
        content: &[Block],
        caption: Option<&[Inline]>,
    ) -> Result<()> {
        pdf.space(0.3);

        // Environment header
        let header = if kind.is_numbered() {
            if let Some(lbl) = label {
                if let Some(num) = self.doc.env_numbers.get(lbl) {
                    format!("{} {}.", kind.display_name(), num)
                } else {
                    format!("{}.", kind.display_name())
                }
            } else {
                format!("{}.", kind.display_name())
            }
        } else if matches!(kind, EnvironmentKind::Proof) {
            "Proof.".to_string()
        } else {
            String::new()
        };

        if !header.is_empty() {
            pdf.paragraph(header);
        }

        for inner_block in content {
            self.render_block(pdf, inner_block)?;
        }

        if let Some(cap) = caption {
            let cap_text = self.inlines_to_string(cap);
            let mut caption_line = String::new();

            if let Some(lbl) = label {
                if let Some(num) = self.doc.env_numbers.get(lbl) {
                    caption_line.push_str(&format!("{} {}: ", kind.display_name(), num));
                }
            }
            caption_line.push_str(&cap_text);
            pdf.paragraph(caption_line);
        }

        if matches!(kind, EnvironmentKind::Proof) {
            pdf.paragraph("QED");
        }

        pdf.space(0.3);
        Ok(())
    }

    fn render_table(
        &mut self,
        pdf: &mut PdfDocument<'_>,
        headers: &[Vec<Inline>],
        rows: &[Vec<Vec<Inline>>],
        label: Option<&str>,
        caption: Option<&[Inline]>,
    ) -> Result<()> {
        pdf.space(0.3);

        if let Some(cap) = caption {
            let cap_text = self.inlines_to_string(cap);
            let mut caption_line = String::new();

            if let Some(lbl) = label {
                if let Some(num) = self.doc.env_numbers.get(lbl) {
                    caption_line.push_str(&format!("Table {}: ", num));
                }
            }
            caption_line.push_str(&cap_text);
            pdf.paragraph(caption_line);
            pdf.space(0.2);
        }

        // Header row
        let header_text: Vec<String> = headers.iter().map(|h| self.inlines_to_string(h)).collect();
        pdf.paragraph(header_text.join(" | "));
        pdf.paragraph("-".repeat(60));

        // Data rows
        for row in rows {
            let row_text: Vec<String> = row.iter().map(|c| self.inlines_to_string(c)).collect();
            pdf.paragraph(row_text.join(" | "));
        }

        pdf.space(0.3);
        Ok(())
    }

    fn render_footnotes_section(&mut self, pdf: &mut PdfDocument<'_>) -> Result<()> {
        if self.footnotes.is_empty() {
            return Ok(());
        }

        pdf.space(1.0);
        pdf.paragraph("-".repeat(30));
        pdf.space(0.2);

        let footnotes = std::mem::take(&mut self.footnotes);
        for (num, content) in footnotes {
            pdf.paragraph(format!("[{}] {}", num, content));
        }

        Ok(())
    }

    fn render_bibliography(&self, pdf: &mut PdfDocument<'_>) -> Result<()> {
        use crate::resolve::citations::get_citation_order;

        let order = get_citation_order(&self.doc.document);
        if order.is_empty() {
            return Ok(());
        }

        pdf.space(1.0);
        pdf.paragraph("References");
        pdf.space(0.3);

        for (i, key) in order.iter().enumerate() {
            if let Some(entry) = self.doc.citations.get(key) {
                let mut parts = Vec::new();

                if !entry.authors.is_empty() {
                    parts.push(entry.authors.join(", "));
                }
                if let Some(ref year) = entry.year {
                    parts.push(format!("({})", year));
                }
                if let Some(ref entry_title) = entry.title {
                    parts.push(format!("\"{}\"", entry_title));
                }
                if let Some(ref journal) = entry.journal {
                    parts.push(journal.clone());
                }
                if let Some(ref booktitle) = entry.booktitle {
                    parts.push(format!("In {}", booktitle));
                }

                let entry_text = parts.join(". ");
                pdf.paragraph(format!("[{}] {}", i + 1, entry_text));
            }
        }

        Ok(())
    }

    fn inlines_to_string(&mut self, inlines: &[Inline]) -> String {
        let mut result = String::new();
        for inline in inlines {
            match inline {
                Inline::Text(t) => result.push_str(t),
                Inline::Emphasis(inner)
                | Inline::Strong(inner)
                | Inline::Strikethrough(inner)
                | Inline::SmallCaps(inner) => {
                    result.push_str(&self.inlines_to_string(inner));
                }
                Inline::Subscript(inner) => {
                    result.push('_');
                    result.push_str(&self.inlines_to_string(inner));
                }
                Inline::Superscript(inner) => {
                    result.push('^');
                    result.push_str(&self.inlines_to_string(inner));
                }
                Inline::Code(c) => {
                    result.push('`');
                    result.push_str(c);
                    result.push('`');
                }
                Inline::Link { content, .. } => {
                    result.push_str(&self.inlines_to_string(content));
                }
                Inline::Image { alt, .. } => {
                    result.push_str(&format!("[Image: {}]", alt));
                }
                Inline::InlineMath(m) => {
                    result.push('$');
                    result.push_str(m);
                    result.push('$');
                }
                Inline::Citation(cite) => match cite.style {
                    CitationStyle::Parenthetical => {
                        let keys: Vec<String> = cite
                            .keys
                            .iter()
                            .map(|k| {
                                if let Some(entry) = self.doc.citations.get(k) {
                                    self.format_short_citation(entry)
                                } else {
                                    k.clone()
                                }
                            })
                            .collect();

                        let mut cite_text = format!("[{}]", keys.join("; "));
                        if let Some(ref loc) = cite.locator {
                            cite_text = format!("[{}, {}]", keys.join("; "), loc);
                        }
                        result.push_str(&cite_text);
                    }
                    CitationStyle::Textual => {
                        for (i, key) in cite.keys.iter().enumerate() {
                            if i > 0 {
                                result.push_str(", ");
                            }
                            if let Some(entry) = self.doc.citations.get(key) {
                                let (author, year) = self.format_author_year(entry);
                                result.push_str(&format!("{} ({})", author, year));
                            } else {
                                result.push_str(key);
                            }
                        }
                    }
                    CitationStyle::AuthorOnly => {
                        for (i, key) in cite.keys.iter().enumerate() {
                            if i > 0 {
                                result.push_str(", ");
                            }
                            if let Some(entry) = self.doc.citations.get(key) {
                                let (author, _) = self.format_author_year(entry);
                                result.push_str(&author);
                            } else {
                                result.push_str(key);
                            }
                        }
                    }
                    CitationStyle::YearOnly => {
                        result.push('(');
                        for (i, key) in cite.keys.iter().enumerate() {
                            if i > 0 {
                                result.push_str(", ");
                            }
                            if let Some(entry) = self.doc.citations.get(key) {
                                let (_, year) = self.format_author_year(entry);
                                result.push_str(&year);
                            } else {
                                result.push_str(key);
                            }
                        }
                        result.push(')');
                    }
                },
                Inline::Reference { label, resolved } => {
                    let fallback = format!("??{}", label);
                    let text = resolved.as_deref().unwrap_or(&fallback);
                    result.push_str(text);
                }
                Inline::Footnote(kind) => {
                    self.footnote_counter += 1;
                    let num = self.footnote_counter;
                    result.push_str(&format!("[{}]", num));

                    if let FootnoteKind::Inline(content) = kind {
                        let footnote_text = self.inlines_to_string(content);
                        self.footnotes.push((num, footnote_text));
                    }
                }
                Inline::SoftBreak | Inline::HardBreak => result.push(' '),
                Inline::RawHtml(_) => {}
            }
        }
        result
    }

    fn format_short_citation(&self, entry: &crate::ast::BibEntry) -> String {
        let author = entry
            .authors
            .first()
            .map(|a| {
                if let Some(comma) = a.find(',') {
                    &a[..comma]
                } else if let Some(space) = a.rfind(' ') {
                    &a[space + 1..]
                } else {
                    a.as_str()
                }
            })
            .unwrap_or("Unknown");

        let year = entry.year.as_deref().unwrap_or("n.d.");

        if entry.authors.len() > 2 {
            format!("{} et al., {}", author, year)
        } else {
            format!("{}, {}", author, year)
        }
    }

    fn format_author_year(&self, entry: &crate::ast::BibEntry) -> (String, String) {
        let author = if entry.authors.len() > 2 {
            let first = entry
                .authors
                .first()
                .map(|a| {
                    if let Some(comma) = a.find(',') {
                        &a[..comma]
                    } else if let Some(space) = a.rfind(' ') {
                        &a[space + 1..]
                    } else {
                        a.as_str()
                    }
                })
                .unwrap_or("Unknown");
            format!("{} et al.", first)
        } else if entry.authors.len() == 2 {
            let first = entry
                .authors
                .first()
                .map(|a| {
                    if let Some(comma) = a.find(',') {
                        &a[..comma]
                    } else if let Some(space) = a.rfind(' ') {
                        &a[space + 1..]
                    } else {
                        a.as_str()
                    }
                })
                .unwrap_or("Unknown");
            let second = entry
                .authors
                .get(1)
                .map(|a| {
                    if let Some(comma) = a.find(',') {
                        &a[..comma]
                    } else if let Some(space) = a.rfind(' ') {
                        &a[space + 1..]
                    } else {
                        a.as_str()
                    }
                })
                .unwrap_or("Unknown");
            format!("{} & {}", first, second)
        } else {
            entry
                .authors
                .first()
                .map(|a| {
                    if let Some(comma) = a.find(',') {
                        a[..comma].to_string()
                    } else if let Some(space) = a.rfind(' ') {
                        a[space + 1..].to_string()
                    } else {
                        a.to_string()
                    }
                })
                .unwrap_or_else(|| "Unknown".to_string())
        };

        let year = entry.year.as_deref().unwrap_or("n.d.").to_string();

        (author, year)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pdf_config_default() {
        let config = PdfConfig::default();
        assert_eq!(config.font_size, 11);
        assert_eq!(config.paper_size, PaperSize::Letter);
    }

    #[test]
    fn test_paper_size_dimensions() {
        assert_eq!(PaperSize::Letter.dimensions(), (215.9, 279.4));
        assert_eq!(PaperSize::A4.dimensions(), (210.0, 297.0));
    }

    /// Renders `source`, or returns `None` on a machine without the font.
    fn render(source: &str, config: &PdfConfig) -> Option<Vec<u8>> {
        if load_font().is_err() {
            eprintln!("skipped: the Liberation fonts are not installed");
            return None;
        }
        Some(crate::render_to_pdf(source, None, Some(config)).unwrap())
    }

    fn page_count(pdf: &[u8]) -> usize {
        String::from_utf8_lossy(pdf)
            .lines()
            .filter(|line| line.trim() == "/Type /Page")
            .count()
    }

    #[test]
    fn test_render_short_document_on_one_page() {
        let config = PdfConfig {
            title: Some("A title".to_string()),
            ..Default::default()
        };
        let Some(pdf) = render("# Hello\n\nSome *text*.", &config) else {
            return;
        };
        assert!(pdf.starts_with(b"%PDF-"));
        assert_eq!(page_count(&pdf), 1);
        assert!(String::from_utf8_lossy(&pdf).contains("(A title)"));
    }

    #[test]
    fn test_render_continues_on_new_pages() {
        let title_page = PdfConfig {
            title_page: true,
            ..Default::default()
        };
        let Some(pdf) = render("One paragraph.", &title_page) else {
            return;
        };
        assert_eq!(page_count(&pdf), 2);

        // 60 one-line paragraphs of 1.3 lines each, about 25 to a page.
        let long = "A paragraph.\n\n".repeat(60);
        let pdf = render(&long, &PdfConfig::default()).unwrap();
        assert_eq!(page_count(&pdf), 3);
    }

    #[test]
    fn test_render_keeps_words_wider_than_a_line() {
        let word = "x".repeat(500);
        let Some(pdf) = render(&word, &PdfConfig::default()) else {
            return;
        };
        // Each line is one string of two-byte glyphs. Nothing may be dropped.
        let narrow = render("x", &PdfConfig::default()).unwrap();
        assert!(pdf.len() >= narrow.len() + 2 * 499);
    }

    #[test]
    fn test_render_rejects_margins_that_leave_no_room() {
        let config = PdfConfig {
            margins: PageMargins {
                top: 150.0,
                ..Default::default()
            },
            ..Default::default()
        };
        if load_font().is_ok() {
            assert!(crate::render_to_pdf("Text", None, Some(&config)).is_err());
        }
    }
}
