//! A bounded peak envelope derived from a checked audio file. The worker only
//! retains two channels of min/max buckets, even for long multichannel files.
use super::*;
use std::{
    collections::VecDeque,
    fs::File,
    io::{Read, Seek, SeekFrom},
    sync::atomic::AtomicBool,
    time::SystemTime,
};

const BUCKETS: usize = 1024;
const CACHE_ENTRIES: usize = 16;

#[derive(PartialEq, Eq)]
struct Revision {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
}

type Cache = Mutex<VecDeque<(Revision, Arc<Waveform>)>>;
static CACHE: OnceLock<Cache> = OnceLock::new();

#[derive(Clone, Copy, Default)]
struct Peak {
    min: f32,
    max: f32,
}

impl Peak {
    fn merge(&mut self, other: Self) {
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
    }
}

pub(super) struct Waveform {
    buckets: Vec<[Peak; 2]>,
    bucket_frames: usize,
    frames: usize,
    channels: u16,
    rate: u32,
    bits: Option<u16>,
    bytes: u64,
    duration: Duration,
}

impl Waveform {
    pub(super) fn load(
        root: &Path,
        rel: &str,
        cancelled: &AtomicBool,
    ) -> anyhow::Result<Arc<Self>> {
        let path = reader_files::checked_path(root, rel)?;
        let mut file = File::open(&path)?;
        let metadata = file.metadata()?;
        anyhow::ensure!(metadata.is_file(), "Choose a regular audio file.");
        let revision = Revision {
            path,
            len: metadata.len(),
            modified: metadata.modified().ok(),
            created: metadata.created().ok(),
        };
        let cache = CACHE.get_or_init(Default::default);
        if revision.modified.is_some() {
            let mut cache = cache.lock().unwrap();
            if let Some(index) = cache.iter().position(|(key, _)| key == &revision) {
                let item = cache.remove(index).unwrap();
                let result = item.1.clone();
                cache.push_front(item);
                return Ok(result);
            }
        }
        let bits = wav_precision(&mut file).ok().flatten();
        file.seek(SeekFrom::Start(0))?;
        let result = Arc::new(Self::decode(file, bits, revision.len, cancelled)?);
        if revision.modified.is_some()
            && std::fs::metadata(&revision.path).is_ok_and(|meta| {
                meta.len() == revision.len && meta.modified().ok() == revision.modified
            })
        {
            let mut cache = cache.lock().unwrap();
            cache.retain(|(key, _)| key.path != revision.path);
            cache.push_front((revision, result.clone()));
            cache.truncate(CACHE_ENTRIES);
        }
        Ok(result)
    }

    fn decode(
        file: File,
        bits: Option<u16>,
        bytes: u64,
        cancelled: &AtomicBool,
    ) -> anyhow::Result<Self> {
        let mut source = Decoder::try_from(file)?;
        let channels = source.channels();
        let rate = source.sample_rate();
        let duration_hint = source.total_duration();
        let mut buckets = Vec::<[Peak; 2]>::with_capacity(BUCKETS);
        let mut bucket_frames = duration_hint.map_or(1, |duration| {
            ((duration.as_secs_f64() * f64::from(rate)).ceil() as usize)
                .div_ceil(BUCKETS)
                .max(1)
        });
        let mut frames = 0usize;
        let mut channel = 0u16;
        while let Some(value) = source.next() {
            if channel == 0 {
                if frames % 4096 == 0 && cancelled.load(Ordering::Relaxed) {
                    anyhow::bail!("Waveform analysis was cancelled.");
                }
                if frames / bucket_frames == BUCKETS {
                    for index in 0..BUCKETS / 2 {
                        let [left, right] = buckets[index * 2 + 1];
                        let mut merged = buckets[index * 2];
                        merged[0].merge(left);
                        merged[1].merge(right);
                        buckets[index] = merged;
                    }
                    buckets.truncate(BUCKETS / 2);
                    bucket_frames *= 2;
                }
                if frames / bucket_frames == buckets.len() {
                    buckets.push(Default::default());
                }
            }
            let lane = if channels == 2 {
                usize::from(channel)
            } else {
                0
            };
            let peak = &mut buckets[frames / bucket_frames][lane];
            if value.is_finite() {
                peak.min = peak.min.min(value);
                peak.max = peak.max.max(value);
            }
            channel += 1;
            if channel == channels {
                channel = 0;
                frames += 1;
            }
        }
        Ok(Self {
            buckets,
            bucket_frames,
            frames,
            channels,
            rate,
            bits,
            bytes,
            duration: duration_hint
                .unwrap_or_else(|| Duration::from_secs_f64(frames as f64 / f64::from(rate))),
        })
    }

    pub(super) fn duration(&self) -> Duration {
        self.duration
    }

    pub(super) fn stereo(&self) -> bool {
        self.channels == 2
    }

    pub(super) fn metadata(&self) -> String {
        let mut fields = vec![format!("{} kHz", f64::from(self.rate) / 1000.)];
        if let Some(bits) = self.bits {
            fields.push(format!("{bits}-bit"));
        }
        fields.push(match self.channels {
            1 => "Mono (1 ch)".into(),
            2 => "Stereo (2 ch)".into(),
            n => format!("{n} ch"),
        });
        fields.push(reader_media::media_time(self.duration));
        fields.push(reader_media::media_size(self.bytes));
        fields.join(" · ")
    }

    pub(super) fn paint(
        &self,
        bounds: Bounds<Pixels>,
        fraction: f32,
        window: &mut Window,
        cx: &App,
    ) {
        if self.frames == 0 || bounds.size.width <= px(0.) {
            return;
        }
        let palette = brand::palette(cx);
        let lane_count = if self.stereo() { 2 } else { 1 };
        let lane_height = bounds.size.height / lane_count as f32;
        let bucket_width = bounds.size.width * (self.bucket_frames as f32 / self.frames as f32);
        for lane in 0..lane_count {
            let middle = bounds.top() + lane_height * (lane as f32 + 0.5);
            let amplitude = lane_height * 0.45;
            for (index, peaks) in self.buckets.iter().enumerate() {
                let x = bucket_width * index as f32;
                let width = (bounds.size.width - x).min((bucket_width * 0.75).max(px(1.)));
                if width <= px(0.) {
                    break;
                }
                let peak = peaks[lane];
                let rect = Bounds::new(
                    point(
                        bounds.left() + x,
                        middle - amplitude * peak.max.clamp(0., 1.),
                    ),
                    size(
                        width,
                        (amplitude * (peak.max - peak.min).clamp(0., 2.)).max(px(1.)),
                    ),
                );
                let played = x <= bounds.size.width * fraction;
                window.paint_quad(fill(
                    rect,
                    if played {
                        palette.accent
                    } else {
                        palette.text_muted
                    },
                ));
            }
        }
    }
}

/// WAV source precision precedes audio data. Seek over ancillary chunks and
/// prefer the valid-bit count in WAVEFORMATEXTENSIBLE when it is present.
fn wav_precision(file: &mut File) -> std::io::Result<Option<u16>> {
    let mut header = [0; 12];
    file.read_exact(&mut header)?;
    if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" {
        return Ok(None);
    }
    let len = file.metadata()?.len();
    for _ in 0..128 {
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk)?;
        let size = u64::from(u32::from_le_bytes(chunk[4..].try_into().unwrap()));
        let end = file.stream_position()? + size + (size % 2);
        if end > len {
            break;
        }
        if &chunk[..4] == b"fmt " && size >= 16 {
            let mut format = [0; 20];
            file.read_exact(&mut format[..size.min(20) as usize])?;
            let word = |offset| u16::from_le_bytes([format[offset], format[offset + 1]]);
            let bits = word(14);
            let valid_bits = if word(0) == 0xfffe { word(18) } else { 0 };
            return Ok(
                (bits > 0).then_some(if valid_bits > 0 && valid_bits <= bits {
                    valid_bits
                } else {
                    bits
                }),
            );
        }
        file.seek(SeekFrom::Start(end))?;
    }
    Ok(None)
}
