//! Strip annotations for a clean copy, keeping the two subtypes that are structure rather than
//! markup.
//!
//! "All annotations gone, links intact" cannot stand on its own: a link *is* an annotation
//! (`/Subtype /Link`, ISO 32000-2 §12.5.6.5) and so is a form field (`/Widget`, §12.5.6.19). A clean
//! copy therefore removes markup — stamps included — and keeps those two. That is the one documented
//! exception to "annotations gone".

use pdfcraft_cos::{Document, ObjRef};

use crate::lookup::{annot_dict, annot_ref, annots, page_refs};
use crate::{AnnotError, delete_annotation};

/// Subtypes a clean copy keeps: navigation (link) and form structure (widget).
pub const CLEAN_COPY_KEPT: [&[u8]; 2] = [b"Link", b"Widget"];

/// What a strip removed and kept, by subtype. Counts rather than one total, because "annotations
/// gone" hides *which* annotations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StripReport {
    pub removed: usize,
    pub stamps_removed: usize,
    pub links_kept: usize,
    pub widgets_kept: usize,
    pub other_kept: usize,
}

impl StripReport {
    /// Everything left on the pages afterwards.
    pub fn kept(&self) -> usize {
        self.links_kept + self.widgets_kept + self.other_kept
    }
}

/// Remove every annotation on every page whose `/Subtype` is not in `keep`.
///
/// Walks each page's `/Annots` downwards, because deleting shifts the entries after it. A `/Popup`
/// is not a comment to the delete helper, so it is left to go with its parent: deleting a stamp
/// removes its pop-up and its replies, which also means an index can disappear under the loop and
/// that a survivor can be *met twice* — so the kept counts come from a second, read-only pass
/// rather than from the loop that is shifting things underneath itself.
pub fn strip_annotations(doc: &mut Document, keep: &[&[u8]]) -> Result<StripReport, AnnotError> {
    let mut report = StripReport::default();
    let pages = page_refs(doc)?.len();
    for page in 0..pages {
        let mut index = annotation_count(doc, page)?;
        while index > 0 {
            index -= 1;
            let Some(subtype) = annotation_subtype(doc, page, index)? else { continue };
            if subtype == b"Popup" {
                continue;
            }
            if keep.contains(&subtype.as_slice()) {
                continue;
            }
            if subtype == b"Stamp" {
                report.stamps_removed += 1;
            }
            delete_annotation(doc, page, index)?;
            report.removed += 1;
        }
    }
    // Survivors, counted once each on a settled document.
    for page in 0..page_refs(doc)?.len() {
        let mut index = annotation_count(doc, page)?;
        while index > 0 {
            index -= 1;
            let Some(subtype) = annotation_subtype(doc, page, index)? else { continue };
            match subtype.as_slice() {
                b"Popup" => {}
                b"Link" => report.links_kept += 1,
                b"Widget" => report.widgets_kept += 1,
                other if keep.contains(&other) => report.other_kept += 1,
                _ => {}
            }
        }
    }
    Ok(report)
}

/// The page object at `page` (0-based), for a caller that needs the page itself.
pub fn page_object(doc: &Document, page: usize) -> Result<pdfcraft_cos::ObjRef, AnnotError> {
    page_refs(doc)?.get(page).copied().ok_or(AnnotError::NoSuchPage(page))
}

/// The `/Annots` entry at `page`/`index` (a 0-based offset into the list, as the layer's other
/// functions take). `annot_ref` only accepts *comment* dictionaries, so these readers work off the
/// entry itself and can therefore also report a `/Link` or a `/Widget`.
fn entry(doc: &Document, page: usize, index: usize) -> Result<pdfcraft_cos::Object, AnnotError> {
    let p = page_refs(doc)?.get(page).copied().ok_or(AnnotError::NoSuchPage(page))?;
    annots(doc, p).get(index).cloned().ok_or(AnnotError::NoSuchAnnotation { page, index })
}

/// How many annotations the page carries right now (the tests read this before and after a strip).
pub fn annotation_count(doc: &Document, page: usize) -> Result<usize, AnnotError> {
    let r = page_refs(doc)?.get(page).copied().ok_or(AnnotError::NoSuchPage(page))?;
    Ok(annots(doc, r).len())
}

/// The `/Subtype` of the annotation at `page`/`index`; `Ok(None)` when that offset is past the end
/// (an index can disappear under a strip, so callers should not have to treat it as an error).
pub fn annotation_subtype(doc: &mut Document, page: usize, index: usize) -> Result<Option<Vec<u8>>, AnnotError> {
    let Some(e) = entry(doc, page, index).ok() else { return Ok(None) };
    Ok(doc.resolve(&e).as_dict().and_then(|d| d.name(b"Subtype")).map(<[u8]>::to_vec))
}

/// Whether the annotation has an appearance stream with a normal (`/N`) entry: what "a `/Stamp`
/// annotation plus appearance stream" has to mean.
pub fn annotation_has_appearance(doc: &mut Document, page: usize, index: usize) -> Result<bool, AnnotError> {
    let Some(e) = entry(doc, page, index).ok() else { return Ok(false) };
    let d = doc.resolve(&e);
    let Some(d) = d.as_dict() else { return Ok(false) };
    let Some(ap) = d.get(b"AP").cloned() else { return Ok(false) };
    let ap = doc.resolve(&ap);
    Ok(ap.as_dict().is_some_and(|d| d.contains(b"N")))
}

/// The `/Subj` text of the annotation, if any.
pub fn annotation_subject(doc: &mut Document, page: usize, index: usize) -> Result<Option<String>, AnnotError> {
    let Some(e) = entry(doc, page, index).ok() else { return Ok(None) };
    let d = doc.resolve(&e);
    Ok(d.as_dict().and_then(|d| crate::info::text_value(doc, d, b"Subj")))
}

/// The raw `/Rect` as written (four numbers, PDF order and orientation).
pub fn annotation_rect(doc: &mut Document, page: usize, index: usize) -> Result<Option<[f64; 4]>, AnnotError> {
    let Some(e) = entry(doc, page, index).ok() else { return Ok(None) };
    let d = doc.resolve(&e);
    let Some(rect) = d.as_dict().and_then(|d| d.get(b"Rect")).cloned() else { return Ok(None) };
    let list = doc.resolve(&rect).as_array().cloned().unwrap_or_default();
    if list.len() != 4 {
        return Ok(None);
    }
    let mut out = [0.0; 4];
    for (i, o) in list.iter().enumerate() {
        match doc.resolve(o).as_f64() {
            Some(n) => out[i] = n,
            None => return Ok(None),
        }
    }
    Ok(Some(out))
}

/// Whether an outline item carries `key`.
pub fn item_has(doc: &Document, item: ObjRef, key: &[u8]) -> bool {
    doc.get(item).as_dict().is_some_and(|d| d.contains(key))
}

/// Remove `key` from an outline item, reporting whether it was there.
pub fn item_take(doc: &mut Document, item: ObjRef, key: &[u8]) -> Result<bool, pdfcraft_cos::CosError> {
    if !item_has(doc, item, key) {
        return Ok(false);
    }
    doc.update_dict(item, |d| {
        d.remove(key);
    })?;
    Ok(true)
}
