use super::copy::Copier;
use super::{Dict, Document, HashMap, HashSet, ObjRef, Object, OrganizeError, name_tree_entries};

/// Copy a source's document-level attachments (`/Names /EmbeddedFiles`) into `dst`.
pub(super) fn collect_attachments(dst: &mut Document, src: &Document, out: &mut Vec<(Vec<u8>, Object)>) -> Result<(), OrganizeError> {
    let Some(tree) = src
        .root()
        .and_then(|r| src.get(r).as_dict().cloned())
        .and_then(|c| c.get(b"Names").map(|n| src.resolve(n)))
        .and_then(|n| n.as_dict().and_then(|d| d.get(b"EmbeddedFiles").cloned()))
    else {
        return Ok(());
    };
    let mut entries = Vec::new();
    name_tree_entries(src, &tree, 0, &mut HashSet::new(), &mut entries);
    let mut copier = Copier::new(src, HashMap::new(), HashMap::new());
    for (k, v) in entries {
        let v = copier.copy_value(dst, &v, None)?;
        out.push((k, v));
    }
    Ok(())
}

/// Write attachments as a flat, sorted `/EmbeddedFiles` name tree; duplicate names get " (2)"…
pub(crate) fn set_attachments(dst: &mut Document, mut entries: Vec<(Vec<u8>, Object)>) -> Result<(), OrganizeError> {
    write_attachments(dst, &mut entries, true)
}

/// Rewrite the name tree without changing attachment keys (used when editing one file spec).
pub(crate) fn set_attachments_exact(dst: &mut Document, mut entries: Vec<(Vec<u8>, Object)>) -> Result<(), OrganizeError> {
    write_attachments(dst, &mut entries, false)
}

/// Write a flat, sorted `/EmbeddedFiles` name tree, optionally renaming duplicate keys.
fn write_attachments(dst: &mut Document, entries: &mut [(Vec<u8>, Object)], uniquify: bool) -> Result<(), OrganizeError> {
    if entries.is_empty() {
        return Ok(());
    }
    // Names are compared and numbered as text: a key written as UTF-16 (a name with an accent
    // or Chinese letters) must not get ASCII bytes appended to it.
    if uniquify {
        let reserved: std::collections::HashSet<String> =
            entries.iter().map(|(k, _)| pdfcraft_cos::PdfString::literal(k.clone()).to_text()).collect();
        let mut seen = std::collections::HashSet::new();
        for (k, _) in entries.iter_mut() {
            let base = pdfcraft_cos::PdfString::literal(k.clone()).to_text();
            let mut text = base.clone();
            let mut n = 2;
            if !seen.insert(text.clone()) {
                loop {
                    text = format!("{base} ({n})");
                    n += 1;
                    if !reserved.contains(&text) && seen.insert(text.clone()) {
                        break;
                    }
                }
            }
            if text != base {
                *k = pdfcraft_cos::PdfString::text(&text).bytes;
            }
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut names = Vec::new();
    for (k, v) in entries.iter() {
        names.push(Object::String(pdfcraft_cos::PdfString::literal(k.clone())));
        names.push(v.clone());
    }
    let mut tree = Dict::new();
    tree.set(b"Names".to_vec(), Object::Array(names));
    let tree = dst.add(tree);
    let root = dst.root().ok_or(OrganizeError::NoPageTree)?;
    // `/Names` may be an indirect dictionary (Acrobat writes it so): update it where it is, so
    // its other trees (/Dests, /JavaScript…) stay.
    if let Some(Object::Ref(names)) = dst.get(root).as_dict().and_then(|c| c.get(b"Names").cloned())
        && dst.get(names).as_dict().is_some()
    {
        dst.update_dict(names, |n| n.set(b"EmbeddedFiles".to_vec(), Object::Ref(tree)))?;
        return Ok(());
    }
    dst.update_dict(root, |c| {
        let mut n = match c.get(b"Names") {
            Some(Object::Dict(d)) => d.clone(),
            _ => Dict::new(),
        };
        n.set(b"EmbeddedFiles".to_vec(), Object::Ref(tree));
        c.set(b"Names".to_vec(), Object::Dict(n));
    })?;
    Ok(())
}

/// A source's entry in the combined outline (see [`add_outline`]): its title, its first page in the
/// result, and its own bookmarks, read from the source when it was added.
pub(super) struct Mark {
    pub(super) title: String,
    pub(super) page: ObjRef,
    pub(super) outline: Vec<OutlineNode>,
}

/// One of a source's bookmarks, read and ready to write: its title, colour and flags, its destination
/// in the result (`None` when the page it points at was not copied), whether it is open, and its own
/// bookmarks.
pub(super) struct OutlineNode {
    title: Option<Object>,
    colour: Option<Object>,
    flags: Option<Object>,
    dest: Option<Object>,
    open: bool,
    /// Every other key the source item carried — a recovered sentinel, a non-GoTo action, `/SE`, or
    /// anything else this model does not name — copied so the carry cannot silently drop it.
    extra: Vec<(Vec<u8>, Object)>,
    children: Vec<OutlineNode>,
}

/// The keys of a source item that [`write_outline_level`] does not write from the model itself.
///
/// This is the difference between carrying a bookmark and carrying a *bookmark as the source had it*:
/// without it the carry rebuilds each item from six fields and a `CoordinatorSentinel`, a JavaScript
/// action or a structure element would quietly disappear. Values are copied as they stand, which is
/// right for a plain value; a reference into the source is not re-mapped, and that is labelled.
fn source_extra(m: &mut Copier<'_>, dst: &mut Document, item: &Dict) -> Result<Vec<(Vec<u8>, Object)>, OrganizeError> {
    const WRITTEN: [&[u8]; 11] = [b"Title", b"Parent", b"Prev", b"Next", b"First", b"Last", b"Count", b"C", b"F", b"Dest", b"A"];
    // A GoTo action is normalised away: its destination was mapped into `/Dest` above, so keeping the
    // original action would leave a second, source-page reference beside the mapped one.
    let goto = item.get(b"A").is_some_and(|a| {
        m.src.resolve(a).as_dict().and_then(|a| a.get(b"S").map(|s| m.src.resolve(s))).as_deref().and_then(Object::as_name) == Some(b"GoTo")
    });
    item.iter()
        .filter(|(k, _)| !WRITTEN.iter().any(|w| w == k) || (*k == b"A".as_slice() && !goto))
        .map(|(k, v)| m.copy_value(dst, v, None).map(|copied| (k.to_vec(), copied)))
        .collect()
}

/// The bookmarks of `src`, with destinations mapped through `pages` (source page to copied page). They
/// are read while `src` is at hand, so the source itself need not be kept.
pub(super) fn source_outline(dst: &mut Document, src: &Document, pages: HashMap<ObjRef, ObjRef>) -> Result<Vec<OutlineNode>, OrganizeError> {
    let first = src
        .root()
        .and_then(|r| src.get(r).as_dict().cloned())
        .and_then(|c| c.get(b"Outlines").map(|o| src.resolve(o)))
        .and_then(|o| o.as_dict().and_then(|d| d.reference(b"First")));
    let whole = crate::page_count(src).is_ok_and(|n| pages.len() >= n);
    let mut mapper = Copier::new(src, HashMap::new(), pages);
    let mut budget = 10_000usize;
    let mut truncated = false;
    let mut chain: HashSet<ObjRef> = HashSet::new();
    let outline = outline_level(&mut mapper, dst, first, 0, &mut budget, &mut chain, &mut truncated)?;
    // Of some of the pages, only the bookmarks that lead to a copied page and those above them:
    // the others would carry their titles along into a file without their pages.
    if truncated {
        // Rather than hand back a half-carried outline, fail: the caller may be Combine, a single
        // insert or Extract, and none of them should have to know about this.
        return Err(OrganizeError::Invalid("the source outline is deeper or larger than the carry reads".into()));
    }
    Ok(if whole { outline } else { kept_bookmarks(outline) })
}

/// `nodes` without the bookmarks whose page was not copied (no destination left), unless a bookmark
/// under them stays. [`outline_level`] already bounds the depth.
pub(super) fn kept_bookmarks(nodes: Vec<OutlineNode>) -> Vec<OutlineNode> {
    nodes
        .into_iter()
        .filter_map(|mut n| {
            n.children = kept_bookmarks(n.children);
            (n.dest.is_some() || !n.children.is_empty()).then_some(n)
        })
        .collect()
}

/// One level of bookmarks from `first` (its siblings), each with its children. Cycle- and size-safe:
/// at most `budget` bookmarks are read in all, and nesting stops at 32 levels.
fn outline_level(
    m: &mut Copier<'_>,
    dst: &mut Document,
    first: Option<ObjRef>,
    depth: u8,
    budget: &mut usize,
    chain: &mut HashSet<ObjRef>,
    truncated: &mut bool,
) -> Result<Vec<OutlineNode>, OrganizeError> {
    // `chain` holds every item on the way down, so a cyclic child can be told from real depth.
    if depth > 32 {
        // Overflow only when the child is *new*: an empty child at the boundary is not, and a child we
        // are already inside of is a cycle, which the long-standing recovery treats as a normal end.
        if let Some(child) = first {
            if !chain.contains(&child) {
                *truncated = true;
            }
        }
        return Ok(Vec::new());
    }
    let mut seen = std::collections::HashSet::new();
    let mut made = Vec::new();
    let mut cur = first;
    while let Some(r) = cur {
        if !seen.insert(r) {
            // A repeated item: its run ends there, which the hostile-outline cases document as normal.
            break;
        }
        if *budget == 0 {
            // Out of budget: nodes really are left behind, so the caller is told.
            *truncated = true;
            break;
        }
        *budget -= 1;
        let Some(item) = m.src.get(r).as_dict().cloned() else {
            // A broken link: the run ends here, as the hostile-outline cases document.
            break;
        };
        cur = item.reference(b"Next");
        let title = item.get(b"Title").map(|t| m.src.resolve(t).as_ref().clone());
        let colour = item.get(b"C").map(|v| m.src.resolve(v).as_ref().clone());
        let flags = item.get(b"F").map(|v| m.src.resolve(v).as_ref().clone());
        let target = item.get(b"Dest").cloned().or_else(|| {
            let a = m.src.resolve(item.get(b"A")?);
            let a = a.as_dict()?;
            let is_goto = a.get(b"S").map(|s| m.src.resolve(s)).as_deref().and_then(Object::as_name) == Some(b"GoTo");
            is_goto.then(|| a.get(b"D").cloned()).flatten()
        });
        let dest = target.and_then(|t| m.map_dest(&t));
        let open = item.get(b"Count").and_then(|c| m.src.resolve(c).as_int()).is_some_and(|c| c > 0);
        chain.insert(r);
        let children = outline_level(m, dst, item.reference(b"First"), depth + 1, budget, chain, truncated)?;
        made.push(OutlineNode { title, colour, flags, dest, extra: source_extra(m, dst, &item)?, open, children });
    }
    Ok(made)
}

/// Write `nodes` as one level under `parent`: each bookmark is created, then its children, depth first
/// and in order, so the object numbers come out as they always did. Returns the level's first and last
/// item and how many items it has (`None` when it is empty).
pub(super) fn write_outline_level(
    dst: &mut Document,
    parent: ObjRef,
    nodes: &[OutlineNode],
) -> Result<Option<(ObjRef, ObjRef, usize)>, OrganizeError> {
    let mut made: Vec<ObjRef> = Vec::new();
    for node in nodes {
        let new = dst.add(Object::Null);
        let mut d = Dict::new();
        if let Some(t) = &node.title {
            d.set(b"Title".to_vec(), t.clone());
        }
        if let Some(c) = &node.colour {
            d.set(b"C".to_vec(), c.clone());
        }
        if let Some(f) = &node.flags {
            d.set(b"F".to_vec(), f.clone());
        }
        if let Some(dest) = &node.dest {
            d.set(b"Dest".to_vec(), dest.clone());
        }
        // Whatever else the source item had, so a sentinel or an action survives the carry.
        for (k, v) in &node.extra {
            d.set(k.clone(), v.clone());
        }
        d.set(b"Parent".to_vec(), Object::Ref(parent));
        if let Some(prev) = made.last() {
            d.set(b"Prev".to_vec(), Object::Ref(*prev));
            dst.update_dict(*prev, |p| p.set(b"Next".to_vec(), Object::Ref(new)))?;
        }
        if let Some((f, l, n)) = write_outline_level(dst, new, &node.children)? {
            d.set(b"First".to_vec(), Object::Ref(f));
            d.set(b"Last".to_vec(), Object::Ref(l));
            // Keep the source's open/closed state.
            d.set(b"Count".to_vec(), Object::Int(if node.open { n as i64 } else { -(n as i64) }));
        }
        dst.set(new, Object::Dict(d));
        made.push(new);
    }
    Ok(match (made.first(), made.last()) {
        (Some(first), Some(last)) => Some((*first, *last, made.len())),
        _ => None,
    })
}

/// Replace the outline with one bookmark per source (title → its first page), each holding a collapsed
/// copy of that source's own bookmarks with destinations mapped to the copied pages.
pub(super) fn add_outline(doc: &mut Document, marks: &[Mark]) -> Result<(), OrganizeError> {
    if marks.is_empty() {
        return Ok(());
    }
    let outlines = doc.add(Object::Null);
    let items: Vec<ObjRef> = marks.iter().map(|_| doc.add(Object::Null)).collect();
    let (Some(&first_item), Some(&last_item)) = (items.first(), items.last()) else { return Ok(()) };
    for (i, (mark, r)) in marks.iter().zip(&items).enumerate() {
        let mut d = Dict::new();
        d.set(b"Title".to_vec(), Object::String(pdfcraft_cos::PdfString::text(&mark.title)));
        d.set(b"Parent".to_vec(), Object::Ref(outlines));
        d.set(b"Dest".to_vec(), Object::Array(vec![Object::Ref(mark.page), Object::name("Fit")]));
        if i > 0 {
            d.set(b"Prev".to_vec(), Object::Ref(items[i - 1]));
        }
        if let Some(next) = items.get(i + 1) {
            d.set(b"Next".to_vec(), Object::Ref(*next));
        }
        if let Some((f, l, n)) = write_outline_level(doc, *r, &mark.outline)? {
            d.set(b"First".to_vec(), Object::Ref(f));
            d.set(b"Last".to_vec(), Object::Ref(l));
            d.set(b"Count".to_vec(), Object::Int(-(n as i64))); // collapsed
        }
        doc.set(*r, Object::Dict(d));
    }
    let mut o = Dict::new();
    o.set(b"Type".to_vec(), Object::name("Outlines"));
    o.set(b"First".to_vec(), Object::Ref(first_item));
    o.set(b"Last".to_vec(), Object::Ref(last_item));
    o.set(b"Count".to_vec(), Object::Int(items.len() as i64));
    doc.set(outlines, Object::Dict(o));
    let root = doc.root().ok_or(OrganizeError::NoPageTree)?;
    doc.update_dict(root, |c| {
        c.set(b"Outlines".to_vec(), Object::Ref(outlines));
        c.set(b"PageMode".to_vec(), Object::name("UseOutlines"));
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::attachment_keys;

    fn build(bodies: &[&str]) -> Document {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, b) in bodies.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{b}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", bodies.len() + 1).as_bytes());
        for o in offsets {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", bodies.len() + 1).as_bytes());
        Document::open(Arc::new(out)).expect("opens")
    }

    #[test]
    fn set_attachments_does_not_clobber_later_numbered_attachment_name() {
        let mut doc = build(&[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 100 100] >>",
            "<< /Type /Page /Parent 2 0 R >>",
        ]);
        let entries =
            vec![(b"report.pdf".to_vec(), Object::Null), (b"report.pdf".to_vec(), Object::Null), (b"report.pdf (2)".to_vec(), Object::Null)];
        set_attachments(&mut doc, entries).unwrap();
        assert_eq!(attachment_keys(&doc), ["report.pdf", "report.pdf (2)", "report.pdf (3)"]);
    }

    #[test]
    fn source_outline_resolves_indirect_goto_action_type_and_count() {
        let src = build(&[
            "<< /Type /Catalog /Pages 2 0 R /Outlines 4 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 100 100] >>",
            "<< /Type /Page /Parent 2 0 R >>",
            "<< /Type /Outlines /First 5 0 R /Last 5 0 R /Count 1 >>",
            "<< /Title (Parent) /Parent 4 0 R /First 6 0 R /Last 6 0 R /Count 8 0 R /A << /S 7 0 R /D [3 0 R /Fit] >> >>",
            "<< /Title (Child) /Parent 5 0 R /Dest [3 0 R /Fit] >>",
            "/GoTo",
            "1",
        ]);
        let mut dst = build(&["<< /Type /Catalog >>"]);
        let nodes = source_outline(&mut dst, &src, HashMap::from([(ObjRef::new(3, 0), ObjRef::new(3, 0))])).unwrap();
        assert_eq!(nodes.len(), 1);
        assert!(nodes[0].dest.is_some());
        assert!(nodes[0].open);
    }
}
