use crate::engine::platform_paths_for_exe;
use crate::*;
use ::core::prelude::v1::test;
use pdfium_render::prelude::{
    PdfPageImageObject, PdfPageObjectsCommon, PdfPagePaperSize, PdfPoints,
};
use std::ffi::OsStr;
use std::path::Path;

fn pixel(bitmap: &Bitmap, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * bitmap.width + x) * 4) as usize;
    bitmap.bgra[at..at + 4].try_into().unwrap()
}

#[test]
fn renders_pages_at_the_requested_width_in_bgra() {
    let bytes = fixture::pdf(&[(600., 800., [0., 0., 1.]), (800., 400., [1., 0., 0.])]);
    let document = PdfDocument::open(bytes, None).unwrap();
    assert_eq!(
        document.sizes(),
        &[
            PageSize {
                width: 600.,
                height: 800.
            },
            PageSize {
                width: 800.,
                height: 400.
            }
        ]
    );
    let renderer = document;
    let blue = renderer.render(0, 300).unwrap();
    assert_eq!((blue.width, blue.height), (300, 400));
    assert_eq!(blue.bgra.len(), 300 * 400 * 4);
    // BGRA: blue is byte 0. A page left white would fail both pages.
    assert_eq!(pixel(&blue, 150, 100), [255, 0, 0, 255]);
    let red = renderer.render(1, 400).unwrap();
    assert_eq!((red.width, red.height), (400, 200));
    assert_eq!(pixel(&red, 200, 50), [0, 0, 255, 255]);
    // The text line is drawn: black ink near the bottom-left corner.
    let ink = (0..red.height)
        .flat_map(|y| (0..red.width).map(move |x| (x, y)))
        .filter(|&(x, y)| pixel(&red, x, y)[..3].iter().all(|&c| c < 96))
        .count();
    assert!(ink > 50, "standard-font text renders: {ink} dark pixels");
    assert!(renderer.render(2, 400).is_none());
}

#[test]
fn bitmap_size_keeps_aspect_and_bounds() {
    let letter = PageSize {
        width: 612.,
        height: 792.,
    };
    assert_eq!(bitmap_size(letter, 1224), (1224, 1584));
    let (w, h) = bitmap_size(letter, 100_000);
    assert!(w <= MAX_SIDE && h == MAX_SIDE, "{w}x{h}");
    let strip = PageSize {
        width: 100.,
        height: 20_000.,
    };
    let (w, h) = bitmap_size(strip, 800);
    assert_eq!(h, MAX_SIDE);
    assert!((1..800).contains(&w));
    assert_eq!(bitmap_size(letter, 0).0, 1);
}

#[test]
fn password_protected_files_are_locked() {
    let locked = include_bytes!("../../okilum-shell/tests/fixtures/pdf/locked.pdf").to_vec();
    assert_eq!(
        PdfDocument::open(locked, None).err(),
        Some(OpenError::NeedsPassword)
    );
    // Positive control: the same document without encryption opens.
    let plain = include_bytes!("../../okilum-shell/tests/fixtures/thumbnail/page.pdf").to_vec();
    assert_eq!(PdfDocument::open(plain, None).unwrap().sizes().len(), 2);
}

#[test]
fn generates_and_opens_the_encrypted_matrix() {
    let files = tempfile::tempdir().unwrap();
    let generator = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/qa/make-pdf-fixture.py");
    let python = if cfg!(windows) { "python" } else { "python3" };
    assert!(std::process::Command::new(python)
        .arg(generator)
        .arg("matrix")
        .arg(files.path())
        .status()
        .unwrap()
        .success());
    let read = |variant| std::fs::read(files.path().join(format!("{variant}.pdf"))).unwrap();
    let user = SecretString::from("user123");
    let wrong = SecretString::from("wrong");
    let owner = SecretString::from("owner123");
    for (variant, revision) in [('a', 6), ('c', 4), ('d', 6), ('e', 3), ('f', 4)] {
        assert_eq!(
            PdfDocument::open(read(variant), None).err(),
            Some(OpenError::NeedsPassword),
            "{variant}"
        );
        assert_eq!(
            PdfDocument::open(read(variant), Some(&wrong)).err(),
            Some(OpenError::WrongPassword),
            "{variant}"
        );
        let pdf = PdfDocument::open(read(variant), Some(&user)).unwrap();
        assert_eq!(pdf.encryption().unwrap().revision, revision, "{variant}");
        assert_eq!(pdf.sizes().len(), 3, "{variant}");
        let bitmap = pdf.render(0, 306).unwrap();
        assert_eq!((bitmap.width, bitmap.height), (306, 396), "{variant}");
        assert_eq!(pdf.find_on_page(0, "sample", 10).len(), 1, "{variant}");
    }
    let restricted = PdfDocument::open(read('b'), None).unwrap();
    let info = restricted.encryption().unwrap();
    assert_eq!(info.revision, 3);
    assert!(!info.permissions.copy && !info.permissions.print);
    assert!(restricted
        .glyphs(0)
        .unwrap()
        .iter()
        .all(|glyph| glyph.text.is_none()));
    assert_eq!(restricted.find_on_page(0, "sample", 10).len(), 1);
    // Image extraction is copying: it honours the copy bit (#3376).
    assert_eq!(
        restricted.extract_images().err(),
        Some(ExtractError::CopyNotAllowed)
    );
    let unlocked = PdfDocument::open(read('b'), Some(&owner)).unwrap();
    assert!(unlocked.encryption().unwrap().permissions.copy);
    assert!(unlocked.extract_images().is_ok());
    let glyphs = unlocked.glyphs(0).unwrap();
    let text: String = glyphs.iter().filter_map(|glyph| glyph.text).collect();
    assert!(text.contains("Okilum sample page 1"), "{text}");
}

/// #3381: password-opened documents reach the high-level API through the
/// zeroizing loader, so no password goes to `load_pdf_from_byte_vec`.
#[test]
fn password_opened_documents_use_the_high_level_api() {
    let files = crate::spikes::encrypted_matrix();
    let read = |variant| std::fs::read(files.path().join(format!("{variant}.pdf"))).unwrap();
    let locked = read('a');
    let owner_only = read('b');
    // Page count and first-page text, plus the nonempty-password flag.
    let load = |bytes: &[u8], password: Option<&str>| {
        let password = password.map(SecretString::from);
        with_engine(|engine| {
            // SAFETY: `bytes` outlives the document, which this closure drops.
            let (document, nonempty) = unsafe { engine.load_document(bytes, password.as_ref()) }?;
            let page = document.pages().get(0).unwrap();
            let text = page.text().unwrap().all();
            Ok::<_, OpenError>((document.pages().len(), text.contains("sample"), nonempty))
        })
        .unwrap()
    };

    assert_eq!(load(&locked, Some("user123")), Ok((3, true, true)));
    assert_eq!(load(&locked, Some("owner123")), Ok((3, true, true)));
    assert_eq!(load(&locked, None), Err(OpenError::NeedsPassword));
    for rejected in ["wrong", "", "user123\0", "user123\0tail"] {
        assert_eq!(
            load(&locked, Some(rejected)),
            Err(OpenError::WrongPassword),
            "{rejected:?}"
        );
    }
    // Opens without a password: an empty credential must not count as one.
    assert_eq!(load(&owner_only, None), Ok((3, true, false)));
    assert_eq!(load(&owner_only, Some("")), Ok((3, true, false)));
    // A failure that is not about the password keeps its own error.
    assert_eq!(
        load(b"not a PDF", Some("user123")),
        Err(OpenError::Unreadable)
    );
}

#[test]
fn empty_password_is_wrong_when_required_and_grants_nothing_when_not() {
    let files = crate::spikes::encrypted_matrix();
    let read = |variant| std::fs::read(files.path().join(format!("{variant}.pdf"))).unwrap();
    let empty = SecretString::from("");
    assert_eq!(
        PdfDocument::open(read('a'), Some(&empty)).err(),
        Some(OpenError::WrongPassword)
    );
    let restricted = PdfDocument::open(read('b'), Some(&empty)).unwrap();
    let permissions = restricted.encryption().unwrap().permissions;
    assert!(!permissions.copy && !permissions.print);
}

#[test]
fn broken_and_empty_files_are_unreadable() {
    assert_eq!(
        PdfDocument::open(b"not a PDF".to_vec(), None).err(),
        Some(OpenError::Unreadable)
    );
    assert_eq!(
        PdfDocument::open(Vec::new(), None).err(),
        Some(OpenError::Unreadable)
    );
    assert_eq!(
        PdfDocument::open(fixture::pdf(&[]), None).err(),
        Some(OpenError::Unreadable)
    );
    // Positive control: the same writer with one page opens.
    assert!(PdfDocument::open(fixture::pdf(&[(100., 100., [1., 1., 1.])]), None).is_ok());
}

#[test]
fn with_engine_initializes_high_level_pdfium_and_image_025_and_tracks_registry() {
    let rgba = image::RgbaImage::from_pixel(32, 24, image::Rgba([16, 200, 48, 255]));
    let source = image::DynamicImage::ImageRgba8(rgba);
    // Borrow `source` from this stack frame to exercise non-'static `with_engine`.
    let saved = with_engine(|engine| {
        let mut doc = engine.pdfium().create_new_pdf().unwrap();
        let mut page = doc
            .pages_mut()
            .create_page_at_end(PdfPagePaperSize::Custom(
                PdfPoints::new(200.),
                PdfPoints::new(200.),
            ))
            .unwrap();
        let object = PdfPageImageObject::new_with_size(
            &doc,
            &source,
            PdfPoints::new(100.),
            PdfPoints::new(100.),
        )
        .unwrap();
        let roundtrip = object.get_raw_image().unwrap().to_rgba8();
        assert_eq!(roundtrip.dimensions(), (32, 24));
        assert_eq!(roundtrip.get_pixel(0, 0).0, [16, 200, 48, 255]);
        page.objects_mut().add_image_object(object).unwrap();
        doc.save_to_bytes().unwrap()
    })
    .unwrap();

    let opened = PdfDocument::open(saved, None).unwrap();
    let id = opened.id();
    assert!(
        with_engine(|engine| engine.contains_document(id) && engine.document_count() >= 1).unwrap()
    );
    let bitmap = opened.render(0, 200).unwrap();
    // Image occupies [0..100, 0..100] in PDF bottom-left coordinates -> bottom-left in BGRA.
    assert_eq!(pixel(&bitmap, 50, 150), [48, 200, 16, 255]);
    // Control: top-right quadrant outside the placed image remains white.
    assert_eq!(pixel(&bitmap, 150, 50), [255, 255, 255, 255]);
    drop(opened);
    assert!(with_engine(|engine| !engine.contains_document(id)).unwrap());
}

#[test]
fn engine_survives_a_panicking_command() {
    let panicked = std::panic::catch_unwind(|| {
        let _ = with_engine(|_| panic!("deliberate engine job panic"));
    });
    assert!(panicked.is_err());
    // Positive control: the engine thread stays alive and serves subsequent opens.
    let doc = PdfDocument::open(fixture::pdf(&[(120., 120., [0., 1., 0.])]), None).unwrap();
    assert_eq!(doc.sizes().len(), 1);
}

#[test]
fn library_location_parameterizes_per_app_search_paths() {
    let linux_app = platform_paths_for_exe(
        Path::new("/usr/bin/okilum"),
        OsStr::new("libpdfium.so"),
        "okilum",
        false,
        true,
    );
    let linux_pdf_tool = platform_paths_for_exe(
        Path::new("/usr/bin/okilum-pdf"),
        OsStr::new("libpdfium.so"),
        "okilum-pdf",
        false,
        true,
    );
    assert_eq!(
        linux_app,
        vec![
            Path::new("/usr/bin")
                .join("../lib")
                .join("okilum")
                .join("libpdfium.so"),
            Path::new("/usr/bin").join("../lib").join("libpdfium.so"),
            Path::new("/usr/bin").join("libpdfium.so"),
        ]
    );
    assert_eq!(
        linux_pdf_tool,
        vec![
            Path::new("/usr/bin")
                .join("../lib")
                .join("okilum-pdf")
                .join("libpdfium.so"),
            Path::new("/usr/bin").join("../lib").join("libpdfium.so"),
            Path::new("/usr/bin").join("libpdfium.so"),
        ]
    );
    assert_ne!(linux_app[0], linux_pdf_tool[0]);

    let macos = platform_paths_for_exe(
        Path::new("/Applications/Okilum PDF.app/Contents/MacOS/okilum-pdf"),
        OsStr::new("libpdfium.dylib"),
        "okilum-pdf",
        true,
        false,
    );
    assert_eq!(
        macos,
        vec![
            Path::new("/Applications/Okilum PDF.app/Contents/MacOS")
                .join("../Frameworks")
                .join("libpdfium.dylib"),
            Path::new("/Applications/Okilum PDF.app/Contents/MacOS").join("libpdfium.dylib"),
        ]
    );

    let deps = platform_paths_for_exe(
        Path::new("target/debug/deps/okilum_pdf-1234"),
        OsStr::new("pdfium.dll"),
        "okilum-pdf",
        false,
        false,
    );
    assert_eq!(
        deps,
        vec![
            Path::new("target/debug/deps").join("pdfium.dll"),
            Path::new("target/debug/deps").join("..").join("pdfium.dll"),
        ]
    );

    let okilum_paths = LibraryLocation::new("okilum").search_paths();
    let pdf_paths = LibraryLocation::new("okilum-pdf").search_paths();
    assert!(!okilum_paths.is_empty());
    #[cfg(target_os = "linux")]
    assert_ne!(okilum_paths[0], pdf_paths[0]);
    #[cfg(not(target_os = "linux"))]
    assert_eq!(okilum_paths, pdf_paths);
}
