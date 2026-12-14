//! One local SVG to a one-page vector PDF (#3885, epic #3369).
//!
//! The SVG is parsed by `usvg` (already in the workspace through `resvg`) and
//! written as PDF drawing operators with `lopdf`. One SVG user unit becomes one
//! PDF point, so the page has the size of the SVG's `width`/`height`, or of its
//! `viewBox` when those are absent.
//!
//! Nothing outside the input bytes is read: every `href`, `url(…)`, `@import`
//! or stylesheet instruction that is not a same-document `#id` or a `data:` URI
//! fails the conversion and is listed. Locally installed fonts are the only
//! other input, and only when the SVG has `<text>`. Features this writer cannot
//! reproduce exactly (masks, filters, patterns, …) are also listed instead of
//! being dropped silently. Publish the returned bytes with
//! [`crate::write_output`].

use crate::{PageSize, MAX_IMAGE_PIXELS};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use usvg::tiny_skia_path::{Path as SkPath, PathSegment, Point};
use usvg::{
    BlendMode, FillRule, Group, ImageKind, LineCap, LineJoin, Node, Paint, SpreadMethod, Transform,
    Tree,
};

/// Largest page side a PDF reader must accept with the default user unit.
const MAX_PAGE_SIDE: f32 = 14_400.;
/// External references listed before "and N more".
const LISTED_REFERENCES: usize = 5;

/// A converted SVG.
#[derive(Debug)]
pub struct SvgPdf {
    pub bytes: Vec<u8>,
    /// Page size in PDF points, equal to the SVG size in user units.
    pub page: PageSize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SvgError {
    /// Not well-formed XML or not an SVG document.
    Malformed(String),
    /// References that would need a file or network fetch, as written in the SVG.
    ExternalResources(Vec<String>),
    /// Content that this writer cannot reproduce.
    Unsupported(Vec<String>),
    /// Page larger than [`MAX_PAGE_SIDE`] points or empty.
    PageSize { width: f32, height: f32 },
}

impl std::fmt::Display for SvgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(reason) => write!(f, "Not a valid SVG: {reason}."),
            Self::ExternalResources(list) => {
                let unit = if list.len() == 1 {
                    "an external resource"
                } else {
                    "external resources"
                };
                write!(
                    f,
                    "This SVG needs {unit}, and Okilum does not fetch files or URLs: {}.",
                    listing(list)
                )
            }
            Self::Unsupported(list) => write!(
                f,
                "This SVG uses features Okilum PDF cannot convert yet: {}.",
                list.join(", ")
            ),
            Self::PageSize { width, height } => write!(
                f,
                "The SVG is {width} × {height} units; a PDF page must be between 1 and {MAX_PAGE_SIDE} points per side."
            ),
        }
    }
}

impl std::error::Error for SvgError {}

fn listing(list: &[String]) -> String {
    let mut shown = list[..list.len().min(LISTED_REFERENCES)].join(", ");
    if list.len() > LISTED_REFERENCES {
        let _ = write!(shown, " and {} more", list.len() - LISTED_REFERENCES);
    }
    shown
}

/// Convert SVG (or gzip SVGZ) bytes into a single-page vector PDF.
pub fn svg_to_pdf(input: &[u8]) -> Result<SvgPdf, SvgError> {
    let inflated;
    let data = if input.starts_with(&[0x1f, 0x8b]) {
        inflated =
            usvg::decompress_svgz(input).map_err(|error| SvgError::Malformed(error.to_string()))?;
        &inflated[..]
    } else {
        input
    };
    let text = std::str::from_utf8(data)
        .map_err(|_| SvgError::Malformed("the file is not UTF-8 text".into()))?;
    let scan = scan_references(text)?;
    if !scan.external.is_empty() {
        return Err(SvgError::ExternalResources(scan.external));
    }

    let refused = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut options = usvg::Options {
        resources_dir: None,
        ..Default::default()
    };
    let record = Arc::clone(&refused);
    options.image_href_resolver.resolve_string = Box::new(move |href, _| {
        record.lock().expect("resolver lock").push(href.to_owned());
        None
    });
    if scan.has_text {
        let mut fonts = usvg::fontdb::Database::new();
        fonts.load_system_fonts();
        options.fontdb = Arc::new(fonts);
    }
    let tree = Tree::from_str(text, &options).map_err(|error| {
        SvgError::Malformed(match error {
            usvg::Error::ParsingFailed(reason) => reason.to_string(),
            other => other.to_string(),
        })
    })?;
    // The scan above should already have caught these; usvg's own resolver
    // is the second line so a missed spelling still cannot read a file.
    let refused = std::mem::take(&mut *refused.lock().expect("resolver lock"));
    if !refused.is_empty() {
        return Err(SvgError::ExternalResources(refused));
    }

    let size = tree.size();
    let (width, height) = (size.width(), size.height());
    if !(1. ..=MAX_PAGE_SIDE).contains(&width) || !(1. ..=MAX_PAGE_SIDE).contains(&height) {
        return Err(SvgError::PageSize { width, height });
    }
    let mut unsupported = BTreeSet::new();
    check_group(tree.root(), &mut unsupported);
    if !unsupported.is_empty() {
        return Err(SvgError::Unsupported(
            unsupported.into_iter().map(str::to_owned).collect(),
        ));
    }

    let bytes = Writer::write(&tree, width, height)?;
    Ok(SvgPdf {
        bytes,
        page: PageSize { width, height },
    })
}

struct Scan {
    external: Vec<String>,
    has_text: bool,
}

/// List every reference to something outside the input bytes.
fn scan_references(text: &str) -> Result<Scan, SvgError> {
    let options = usvg::roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let document = usvg::roxmltree::Document::parse_with_options(text, options)
        .map_err(|error| SvgError::Malformed(error.to_string()))?;
    let mut external = Vec::new();
    let mut has_text = false;
    let mut add = |reference: &str| {
        let reference = reference.trim().to_owned();
        if !external.contains(&reference) {
            external.push(reference);
        }
    };
    for node in document.descendants() {
        if let Some(pi) = node.pi() {
            if pi.target == "xml-stylesheet" {
                add(&stylesheet_href(pi.value.unwrap_or_default()));
            }
            continue;
        }
        if !node.is_element() {
            continue;
        }
        let name = node.tag_name().name();
        has_text |= matches!(name, "text" | "tspan" | "textPath");
        for attribute in node.attributes() {
            let value = attribute.value();
            // A hyperlink is followed only on click, never while drawing.
            if attribute.name() == "href" && name != "a" && !is_local(value) {
                add(value);
            }
            for target in css_urls(value) {
                add(&target);
            }
        }
        if name == "style" {
            let css: String = node.children().filter_map(|child| child.text()).collect();
            for target in css_urls(&css).into_iter().chain(css_imports(&css)) {
                add(&target);
            }
        }
    }
    Ok(Scan { external, has_text })
}

/// The `href` pseudo-attribute of an `xml-stylesheet` instruction.
fn stylesheet_href(value: &str) -> String {
    value
        .find("href=")
        .and_then(|at| {
            let rest = &value[at + 5..];
            let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
            let rest = &rest[1..];
            rest.find(quote).map(|end| rest[..end].to_owned())
        })
        .unwrap_or_else(|| "xml-stylesheet".to_owned())
}

fn is_local(reference: &str) -> bool {
    let reference = reference.trim();
    reference.starts_with('#')
        || reference
            .get(..5)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
}

fn unquote(value: &str) -> &str {
    value.trim().trim_matches(|c| c == '"' || c == '\'').trim()
}

/// Non-local `url(…)` targets in CSS or a presentation attribute.
fn css_urls(css: &str) -> Vec<String> {
    let lower = css.to_ascii_lowercase();
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = lower[from..].find("url(") {
        let start = from + at + 4;
        let end = css[start..].find(')').map_or(css.len(), |end| start + end);
        let target = unquote(&css[start..end]);
        if !is_local(target) {
            found.push(target.to_owned());
        }
        from = end.min(css.len());
    }
    found
}

/// `@import "x.css"` targets (the `url(…)` form is found by [`css_urls`]).
fn css_imports(css: &str) -> Vec<String> {
    let lower = css.to_ascii_lowercase();
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = lower[from..].find("@import") {
        let start = from + at + 7;
        let end = css[start..].find(';').map_or(css.len(), |end| start + end);
        let target = unquote(&css[start..end]);
        if !target.to_ascii_lowercase().starts_with("url(") {
            let target = target.split_whitespace().next().map(unquote).unwrap_or("");
            found.push(if target.is_empty() { "@import" } else { target }.to_owned());
        }
        from = end;
    }
    found
}

fn check_group(group: &Group, unsupported: &mut BTreeSet<&'static str>) {
    if group.mask().is_some() {
        unsupported.insert("masks");
    }
    if !group.filters().is_empty() {
        unsupported.insert("filters");
    }
    if group.blend_mode() != BlendMode::Normal {
        unsupported.insert("blend modes");
    }
    if let Some(clip) = group.clip_path() {
        check_clip(clip, unsupported);
    }
    for node in group.children() {
        check_node(node, unsupported);
    }
}

fn check_clip(clip: &usvg::ClipPath, unsupported: &mut BTreeSet<&'static str>) {
    let mut shapes = Vec::new();
    if !clip_shapes(clip.root(), clip.transform(), &mut shapes) || shapes.len() > 1 {
        unsupported.insert("clip paths with several shapes");
    }
    if let Some(inner) = clip.clip_path() {
        check_clip(inner, unsupported);
    }
}

fn check_node(node: &Node, unsupported: &mut BTreeSet<&'static str>) {
    match node {
        Node::Group(group) => check_group(group, unsupported),
        Node::Path(path) => {
            let paints = path
                .fill()
                .map(|fill| fill.paint())
                .into_iter()
                .chain(path.stroke().map(|stroke| stroke.paint()));
            for paint in paints {
                check_paint(paint, unsupported);
            }
        }
        Node::Image(image) => match image.kind() {
            ImageKind::GIF(_) => {
                unsupported.insert("GIF images");
            }
            ImageKind::SVG(tree) => check_group(tree.root(), unsupported),
            ImageKind::JPEG(_) | ImageKind::PNG(_) | ImageKind::WEBP(_) => {}
        },
        Node::Text(text) => {
            let has_glyphs = !text.flattened().children().is_empty();
            let has_letters = text
                .chunks()
                .iter()
                .any(|chunk| chunk.text().chars().any(|c| !c.is_whitespace()));
            if has_letters && !has_glyphs {
                unsupported.insert("text without an installed font");
            }
            check_group(text.flattened(), unsupported);
        }
    }
}

fn check_paint(paint: &Paint, unsupported: &mut BTreeSet<&'static str>) {
    let base: &usvg::BaseGradient = match paint {
        Paint::Color(_) => return,
        Paint::Pattern(_) => {
            unsupported.insert("pattern fills");
            return;
        }
        Paint::LinearGradient(gradient) => gradient,
        Paint::RadialGradient(gradient) => gradient,
    };
    if base.spread_method() != SpreadMethod::Pad {
        unsupported.insert("repeating gradients");
    }
    if base.stops().iter().any(|stop| stop.opacity().get() < 1.) {
        unsupported.insert("transparent gradient stops");
    }
}

/// The clip shapes in clip space. Returns false for content a single PDF
/// clipping path cannot express (images, nested clipped groups).
fn clip_shapes(group: &Group, transform: Transform, shapes: &mut Vec<(SkPath, FillRule)>) -> bool {
    let transform = transform.pre_concat(group.transform());
    if group.clip_path().is_some() || group.mask().is_some() || !group.filters().is_empty() {
        return false;
    }
    for node in group.children() {
        let ok = match node {
            Node::Group(child) => clip_shapes(child, transform, shapes),
            Node::Text(text) => clip_shapes(text.flattened(), transform, shapes),
            Node::Image(_) => false,
            Node::Path(path) => {
                if path.is_visible() {
                    let rule = path.fill().map_or(FillRule::NonZero, |fill| fill.rule());
                    if let Some(data) = path.data().clone().transform(transform) {
                        shapes.push((data, rule));
                    }
                }
                true
            }
        };
        if !ok {
            return false;
        }
    }
    true
}

/// One content stream: the page or a transparency group form.
struct Canvas {
    ops: String,
    /// Current transform relative to this stream's default space, which
    /// shading pattern matrices are expressed in.
    ctm: Transform,
}

impl Canvas {
    fn new(ctm: Transform) -> Self {
        Self {
            ops: String::new(),
            ctm,
        }
    }

    fn op(&mut self, text: &str) {
        self.ops.push_str(text);
        self.ops.push('\n');
    }

    fn concat(&mut self, transform: Transform) {
        if !transform.is_identity() {
            let line = format!("{} cm", matrix(transform));
            self.op(&line);
            self.ctm = self.ctm.pre_concat(transform);
        }
    }

    fn path(&mut self, data: &SkPath) {
        let mut line = String::new();
        let mut last = Point::zero();
        for segment in data.segments() {
            match segment {
                PathSegment::MoveTo(p) => {
                    let _ = writeln!(line, "{} {} m", num(p.x), num(p.y));
                    last = p;
                }
                PathSegment::LineTo(p) => {
                    let _ = writeln!(line, "{} {} l", num(p.x), num(p.y));
                    last = p;
                }
                PathSegment::QuadTo(q, p) => {
                    let c1 = Point::from_xy(
                        last.x + 2. / 3. * (q.x - last.x),
                        last.y + 2. / 3. * (q.y - last.y),
                    );
                    let c2 =
                        Point::from_xy(p.x + 2. / 3. * (q.x - p.x), p.y + 2. / 3. * (q.y - p.y));
                    let _ = writeln!(
                        line,
                        "{} {} {} {} {} {} c",
                        num(c1.x),
                        num(c1.y),
                        num(c2.x),
                        num(c2.y),
                        num(p.x),
                        num(p.y)
                    );
                    last = p;
                }
                PathSegment::CubicTo(c1, c2, p) => {
                    let _ = writeln!(
                        line,
                        "{} {} {} {} {} {} c",
                        num(c1.x),
                        num(c1.y),
                        num(c2.x),
                        num(c2.y),
                        num(p.x),
                        num(p.y)
                    );
                    last = p;
                }
                PathSegment::Close => line.push_str("h\n"),
            }
        }
        self.ops.push_str(&line);
    }
}

fn num(value: f32) -> String {
    if !value.is_finite() {
        return "0".into();
    }
    let text = format!("{:.4}", value);
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" || text.is_empty() {
        "0".into()
    } else {
        text.to_owned()
    }
}

fn matrix(t: Transform) -> String {
    format!(
        "{} {} {} {} {} {}",
        num(t.sx),
        num(t.ky),
        num(t.kx),
        num(t.sy),
        num(t.tx),
        num(t.ty)
    )
}

fn real(value: f32) -> Object {
    Object::Real(if value.is_finite() { value } else { 0. })
}

fn matrix_array(t: Transform) -> Object {
    Object::Array([t.sx, t.ky, t.kx, t.sy, t.tx, t.ty].map(real).to_vec())
}

fn rgb(color: usvg::Color) -> [f32; 3] {
    [color.red, color.green, color.blue].map(|c| f32::from(c) / 255.)
}

/// Builds the PDF objects; all content streams share one resource dictionary.
struct Writer {
    document: Document,
    resources: Dictionary,
    ext_gstates: Vec<(u32, u32)>,
    counter: usize,
    page: (f32, f32),
}

impl Writer {
    fn write(tree: &Tree, width: f32, height: f32) -> Result<Vec<u8>, SvgError> {
        let mut writer = Writer {
            document: Document::with_version("1.7"),
            resources: Dictionary::new(),
            ext_gstates: Vec::new(),
            counter: 0,
            page: (width, height),
        };
        let resources_id = writer.document.new_object_id();
        // SVG has y down from the top-left corner; PDF has y up from the bottom-left.
        let flip = Transform::from_row(1., 0., 0., -1., 0., height);
        let mut canvas = Canvas::new(Transform::identity());
        canvas.concat(flip);
        writer.group(&mut canvas, tree.root(), resources_id)?;

        let mut content = Stream::new(Dictionary::new(), canvas.ops.into_bytes());
        let _ = content.compress();
        let content_id = writer.document.add_object(content);
        let pages_id = writer.document.new_object_id();
        let page_id = writer.document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), real(width), real(height)],
            "Contents" => content_id,
            "Resources" => resources_id,
            "Group" => dictionary! { "S" => "Transparency", "CS" => "DeviceRGB" },
        });
        writer.document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = writer.document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        writer.document.trailer.set("Root", catalog_id);
        let resources = std::mem::take(&mut writer.resources);
        writer
            .document
            .objects
            .insert(resources_id, Object::Dictionary(resources));
        let mut bytes = Vec::new();
        writer
            .document
            .save_to(&mut bytes)
            .map_err(|error| SvgError::Malformed(format!("could not write the PDF: {error}")))?;
        Ok(bytes)
    }

    fn name(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("{prefix}{}", self.counter)
    }

    fn add_resource(&mut self, category: &str, name: &str, object: Object) {
        if !self.resources.has(category.as_bytes()) {
            self.resources.set(category, Dictionary::new());
        }
        if let Ok(Object::Dictionary(entries)) = self.resources.get_mut(category.as_bytes()) {
            entries.set(name, object);
        }
    }

    /// Graphics state with the given fill and stroke alpha, reused by value.
    fn alpha(&mut self, fill: f32, stroke: f32) -> String {
        let key = (
            (fill * 1000.).round() as u32,
            (stroke * 1000.).round() as u32,
        );
        let index = match self.ext_gstates.iter().position(|k| *k == key) {
            Some(index) => index,
            None => {
                self.ext_gstates.push(key);
                let index = self.ext_gstates.len() - 1;
                let id = self.document.add_object(dictionary! {
                    "Type" => "ExtGState",
                    "ca" => real(fill),
                    "CA" => real(stroke),
                });
                self.add_resource("ExtGState", &format!("GS{index}"), id.into());
                index
            }
        };
        format!("GS{index}")
    }

    fn group(
        &mut self,
        canvas: &mut Canvas,
        group: &Group,
        resources: ObjectId,
    ) -> Result<(), SvgError> {
        if group.children().is_empty() {
            return Ok(());
        }
        canvas.op("q");
        canvas.concat(group.transform());
        if let Some(clip) = group.clip_path() {
            self.clip(canvas, clip);
        }
        let opacity = group.opacity().get();
        if opacity < 1. {
            // Group opacity applies to the composited children, so they go
            // into a transparency group drawn once with that alpha.
            let Some(bbox) = self.visible_box(canvas.ctm) else {
                canvas.op("Q");
                return Ok(());
            };
            let mut inner = Canvas::new(Transform::identity());
            for node in group.children() {
                self.node(&mut inner, node, resources)?;
            }
            let mut form = Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => bbox,
                    "Resources" => resources,
                    "Group" => dictionary! { "S" => "Transparency", "CS" => "DeviceRGB" },
                },
                inner.ops.into_bytes(),
            );
            let _ = form.compress();
            let id = self.document.add_object(form);
            let name = self.name("Fm");
            self.add_resource("XObject", &name, id.into());
            let state = self.alpha(opacity, opacity);
            canvas.op(&format!("/{state} gs /{name} Do"));
        } else {
            for node in group.children() {
                self.node(canvas, node, resources)?;
            }
        }
        canvas.op("Q");
        Ok(())
    }

    /// The page rectangle in the coordinates of `ctm`, for a form BBox.
    fn visible_box(&self, ctm: Transform) -> Option<Vec<Object>> {
        let inverse = ctm.invert()?;
        let (w, h) = self.page;
        let mut corners = [
            Point::from_xy(0., 0.),
            Point::from_xy(w, 0.),
            Point::from_xy(0., h),
            Point::from_xy(w, h),
        ];
        inverse.map_points(&mut corners);
        let xs = corners.map(|p| p.x);
        let ys = corners.map(|p| p.y);
        let min = |v: [f32; 4]| v.into_iter().fold(f32::INFINITY, f32::min);
        let max = |v: [f32; 4]| v.into_iter().fold(f32::NEG_INFINITY, f32::max);
        let bbox = [min(xs), min(ys), max(xs), max(ys)];
        bbox.iter()
            .all(|v| v.is_finite())
            .then(|| bbox.map(real).to_vec())
    }

    fn clip(&mut self, canvas: &mut Canvas, clip: &usvg::ClipPath) {
        if let Some(inner) = clip.clip_path() {
            self.clip(canvas, inner);
        }
        let mut shapes = Vec::new();
        clip_shapes(clip.root(), clip.transform(), &mut shapes);
        match shapes.first() {
            Some((data, rule)) => {
                canvas.path(data);
                canvas.op(if *rule == FillRule::EvenOdd {
                    "W* n"
                } else {
                    "W n"
                });
            }
            // An empty clip path hides everything.
            None => canvas.op("0 0 0 0 re W n"),
        }
    }

    fn node(
        &mut self,
        canvas: &mut Canvas,
        node: &Node,
        resources: ObjectId,
    ) -> Result<(), SvgError> {
        match node {
            Node::Group(group) => self.group(canvas, group, resources),
            Node::Text(text) => self.group(canvas, text.flattened(), resources),
            Node::Path(path) => {
                self.path(canvas, path);
                Ok(())
            }
            Node::Image(image) => self.image(canvas, image, resources),
        }
    }

    fn path(&mut self, canvas: &mut Canvas, path: &usvg::Path) {
        if !path.is_visible() {
            return;
        }
        match path.paint_order() {
            usvg::PaintOrder::FillAndStroke => {
                self.fill(canvas, path);
                self.stroke(canvas, path);
            }
            usvg::PaintOrder::StrokeAndFill => {
                self.stroke(canvas, path);
                self.fill(canvas, path);
            }
        }
    }

    fn fill(&mut self, canvas: &mut Canvas, path: &usvg::Path) {
        let Some(fill) = path.fill() else {
            return;
        };
        canvas.op("q");
        let opacity = fill.opacity().get();
        if opacity < 1. {
            let state = self.alpha(opacity, 1.);
            canvas.op(&format!("/{state} gs"));
        }
        let paint = self.paint(canvas.ctm, fill.paint());
        canvas.op(&format!("{paint} scn"));
        canvas.path(path.data());
        canvas.op(if fill.rule() == FillRule::EvenOdd {
            "f*"
        } else {
            "f"
        });
        canvas.op("Q");
    }

    fn stroke(&mut self, canvas: &mut Canvas, path: &usvg::Path) {
        let Some(stroke) = path.stroke() else {
            return;
        };
        canvas.op("q");
        let opacity = stroke.opacity().get();
        if opacity < 1. {
            let state = self.alpha(1., opacity);
            canvas.op(&format!("/{state} gs"));
        }
        let paint = self.paint(canvas.ctm, stroke.paint());
        canvas.op(&format!("{} SCN", paint.stroke_ops()));
        let cap = match stroke.linecap() {
            LineCap::Butt => 0,
            LineCap::Round => 1,
            LineCap::Square => 2,
        };
        let join = match stroke.linejoin() {
            LineJoin::Miter | LineJoin::MiterClip => 0,
            LineJoin::Round => 1,
            LineJoin::Bevel => 2,
        };
        let mut line = format!(
            "{} w {cap} J {join} j {} M",
            num(stroke.width().get()),
            num(stroke.miterlimit().get())
        );
        if let Some(dashes) = stroke.dasharray() {
            let dashes: Vec<String> = dashes.iter().map(|d| num(*d)).collect();
            let _ = write!(
                line,
                " [{}] {} d",
                dashes.join(" "),
                num(stroke.dashoffset())
            );
        }
        canvas.op(&line);
        canvas.path(path.data());
        canvas.op("S");
        canvas.op("Q");
    }

    /// Colour-space and colour operands for a fill (`scn`) or stroke (`SCN`).
    fn paint(&mut self, ctm: Transform, paint: &Paint) -> PaintOps {
        let (shading, transform) = match paint {
            Paint::Color(color) => {
                let [r, g, b] = rgb(*color);
                return PaintOps::Rgb(format!("{} {} {}", num(r), num(g), num(b)));
            }
            Paint::LinearGradient(gradient) => {
                let coords = [gradient.x1(), gradient.y1(), gradient.x2(), gradient.y2()];
                let shading = dictionary! {
                    "ShadingType" => 2,
                    "ColorSpace" => "DeviceRGB",
                    "Coords" => coords.map(real).to_vec(),
                    "Function" => self.stops_function(gradient.stops()),
                    "Extend" => vec![true.into(), true.into()],
                };
                (shading, gradient.transform())
            }
            Paint::RadialGradient(gradient) => {
                let coords = [
                    gradient.fx(),
                    gradient.fy(),
                    0.,
                    gradient.cx(),
                    gradient.cy(),
                    gradient.r().get(),
                ];
                let shading = dictionary! {
                    "ShadingType" => 3,
                    "ColorSpace" => "DeviceRGB",
                    "Coords" => coords.map(real).to_vec(),
                    "Function" => self.stops_function(gradient.stops()),
                    "Extend" => vec![true.into(), true.into()],
                };
                (shading, gradient.transform())
            }
            // Rejected by `check_paint` before writing starts.
            Paint::Pattern(_) => return PaintOps::Rgb("0 0 0".into()),
        };
        let shading_id = self.document.add_object(shading);
        let pattern_id = self.document.add_object(dictionary! {
            "Type" => "Pattern",
            "PatternType" => 2,
            "Shading" => shading_id,
            "Matrix" => matrix_array(ctm.pre_concat(transform)),
        });
        let name = self.name("P");
        self.add_resource("Pattern", &name, pattern_id.into());
        PaintOps::Pattern(name)
    }

    /// Piecewise-linear RGB function over the gradient stops, padded to 0..1.
    fn stops_function(&mut self, stops: &[usvg::Stop]) -> ObjectId {
        let mut points: Vec<(f32, [f32; 3])> = stops
            .iter()
            .map(|stop| (stop.offset().get(), rgb(stop.color())))
            .collect();
        if points.is_empty() {
            points.push((0., [0.; 3]));
        }
        if points[0].0 > 0. {
            points.insert(0, (0., points[0].1));
        }
        if points[points.len() - 1].0 < 1. {
            points.push((1., points[points.len() - 1].1));
        }
        if points.len() == 1 {
            points.push((1., points[0].1));
        }
        let segment = |a: [f32; 3], b: [f32; 3]| {
            dictionary! {
                "FunctionType" => 2,
                "Domain" => vec![0.into(), 1.into()],
                "C0" => a.map(real).to_vec(),
                "C1" => b.map(real).to_vec(),
                "N" => 1,
            }
        };
        if points.len() == 2 {
            return self.document.add_object(segment(points[0].1, points[1].1));
        }
        let functions: Vec<Object> = points
            .windows(2)
            .map(|pair| Object::Dictionary(segment(pair[0].1, pair[1].1)))
            .collect();
        let bounds: Vec<Object> = points[1..points.len() - 1]
            .iter()
            .map(|(offset, _)| real(*offset))
            .collect();
        let encode: Vec<Object> = (0..functions.len())
            .flat_map(|_| [0.into(), 1.into()])
            .collect();
        self.document.add_object(dictionary! {
            "FunctionType" => 3,
            "Domain" => vec![0.into(), 1.into()],
            "Functions" => functions,
            "Bounds" => bounds,
            "Encode" => encode,
        })
    }

    fn image(
        &mut self,
        canvas: &mut Canvas,
        image: &usvg::Image,
        resources: ObjectId,
    ) -> Result<(), SvgError> {
        if !image.is_visible() {
            return Ok(());
        }
        let data = match image.kind() {
            ImageKind::SVG(tree) => return self.group(canvas, tree.root(), resources),
            ImageKind::JPEG(data) | ImageKind::PNG(data) | ImageKind::WEBP(data) => data,
            // Rejected by `check_node` before writing starts.
            ImageKind::GIF(_) => return Ok(()),
        };
        let unreadable = || SvgError::Unsupported(vec!["unreadable embedded images".into()]);
        let mut reader = image::ImageReader::new(std::io::Cursor::new(&data[..]))
            .with_guessed_format()
            .map_err(|_| unreadable())?;
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(MAX_IMAGE_PIXELS * 4);
        reader.limits(limits);
        let decoded = reader.decode().map_err(|_| unreadable())?.into_rgba8();
        let (width, height) = decoded.dimensions();
        if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
            return Err(unreadable());
        }
        let mut colour = Vec::with_capacity(decoded.len() / 4 * 3);
        let mut alpha = Vec::with_capacity(decoded.len() / 4);
        for pixel in decoded.pixels() {
            colour.extend_from_slice(&pixel.0[..3]);
            alpha.push(pixel.0[3]);
        }
        let mut dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(width),
            "Height" => i64::from(height),
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        };
        if alpha.iter().any(|a| *a < 255) {
            let mut mask = Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => i64::from(width),
                    "Height" => i64::from(height),
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 8,
                },
                alpha,
            );
            let _ = mask.compress();
            dict.set("SMask", self.document.add_object(mask));
        }
        if image.rendering_mode() == usvg::ImageRendering::OptimizeSpeed {
            dict.set("Interpolate", false);
        }
        let mut stream = Stream::new(dict, colour);
        let _ = stream.compress();
        let id = self.document.add_object(stream);
        let name = self.name("Im");
        self.add_resource("XObject", &name, id.into());
        let size = image.size();
        // The unit image square, top row first, onto (0,0)–(w,h) with y down.
        canvas.op(&format!(
            "q {} 0 0 {} 0 {} cm /{name} Do Q",
            num(size.width()),
            num(-size.height()),
            num(size.height())
        ));
        Ok(())
    }
}

enum PaintOps {
    Rgb(String),
    Pattern(String),
}

impl PaintOps {
    /// Stroke operands: the same values with `CS` instead of `cs`.
    fn stroke_ops(&self) -> String {
        match self {
            Self::Rgb(values) => format!("/DeviceRGB CS {values}"),
            Self::Pattern(name) => format!("/Pattern CS /{name}"),
        }
    }
}

impl std::fmt::Display for PaintOps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rgb(values) => write!(f, "/DeviceRGB cs {values}"),
            Self::Pattern(name) => write!(f, "/Pattern cs /{name}"),
        }
    }
}

#[cfg(test)]
#[path = "svg_tests.rs"]
mod tests;
