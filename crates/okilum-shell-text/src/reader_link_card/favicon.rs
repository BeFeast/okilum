//! Best-effort origin icons for visible web-link hover cards.
use gpui::{App, Global, RenderImage};
use image::{ImageFormat, ImageReader};
use std::{
    collections::{HashSet, VecDeque},
    io::{Cursor, Read},
    sync::Arc,
    time::{Duration, Instant},
};
use url::Url;

const CACHE_CAPACITY: usize = 64;
const MAX_IN_FLIGHT: usize = 4;
const RETRY_DELAY: Duration = Duration::from_secs(60);
const FETCH_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_BYTES: u64 = 128 * 1024;
const MAX_DIMENSION: u32 = 256;

#[derive(Default)]
struct Cache {
    in_flight: HashSet<Url>,
    entries: VecDeque<(Url, Entry)>,
}

enum Entry {
    Icon(Arc<RenderImage>),
    RetryAfter(Instant),
}

impl Global for Cache {}

impl Cache {
    fn begin(&mut self, url: &Url, now: Instant) -> bool {
        if let Some(index) = self.entries.iter().position(|(key, _)| key == url) {
            let entry = self.entries.remove(index).unwrap();
            if !matches!(entry.1, Entry::RetryAfter(time) if time <= now) {
                self.entries.push_back(entry);
                return false;
            }
        }
        self.in_flight.len() < MAX_IN_FLIGHT && self.in_flight.insert(url.clone())
    }

    fn complete(
        &mut self,
        url: Url,
        icon: Option<Arc<RenderImage>>,
        now: Instant,
    ) -> Option<Arc<RenderImage>> {
        self.in_flight.remove(&url);
        let entry = icon.map_or_else(|| Entry::RetryAfter(now + RETRY_DELAY), Entry::Icon);
        self.entries.push_back((url, entry));
        if self.entries.len() > CACHE_CAPACITY {
            if let Some((_, Entry::Icon(icon))) = self.entries.pop_front() {
                return Some(icon);
            }
        }
        None
    }

    fn icon(&self, url: &Url) -> Option<Arc<RenderImage>> {
        self.entries.iter().find_map(|(key, entry)| match entry {
            Entry::Icon(icon) if key == url => Some(icon.clone()),
            _ => None,
        })
    }
}

fn icon_url(link: &str) -> Option<Url> {
    let url = Url::parse(link).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let origin = url.origin().ascii_serialization();
    if !fetchable_origin(url.scheme(), &origin) {
        return None;
    }
    Url::parse(&origin).ok()?.join("/favicon.ico").ok()
}

fn fetchable_origin(scheme: &str, origin: &str) -> bool {
    if cfg!(debug_assertions) {
        if let Ok(fixture) = std::env::var("OKILUM_VERIFY_FAVICON_ORIGIN") {
            return fixture == origin && origin.starts_with("http://127.0.0.1:");
        }
    }
    scheme == "https"
}

pub(super) fn cached(link: &str, cx: &App) -> Option<Arc<RenderImage>> {
    let cache = cx.try_global::<Cache>()?;
    cache.icon(&icon_url(link)?)
}

pub(super) fn request(link: &str, cx: &mut App) {
    let Some(url) = icon_url(link) else {
        return;
    };
    if !cx.default_global::<Cache>().begin(&url, Instant::now()) {
        return;
    }
    let work = cx.background_executor().spawn({
        let url = url.clone();
        async move { fetch(&url, url.scheme() == "http") }
    });
    cx.spawn(async move |cx| {
        let icon = work.await;
        let ready = icon.is_some();
        cx.update(|cx| {
            let cache = cx.default_global::<Cache>();
            if let Some(evicted) = cache.complete(url, icon, Instant::now()) {
                cx.drop_image(evicted, None);
            }
            if ready {
                cx.refresh_windows();
            }
        });
    })
    .detach();
}

fn fetch(url: &Url, allow_loopback: bool) -> Option<Arc<RenderImage>> {
    let client = okilum_http::public_host_client(
        url,
        okilum_shell_platform::hooks::release_version(),
        FETCH_TIMEOUT,
        allow_loopback,
    )
    .ok()?;
    let response = client.get(url.as_str()).send().ok()?;
    if !response.status().is_success() || response.content_length().is_some_and(|n| n > MAX_BYTES) {
        return None;
    }
    let mut bytes = Vec::new();
    response.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    decode(&bytes)
}

fn decode(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    if !matches!(
        reader.format()?,
        ImageFormat::Ico
            | ImageFormat::Png
            | ImageFormat::Bmp
            | ImageFormat::Jpeg
            | ImageFormat::WebP
    ) {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(1024 * 1024);
    reader.limits(limits);
    let mut image = reader.decode().ok()?.into_rgba8();
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(image)])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, Rgba, RgbaImage};
    use std::{io::Write, net::TcpListener};

    #[test]
    fn address_keeps_origin_only_and_rejects_insecure_schemes_and_credentials() {
        let first = icon_url("https://EXAMPLE.org:443/private?token=fixture#part").unwrap();
        assert_eq!(first.as_str(), "https://example.org/favicon.ico");
        assert_eq!(icon_url("https://example.org/other"), Some(first));
        for link in [
            "http://example.org/path",
            "https://user:secret@example.org/path",
            "mailto:hello@example.org",
        ] {
            assert!(icon_url(link).is_none(), "{link}");
        }
    }

    #[test]
    fn decodes_real_ico_and_rejects_invalid_or_oversized_pixels() {
        fn ico(width: u32) -> Vec<u8> {
            let pixels = RgbaImage::from_pixel(width, 16, Rgba([64, 128, 192, 255]));
            let mut encoded = Cursor::new(Vec::new());
            DynamicImage::ImageRgba8(pixels)
                .write_to(&mut encoded, ImageFormat::Ico)
                .unwrap();
            encoded.into_inner()
        }

        assert!(decode(&ico(32)).is_some());
        assert!(decode(b"<html>not an icon</html>").is_none());
        let mut oversized = Cursor::new(Vec::new());
        DynamicImage::new_rgba8(MAX_DIMENSION + 1, 16)
            .write_to(&mut oversized, ImageFormat::Png)
            .unwrap();
        assert!(decode(oversized.get_ref()).is_none());
    }

    #[test]
    fn network_failure_backs_off_and_cache_bounds_requests_and_entries() {
        let now = Instant::now();
        let mut cache = Cache::default();
        let url_at = |i| Url::parse(&format!("https://site{i}.example/favicon.ico")).unwrap();
        let url = url_at(0);
        assert!(cache.begin(&url, now));
        assert!(!cache.begin(&url, now));
        for i in 1..MAX_IN_FLIGHT {
            assert!(cache.begin(&url_at(i), now));
        }
        assert!(!cache.begin(&url_at(MAX_IN_FLIGHT), now));
        cache.complete(url.clone(), None, now);
        assert!(!cache.begin(&url, now));
        assert!(cache.begin(&url, now + RETRY_DELAY));
        cache.complete(url, None, now + RETRY_DELAY);
        for i in MAX_IN_FLIGHT..MAX_IN_FLIGHT + CACHE_CAPACITY {
            assert!(cache.begin(&url_at(i), now));
            cache.complete(url_at(i), None, now);
        }
        assert_eq!(cache.entries.len(), CACHE_CAPACITY);
        assert!(cache.begin(&url_at(0), now + RETRY_DELAY));
    }

    #[test]
    fn automatic_fetch_stays_direct_and_does_not_follow_redirects() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!(
            "http://{}/favicon.ico",
            server.local_addr().unwrap()
        ))
        .unwrap();
        assert!(fetch(&url, false).is_none());
        let listener = std::thread::spawn(move || {
            use std::io::{BufRead, BufReader};

            server.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + FETCH_TIMEOUT;
            let (mut conn, _) = loop {
                match server.accept() {
                    Ok(connection) => break connection,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(error) => panic!("fixture did not receive the favicon request: {error}"),
                }
            };
            conn.set_nonblocking(false).unwrap();
            conn.set_read_timeout(Some(FETCH_TIMEOUT)).unwrap();
            let mut request = BufReader::new(&conn);
            let mut line = String::new();
            request.read_line(&mut line).unwrap();
            assert_eq!(line, "GET /favicon.ico HTTP/1.1\r\n");
            loop {
                line.clear();
                if request.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            conn.write_all(b"HTTP/1.1 302 Found\r\nLocation: /other\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            // Leave the listener alive until the first request returns. A
            // followed redirect would have to wait for the request timeout.
            server
        });
        assert!(fetch(&url, true).is_none());
        let server = listener.join().unwrap();
        server.set_nonblocking(true).unwrap();
        assert_eq!(
            server.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
