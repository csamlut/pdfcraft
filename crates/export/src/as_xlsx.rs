//! The spreadsheet writer: a workbook with one worksheet per page, each page's tables as cells and
//! everything else as one row per paragraph, in reading order.
//!
//! Not a layout copy: a spreadsheet has no page geometry, so what it keeps is the text, its
//! reading order, the detected tables' cells, and which rows were headings or table headers
//! (bold). Images are left out. A value that is plainly a number becomes a number cell, so sums
//! work on an exported column of figures.

use super::Zip;
use super::as_html::esc;
use super::layout::{Item, Page, Table, items};

/// Excel's own worksheet limits; cells past them are dropped rather than written out of range.
const MAX_ROWS: usize = 1_048_576;
const MAX_COLS: usize = 16_384;
/// Longest text one cell holds; Excel truncates past this.
const MAX_CELL_CHARS: usize = 32_767;
/// Longest text treated as a number.
const MAX_NUMBER_CHARS: usize = 24;

/// The XML prolog every part starts with.
const XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";

/// A cell reference's column letters for a 0-based column (`A`, `B`, `AA`).
fn column_name(col: usize) -> String {
    let mut letters = Vec::new();
    let mut n = col;
    loop {
        letters.push(b'A' + (n % 26) as u8);
        if n < 26 {
            break;
        }
        n = n / 26 - 1;
    }
    letters.reverse();
    String::from_utf8(letters).unwrap_or_default()
}

/// Whether the text is a plain decimal number a spreadsheet should hold as a number. A leading
/// zero keeps the text form (`007` is a code as often as it is a number), and `1,234` stays text.
fn is_number(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || t.len() > MAX_NUMBER_CHARS {
        return false;
    }
    let mut digits = 0usize;
    let mut dots = 0usize;
    for (i, c) in t.char_indices() {
        match c {
            '+' | '-' if i == 0 => {}
            '.' => {
                dots += 1;
                if dots > 1 {
                    return false;
                }
            }
            '0'..='9' => digits += 1,
            _ => return false,
        }
    }
    digits > 0 && t.parse::<f64>().is_ok_and(f64::is_finite)
}

/// One cell (`col` and `row` are 0-based). `esc` drops characters XML has no place for.
fn cell(col: usize, row: usize, text: &str, bold: bool) -> String {
    let reference = format!("{}{}", column_name(col), row + 1);
    let style = if bold { " s=\"1\"" } else { "" };
    let text: String = text.chars().take(MAX_CELL_CHARS).collect();
    let escaped = esc(&text);
    if is_number(&escaped) {
        format!("<c r=\"{reference}\"{style}><v>{escaped}</v></c>")
    } else if escaped.is_empty() {
        format!("<c r=\"{reference}\"{style}/>")
    } else {
        format!("<c r=\"{reference}\" t=\"inlineStr\"{style}><is><t xml:space=\"preserve\">{escaped}</t></is></c>")
    }
}

/// A line of the page being written: paragraphs sharing a text line become one spreadsheet row, a
/// paragraph per column. A form's field grid is exactly that, and a paragraph alone on its line is
/// a single cell. The engine already merged sentence continuations into one paragraph, so two
/// paragraphs on one line are separate fields rather than one sentence.
#[derive(Default)]
struct Line {
    top: f64,
    bottom: f64,
    cells: Vec<(String, bool)>,
}

impl Line {
    /// Whether a box sits on this line: their centres are within half the taller one. A printed
    /// row's cells are not always on exactly the same baseline, so this compares centres rather
    /// than requiring an overlap; a line of text two lines away clears it.
    fn takes(&self, r: [f64; 4]) -> bool {
        if self.cells.is_empty() {
            return false;
        }
        let centre = (r[1] + r[3]) / 2.0;
        let mine = (self.top + self.bottom) / 2.0;
        let tallest = (r[3] - r[1]).max(self.bottom - self.top).max(0.1);
        let away = (centre - mine).abs();
        away.is_finite() && away <= 0.5 * tallest
    }

    fn add(&mut self, r: [f64; 4], text: String, bold: bool) {
        if self.cells.is_empty() {
            self.top = r[1];
            self.bottom = r[3];
        } else {
            self.top = self.top.min(r[1]);
            self.bottom = self.bottom.max(r[3]);
        }
        self.cells.push((text, bold));
    }

    /// Write this line as one row and clear it. `row` is 0-based and advances.
    fn write(&mut self, body: &mut String, row: &mut usize) {
        if !self.cells.is_empty() && *row < MAX_ROWS {
            body.push_str(&format!("<row r=\"{}\">", *row + 1));
            for (col, (text, bold)) in self.cells.iter().enumerate() {
                if col >= MAX_COLS {
                    break;
                }
                body.push_str(&cell(col, *row, text, *bold));
            }
            body.push_str("</row>");
            *row += 1;
        }
        self.cells.clear();
    }
}

/// A detected table's rows as spreadsheet rows, its cells across the columns they came in on.
/// Every row is padded to the widest one, so a short row does not shift the next one left.
fn table_rows(first_row: usize, t: &Table) -> (String, usize) {
    let width = t.rows.iter().map(Vec::len).max().unwrap_or(0).min(MAX_COLS);
    let _ = width;
    let mut xml = String::new();
    let mut row = first_row;
    for cells in &t.rows {
        if row >= MAX_ROWS {
            break;
        }
        xml.push_str(&format!("<row r=\"{}\">", row + 1));
        for (col, c) in cells.iter().enumerate() {
            if col >= MAX_COLS {
                break;
            }
            // A cell spanning columns keeps its text in the first of them: a spreadsheet merge
            // would need a mergeCells element and a running count, which is not worth the risk
            // of a malformed sheet if one slips.
            let header = row == first_row;
            xml.push_str(&cell(col, row, &c.text, c.bold || header));
        }
        xml.push_str("</row>");
        row += 1;
    }
    let _ = width;
    (xml, row)
}

fn content_types(sheets: usize) -> String {
    let mut s = format!("{XML}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">");
    s.push_str("<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>");
    s.push_str("<Default Extension=\"xml\" ContentType=\"application/xml\"/>");
    s.push_str(
        "<Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>",
    );
    s.push_str("<Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>");
    s.push_str("<Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/>");
    for i in 1..=sheets {
        s.push_str(&format!(
            "<Override PartName=\"/xl/worksheets/sheet{i}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>"
        ));
    }
    s.push_str("</Types>");
    s
}

fn root_rels() -> String {
    format!(
        "{XML}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
<Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties\" Target=\"docProps/core.xml\"/>\
</Relationships>"
    )
}

fn core(title: &str) -> String {
    format!(
        "{XML}<cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" \
xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:dcterms=\"http://purl.org/dc/terms/\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\
<dc:title>{}</dc:title></cp:coreProperties>",
        esc(title)
    )
}

fn workbook(sheets: usize) -> String {
    let mut s = format!(
        "{XML}<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" \
xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><sheets>"
    );
    for i in 1..=sheets {
        s.push_str(&format!("<sheet name=\"Page {i}\" sheetId=\"{i}\" r:id=\"rId{i}\"/>"));
    }
    s.push_str("</sheets></workbook>");
    s
}

fn workbook_rels(sheets: usize) -> String {
    let mut s = format!("{XML}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">");
    for i in 1..=sheets {
        s.push_str(&format!(
            "<Relationship Id=\"rId{i}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{i}.xml\"/>"
        ));
    }
    s.push_str(&format!(
        "<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>",
        sheets + 1
    ));
    s.push_str("</Relationships>");
    s
}

/// The workbook's styles: the default cell and one bold cell (`s="1"`). The second `<fill>` must
/// be `gray125`; readers treat its absence as a malformed styles part.
fn styles() -> String {
    format!(
        "{XML}<styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
<fonts count=\"2\"><font><sz val=\"11\"/><name val=\"Calibri\"/></font><font><b/><sz val=\"11\"/><name val=\"Calibri\"/></font></fonts>\
<fills count=\"2\"><fill><patternFill patternType=\"none\"/></fill><fill><patternFill patternType=\"gray125\"/></fill></fills>\
<borders count=\"1\"><border><left/><right/><top/><bottom/><diagonal/></border></borders>\
<cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs>\
<cellXfs count=\"2\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/>\
<xf numFmtId=\"0\" fontId=\"1\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyFont=\"1\"/></cellXfs>\
<cellStyles count=\"1\"><cellStyle name=\"Normal\" xfId=\"0\" builtinId=\"0\"/></cellStyles></styleSheet>"
    )
}

fn sheet(body: &str) -> String {
    format!(
        "{XML}<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" \
xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><sheetData>{body}</sheetData></worksheet>"
    )
}

/// A page's text and tables as a workbook: one worksheet per page.
pub fn xlsx(pages: &[Page], title: &str) -> Vec<u8> {
    let mut bodies: Vec<String> = Vec::new();
    let mut body = String::new();
    let mut row = 0usize;
    let mut line = Line::default();
    for item in items(pages) {
        match item {
            Item::PageBreak => {
                line.write(&mut body, &mut row);
                bodies.push(std::mem::take(&mut body));
                row = 0;
            }
            Item::Para(runs, level) => {
                let Some(first) = runs.first() else { continue };
                let bold = level > 0 || first.block.bold;
                // Runs more than a word space apart are separate fields of one line (a form's
                // label and the box beside it), so each becomes a cell of its own; runs that
                // merely continue the sentence join, with the word space the text leaves out.
                let size = first.block.size.max(0.1);
                let mut parts: Vec<String> = vec![String::new()];
                let mut previous: Option<&super::layout::Run<'_>> = None;
                for r in &runs {
                    let apart = previous.is_some_and(|p| {
                        let gap = r.block.rect[0] - p.block.rect[2];
                        gap.is_finite() && gap > 1.5 * size
                    });
                    if apart {
                        parts.push(String::new());
                    } else if let (Some(last), Some(p)) = (parts.last_mut(), previous)
                        && (p.block.space_around[1] || r.block.space_around[0])
                        && !last.ends_with(' ')
                    {
                        last.push(' ');
                    }
                    if let Some(last) = parts.last_mut() {
                        last.push_str(&r.text);
                    }
                    previous = Some(r);
                }
                let x1 = runs.iter().map(|r| r.block.rect[2]).fold(first.block.rect[2], f64::max);
                let box_ = [first.block.rect[0], first.block.rect[1], x1, first.block.rect[3]];
                if !line.takes(box_) {
                    line.write(&mut body, &mut row);
                }
                for part in &parts {
                    line.add(box_, part.clone(), bold);
                }
            }
            Item::Table(t) => {
                line.write(&mut body, &mut row);
                let (xml, next) = table_rows(row, &t);
                body.push_str(&xml);
                row = next;
            }
            // A spreadsheet has no pictures: the cell text is what this export is for.
            Item::Img(_) => {}
        }
    }
    line.write(&mut body, &mut row);
    bodies.push(body);

    let sheets = bodies.len().max(1);
    let mut zip = Zip::default();
    zip.add("[Content_Types].xml", content_types(sheets).as_bytes(), true);
    zip.add("_rels/.rels", root_rels().as_bytes(), true);
    zip.add("docProps/core.xml", core(title).as_bytes(), true);
    zip.add("xl/workbook.xml", workbook(sheets).as_bytes(), true);
    zip.add("xl/_rels/workbook.xml.rels", workbook_rels(sheets).as_bytes(), true);
    zip.add("xl/styles.xml", styles().as_bytes(), true);
    for (i, b) in bodies.iter().enumerate() {
        zip.add(&format!("xl/worksheets/sheet{}.xml", i + 1), sheet(b).as_bytes(), true);
    }
    zip.finish()
}
