use super::*;
use ::core::prelude::v1::test;

#[gpui::test]
#[ignore = "requires the pinned corpus staged by scripts/ci/heif-sips-reference.py"]
async fn production_sips_pixels(cx: &mut TestAppContext) {
    let directory = PathBuf::from(std::env::var_os("OKILUM_SIPS_CORPUS").unwrap());
    let fixtures: Vec<String> =
        serde_json::from_slice(&std::fs::read(directory.join("fixtures.json")).unwrap()).unwrap();
    assert!(!fixtures.is_empty());

    for fixture in fixtures {
        let source = directory.join(&fixture);
        let before = std::fs::read(&source).unwrap();
        let preview = cx.update(|cx| -> futures::future::BoxFuture<'static, _> {
            Box::pin(heic::HeicImage::load(source.clone(), cx))
        });
        match preview.await {
            Ok(image) => {
                let size = image.size(0);
                let mut rgba = image.as_bytes(0).unwrap().to_vec();
                for pixel in rgba.as_chunks_mut::<4>().0 {
                    pixel.swap(0, 2);
                }
                image::save_buffer_with_format(
                    source.with_extension("png"),
                    &rgba,
                    size.width.0.try_into().unwrap(),
                    size.height.0.try_into().unwrap(),
                    image::ColorType::Rgba8,
                    image::ImageFormat::Png,
                )
                .unwrap();
            }
            Err(error) => {
                std::fs::write(source.with_extension("error"), image_error_message(&error))
                    .unwrap();
            }
        }
        assert_eq!(std::fs::read(source).unwrap(), before, "{fixture}");
    }
}
