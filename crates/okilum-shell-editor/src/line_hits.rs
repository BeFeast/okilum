//! Which ranges of a projection touch which display line (#3564).
//!
//! The Live Preview host rebuilds its display lines on every frame, so on
//! every keystroke. Looking through all styles, marks and links of the note
//! for each line made that work grow with lines times ranges.
use std::ops::Range;

/// `(line, index)` for every line a range touches, sorted by line. Ranges on
/// one line keep the order they were given in: later styles and markers
/// override earlier ones, and providers may list them unsorted.
pub(crate) struct LineHits(Vec<(usize, usize)>);

impl LineHits {
    /// `line_starts` holds the first byte of every line, ascending from 0.
    pub(crate) fn new(
        line_starts: &[usize],
        ranges: impl IntoIterator<Item = Range<usize>>,
    ) -> Self {
        let mut hits = Vec::new();
        for (index, range) in ranges.into_iter().enumerate() {
            #[cfg(test)]
            if probe::scans_every_range() {
                hits.extend((0..line_starts.len()).map(|line| (line, index)));
                continue;
            }
            if range.start >= range.end {
                continue;
            }
            let first = line_starts
                .partition_point(|&start| start <= range.start)
                .saturating_sub(1);
            let end = line_starts.partition_point(|&start| start < range.end);
            hits.extend((first..end).map(|line| (line, index)));
        }
        // Stable: the given order survives within a line.
        hits.sort_by_key(|&(line, _)| line);
        Self(hits)
    }

    /// Indices of the ranges touching `line`, in the order they were given.
    pub(crate) fn on(&self, line: usize) -> impl Iterator<Item = usize> + '_ {
        let start = self.0.partition_point(|&(at, _)| at < line);
        self.0[start..]
            .iter()
            .take_while(move |&&(at, _)| at == line)
            .map(|&(_, index)| {
                #[cfg(test)]
                probe::visit();
                index
            })
    }
}

/// Counts the ranges looked at, and can bring back the scan of every range
/// for every line as the reference for results and work.
#[cfg(test)]
pub(crate) mod probe {
    use std::cell::Cell;

    thread_local! {
        static VISITED: Cell<usize> = const { Cell::new(0) };
        static SCAN_ALL: Cell<bool> = const { Cell::new(false) };
    }
    pub(super) fn visit() {
        VISITED.with(|n| n.set(n.get() + 1));
    }
    pub(super) fn scans_every_range() -> bool {
        SCAN_ALL.with(Cell::get)
    }
    /// The result of `run` and the number of ranges it looked at.
    pub(crate) fn measure<T>(scan_all: bool, run: impl FnOnce() -> T) -> (T, usize) {
        VISITED.with(|n| n.set(0));
        SCAN_ALL.with(|scan| scan.set(scan_all));
        let result = run();
        SCAN_ALL.with(|scan| scan.set(false));
        (result, VISITED.with(Cell::get))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hits_are_the_overlapping_ranges_in_their_given_order() {
        // Lines "ab", "", "cdef", "g", with bytes 2, 3 and 8 as line breaks.
        let text = "ab\n\ncdef\ng";
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
        // Every range, longest first: unsorted, overlapping, empty, reversed
        // and past the end.
        let mut ranges = Vec::new();
        for start in (0..=text.len() + 1).rev() {
            for end in (0..=text.len() + 1).rev() {
                ranges.push(start..end);
            }
        }
        let hits = LineHits::new(&starts, ranges.iter().cloned());
        for (line, &start) in starts.iter().enumerate() {
            let end = start + text[start..].split('\n').next().unwrap().len();
            let overlaps = |ix: &usize| ranges[*ix].start.max(start) < ranges[*ix].end.min(end);
            let expected: Vec<usize> = (0..ranges.len()).filter(overlaps).collect();
            assert_eq!(hits.on(line).filter(overlaps).collect::<Vec<_>>(), expected);
        }
        assert_eq!(hits.on(starts.len()).count(), 0);
    }
}
