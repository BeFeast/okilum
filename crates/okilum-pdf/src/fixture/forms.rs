//! AcroForm fixture: every field kind of the design's section 4.2 on one page.

use super::writer::{label, text_string, Writer, HELVETICA};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    Text,
    Checkbox,
    Radio,
    Combo,
    List,
}

/// Fully qualified field names, kinds and widget counts written by [`forms`].
pub const FORM_FIELDS: &[(&str, FieldKind, usize)] = &[
    ("name", FieldKind::Text, 1),
    ("notes", FieldKind::Text, 1),
    ("agree", FieldKind::Checkbox, 1),
    ("color", FieldKind::Radio, 2),
    ("country", FieldKind::Combo, 1),
    ("langs", FieldKind::List, 1),
    ("id", FieldKind::Text, 1),
    ("address.street", FieldKind::Text, 1),
    ("address.city", FieldKind::Text, 1),
    ("ru", FieldKind::Text, 1),
    ("he", FieldKind::Text, 1),
];

const DA: &str = "(/Helv 10 Tf 0 g)";
const FF_READ_ONLY: u32 = 1;
const FF_MULTILINE: u32 = 1 << 12;
const FF_NO_TOGGLE_TO_OFF: u32 = 1 << 14;
const FF_RADIO: u32 = 1 << 15;
const FF_COMBO: u32 = 1 << 17;

/// A one-page form.
///
/// - Text: `name` (value `Ada`, rect `[100 700 400 720]`), multiline `notes`,
///   read-only `id`, Cyrillic `ru` and Hebrew `he`.
/// - Inheritance: `address` is a non-terminal parent with `/FT /Tx` and two
///   child fields `street` and `city` that inherit the type through `/Kids`.
/// - Buttons: checkbox `agree` (on), radio group `color` (two widgets, `red` on).
/// - Choice: combo `country`, list `langs`.
///
/// With `need_appearances`, `/NeedAppearances true` is set and no widget has
/// an `/AP`. Otherwise every widget carries a normal appearance stream, and
/// ASCII text values are drawn in it.
pub fn forms(need_appearances: bool) -> Vec<u8> {
    let mut w = Writer::new();
    let catalog = w.reserve();
    let pages = w.reserve();
    let page = w.reserve();
    let helv = w.add(HELVETICA);
    let mut fields = Vec::new();
    let mut annots = Vec::new();

    let ap = |w: &mut Writer, width: f32, height: f32, value: Option<&str>| -> Option<usize> {
        if need_appearances {
            return None;
        }
        let mut content = format!("0.5 w 0.25 0.25 {} {} re S\n", width - 0.5, height - 0.5);
        if let Some(value) = value.filter(|v| v.is_ascii()) {
            let first = value.split('\r').next().unwrap_or_default();
            content.push_str(&format!(
                "/Tx BMC q BT /Helv 10 Tf 0 g 2 {} Td {} Tj ET Q EMC\n",
                height - 13.,
                text_string(first)
            ));
        }
        Some(w.stream(
            &format!(
                "/Type /XObject /Subtype /Form /BBox [0 0 {width} {height}] \
                 /Resources << /Font << /Helv {helv} 0 R >> >>"
            ),
            content.as_bytes(),
        ))
    };
    let ap_entry =
        |id: Option<usize>| id.map_or(String::new(), |id| format!("/AP << /N {id} 0 R >>"));
    let widget = |rect: [f32; 4]| {
        format!(
            "/Type /Annot /Subtype /Widget /F 4 /P {page} 0 R /Rect [{} {} {} {}]",
            rect[0], rect[1], rect[2], rect[3]
        )
    };

    // Terminal text fields merged with their widget.
    let texts: [(&str, &str, u32, [f32; 4]); 5] = [
        ("name", "Ada", 0, [100., 700., 400., 720.]),
        (
            "notes",
            "Line one\rLine two",
            FF_MULTILINE,
            [100., 640., 400., 690.],
        ),
        ("id", "ID-0042", FF_READ_ONLY, [100., 610., 400., 630.]),
        ("ru", "Привет, мир", 0, [100., 280., 400., 300.]),
        ("he", "שלום עולם", 0, [100., 250., 400., 270.]),
    ];
    for (name, value, flags, rect) in texts {
        let appearance = ap(&mut w, rect[2] - rect[0], rect[3] - rect[1], Some(value));
        let id = w.add(format!(
            "<< {} /FT /Tx /T {} /V {} /DA {DA} /Ff {flags} {} >>",
            widget(rect),
            text_string(name),
            text_string(value),
            ap_entry(appearance)
        ));
        fields.push(id);
        annots.push(id);
    }

    // Checkbox, on.
    let rect = [100., 570., 116., 586.];
    let check = if need_appearances {
        String::new()
    } else {
        let yes = w.stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 16 16]",
            b"0 g 2 2 12 12 re f 0.5 w 0.25 0.25 15.5 15.5 re S",
        );
        let off = w.stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 16 16]",
            b"0.5 w 0.25 0.25 15.5 15.5 re S",
        );
        format!("/AP << /N << /Yes {yes} 0 R /Off {off} 0 R >> >>")
    };
    let agree = w.add(format!(
        "<< {} /FT /Btn /T (agree) /V /Yes /AS /Yes /Ff 0 {check} >>",
        widget(rect)
    ));
    fields.push(agree);
    annots.push(agree);

    // Radio group: a parent field with two widget kids.
    let color = w.reserve();
    let mut kids = Vec::new();
    for (state, x, on) in [("red", 100., true), ("blue", 140., false)] {
        let rect = [x, 530., x + 16., 546.];
        let appearance = if need_appearances {
            String::new()
        } else {
            let state_ap = w.stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 16 16]",
                b"0 g 4 4 8 8 re f 0.5 w 0.25 0.25 15.5 15.5 re S",
            );
            let off = w.stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 16 16]",
                b"0.5 w 0.25 0.25 15.5 15.5 re S",
            );
            format!("/AP << /N << /{state} {state_ap} 0 R /Off {off} 0 R >> >>")
        };
        let kid = w.add(format!(
            "<< {} /Parent {color} 0 R /AS /{} {appearance} >>",
            widget(rect),
            if on { state } else { "Off" }
        ));
        kids.push(format!("{kid} 0 R"));
        annots.push(kid);
    }
    w.set(
        color,
        format!(
            "<< /FT /Btn /T (color) /Ff {} /V /red /Kids [{}] >>",
            FF_RADIO | FF_NO_TOGGLE_TO_OFF,
            kids.join(" ")
        ),
    );
    fields.push(color);

    // Choice fields.
    for (name, flags, value, rect) in [
        ("country", FF_COMBO, "Israel", [100., 490., 300., 510.]),
        ("langs", 0, "English", [100., 400., 300., 470.]),
    ] {
        let appearance = ap(&mut w, rect[2] - rect[0], rect[3] - rect[1], Some(value));
        let id = w.add(format!(
            "<< {} /FT /Ch /T ({name}) /Ff {flags} /Opt [(English) (Israel) (Germany) (Russia)] \
             /V ({value}) /DA {DA} {} >>",
            widget(rect),
            ap_entry(appearance)
        ));
        fields.push(id);
        annots.push(id);
    }

    // Inheritance: /FT and /DA come from the non-terminal parent.
    let address = w.reserve();
    let mut kids = Vec::new();
    for (name, value, y) in [("street", "Main St 1", 350.), ("city", "Haifa", 320.)] {
        let rect = [100., y, 400., y + 20.];
        let appearance = ap(&mut w, 300., 20., Some(value));
        let kid = w.add(format!(
            "<< {} /Parent {address} 0 R /T ({name}) /V {} {} >>",
            widget(rect),
            text_string(value),
            ap_entry(appearance)
        ));
        kids.push(format!("{kid} 0 R"));
        annots.push(kid);
    }
    w.set(
        address,
        format!(
            "<< /FT /Tx /T (address) /DA {DA} /Kids [{}] >>",
            kids.join(" ")
        ),
    );
    fields.push(address);

    let content = w.stream(
        "",
        label("F1", 18., 72., 750., "Okilum form fixture").as_bytes(),
    );
    let refs = |ids: &[usize]| {
        ids.iter()
            .map(|id| format!("{id} 0 R"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    w.set(
        page,
        format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 {helv} 0 R /Helv {helv} 0 R >> >> \
             /Contents {content} 0 R /Annots [{}] >>",
            refs(&annots)
        ),
    );
    w.set(
        pages,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"),
    );
    let acroform = w.add(format!(
        "<< /Fields [{}] /DA {DA} /DR << /Font << /Helv {helv} 0 R >> >> /NeedAppearances {need_appearances} >>",
        refs(&fields)
    ));
    w.set(
        catalog,
        format!("<< /Type /Catalog /Pages {pages} 0 R /AcroForm {acroform} 0 R >>"),
    );
    w.finish(catalog)
}
