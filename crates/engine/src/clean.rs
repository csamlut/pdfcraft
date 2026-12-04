//! Clean copy: a separate output with markup and the recovered workpaper markers stripped, and the
//! document's own content, links and form fields kept.
//!
//! The policy is deliberately narrow and written down, because "clean" hides choices:
//!
//! * **Removed**: every annotation that is markup, stamps included (and with a stamp, its pop-up and
//!   replies), every attachment, `PDFlyerStatus` and `/C` and `/F` on outline items.
//! * **Kept**: page content, text, the outline's titles and destinations, `/Link` and `/Widget`
//!   annotations, and `/Keywords` (standard metadata, not a marker).
//!
//! Links and widgets are the documented exception to "annotations gone": a link is an annotation
//! (`/Subtype /Link`) and so is a form field (`/Widget`), so removing *all* annotations and claiming
//! links survive would otherwise be self-contradictory.

use std::sync::Arc;

use pdfcraft_cos::{Document, ObjRef};

/// What a clean copy removed and kept. Counts are by kind, never one total.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CleanReport {
    pub annotations_removed: usize,
    pub stamps_removed: usize,
    pub links_kept: usize,
    pub widgets_kept: usize,
    pub other_annotations_kept: usize,
    pub outline_nodes: usize,
    pub outline_roots: usize,
    pub markers_cleared: usize,
    pub colours_cleared: usize,
    pub flags_cleared: usize,
    pub attachments_removed: usize,
    /// Distinct embedded files the name tree held (deduplicated by file object: one file can be
    /// listed more than once).
    pub embedded_files_removed: usize,
    /// `/AF` references that pointed at those files. Kept apart from the files themselves, because
    /// one file referenced twice is one file and two references.
    pub embedded_file_references_removed: usize,
    pub bytes_before: usize,
    pub bytes_after: usize,
}

/// Errors a clean copy can hit.
#[derive(Debug)]
pub enum CleanError {
    Cos(pdfcraft_cos::CosError),
    Annot(pdfcraft_annot::AnnotError),
    Outline(pdfcraft_organize::OrganizeError),
    Bookmarks(pdfcraft_organize::OutlineError),
    Read(crate::EditError),
}

impl std::fmt::Display for CleanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CleanError::Cos(e) => write!(f, "clean copy: {e}"),
            CleanError::Annot(e) => write!(f, "clean copy: {e}"),
            CleanError::Outline(e) => write!(f, "clean copy: {e}"),
            CleanError::Bookmarks(e) => write!(f, "clean copy: {e}"),
            CleanError::Read(e) => write!(f, "clean copy: {e}"),
        }
    }
}

impl std::error::Error for CleanError {}
impl From<pdfcraft_organize::OutlineError> for CleanError {
    fn from(e: pdfcraft_organize::OutlineError) -> Self {
        CleanError::Bookmarks(e)
    }
}
impl From<crate::EditError> for CleanError {
    fn from(e: crate::EditError) -> Self {
        CleanError::Read(e)
    }
}
impl From<pdfcraft_cos::CosError> for CleanError {
    fn from(e: pdfcraft_cos::CosError) -> Self {
        CleanError::Cos(e)
    }
}
impl From<pdfcraft_annot::AnnotError> for CleanError {
    fn from(e: pdfcraft_annot::AnnotError) -> Self {
        CleanError::Annot(e)
    }
}
impl From<pdfcraft_organize::OrganizeError> for CleanError {
    fn from(e: pdfcraft_organize::OrganizeError) -> Self {
        CleanError::Outline(e)
    }
}

/// Strip `doc` in place, counting what went and what stayed.
pub fn clean(doc: &mut Document) -> Result<CleanReport, CleanError> {
    let mut report = CleanReport::default();
    let pages = pdfcraft_organize::page_count(doc)?;
    let live = |doc: &Document| -> usize {
        (0..pages).map(|p| pdfcraft_annot::strip::annotation_count(doc, p).unwrap_or(0)).sum()
    };
    let before = live(doc);
    let strip = pdfcraft_annot::strip_annotations(doc, &pdfcraft_annot::CLEAN_COPY_KEPT)?;
    // `removed` counts what is gone, not only what was deleted outright: a stamp takes its pop-up
    // and its replies with it, and a report that said "1" while three disappeared would be useless.
    report.annotations_removed = before.saturating_sub(live(doc));
    report.stamps_removed = strip.stamps_removed;
    report.links_kept = strip.links_kept;
    report.widgets_kept = strip.widgets_kept;
    report.other_annotations_kept = strip.other_kept;

    let cleared = pdfcraft_organize::clear_outline_marks(doc)?;
    report.outline_nodes = cleared.nodes;
    report.outline_roots = cleared.roots;
    report.markers_cleared = cleared.markers;
    report.colours_cleared = cleared.colours;
    report.flags_cleared = cleared.flags;

    let (files, references) = remove_attachments(doc)?;
    report.embedded_files_removed = files;
    report.embedded_file_references_removed = references;
    report.attachments_removed = files + references;
    Ok(report)
}

/// Remove the document's attachments: the `/EmbeddedFiles` name tree *and* every `/AF`
/// associated-files reference that would otherwise keep the same file objects reachable.
///
/// Both the `/Names` dictionary and the tree under it may be direct (an inline dictionary) or
/// indirect, and the tree itself may be nested, so every level is handled both ways. Returns how
/// many embedded files the tree held.
/// The file objects a name tree lists, in `/Names` order (odd slots carry the value), recursing
/// through `/Kids` and deduplicating by object.
fn collect_files(doc: &Document, node: &pdfcraft_cos::Object, out: &mut Vec<ObjRef>, seen: &mut Vec<ObjRef>, depth: usize) {
    const MAX_DEPTH: usize = 32;
    if depth > MAX_DEPTH {
        return;
    }
    if let Some(r) = node.as_ref() {
        if seen.contains(&r) {
            return;
        }
        seen.push(r);
    }
    let resolved = doc.resolve(node);
    let Some(d) = resolved.as_dict() else { return };
    if let Some(names) = d.get(b"Names").cloned() {
        let arr = doc.resolve(&names).as_array().cloned().unwrap_or_default();
        let mut i = 1;
        while i < arr.len() {
            if let Some(r) = arr[i].as_ref() {
                out.push(r);
            }
            i += 2;
        }
    }
    if let Some(kids) = d.get(b"Kids").cloned() {
        for kid in doc.resolve(&kids).as_array().cloned().unwrap_or_default() {
            collect_files(doc, &kid, out, seen, depth + 1);
        }
    }
}

/// `(distinct files, /AF references)` removed.
fn remove_attachments(doc: &mut Document) -> Result<(usize, usize), CleanError> {
    const MAX_DEPTH: usize = 32;

    /// Recurse a name tree node given as a *value* (a reference or an inline dictionary).
    fn count(doc: &Document, node: &pdfcraft_cos::Object, seen: &mut Vec<ObjRef>, depth: usize) -> usize {
        if depth > MAX_DEPTH {
            return 0;
        }
        if let Some(r) = node.as_ref() {
            if seen.contains(&r) {
                return 0;
            }
            seen.push(r);
        }
        let resolved = doc.resolve(node);
        let Some(d) = resolved.as_dict() else { return 0 };
        let mut out = d
            .get(b"Names")
            .cloned()
            .map(|n| doc.resolve(&n).as_array().map_or(0, |a| a.len() / 2))
            .unwrap_or(0);
        if let Some(kids) = d.get(b"Kids").cloned() {
            for kid in doc.resolve(&kids).as_array().cloned().unwrap_or_default() {
                out += count(doc, &kid, seen, depth + 1);
            }
        }
        out
    }

    let mut removed = 0usize;
    let mut files: Vec<ObjRef> = Vec::new();
    let Some(catalog) = doc.root() else { return Ok((0, 0)) };

    // The /Names dictionary: inline or through a reference.
    let names_value = doc.get(catalog).as_dict().and_then(|d| d.get(b"Names")).cloned();
    if let Some(names_value) = names_value {
        let resolved = doc.resolve(&names_value);
        if let Some(d) = resolved.as_dict() {
            if let Some(tree) = d.get(b"EmbeddedFiles").cloned() {
                let mut seen = Vec::new();
                removed = count(doc, &tree, &mut seen, 0);
                // Distinct files: the same file object may be listed more than once.
                let mut pairs = Vec::new();
                collect_files(doc, &tree, &mut pairs, &mut Vec::new(), 0);
                for pair in pairs {
                    if !files.contains(&pair) {
                        files.push(pair);
                    }
                }
                match names_value.as_ref() {
                    Some(r) => {
                        doc.update_dict(r, |d| {
                            d.remove(b"EmbeddedFiles");
                        })?;
                    }
                    None => {
                        // An inline /Names dictionary has to be written back into the catalog.
                        let mut d = d.clone();
                        d.remove(b"EmbeddedFiles");
                        doc.update_dict(catalog, |c| {
                            c.set(b"Names".to_vec(), pdfcraft_cos::Object::Dict(d));
                        })?;
                    }
                }
            }
        }
    }

    // /AF: on the catalog and on every page. Left alone, it keeps the file objects reachable and a
    // viewer can still list the "removed" attachment.
    let mut af = 0usize;
    if let Some(d) = doc.get(catalog).as_dict() {
        if d.contains(b"AF") {
            af += 1;
        }
    }
    doc.update_dict(catalog, |d| {
        d.remove(b"AF");
    })?;
    for page in 0..pdfcraft_organize::page_count(doc)? {
        let p = pdfcraft_annot::page_object(doc, page)?;
        let has = doc.get(p).as_dict().is_some_and(|d| d.contains(b"AF"));
        if has {
            af += 1;
            doc.update_dict(p, |d| {
                d.remove(b"AF");
            })?;
        }
    }
    Ok((files.len(), af))
}

/// A reference entry of the document catalog.
fn catalog_entry(doc: &Document, key: &[u8]) -> Option<ObjRef> {
    let root = doc.root()?;
    doc.get(root).as_dict()?.reference(key)
}

/// Open `bytes` (named `name`) and return a clean copy of it as bytes, leaving the input untouched.
pub fn clean_copy(name: &str, bytes: &Arc<Vec<u8>>) -> Result<(Vec<u8>, CleanReport), CleanError> {
    let mut doc = crate::sources::open_source(name, bytes).map_err(CleanError::from)?;
    let mut report = clean(&mut doc)?;
    report.bytes_before = bytes.len();
    let out = pdfcraft_cos::write_full(&doc, &pdfcraft_cos::SaveOptions::default())?;
    report.bytes_after = out.len();
    Ok((out, report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfcraft_cos::Object;

    /// A wholly synthetic document with the awkward shapes on purpose: a sentinel AcroForm field,
    /// a stamp with its reply *before* it and its pop-up *after* it in `/Annots` (so a
    /// delete-by-reverse-index has to cope), a nested `/EmbeddedFiles` name tree, a `/AF` reference,
    /// a marked bookmark (marker + `/C` + `/F`), a link, and a rotated page. Invented names
    /// throughout; no client form is involved.
    fn fixture() -> Arc<Vec<u8>> {
        let mut o: Vec<(u32, &str)> = Vec::new();
        o.push((1, "<< /Type /Catalog /Pages 2 0 R /Outlines 10 0 R /Names 20 0 R /AcroForm 30 0 R /AF [23 0 R] >>"));
        o.push((2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>"));
        o.push((3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 5 0 R /Annots [7 0 R 6 0 R 8 0 R] >>"));
        o.push((4, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Rotate 90 /Annots [9 0 R 31 0 R] >>"));
        o.push((5, "<< /Length 44 >>\nstream\nBT /F1 12 Tf 20 200 Td (SENTINEL-PAGE-TEXT) Tj ET\nendstream"));
        o.push((6, "<< /Type /Annot /Subtype /Stamp /Rect [10 20 90 60] /Subj (Status:Reviewed) /P 3 0 R /Popup 8 0 R /AP << /N 15 0 R >> >>"));
        o.push((7, "<< /Type /Annot /Subtype /Text /Rect [12 62 30 80] /Contents (SENTINEL-REPLY) /IRT 6 0 R /P 3 0 R >>"));
        o.push((8, "<< /Type /Annot /Subtype /Popup /Rect [92 20 220 80] /Parent 6 0 R /Open true >>"));
        o.push((9, "<< /Type /Annot /Subtype /Link /Rect [20 20 120 40] /Border [0 0 0] /A << /S /URI /URI (https://example.invalid/sentinel) >> >>"));
        o.push((10, "<< /Type /Outlines /First 11 0 R /Count 2 >>"));
        o.push((11, "<< /Title (SENTINEL-CHAPTER) /Parent 10 0 R /Dest [3 0 R /Fit] /First 12 0 R /PDFlyerStatus true /C [0 0 1] /F 2 >>"));
        o.push((12, "<< /Title (SENTINEL-SECTION) /Parent 11 0 R /Dest [4 0 R /Fit] /PDFlyerStatus true /C [1 0 0] >>"));
        o.push((15, "<< /Type /XObject /Subtype /Form /BBox [0 0 80 40] /Length 34 >>\nstream\n0 0 1 rg 0 0 80 40 re f\nendstream"));
        o.push((20, "<< /EmbeddedFiles 21 0 R >>"));
        o.push((21, "<< /Kids [22 0 R] >>"));
        o.push((22, "<< /Names [(sentinel-attachment.txt) 23 0 R] >>"));
        o.push((23, "<< /Type /Filespec /F (sentinel-attachment.txt) /EF << /F 24 0 R >> >>"));
        o.push((24, "<< /Type /EmbeddedFile /Length 12 >>\nstream\nSENTINEL-ATT\nendstream"));
        o.push((30, "<< /Fields [31 0 R] /DA (/Helv 0 Tf 0 g) >>"));
        o.push((31, "<< /Type /Annot /Subtype /Widget /FT /Tx /T (SentinelField) /V (SENTINEL-VALUE-7731) /Rect [20 60 200 80] /P 4 0 R >>"));
        o.push((45, "<< /Keywords (Sentinel, keys) /Title (Sentinel document) >>"));

        let mut body = Vec::new();
        let mut offsets = Vec::new();
        body.extend_from_slice(b"%PDF-1.7\n");
        for (n, text) in &o {
            offsets.push((*n, body.len()));
            body.extend_from_slice(format!("{n} 0 obj\n{text}\nendobj\n").as_bytes());
        }
        let xref = body.len();
        // A real xref: one subsection per run of consecutive object numbers, plus the free head.
        body.extend_from_slice(b"xref\n0 1\n0000000000 65535 f \n");
        let nums: Vec<u32> = o.iter().map(|(n, _)| *n).collect();
        let mut i = 0;
        while i < o.len() {
            let mut j = i;
            while j + 1 < o.len() && nums[j + 1] == nums[j] + 1 {
                j += 1;
            }
            body.extend_from_slice(format!("{} {}\n", nums[i], nums[j] - nums[i] + 1).as_bytes());
            for k in i..=j {
                body.extend_from_slice(format!("{:010} 00000 n \n", offsets[k].1).as_bytes());
            }
            i = j + 1;
        }
        body.extend_from_slice(format!("trailer\n<< /Size 50 /Root 1 0 R /Info 45 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
        Arc::new(body)
    }

    fn open() -> Document {
        crate::sources::open_source("sentinel.pdf", &fixture()).expect("opens")
    }

    /// Apply one edit the way the session does.
    fn apply(doc: &mut Document, edit: &crate::Edit) {
        let mut cx = crate::edit::EditCtx::new(None, 0);
        crate::edit::run_edit(doc, edit, &mut cx).expect("edit applies");
    }

    /// `/Annots` offsets are 0-based at this layer, as the layer's other functions take them.
    fn annots(doc: &mut Document, page: usize) -> Vec<Vec<u8>> {
        let count = pdfcraft_annot::strip::annotation_count(doc, page).unwrap();
        (0..count)
            .map(|i| pdfcraft_annot::annotation_subtype(doc, page, i).unwrap().unwrap_or_default())
            .collect()
    }

    #[test]
    fn a_stamp_is_written_with_an_appearance_and_its_subject_and_survives_a_save() {
        let mut doc = open();
        // Page 2 is rotated 90°: a stamp placed there must still come out as a real `/Stamp`
        // annotation with an appearance stream, whatever the rotation does to the numbers.
        let shape = pdfcraft_annot::Shape::Stamp {
            rect: [40.0, 40.0, 120.0, 90.0],
            stamp: pdfcraft_annot::StampKind::Approved,
            by: None,
        };
        let style = pdfcraft_annot::Style::default_for(&shape);
        apply(
            &mut doc,
            &crate::Edit::AddAnnotation(pdfcraft_annot::NewAnnotation {
                page: 1,
                shape,
                style,
                contents: "SENTINEL-STAMP".into(),
                author: "Samlut".into(),
            }),
        );
        let index = annots(&mut doc, 1).len() - 1;
        apply(
            &mut doc,
            &crate::Edit::SetAnnotationInfo { page: 1, index, author: None, subject: Some("Status:Reviewed".into()), icon: None },
        );

        assert_eq!(pdfcraft_annot::annotation_subtype(&mut doc, 1, index).unwrap().as_deref(), Some(&b"Stamp"[..]));
        assert!(pdfcraft_annot::annotation_has_appearance(&mut doc, 1, index).unwrap(), "a stamp needs its /AP /N");
        assert_eq!(pdfcraft_annot::annotation_subject(&mut doc, 1, index).unwrap().as_deref(), Some("Status:Reviewed"));
        let rect = pdfcraft_annot::annotation_rect(&mut doc, 1, index).unwrap().expect("a rect is written");
        assert!(rect[0] < rect[2] && rect[1] < rect[3], "the written rect is normalised: {rect:?}");

        // Round trip: save, reopen, look again.
        let bytes = Arc::new(pdfcraft_cos::write_full(&doc, &Default::default()).unwrap());
        let mut back = crate::sources::open_source("sentinel.pdf", &bytes).expect("reopens");
        let subtypes = annots(&mut back, 1);
        let at = subtypes.iter().position(|s| s == b"Stamp").expect("the stamp is in the saved file");
        assert!(pdfcraft_annot::annotation_has_appearance(&mut back, 1, at).unwrap());
        assert_eq!(pdfcraft_annot::annotation_subject(&mut back, 1, at).unwrap().as_deref(), Some("Status:Reviewed"));
    }

    #[test]
    fn clean_removes_markup_and_markers_and_keeps_what_it_promises() {
        let mut doc = open();
        assert_eq!(annots(&mut doc, 0), vec![b"Text".to_vec(), b"Stamp".to_vec(), b"Popup".to_vec()]);
        assert_eq!(annots(&mut doc, 1), vec![b"Link".to_vec(), b"Widget".to_vec()]);

        let report = clean(&mut doc).expect("cleans");

        // Removed: the stamp, and with it its reply and its pop-up (they cascade, and the count is
        // of what is gone, not only of what was deleted outright).
        assert_eq!(report.annotations_removed, 3, "stamp, its reply and its pop-up");
        assert_eq!(report.stamps_removed, 1);
        assert_eq!(annots(&mut doc, 0), Vec::<Vec<u8>>::new(), "page 1 keeps nothing, pop-up included");
        // Kept: the link and the form field, the documented exception.
        assert_eq!(annots(&mut doc, 1), vec![b"Link".to_vec(), b"Widget".to_vec()]);
        assert_eq!((report.links_kept, report.widgets_kept), (1, 1));
        // Markers cleared, with roots counted apart from descendants.
        assert_eq!((report.outline_nodes, report.outline_roots), (2, 1));
        assert_eq!((report.markers_cleared, report.colours_cleared, report.flags_cleared), (2, 2, 1));
        // Attachments: the nested name tree is walked, and the /AF reference that would otherwise
        // keep the same file reachable goes with it. Files and references are counted apart.
        assert_eq!((report.embedded_files_removed, report.embedded_file_references_removed), (1, 1));
        assert_eq!(report.attachments_removed, 2);

        // Content, the outline's own titles and destinations, /Keywords, the field value and the
        // /AF reference all stay.
        let catalog = doc.root().unwrap();
        let pages = doc.get(catalog).as_dict().and_then(|d| d.reference(b"Pages")).unwrap();
        let kids = doc.get(pages).as_dict().and_then(|d| d.get(b"Kids")).cloned().unwrap();
        let first = doc.resolve(&kids).as_array().and_then(|a| a.first().cloned()).and_then(|o| o.as_ref()).unwrap();
        assert!(doc.get(first).as_dict().is_some_and(|d| d.contains(b"Contents")), "page content stays");
        let items = pdfcraft_organize::bookmarks(&doc);
        assert_eq!(items.len(), 2, "both the entry and its descendant stay");
        assert_eq!(items[0].title, "SENTINEL-CHAPTER");
        assert_eq!(items[1].title, "SENTINEL-SECTION");
        assert_eq!(items[1].path.len(), 2, "the descendant is still nested");
        // `/Keywords` is standard metadata rather than a marker: it survives, checked in the bytes
        // because the info dictionary lives in the trailer, not the catalog.
        let saved = pdfcraft_cos::write_full(&doc, &Default::default()).expect("saves");
        assert!(String::from_utf8_lossy(&saved).contains("SENTINEL-PAGE-TEXT"), "page text survives");
        // `/Keywords` is standard metadata rather than a marker; read it back through the parser,
        // since a re-serialised string need not be greppable in the bytes.
        let out_doc = crate::sources::open_source("clean.pdf", &Arc::new(saved.clone())).expect("the output reopens");
        let info = out_doc.trailer().reference(b"Info").expect("/Info is still in the trailer");
        let info_obj = out_doc.get(info);
        assert!(info_obj.as_dict().is_some_and(|d| d.contains(b"Keywords")), "/Keywords survives the clean copy");
        assert!(saved.len() > 100);
        assert!(!doc.get(catalog).as_dict().is_some_and(|d| d.contains(b"AF")), "the /AF reference is gone, so nothing keeps the file reachable");
        let names = doc.get(catalog).as_dict().and_then(|d| d.reference(b"Names")).unwrap();
        assert!(
            !doc.get(names).as_dict().is_some_and(|d| d.contains(b"EmbeddedFiles")),
            "the EmbeddedFiles tree is detached"
        );
    }

    #[test]
    fn clean_copy_writes_a_separate_file_and_leaves_the_source_alone() {
        // Kept in the workspace, not only in temp, so an independent check can look at the pair.
        let dir = std::path::Path::new(r"C:\AI\PDF\verify\clean-copy").to_path_buf();
        let _ = std::fs::create_dir_all(&dir);
        let src = dir.join("sentinel-source.pdf");
        let dst = dir.join("sentinel-clean.pdf");
        let bytes = fixture();
        std::fs::write(&src, &*bytes).unwrap();
        let before = std::fs::read(&src).unwrap();

        let (out, report) = clean_copy("sentinel-source.pdf", &bytes).expect("clean copy");
        std::fs::write(&dst, &out).unwrap();

        assert_eq!(std::fs::read(&src).unwrap(), before, "the source file is untouched");
        assert_eq!(report.stamps_removed, 1);
        assert_eq!(report.bytes_before, bytes.len());
        assert!(report.bytes_after > 100);

        let mut back = open_bytes(&dst);
        assert!(annots(&mut back, 0).is_empty(), "markup is gone from the copy");
        assert_eq!(annots(&mut back, 1), vec![b"Link".to_vec(), b"Widget".to_vec()]);

        // Exact values, not just their presence, read from the reopened output.
        let info = back.trailer().reference(b"Info").expect("/Info survives");
        let info_obj = back.get(info);
        let info_dict = info_obj.as_dict().expect("/Info is a dictionary").clone();
        assert_eq!(pdfcraft_annot::text_value(&back, &info_dict, b"Keywords").as_deref(), Some("Sentinel, keys"));

        let widget = annots_entry(&mut back, 1, 1);
        let widget_obj = back.get(widget);
        let widget_dict = widget_obj.as_dict().expect("the widget survives").clone();
        assert_eq!(pdfcraft_annot::text_value(&back, &widget_dict, b"V").as_deref(), Some("SENTINEL-VALUE-7731"));

        // Destinations still point at their own pages.
        let items = pdfcraft_organize::bookmarks(&back);
        assert_eq!(items.len(), 2);
        let first_page = pdfcraft_annot::page_object(&back, 0).unwrap();
        let second_page = pdfcraft_annot::page_object(&back, 1).unwrap();
        assert_eq!(items[0].page, Some(0), "the chapter still points at page 1");
        assert_eq!(items[1].page, Some(1), "the section still points at page 2");
        assert!(doc_has_dest(&back, items[0].obj, first_page), "the chapter's /Dest is its own page");
        assert!(doc_has_dest(&back, items[1].obj, second_page), "the section's /Dest is its own page");

        let catalog = back.root().unwrap();
        assert!(!back.get(catalog).as_dict().is_some_and(|d| d.contains(b"AF")), "no /AF in the copy either");
    }

    /// The `/Annots` entry object at `page`/`index`.
    fn annots_entry(doc: &mut Document, page: usize, index: usize) -> ObjRef {
        let pages = pdfcraft_organize::page_count(doc).unwrap();
        assert!(page < pages);
        let p = pdfcraft_annot::page_object(doc, page).unwrap();
        let list = doc.get(p).as_dict().and_then(|d| d.get(b"Annots")).cloned().unwrap();
        doc.resolve(&list).as_array().unwrap()[index].as_ref().unwrap()
    }

    /// Whether an outline item's `/Dest` names `page`.
    fn doc_has_dest(doc: &Document, item: ObjRef, page: ObjRef) -> bool {
        let d = doc.get(item);
        let Some(dest) = d.as_dict().and_then(|d| d.get(b"Dest")).cloned() else { return false };
        doc.resolve(&dest).as_array().and_then(|a| a.first().cloned()).and_then(|o| o.as_ref()) == Some(page)
    }

    fn open_bytes(path: &std::path::Path) -> Document {
        let bytes = Arc::new(std::fs::read(path).unwrap());
        crate::sources::open_source("sentinel-clean.pdf", &bytes).expect("the copy opens")
    }

    #[test]
    fn the_written_marker_is_a_boolean_beside_a_colour() {
        let mut doc = open();
        // Paths are 0-based at this layer (`[0]` is the first top-level entry).
        pdfcraft_organize::set_bookmark_marker(&mut doc, &[0], false).expect("unmark");
        let item = outline_item(&doc, &[0]);
        assert!(!pdfcraft_annot::item_has(&doc, item, pdfcraft_organize::PDFLYER_STATUS));
        pdfcraft_organize::set_bookmark_marker(&mut doc, &[0], true).expect("mark");
        let item = outline_item(&doc, &[0]);
        assert!(pdfcraft_annot::item_has(&doc, item, pdfcraft_organize::PDFLYER_STATUS));
        assert_eq!(doc.get(item).as_dict().and_then(|d| d.get(b"PDFlyerStatus")).cloned(), Some(Object::Bool(true)));
    }

    fn outline_item(doc: &Document, path: &[usize]) -> pdfcraft_cos::ObjRef {
        let root = doc.root().and_then(|r| doc.get(r).as_dict().and_then(|d| d.reference(b"Outlines"))).unwrap();
        let mut item = doc.get(root).as_dict().and_then(|d| d.reference(b"First")).unwrap();
        for _ in 1..path[path.len() - 1] {
            item = doc.get(item).as_dict().and_then(|d| d.reference(b"Next")).unwrap();
        }
        item
    }
}
