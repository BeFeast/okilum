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
/// Largest inflated SVGZ accepted, against gzip bombs.
const MAX_INFLATED_BYTES: u64 = 32 << 20;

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
    /// The written PDF does not look like the SVG (see [`compare_rendering`]).
    RenderMismatch(String),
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
            Self::RenderMismatch(detail) => {
                write!(f, "The PDF does not match the SVG rendering ({detail}).")
            }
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
    let inflated = inflate(input)?;
    let text = std::str::from_utf8(&inflated)
        .map_err(|_| SvgError::Malformed("the file is not UTF-8 text".into()))?;
    let scan = scan_references(text, false)?;
    if !scan.external.is_empty() {
        return Err(SvgError::ExternalResources(scan.external));
    }
    let declared = page_size_of(text)?;

    let refusals = Arc::new(Mutex::new(Refusals::default()));
    let mut options = usvg::Options {
        resources_dir: None,
        ..Default::default()
    };
    // Embedded `data:` SVGs are parsed later with the same font database,
    // so any data: image may need fonts too.
    let fonts = if scan.has_text || scan.has_data_images {
        system_fonts()
    } else {
        Fonts {
            db: Arc::clone(&options.fontdb),
            fallback: None,
        }
    };
    options.fontdb = Arc::clone(&fonts.db);
    options.font_resolver = font_resolver(fonts.fallback.clone());
    options.image_href_resolver = resolver(Arc::clone(&refusals), Some(fonts));
    let tree = Tree::from_str(text, &options).map_err(|error| {
        SvgError::Malformed(match error {
            usvg::Error::ParsingFailed(reason) => reason.to_string(),
            other => other.to_string(),
        })
    })?;
    let mut refusals = std::mem::take(&mut *refusals.lock().expect("resolver lock"));
    // The scan above should already have caught these; the resolver is the
    // second line so a missed spelling still cannot read a file.
    if !refusals.external.is_empty() {
        return Err(SvgError::ExternalResources(refusals.external));
    }

    // The page is the viewBox, one unit per point. usvg lays the tree out in
    // the width × height viewport; undo that viewBox mapping so viewBox
    // coordinates land on the page. The XML itself is parsed unchanged.
    let size = tree.size();
    let root = parse_xml(text)?;
    let root = root.root_element();
    let (width, height, content) = match root.attribute("viewBox").and_then(view_box) {
        Some(view) => {
            let viewport = (f64::from(size.width()), f64::from(size.height()));
            let to_page =
                viewport_to_view_box(view, root.attribute("preserveAspectRatio"), Some(viewport))
                    .map_err(|reason| SvgError::Unsupported(vec![reason.into()]))?
                    .expect("a viewport was given");
            (view[2], view[3], to_page)
        }
        None => (size.width(), size.height(), M64::IDENTITY),
    };
    if (width - declared.width).abs() > 0.01 || (height - declared.height).abs() > 0.01 {
        return Err(SvgError::Malformed(format!(
            "the drawing is {width} × {height} units but its viewBox or size says {} × {}",
            declared.width, declared.height
        )));
    }
    if !(1. ..=MAX_PAGE_SIDE).contains(&width) || !(1. ..=MAX_PAGE_SIDE).contains(&height) {
        return Err(SvgError::PageSize { width, height });
    }
    refusals.unsupported.extend(scan.unsupported);
    // usvg leaves out a text element it found no font for at all.
    let mut expected = scan.text;
    expected.add(std::mem::take(&mut refusals.nested_text));
    if text_nodes(tree.root()) < expected.elements {
        refusals.unsupported.insert(format!(
            "text could not be rendered: no font for \"{}\"",
            expected.sample
        ));
    }
    check_group(tree.root(), &mut refusals.unsupported);
    if !refusals.unsupported.is_empty() {
        return Err(SvgError::Unsupported(
            refusals.unsupported.into_iter().collect(),
        ));
    }

    let bytes = Writer::write(&tree, width, height, content)?;
    // Whatever the cause (a precision corner, a writer bug), a PDF that does
    // not look like the SVG is never returned.
    #[cfg(test)]
    let skip = SKIP_COMPARISON.with(std::cell::Cell::get);
    #[cfg(not(test))]
    let skip = false;
    if !skip {
        compare_rendering(&tree, content, PageSize { width, height }, &bytes)?;
    }
    Ok(SvgPdf {
        bytes,
        page: PageSize { width, height },
    })
}

/// The page an SVG converts to, read from the XML alone (not from usvg): the
/// root `viewBox` size when present, otherwise its absolute `width`/`height`
/// in CSS pixels; neither is refused. Use it to check a converted PDF.
pub fn svg_page_size(input: &[u8]) -> Result<PageSize, SvgError> {
    let inflated = inflate(input)?;
    let text = std::str::from_utf8(&inflated)
        .map_err(|_| SvgError::Malformed("the file is not UTF-8 text".into()))?;
    page_size_of(text)
}

fn page_size_of(text: &str) -> Result<PageSize, SvgError> {
    let document = parse_xml(text)?;
    let root = document.root_element();
    if let Some([_, _, width, height]) = root.attribute("viewBox").and_then(view_box) {
        return Ok(PageSize { width, height });
    }
    let length = |name: &str| match root.attribute(name) {
        None => Err(SvgError::Malformed(
            "the SVG has no viewBox and no width and height, so its page size is unknown".into(),
        )),
        Some(value) => css_length(value).ok_or_else(|| {
            SvgError::Malformed(format!("unsupported {name} {value:?} without a viewBox"))
        }),
    };
    Ok(PageSize {
        width: length("width")?,
        height: length("height")?,
    })
}

/// A valid `viewBox` (positive width and height), as usvg accepts it.
fn view_box(value: &str) -> Option<[f32; 4]> {
    let numbers: Vec<f32> = value
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|part| !part.is_empty())
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let [x, y, width, height] = <[f32; 4]>::try_from(numbers).ok()?;
    (width > 0. && height > 0. && [x, y, width, height].iter().all(|v| v.is_finite()))
        .then_some([x, y, width, height])
}

/// Most viewBox units any position may be from the origin, in the root
/// mapping. usvg stores that mapping and every path in f32 (24-bit
/// mantissa, relative step 2^-24 ≈ 6e-8), so a position of magnitude M
/// viewBox units can move by M · 6e-8: at 1e5 that is under 0.006 pt.
const MAX_VIEW_EXTENT: f64 = 1e5;
/// Viewport-to-viewBox scales kept within three orders of magnitude, so the
/// forward scale usvg rounds and its inverse stay well conditioned.
const SCALE_RANGE: std::ops::RangeInclusive<f64> = 1e-3..=1e3;
/// Largest viewBox origin or size.
const MAX_VIEW_BOX: f64 = 1e6;
/// Largest viewBox origin relative to its size: beyond it the origin's f32
/// step (origin · 6e-8) exceeds 6e-4 of the page.
const MAX_ORIGIN_TO_SIZE: f64 = 1e4;

const SCALE_TOO_EXTREME: &str = "viewBox/viewport scale too extreme to convert precisely";
const VIEW_BOX_TOO_LARGE: &str = "viewBox coordinates too large to convert precisely";
const ORIGIN_TOO_FAR: &str = "viewBox origin too far from its size to convert precisely";
const VIEWPORT_TOO_LARGE: &str = "viewport too large for its viewBox to convert precisely";

/// The inverse of usvg's viewBox → viewport mapping (SVG
/// `preserveAspectRatio`), then the viewBox origin moved to the page corner:
/// tree coordinates to viewBox-relative page coordinates, in f64.
///
/// Refuses geometry that usvg's f32 transforms cannot carry precisely
/// (see the limits above). Without a `viewport` (an embedded SVG, whose
/// placement is not known here) only the viewBox itself is checked and no
/// mapping is returned.
fn viewport_to_view_box(
    view: [f32; 4],
    aspect: Option<&str>,
    viewport: Option<(f64, f64)>,
) -> Result<Option<M64>, &'static str> {
    let [x, y, width, height] = view.map(f64::from);
    if [x, y, width, height].iter().any(|v| v.abs() > MAX_VIEW_BOX) {
        return Err(VIEW_BOX_TOO_LARGE);
    }
    if x.abs().max(y.abs()) > MAX_ORIGIN_TO_SIZE * width.min(height) {
        return Err(ORIGIN_TOO_FAR);
    }
    let Some((viewport_width, viewport_height)) = viewport else {
        return Ok(None);
    };
    let (sx, sy) = (viewport_width / width, viewport_height / height);
    let mut words = aspect
        .unwrap_or("")
        .split_whitespace()
        .filter(|word| *word != "defer");
    let align = words.next().unwrap_or("xMidYMid");
    let slice = words.next() == Some("slice");
    // viewport = scale · view + offset
    let (scale_x, scale_y, offset_x, offset_y) = if align == "none" {
        (sx, sy, -x * sx, -y * sy)
    } else {
        let scale = if slice { sx.max(sy) } else { sx.min(sy) };
        let factor = |min: &str, mid: &str| {
            if align.contains(min) {
                0.
            } else if align.contains(mid) {
                0.5
            } else {
                1.
            }
        };
        (
            scale,
            scale,
            -x * scale + factor("xMin", "xMid") * (viewport_width - width * scale),
            -y * scale + factor("YMin", "YMid") * (viewport_height - height * scale),
        )
    };
    if !(SCALE_RANGE.contains(&scale_x) && SCALE_RANGE.contains(&scale_y)) {
        return Err(SCALE_TOO_EXTREME);
    }
    // Everything usvg positions, in viewBox units: the viewport and the
    // alignment offset (a centred 1e12-wide viewport puts the drawing at
    // 5e11, where f32 cannot keep a 10-unit offset).
    let extent = [
        viewport_width / scale_x,
        viewport_height / scale_y,
        offset_x.abs() / scale_x,
        offset_y.abs() / scale_y,
    ];
    if extent
        .iter()
        .any(|v| !v.is_finite() || *v > MAX_VIEW_EXTENT)
    {
        return Err(VIEWPORT_TOO_LARGE);
    }
    // page = view − origin = (viewport − offset) / scale − origin
    Ok(Some(M64([
        1. / scale_x,
        0.,
        0.,
        1. / scale_y,
        -offset_x / scale_x - x,
        -offset_y / scale_y - y,
    ])))
}

/// An affine transform `[a b c d e f]` (PDF order) in f64, so every
/// transform Okilum composes keeps full precision until it is written.
#[derive(Clone, Copy, Debug, PartialEq)]
struct M64([f64; 6]);

impl M64 {
    const IDENTITY: Self = Self([1., 0., 0., 1., 0., 0.]);

    fn from_skia(t: Transform) -> Self {
        Self([t.sx, t.ky, t.kx, t.sy, t.tx, t.ty].map(f64::from))
    }

    fn is_identity(self) -> bool {
        self == Self::IDENTITY
    }

    /// `self` after `inner`: `inner` maps first.
    fn pre_concat(self, inner: Self) -> Self {
        let [a, b, c, d, e, f] = self.0;
        let [ia, ib, ic, id, ie, iff] = inner.0;
        Self([
            a * ia + c * ib,
            b * ia + d * ib,
            a * ic + c * id,
            b * ic + d * id,
            a * ie + c * iff + e,
            b * ie + d * iff + f,
        ])
    }

    fn invert(self) -> Option<Self> {
        let [a, b, c, d, e, f] = self.0;
        let det = a * d - b * c;
        if det == 0. || !det.is_finite() {
            return None;
        }
        Some(Self([
            d / det,
            -b / det,
            -c / det,
            a / det,
            (c * f - d * e) / det,
            (b * e - a * f) / det,
        ]))
    }

    fn map(self, x: f64, y: f64) -> (f64, f64) {
        let [a, b, c, d, e, f] = self.0;
        (a * x + c * y + e, b * x + d * y + f)
    }
}

/// An absolute CSS length in pixels (96 per inch).
fn css_length(value: &str) -> Option<f32> {
    let value = value.trim();
    let split = value
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E')))
        .unwrap_or(value.len());
    let (number, unit) = value.split_at(split);
    let number: f32 = number.parse().ok()?;
    let scale = match unit.trim() {
        "" | "px" => 1.,
        "in" => 96.,
        "cm" => 96. / 2.54,
        "mm" => 96. / 25.4,
        "pt" => 4. / 3.,
        "pc" => 16.,
        _ => return None,
    };
    let length = number * scale;
    length.is_finite().then_some(length)
}

/// Gzip input inflated with a hard output cap; anything else as is.
fn inflate(input: &[u8]) -> Result<std::borrow::Cow<'_, [u8]>, SvgError> {
    use std::io::Read;
    if !input.starts_with(&[0x1f, 0x8b]) {
        return Ok(input.into());
    }
    let mut output = Vec::new();
    flate2::read::GzDecoder::new(input)
        .take(MAX_INFLATED_BYTES + 1)
        .read_to_end(&mut output)
        .map_err(|error| SvgError::Malformed(format!("broken SVGZ compression ({error})")))?;
    if output.len() as u64 > MAX_INFLATED_BYTES {
        return Err(SvgError::Malformed(format!(
            "the SVGZ expands to more than {} MiB",
            MAX_INFLATED_BYTES >> 20
        )));
    }
    Ok(output.into())
}

/// What the href resolvers refused while usvg parsed the tree.
#[derive(Default)]
struct Refusals {
    external: Vec<String>,
    unsupported: BTreeSet<String>,
    /// Drawable `<text>` elements in embedded SVGs, with a sample of their text.
    nested_text: TextCount,
}

/// Drawable `<text>` elements in the XML and the start of their text.
#[derive(Default)]
struct TextCount {
    elements: usize,
    sample: String,
}

impl TextCount {
    fn add(&mut self, other: TextCount) {
        self.elements += other.elements;
        if self.sample.chars().count() < 12 {
            self.sample.push_str(&other.sample);
        }
    }
}

/// Installed fonts and the family used when none of an element's
/// `font-family` entries is installed.
#[derive(Clone)]
struct Fonts {
    db: Arc<usvg::fontdb::Database>,
    fallback: Option<String>,
}

fn system_fonts() -> Fonts {
    use usvg::fontdb::{Family, Query};
    let mut db = usvg::fontdb::Database::new();
    db.load_system_fonts();
    let installed = |family: Family<'_>| {
        db.query(&Query {
            families: &[family],
            ..Default::default()
        })
        .is_some()
    };
    let fallback = [
        "DejaVu Serif",
        "Liberation Serif",
        "Noto Serif",
        "DejaVu Sans",
        "Liberation Sans",
        "Noto Sans",
        "Arial",
        "Helvetica",
    ]
    .iter()
    .find(|name| installed(Family::Name(name)))
    .map(|name| (*name).to_owned())
    .or_else(|| {
        db.faces()
            .find_map(|face| face.families.first().map(|(name, _)| name.clone()))
    });
    Fonts {
        db: Arc::new(db),
        fallback,
    }
}

/// usvg's font selection in CSS order: the first `font-family` entry, named
/// or generic, that resolves to an installed face wins. usvg's own selector
/// queries the whole list at once with serif appended, and fontdb maps
/// serif to "Times New Roman" whether installed or not; without it text is
/// dropped. Only when no entry is installed, the serif generic and then an
/// installed fallback family are used.
fn font_resolver(fallback: Option<String>) -> usvg::FontResolver<'static> {
    use usvg::fontdb::{Family, Query, Stretch, Style, Weight};
    use usvg::{FontFamily, FontStretch, FontStyle};
    usvg::FontResolver {
        select_font: Box::new(move |font, db| {
            let stretch = match font.stretch() {
                FontStretch::UltraCondensed => Stretch::UltraCondensed,
                FontStretch::ExtraCondensed => Stretch::ExtraCondensed,
                FontStretch::Condensed => Stretch::Condensed,
                FontStretch::SemiCondensed => Stretch::SemiCondensed,
                FontStretch::Normal => Stretch::Normal,
                FontStretch::SemiExpanded => Stretch::SemiExpanded,
                FontStretch::Expanded => Stretch::Expanded,
                FontStretch::ExtraExpanded => Stretch::ExtraExpanded,
                FontStretch::UltraExpanded => Stretch::UltraExpanded,
            };
            let style = match font.style() {
                FontStyle::Normal => Style::Normal,
                FontStyle::Italic => Style::Italic,
                FontStyle::Oblique => Style::Oblique,
            };
            let query = |family: Family<'_>| {
                db.query(&Query {
                    families: &[family],
                    weight: Weight(font.weight()),
                    stretch,
                    style,
                })
            };
            font.families()
                .iter()
                .find_map(|family| {
                    query(match family {
                        FontFamily::Serif => Family::Serif,
                        FontFamily::SansSerif => Family::SansSerif,
                        FontFamily::Cursive => Family::Cursive,
                        FontFamily::Fantasy => Family::Fantasy,
                        FontFamily::Monospace => Family::Monospace,
                        FontFamily::Named(name) => Family::Name(name),
                    })
                })
                .or_else(|| query(Family::Serif))
                .or_else(|| {
                    fallback
                        .as_deref()
                        .and_then(|name| query(Family::Name(name)))
                })
        }),
        select_fallback: usvg::FontResolver::default_fallback_selector(),
    }
}

/// `<text>` nodes usvg kept, including inside embedded SVG images.
fn text_nodes(group: &Group) -> usize {
    group
        .children()
        .iter()
        .map(|node| match node {
            Node::Group(group) => text_nodes(group),
            Node::Text(_) => 1,
            Node::Image(image) => match image.kind() {
                ImageKind::SVG(tree) => text_nodes(tree.root()),
                _ => 0,
            },
            Node::Path(_) => 0,
        })
        .sum()
}

/// Rendered `<text>` elements: with visible characters, outside
/// definitions and not hidden with `display="none"`.
fn count_text(document: &usvg::roxmltree::Document<'_>) -> TextCount {
    let mut count = TextCount::default();
    for node in document
        .descendants()
        .filter(|node| node.has_tag_name(("http://www.w3.org/2000/svg", "text")))
    {
        let hidden = node.ancestors().any(|ancestor| {
            matches!(
                ancestor.tag_name().name(),
                "defs" | "clipPath" | "mask" | "pattern" | "symbol" | "marker" | "switch"
            ) || ancestor.attribute("display") == Some("none")
        });
        let content: String = node
            .descendants()
            .filter(|child| child.is_text())
            .filter_map(|child| child.text())
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if hidden || content.is_empty() {
            continue;
        }
        count.elements += 1;
        if count.sample.chars().count() < 12 {
            count.sample.push_str(&content);
        }
    }
    count.sample = count.sample.chars().take(12).collect();
    count
}

const NESTED_IMAGES: &str = "images inside embedded SVG images";
const UNREADABLE_IMAGES: &str = "unreadable embedded images";
const UNSUPPORTED_FORMATS: &str = "embedded images in formats other than PNG, JPEG, WebP or SVG";

/// usvg's image resolvers, replaced: file and URL hrefs are recorded and
/// never read; `data:` rasters are kept; a `data:` SVG is scanned like the
/// outer file and parsed with resolvers that refuse every image, since usvg
/// would drop them silently. `fonts` is `None` inside an embedded SVG.
fn resolver(
    refusals: Arc<Mutex<Refusals>>,
    fonts: Option<Fonts>,
) -> usvg::ImageHrefResolver<'static> {
    let strings = Arc::clone(&refusals);
    let nested = fonts.is_none();
    usvg::ImageHrefResolver {
        resolve_string: Box::new(move |href, _| {
            let mut refusals = strings.lock().expect("resolver lock");
            if nested {
                refusals.unsupported.insert(NESTED_IMAGES.into());
            }
            if !refusals.external.iter().any(|known| known == href) {
                refusals.external.push(href.to_owned());
            }
            None
        }),
        resolve_data: Box::new(move |mime, data, _| {
            if nested {
                refusals
                    .lock()
                    .expect("resolver lock")
                    .unsupported
                    .insert(NESTED_IMAGES.into());
                return None;
            }
            let raster = match mime {
                "image/jpg" | "image/jpeg" => Some(ImageKind::JPEG(data.clone())),
                "image/png" => Some(ImageKind::PNG(data.clone())),
                "image/gif" => Some(ImageKind::GIF(data.clone())),
                "image/webp" => Some(ImageKind::WEBP(data.clone())),
                "image/svg+xml" => None,
                "text/plain" => sniff_raster(&data),
                _ => {
                    refusals
                        .lock()
                        .expect("resolver lock")
                        .unsupported
                        .insert(UNSUPPORTED_FORMATS.into());
                    return None;
                }
            };
            if raster.is_some() {
                return raster;
            }
            let fonts = fonts.clone().expect("outer resolver has fonts");
            nested_svg(&data, fonts, &refusals)
        }),
    }
}

fn sniff_raster(data: &Arc<Vec<u8>>) -> Option<ImageKind> {
    let bytes = &data[..];
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(ImageKind::JPEG(data.clone()))
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageKind::PNG(data.clone()))
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(ImageKind::GIF(data.clone()))
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageKind::WEBP(data.clone()))
    } else {
        None
    }
}

/// An SVG embedded as a `data:` image, checked like the outer document.
fn nested_svg(data: &[u8], fonts: Fonts, refusals: &Arc<Mutex<Refusals>>) -> Option<ImageKind> {
    let unreadable = || {
        refusals
            .lock()
            .expect("resolver lock")
            .unsupported
            .insert("unreadable embedded SVG images".into());
        None
    };
    let Ok(inflated) = inflate(data) else {
        return unreadable();
    };
    let Ok(text) = std::str::from_utf8(&inflated) else {
        return unreadable();
    };
    let Ok(scan) = scan_references(text, true) else {
        return unreadable();
    };
    {
        let mut shared = refusals.lock().expect("resolver lock");
        for reference in scan.external {
            if !shared.external.contains(&reference) {
                shared.external.push(reference);
            }
        }
        shared.unsupported.extend(scan.unsupported);
        shared.nested_text.add(scan.text);
    }
    let mut options = usvg::Options {
        resources_dir: None,
        fontdb: fonts.db,
        font_resolver: font_resolver(fonts.fallback),
        ..Default::default()
    };
    options.image_href_resolver = resolver(Arc::clone(refusals), None);
    match Tree::from_str(text, &options) {
        Ok(tree) => Some(ImageKind::SVG(tree)),
        Err(_) => unreadable(),
    }
}

struct Scan {
    external: Vec<String>,
    unsupported: BTreeSet<String>,
    has_text: bool,
    has_data_images: bool,
    text: TextCount,
}

fn parse_xml(text: &str) -> Result<usvg::roxmltree::Document<'_>, SvgError> {
    let options = usvg::roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    usvg::roxmltree::Document::parse_with_options(text, options)
        .map_err(|error| SvgError::Malformed(error.to_string()))
}

/// List every reference to something outside the input bytes, and features
/// usvg would accept but silently change. In an embedded SVG (`nested`),
/// usvg drops every image, so each `<image>` is refused.
fn scan_references(text: &str, nested: bool) -> Result<Scan, SvgError> {
    let document = parse_xml(text)?;
    let mut external = Vec::new();
    let mut unsupported = BTreeSet::new();
    let mut has_text = false;
    let mut add = |reference: &str| {
        let reference = reference.trim().to_owned();
        if !external.contains(&reference) {
            external.push(reference);
        }
    };
    let mut has_data_images = false;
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
        if nested && matches!(name, "image" | "feImage") {
            unsupported.insert(NESTED_IMAGES.into());
        }
        // Text that cannot be counted from the XML is refused, so the
        // source text count always matches what usvg keeps.
        if let Some(view) = node.attribute("viewBox").and_then(view_box) {
            // Elements other than the outer root map their viewBox with
            // usvg's f32 transforms too; check what is known here.
            let viewport = if node == document.root_element() && !nested {
                None
            } else {
                match (
                    node.attribute("width").and_then(css_length),
                    node.attribute("height").and_then(css_length),
                ) {
                    (Some(w), Some(h)) => Some((f64::from(w), f64::from(h))),
                    _ => None,
                }
            };
            if let Err(reason) =
                viewport_to_view_box(view, node.attribute("preserveAspectRatio"), viewport)
            {
                unsupported.insert(reason.into());
            }
        }
        for attribute in node.attributes() {
            if GEOMETRY_ATTRIBUTES.contains(&attribute.name())
                && numbers(attribute.value()).any(|n| n.abs() > MAX_COORDINATE)
            {
                unsupported.insert(COORDINATES_TOO_LARGE.into());
            }
        }
        if name == "switch" {
            unsupported.insert("switch elements".into());
        }
        if name == "use" && uses_text(&document, node) {
            unsupported.insert("text reused with use elements".into());
        }
        for attribute in node.attributes() {
            let value = attribute.value();
            // A hyperlink is followed only on click, never while drawing.
            if attribute.name() == "href" && name != "a" && !is_local(value) {
                add(value);
            }
            if attribute.name() == "href"
                && matches!(name, "image" | "feImage")
                && !value.trim().starts_with('#')
            {
                has_data_images = true;
                // usvg drops a data: URI or raster it cannot read without a word.
                if let Err(problem) = check_data_image(value.trim()) {
                    unsupported.insert(problem.into());
                }
            }
            for target in css_urls(value) {
                add(&target);
            }
            if (attribute.name() == "stroke-linejoin" && value.trim() == "arcs")
                || (attribute.name() == "style" && css_has_arcs_join(value))
            {
                unsupported.insert(ARCS_JOIN.into());
            }
        }
        if name == "style" {
            let css: String = node.children().filter_map(|child| child.text()).collect();
            for target in css_urls(&css).into_iter().chain(css_imports(&css)) {
                add(&target);
            }
            if css_has_arcs_join(&css) {
                unsupported.insert(ARCS_JOIN.into());
            }
        }
    }
    Ok(Scan {
        external,
        unsupported,
        has_text,
        has_data_images,
        text: count_text(&document),
    })
}

const ARCS_JOIN: &str = "arcs line joins";

/// Whether a `<use>` element references a subtree that contains `<text>`.
fn uses_text(
    document: &usvg::roxmltree::Document<'_>,
    node: usvg::roxmltree::Node<'_, '_>,
) -> bool {
    // Both `href` and `xlink:href` are checked: usvg prefers xlink:href,
    // and either may point at text.
    node.attributes()
        .filter(|attribute| attribute.name() == "href")
        .filter_map(|attribute| attribute.value().trim().strip_prefix('#'))
        .any(|id| {
            document
                .descendants()
                .find(|candidate| candidate.attribute("id") == Some(id))
                .is_some_and(|target| {
                    target
                        .descendants()
                        .any(|child| child.tag_name().name() == "text")
                })
        })
}

/// A `data:` image usvg will draw: decodable, and if a raster, of the
/// format its MIME type names with a non-zero, bounded size. GIF, which
/// usvg also drops when unreadable, is refused outright.
fn check_data_image(href: &str) -> Result<(), &'static str> {
    let Ok(url) = data_url::DataUrl::process(href) else {
        // Not a data: URI; the external scan lists it.
        return Ok(());
    };
    let mime = format!(
        "{}/{}",
        url.mime_type().type_.as_str(),
        url.mime_type().subtype.as_str()
    );
    let (bytes, _) = url.decode_to_vec().map_err(|_| UNREADABLE_IMAGES)?;
    let expected = match mime.as_str() {
        "image/png" => image::ImageFormat::Png,
        "image/jpg" | "image/jpeg" => image::ImageFormat::Jpeg,
        "image/webp" => image::ImageFormat::WebP,
        "image/gif" => return Err("GIF images"),
        "image/svg+xml" => return Ok(()),
        "text/plain" => match image::guess_format(&bytes) {
            Ok(image::ImageFormat::Gif) => return Err("GIF images"),
            Ok(
                format @ (image::ImageFormat::Png
                | image::ImageFormat::Jpeg
                | image::ImageFormat::WebP),
            ) => format,
            // Anything else is tried as an SVG, which checks itself.
            _ => return Ok(()),
        },
        _ => return Err(UNSUPPORTED_FORMATS),
    };
    let reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|_| UNREADABLE_IMAGES)?;
    if reader.format() != Some(expected) {
        return Err(UNREADABLE_IMAGES);
    }
    let (width, height) = reader.into_dimensions().map_err(|_| UNREADABLE_IMAGES)?;
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
        return Err(UNREADABLE_IMAGES);
    }
    Ok(())
}

/// usvg ignores `stroke-linejoin: arcs` and strokes with the inherited join.
fn css_has_arcs_join(css: &str) -> bool {
    let compact: String = css
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    compact.contains("stroke-linejoin:arcs")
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

fn check_group(group: &Group, unsupported: &mut BTreeSet<String>) {
    if group.mask().is_some() {
        unsupported.insert("masks".into());
    }
    if !group.filters().is_empty() {
        unsupported.insert("filters".into());
    }
    if group.blend_mode() != BlendMode::Normal {
        unsupported.insert("blend modes".into());
    }
    if let Some(clip) = group.clip_path() {
        check_clip(clip, unsupported);
    }
    for node in group.children() {
        check_node(node, unsupported);
    }
}

fn check_clip(clip: &usvg::ClipPath, unsupported: &mut BTreeSet<String>) {
    let mut shapes = Vec::new();
    if !clip_shapes(clip.root(), clip.transform(), &mut shapes) || shapes.len() > 1 {
        unsupported.insert("clip paths with several shapes".into());
    }
    if let Some(inner) = clip.clip_path() {
        check_clip(inner, unsupported);
    }
}

fn check_node(node: &Node, unsupported: &mut BTreeSet<String>) {
    match node {
        Node::Group(group) => check_group(group, unsupported),
        Node::Path(path) => {
            if path
                .stroke()
                .is_some_and(|stroke| stroke.linejoin() == LineJoin::MiterClip)
            {
                unsupported.insert("miter-clip line joins".into());
            }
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
                unsupported.insert("GIF images".into());
            }
            ImageKind::SVG(tree) => check_group(tree.root(), unsupported),
            ImageKind::JPEG(_) | ImageKind::PNG(_) | ImageKind::WEBP(_) => {}
        },
        Node::Text(text) => {
            if let Some(missing) = missing_glyphs(text) {
                unsupported.insert(format!(
                    "text could not be rendered: no font for \"{missing}\""
                ));
            }
            check_group(text.flattened(), unsupported);
        }
    }
}

/// The text of every glyph drawn with glyph 0 (`.notdef`): no available
/// font has it. Checked per glyph id, so a cluster cannot hide one.
fn missing_glyphs(text: &usvg::Text) -> Option<String> {
    let mut missing = String::new();
    let mut count = 0;
    for glyph in text
        .layouted()
        .iter()
        .flat_map(|span| &span.positioned_glyphs)
    {
        if glyph.id.0 != 0 {
            continue;
        }
        count += 1;
        for c in glyph.text.chars() {
            if !missing.contains(c) && missing.chars().count() < 12 {
                missing.push(c);
            }
        }
    }
    (count > 0).then(|| {
        if missing.is_empty() {
            "?".into()
        } else {
            missing
        }
    })
}

fn check_paint(paint: &Paint, unsupported: &mut BTreeSet<String>) {
    let base: &usvg::BaseGradient = match paint {
        Paint::Color(_) => return,
        Paint::Pattern(_) => {
            unsupported.insert("pattern fills".into());
            return;
        }
        Paint::LinearGradient(gradient) => gradient,
        Paint::RadialGradient(gradient) => gradient,
    };
    if base.spread_method() != SpreadMethod::Pad {
        unsupported.insert("repeating gradients".into());
    }
    if base.stops().iter().any(|stop| stop.opacity().get() < 1.) {
        unsupported.insert("transparent gradient stops".into());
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
    ctm: M64,
    /// `ctm` at each open `q`, restored by the matching `Q`.
    saved: Vec<M64>,
}

impl Canvas {
    fn new(ctm: M64) -> Self {
        Self {
            ops: String::new(),
            ctm,
            saved: Vec::new(),
        }
    }

    fn save(&mut self) {
        self.op("q");
        self.saved.push(self.ctm);
    }

    fn restore(&mut self) {
        self.op("Q");
        self.ctm = self.saved.pop().expect("Q matches a q");
    }

    fn op(&mut self, text: &str) {
        self.ops.push_str(text);
        self.ops.push('\n');
    }

    /// A usvg transform, written with its exact f32 values.
    fn concat(&mut self, transform: Transform) {
        if !transform.is_identity() {
            let line = format!("{} cm", matrix(transform));
            self.op(&line);
            self.ctm = self.ctm.pre_concat(M64::from_skia(transform));
        }
    }

    /// A transform Okilum computed, written from its f64 values.
    fn concat64(&mut self, transform: M64) {
        if !transform.is_identity() {
            let line = format!("{} cm", transform.0.map(num64).join(" "));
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

/// A PDF number: Rust's shortest round-trip spelling, which never uses an
/// exponent (PDF has none). Fixed decimals would turn 1/600 into 1/588.
fn num(value: f32) -> String {
    if !value.is_finite() || value == 0. {
        return "0".into();
    }
    value.to_string()
}

/// [`num`] for f64: Rust's shortest round-trip f64 spelling, no exponent.
fn num64(value: f64) -> String {
    if !value.is_finite() || value == 0. {
        return "0".into();
    }
    value.to_string()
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

/// lopdf stores PDF reals as f32, so a pattern matrix is rounded once here,
/// after composing in f64. The rendering comparison before publication
/// catches a gradient this moves visibly.
fn matrix_array(t: M64) -> Object {
    Object::Array(t.0.map(|v| real(v as f32)).to_vec())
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
    /// Visible paths written so far (test seam index).
    paths: usize,
    page: (f32, f32),
}

impl Writer {
    /// `content` maps tree coordinates to page coordinates (y down).
    fn write(tree: &Tree, width: f32, height: f32, content: M64) -> Result<Vec<u8>, SvgError> {
        let mut writer = Writer {
            document: Document::with_version("1.7"),
            resources: Dictionary::new(),
            ext_gstates: Vec::new(),
            counter: 0,
            paths: 0,
            page: (width, height),
        };
        let resources_id = writer.document.new_object_id();
        // SVG has y down from the top-left corner; PDF has y up from the bottom-left.
        let flip = Transform::from_row(1., 0., 0., -1., 0., height);
        let mut canvas = Canvas::new(M64::IDENTITY);
        canvas.concat(flip);
        if !content.is_identity() {
            // The viewport may extend past the viewBox; the page shows the viewBox.
            canvas.op(&format!("0 0 {} {} re W n", num(width), num(height)));
        }
        canvas.concat64(content);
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
        canvas.save();
        canvas.concat(group.transform());
        if let Some(clip) = group.clip_path() {
            self.clip(canvas, clip);
        }
        let opacity = group.opacity().get();
        if opacity < 1. {
            // Group opacity applies to the composited children, so they go
            // into a transparency group drawn once with that alpha.
            let Some(bbox) = self.visible_box(canvas.ctm) else {
                canvas.restore();
                return Ok(());
            };
            let mut inner = Canvas::new(M64::IDENTITY);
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
        canvas.restore();
        Ok(())
    }

    /// The page rectangle in the coordinates of `ctm`, for a form BBox.
    fn visible_box(&self, ctm: M64) -> Option<Vec<Object>> {
        let inverse = ctm.invert()?;
        let (w, h) = (f64::from(self.page.0), f64::from(self.page.1));
        let corners = [(0., 0.), (w, 0.), (0., h), (w, h)].map(|(x, y)| inverse.map(x, y));
        let xs = corners.map(|p| p.0);
        let ys = corners.map(|p| p.1);
        let min = |v: [f64; 4]| v.into_iter().fold(f64::INFINITY, f64::min);
        let max = |v: [f64; 4]| v.into_iter().fold(f64::NEG_INFINITY, f64::max);
        // Whole units outward plus one of slack, then rounded outward again
        // to f32 (lopdf's real), so the box never cuts into its content.
        let bbox = [
            (min(xs) - 1.).floor(),
            (min(ys) - 1.).floor(),
            (max(xs) + 1.).ceil(),
            (max(ys) + 1.).ceil(),
        ];
        bbox.iter().all(|v| v.is_finite()).then(|| {
            vec![
                real(f32_down(bbox[0])),
                real(f32_down(bbox[1])),
                real(f32_up(bbox[2])),
                real(f32_up(bbox[3])),
            ]
        })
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
        let index = self.paths;
        self.paths += 1;
        #[cfg(test)]
        if DROP_PATH.with(std::cell::Cell::get) == Some(index) {
            return;
        }
        let _ = index;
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
        canvas.save();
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
        canvas.restore();
    }

    fn stroke(&mut self, canvas: &mut Canvas, path: &usvg::Path) {
        let Some(stroke) = path.stroke() else {
            return;
        };
        canvas.save();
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
            // MiterClip is refused by `check_node` before writing starts.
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
        canvas.restore();
    }

    /// Colour-space and colour operands for a fill (`scn`) or stroke (`SCN`).
    fn paint(&mut self, ctm: M64, paint: &Paint) -> PaintOps {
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
            "Matrix" => matrix_array(ctm.pre_concat(M64::from_skia(transform))),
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
        let unreadable = || SvgError::Unsupported(vec![UNREADABLE_IMAGES.into()]);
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

fn f32_down(value: f64) -> f32 {
    let rounded = value as f32;
    if f64::from(rounded) > value {
        rounded.next_down()
    } else {
        rounded
    }
}

fn f32_up(value: f64) -> f32 {
    let rounded = value as f32;
    if f64::from(rounded) < value {
        rounded.next_up()
    } else {
        rounded
    }
}

/// Largest coordinate, length or transform operand accepted anywhere in the
/// SVG, in user units. usvg composes transforms, nested viewports and paths
/// in f32 (relative step 2^-24 ≈ 6e-8) before Okilum sees them, so an
/// offset next to a value of 1e8 can vanish (a nested `<svg x="268435456">`
/// swallows a 10-unit viewBox origin). At 1e5 the f32 step is under 0.01.
const MAX_COORDINATE: f64 = 1e5;
const COORDINATES_TOO_LARGE: &str =
    "coordinates beyond ±100000 units, which cannot be converted precisely";

const GEOMETRY_ATTRIBUTES: &[&str] = &[
    "x",
    "y",
    "x1",
    "y1",
    "x2",
    "y2",
    "cx",
    "cy",
    "r",
    "rx",
    "ry",
    "fx",
    "fy",
    "fr",
    "dx",
    "dy",
    "width",
    "height",
    "d",
    "points",
    "transform",
    "gradientTransform",
    "patternTransform",
    "viewBox",
    "stroke-width",
    "stroke-dashoffset",
    "stroke-dasharray",
    "font-size",
    "refX",
    "refY",
    "markerWidth",
    "markerHeight",
    "startOffset",
    "textLength",
];

/// Every number in an attribute value (path data, lists, transforms).
fn numbers(value: &str) -> impl Iterator<Item = f64> + '_ {
    let bytes = value.as_bytes();
    let mut at = 0;
    std::iter::from_fn(move || {
        while at < bytes.len() {
            let start = at;
            let mut end = at;
            if matches!(bytes[end], b'+' | b'-') {
                end += 1;
            }
            let digits_start = end;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end < bytes.len() && bytes[end] == b'.' {
                end += 1;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
            }
            let mantissa = &value[digits_start..end];
            if mantissa.is_empty() || mantissa == "." {
                at = start + 1;
                continue;
            }
            if end < bytes.len() && matches!(bytes[end], b'e' | b'E') {
                let mut exponent = end + 1;
                if exponent < bytes.len() && matches!(bytes[exponent], b'+' | b'-') {
                    exponent += 1;
                }
                let digits = exponent;
                while exponent < bytes.len() && bytes[exponent].is_ascii_digit() {
                    exponent += 1;
                }
                if exponent > digits {
                    end = exponent;
                }
            }
            at = end;
            if let Ok(number) = value[start..end].parse::<f64>() {
                return Some(number);
            }
        }
        None
    })
}

/// Pixels per point of the comparison renders, and their longest side.
const COMPARE_PX_PER_PT: f32 = 2.;
const COMPARE_MAX_SIDE: f32 = 4096.;
/// A pixel has ink when a channel is this far from white.
const INK_LEVEL: u8 = 40;
/// Neighbouring pixels closer than this belong to one flat area.
const EDGE_LEVEL: u8 = 24;
/// Pixels this close to an edge are anti-aliasing territory and not compared.
const EDGE_MARGIN: usize = 2;
/// Two renders disagree on a pixel when a channel differs by more than this.
const MISMATCH_LEVEL: u8 = 64;
/// Disagreeing pixels tolerated before the PDF is refused.
const MISMATCH_LIMIT: usize = 4;

#[cfg(test)]
thread_local! {
    /// Leave out the visible path with this index when writing (test seam).
    pub(super) static DROP_PATH: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    /// Skip the rendering comparison (timing test only).
    pub(super) static SKIP_COMPARISON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Render the usvg tree with resvg and the written PDF with PDFium at the
/// same size, and refuse the PDF when either has ink in a flat area where
/// the other shows something else: content missing from the PDF, or drawn
/// where the SVG has none. Anti-aliased edges (pixels within
/// [`EDGE_MARGIN`] of a colour change) are not compared.
fn compare_rendering(
    tree: &Tree,
    content: M64,
    page: PageSize,
    pdf: &[u8],
) -> Result<(), SvgError> {
    let failed = |what: &str| {
        SvgError::RenderMismatch(format!("{what} could not be rendered for comparison"))
    };
    let scale = COMPARE_PX_PER_PT.min(COMPARE_MAX_SIDE / page.width.max(page.height));
    let px_width = ((page.width * scale).round() as u32).max(1);
    let document = crate::PdfDocument::open(pdf.to_vec(), None).map_err(|_| failed("the PDF"))?;
    let bitmap = document
        .render_for_verification(0, px_width)
        .ok_or_else(|| failed("the PDF"))?;
    let (width, height) = (bitmap.width, bitmap.height);
    let mut pixmap =
        resvg::tiny_skia::Pixmap::new(width, height).ok_or_else(|| failed("the SVG"))?;
    let (sx, sy) = (
        f64::from(width) / f64::from(page.width),
        f64::from(height) / f64::from(page.height),
    );
    let [a, b, c, d, e, f] = M64([sx, 0., 0., sy, 0., 0.])
        .pre_concat(content)
        .0
        .map(|v| v as f32);
    resvg::render(
        tree,
        resvg::tiny_skia::Transform::from_row(a, b, c, d, e, f),
        &mut pixmap.as_mut(),
    );
    // Premultiplied RGBA over a white page, as PDFium draws it.
    let svg: Vec<[u8; 3]> = pixmap
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| [0, 1, 2].map(|i| (u16::from(p[i]) + 255 - u16::from(p[3])).min(255) as u8))
        .collect();
    let rendered: Vec<[u8; 3]> = bitmap
        .bgra
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| [p[2], p[1], p[0]])
        .collect();
    let (width, height) = (width as usize, height as usize);
    let to_points = |(x, y): (usize, usize)| (x as f32 / sx as f32, y as f32 / sy as f32);
    for (reference, other, what) in [(&svg, &rendered, "missing"), (&rendered, &svg, "extra")] {
        let (count, near) = disagreement(reference, other, width, height);
        if count > MISMATCH_LIMIT {
            let (x, y) = to_points(near);
            return Err(SvgError::RenderMismatch(format!(
                "{count} px {what} near {x:.0}, {y:.0} pt"
            )));
        }
    }
    Ok(())
}

fn channel_distance(a: [u8; 3], b: [u8; 3]) -> u8 {
    (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap_or(0)
}

/// Pixels with ink in a flat area of `reference` that `other` draws
/// differently, and the first such pixel.
fn disagreement(
    reference: &[[u8; 3]],
    other: &[[u8; 3]],
    width: usize,
    height: usize,
) -> (usize, (usize, usize)) {
    // Edge pixels of the reference, widened by EDGE_MARGIN in both axes.
    let mut edge = vec![false; width * height];
    for y in 0..height {
        for x in 0..width {
            let here = reference[y * width + x];
            let differs = |nx: usize, ny: usize| {
                channel_distance(here, reference[ny * width + nx]) > EDGE_LEVEL
            };
            edge[y * width + x] = (x > 0 && differs(x - 1, y))
                || (x + 1 < width && differs(x + 1, y))
                || (y > 0 && differs(x, y - 1))
                || (y + 1 < height && differs(x, y + 1));
        }
    }
    let mut wide = vec![false; width * height];
    for y in 0..height {
        for x in 0..width {
            let from = x.saturating_sub(EDGE_MARGIN);
            let to = (x + EDGE_MARGIN).min(width - 1);
            wide[y * width + x] = (from..=to).any(|nx| edge[y * width + nx]);
        }
    }
    let mut count = 0;
    let mut near = (0, 0);
    for y in 0..height {
        for x in 0..width {
            let from = y.saturating_sub(EDGE_MARGIN);
            let to = (y + EDGE_MARGIN).min(height - 1);
            if (from..=to).any(|ny| wide[ny * width + x]) {
                continue;
            }
            let here = reference[y * width + x];
            if channel_distance(here, [255; 3]) <= INK_LEVEL {
                continue;
            }
            if channel_distance(here, other[y * width + x]) > MISMATCH_LEVEL {
                if count == 0 {
                    near = (x, y);
                }
                count += 1;
            }
        }
    }
    (count, near)
}
