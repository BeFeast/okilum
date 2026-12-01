/// Read bounded container timing only; never launch a player, codec or process.
pub fn duration_seconds(path: &std::path::Path, max_bytes: u64) -> anyhow::Result<f64> {
    use anyhow::{ensure, Context};
    ensure!(
        std::fs::metadata(path)?.is_file(),
        "Choose a regular video file"
    );
    let mut file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= max_bytes,
        "Choose a bounded regular video file"
    );
    let mut budget = 64 * 1024;
    let mut nodes = 0;
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let duration = if matches!(extension.as_str(), "webm" | "mkv") {
        webm_duration(&mut file, metadata.len(), &mut budget, &mut nodes)?
    } else if matches!(extension.as_str(), "mp4" | "m4v" | "mov" | "qt") {
        mp4_duration(&mut file, 0, metadata.len(), false, &mut budget, &mut nodes)?
            .context("The video has no readable movie duration")?
    } else {
        anyhow::bail!("Video container timing is unsupported");
    };
    ensure!(
        duration.is_finite() && duration > 0.,
        "The video duration is unknown or invalid"
    );
    Ok(duration)
}

fn read_at(
    file: &mut std::fs::File,
    offset: u64,
    length: usize,
    budget: &mut usize,
) -> anyhow::Result<Vec<u8>> {
    use std::io::{Read, Seek};
    anyhow::ensure!(
        length <= *budget,
        "Video timing metadata exceeds the inspection limit"
    );
    *budget -= length;
    file.seek(std::io::SeekFrom::Start(offset))?;
    let mut bytes = vec![0; length];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn mp4_duration(
    file: &mut std::fs::File,
    mut offset: u64,
    end: u64,
    movie: bool,
    budget: &mut usize,
    nodes: &mut usize,
) -> anyhow::Result<Option<f64>> {
    while offset < end {
        *nodes += 1;
        anyhow::ensure!(
            *nodes <= 1024 && end - offset >= 8,
            "Invalid or excessive movie metadata"
        );
        let header = read_at(file, offset, 8, budget)?;
        let length = u32::from_be_bytes(header[..4].try_into()?) as u64;
        let (length, header_size) = match length {
            0 => (end - offset, 8),
            1 => {
                anyhow::ensure!(end - offset >= 16, "Truncated extended movie box");
                (
                    u64::from_be_bytes(read_at(file, offset + 8, 8, budget)?.try_into().unwrap()),
                    16,
                )
            }
            n => (n, 8),
        };
        anyhow::ensure!(
            length >= header_size && length <= end - offset,
            "Movie box exceeds its container"
        );
        let content = offset + header_size;
        if !movie && &header[4..] == b"moov" {
            if let Some(duration) =
                mp4_duration(file, content, offset + length, true, budget, nodes)?
            {
                return Ok(Some(duration));
            }
        } else if movie && &header[4..] == b"mvhd" {
            anyhow::ensure!(length - header_size >= 4, "Missing movie timing version");
            let version = read_at(file, content, 4, budget)?[0];
            let needed = match version {
                0 => 20,
                1 => 32,
                _ => anyhow::bail!("Unsupported movie timing version"),
            };
            anyhow::ensure!(
                length - header_size >= needed as u64,
                "Truncated movie timing"
            );
            let timing = read_at(file, content, needed, budget)?;
            let (scale, duration) = if version == 0 {
                let scale = u32::from_be_bytes(timing[12..16].try_into()?);
                let duration = u32::from_be_bytes(timing[16..20].try_into()?);
                anyhow::ensure!(duration != u32::MAX, "Unknown movie duration");
                (scale, duration as u64)
            } else {
                let scale = u32::from_be_bytes(timing[20..24].try_into()?);
                let duration = u64::from_be_bytes(timing[24..32].try_into()?);
                anyhow::ensure!(duration != u64::MAX, "Unknown movie duration");
                (scale, duration)
            };
            anyhow::ensure!(scale > 0 && duration > 0, "Unknown movie duration");
            return Ok(Some(duration as f64 / scale as f64));
        }
        offset += length;
    }
    Ok(None)
}

fn vint(
    file: &mut std::fs::File,
    offset: &mut u64,
    end: u64,
    id: bool,
    budget: &mut usize,
) -> anyhow::Result<(u64, bool)> {
    anyhow::ensure!(*offset < end, "Truncated WebM metadata");
    let first = read_at(file, *offset, 1, budget)?[0];
    let width = first.leading_zeros() as usize + 1;
    anyhow::ensure!(
        width <= if id { 4 } else { 8 },
        "Invalid WebM element header"
    );
    anyhow::ensure!(
        width as u64 <= end - *offset,
        "Truncated WebM element header"
    );
    let mut value = if id {
        first as u64
    } else {
        (first & (0x7f >> (width - 1))) as u64
    };
    if width > 1 {
        for byte in read_at(file, *offset + 1, width - 1, budget)? {
            value = (value << 8) | byte as u64;
        }
    }
    *offset += width as u64;
    let unknown = !id && value == (1u64 << (7 * width)) - 1;
    Ok((value, unknown))
}

fn webm_duration(
    file: &mut std::fs::File,
    end: u64,
    budget: &mut usize,
    nodes: &mut usize,
) -> anyhow::Result<f64> {
    fn scan(
        file: &mut std::fs::File,
        mut offset: u64,
        end: u64,
        level: u8,
        budget: &mut usize,
        nodes: &mut usize,
    ) -> anyhow::Result<Option<f64>> {
        let mut scale = 1_000_000u64;
        let mut duration = None;
        while offset < end {
            *nodes += 1;
            anyhow::ensure!(*nodes <= 1024, "Excessive WebM metadata");
            let (id, _) = vint(file, &mut offset, end, true, budget)?;
            let (length, unknown) = vint(file, &mut offset, end, false, budget)?;
            anyhow::ensure!(
                !unknown || id == 0x18538067,
                "Unknown WebM timing element size"
            );
            let length = if unknown { end - offset } else { length };
            anyhow::ensure!(length <= end - offset, "WebM element exceeds its container");
            if (level == 0 && id == 0x18538067) || (level == 1 && id == 0x1549a966) {
                if let Some(value) = scan(file, offset, offset + length, level + 1, budget, nodes)?
                {
                    return Ok(Some(value));
                }
            } else if level == 2 && id == 0x2ad7b1 {
                anyhow::ensure!((1..=8).contains(&length), "Invalid WebM time scale");
                scale = read_at(file, offset, length as usize, budget)?
                    .iter()
                    .fold(0, |n, b| (n << 8) | *b as u64);
            } else if level == 2 && id == 0x4489 {
                duration = Some(match length {
                    4 => f32::from_be_bytes(read_at(file, offset, 4, budget)?.try_into().unwrap())
                        as f64,
                    8 => f64::from_be_bytes(read_at(file, offset, 8, budget)?.try_into().unwrap()),
                    _ => anyhow::bail!("Invalid WebM duration"),
                });
            }
            offset += length;
        }
        anyhow::ensure!(scale > 0, "Invalid WebM time scale");
        Ok(duration.map(|duration| duration * scale as f64 / 1_000_000_000.))
    }
    scan(file, 0, end, 0, budget, nodes)?
        .ok_or_else(|| anyhow::anyhow!("The video has no readable WebM duration"))
}
