//! The platform of the Okilum app: `okilum-text-platform` with the shaped-line
//! cache (#1312) over its text system. The cache sits outermost, so it stores
//! the repaired layout and a hit returns exactly what the repair returned.
use super::shaped_line_cache::ShapedLineCache;
use gpui::PlatformTextSystem;
use okilum_shell_kit::brand::SANS_FONT;
use okilum_text_platform::Host;
use std::sync::Arc;

pub fn application() -> gpui::Application {
    let host = Host {
        launching: crate::first_window::watch,
        open_window: |open| crate::first_window::attempted(open),
        credential_key: crate::credential_key,
    };
    okilum_text_platform::application(host, |platform| ShapedLineCache::install(shaper(platform)))
}

/// The platform's shaper as the cache sees it.
pub fn shaper(platform: Arc<dyn PlatformTextSystem>) -> Arc<dyn PlatformTextSystem> {
    okilum_text_platform::shaper(platform, SANS_FONT)
}
