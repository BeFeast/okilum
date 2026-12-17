//! Audio track of an MP4 file as a rodio source, for the Linux and Windows
//! backends (#4002).
//!
//! rodio 0.21.1's Symphonia decoder picks the audio track when it opens the
//! file, but after the first packet its iterator hands every demuxed packet to
//! the audio decoder, including the H.264 packets of the video track. The AAC
//! decoder reads them as raw AAC; when one of them fails with an error other
//! than a decode error (e.g. "aac: program config"), the iterator ends and the
//! sink goes silent while the output stream stays open. A mono AAC track next
//! to a 720p video stopped after two frames. This source decodes only the
//! packets of its own track.
use rodio::{source::SeekError, Source};
use std::{fs::File, path::Path, time::Duration};
use symphonia::core::{
    audio::{SampleBuffer, SignalSpec},
    codecs::{Decoder, DecoderOptions, CODEC_TYPE_NULL},
    errors::Error,
    formats::{FormatOptions, FormatReader, SeekMode, SeekTo},
    io::MediaSourceStream,
    meta::MetadataOptions,
    probe::Hint,
    units::{self, Time},
};

pub(super) struct Mp4Audio {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    spec: SignalSpec,
    buffer: Option<SampleBuffer<f32>>,
    offset: usize,
    total_duration: Option<Duration>,
}

impl Mp4Audio {
    /// Opens the first track Symphonia can decode. A file without one (a
    /// video-only MP4) is an error, so callers report "no audio track".
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) fn open(path: &Path) -> anyhow::Result<Self> {
        Self::from_file(File::open(path)?)
    }

    pub(super) fn from_file(file: File) -> anyhow::Result<Self> {
        let stream = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        hint.with_extension("mp4");
        let probed = symphonia::default::get_probe().format(
            &hint,
            stream,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )?;
        let codecs = symphonia::default::get_codecs();
        let track = probed
            .format
            .tracks()
            .iter()
            .find(|track| {
                track.codec_params.codec != CODEC_TYPE_NULL
                    && codecs.get_codec(track.codec_params.codec).is_some()
            })
            .ok_or_else(|| anyhow::anyhow!("no decodable audio track"))?;
        let track_id = track.id;
        let decoder = codecs.make(&track.codec_params, &DecoderOptions::default())?;
        let total_duration = track
            .codec_params
            .time_base
            .zip(track.codec_params.n_frames)
            .map(|(base, frames)| base.calc_time(frames).into());
        let mut audio = Self {
            format: probed.format,
            decoder,
            track_id,
            spec: SignalSpec::new(0, Default::default()),
            buffer: None,
            offset: 0,
            total_duration,
        };
        if !audio.decode_next() {
            anyhow::bail!("the audio track has no decodable frames");
        }
        Ok(audio)
    }

    /// Decodes the next packet of this track into `buffer`. Packets of other
    /// tracks are skipped and so are packets that fail to decode, as rodio
    /// does. Returns false at the end of the stream (the buffer is dropped).
    fn decode_next(&mut self) -> bool {
        loop {
            let Ok(packet) = self.format.next_packet() else {
                self.buffer = None;
                return false;
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let decoded = match self.decoder.decode(&packet) {
                Ok(decoded) => decoded,
                Err(Error::DecodeError(_)) => continue,
                Err(_) => {
                    self.buffer = None;
                    return false;
                }
            };
            if decoded.frames() == 0 {
                continue;
            }
            let spec = *decoded.spec();
            let capacity = decoded.capacity();
            let buffer = match self.buffer.take() {
                Some(buffer)
                    if spec == self.spec
                        && buffer.capacity() >= capacity * spec.channels.count() =>
                {
                    buffer
                }
                _ => SampleBuffer::new(capacity as units::Duration, spec),
            };
            let mut buffer = buffer;
            buffer.copy_interleaved_ref(decoded);
            self.spec = spec;
            self.buffer = Some(buffer);
            self.offset = 0;
            return true;
        }
    }

    fn remaining(&self) -> usize {
        self.buffer
            .as_ref()
            .map_or(0, |buffer| buffer.len() - self.offset)
    }

    /// Seeks to `at` and skips the decoded samples before it, so playback
    /// resumes at the requested position and not at the previous sync point.
    pub(super) fn seek(&mut self, at: Duration) -> anyhow::Result<()> {
        let at = self.total_duration.map_or(at, |total| at.min(total));
        let seeked = self.format.seek(
            SeekMode::Accurate,
            SeekTo::Time {
                time: Time::from(at),
                track_id: Some(self.track_id),
            },
        )?;
        self.decoder.reset();
        if !self.decode_next() {
            return Ok(());
        }
        let skipped = self
            .decoder
            .codec_params()
            .time_base
            .map(|base| {
                let time: Duration = base
                    .calc_time(seeked.required_ts.saturating_sub(seeked.actual_ts))
                    .into();
                (time.as_secs_f64() * f64::from(self.spec.rate)).round() as usize
            })
            .unwrap_or(0);
        let mut samples = skipped * self.spec.channels.count();
        while samples > 0 {
            let remaining = self.remaining();
            if samples < remaining {
                self.offset += samples;
                break;
            }
            samples -= remaining;
            if !self.decode_next() {
                break;
            }
        }
        Ok(())
    }
}

impl Iterator for Mp4Audio {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        let sample = *self.buffer.as_ref()?.samples().get(self.offset)?;
        self.offset += 1;
        if self.remaining() == 0 {
            // Decode eagerly so `current_span_len` is never 0 mid-stream.
            self.decode_next();
        }
        Some(sample)
    }
}

impl Source for Mp4Audio {
    fn current_span_len(&self) -> Option<usize> {
        Some(self.remaining())
    }

    fn channels(&self) -> u16 {
        self.spec.channels.count() as u16
    }

    fn sample_rate(&self) -> u32 {
        self.spec.rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.total_duration
    }

    fn try_seek(&mut self, at: Duration) -> Result<(), SeekError> {
        self.seek(at)
            .map_err(|error| SeekError::Other(Box::new(std::io::Error::other(error.to_string()))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn fixture(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../okilum-core/tests/fixtures/viewers/video-playback")
            .join(name)
    }

    fn peak(samples: &[f32]) -> f32 {
        samples.iter().copied().map(f32::abs).fold(0.0, f32::max)
    }

    /// #4002: H.264 1280×720 + mono AAC LC 48 kHz, as on the Windows report.
    /// rodio's decoder fed the video packets to the AAC decoder and ended
    /// after 2048 samples; the track is 4 s of a 440 Hz tone.
    #[test]
    fn mono_aac_next_to_hd_video_decodes_the_whole_track() {
        let mut audio = Mp4Audio::open(&fixture("ToneMono720.mp4")).unwrap();
        assert_eq!(audio.channels(), 1);
        assert_eq!(audio.sample_rate(), 48_000);
        let samples: Vec<f32> = audio.by_ref().collect();
        assert!(
            samples.len() >= 48_000 * 7 / 2,
            "expected about 4 s of mono samples, got {}",
            samples.len()
        );
        let tail = &samples[samples.len() - 48_000..samples.len() - 4_800];
        assert!(peak(tail) > 0.05, "the last second should be audible");
        assert!(samples.iter().all(|sample| sample.is_finite()));
    }

    #[test]
    fn stereo_aac_decodes_and_seeks_and_video_only_has_no_track() {
        let mut audio = Mp4Audio::open(&fixture("Tone.mp4")).unwrap();
        assert_eq!((audio.channels(), audio.sample_rate()), (2, 48_000));
        let total = audio.total_duration().unwrap();
        assert!(total > Duration::from_secs(17), "{total:?}");
        let head: Vec<f32> = audio.by_ref().take(9_600).collect();
        assert!(peak(&head) > 0.05);

        audio.seek(Duration::from_secs(16)).unwrap();
        let rest = audio.count();
        // About 2 s of stereo samples remain after seeking to 16 s of 18 s.
        assert!((150_000..=230_000).contains(&rest), "{rest} samples left");

        assert!(Mp4Audio::open(&fixture("Prism.mp4")).is_err());
    }
}
