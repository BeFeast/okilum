//! Non-shipping native event-loop and clipboard acceptance, without test-support.
use super::*;

pub(crate) fn entry() -> bool {
    if super::toolbar_native::entry() {
        return true;
    }
    let Some(directory) = std::env::var_os("OKILUM_DATA_VIEW_NATIVE_FIXTURE") else {
        return false;
    };
    assert!(!build_info::gpui_test_support(), "real platform required");
    let directory = PathBuf::from(directory);
    platform::text_platform::application()
        .with_assets(Assets)
        .run(move |cx| {
            reader_features::install_defaults(cx);
            gpui_component::init(cx);
            source_presentation::code_languages::install();
            bind_keys(cx);
            brand::load_fonts(cx).unwrap();
            brand::apply_theme(cx);
            cx.activate(true);
            okilum_shell_viewers::reader_code_file::toolbar_native::exercise::run(directory, cx);
        });
    true
}
