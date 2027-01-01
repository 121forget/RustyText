//! Pure hit-testing and highlight geometry for the OCR text layer.

use rustytext_core::ocr::{Line, Word};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn union(&self, other: &RectF) -> RectF {
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        RectF {
            x: x0,
            y: y0,
            w: (x1 - x0).max(0.0),
            h: (y1 - y0).max(0.0),
        }
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x <= self.right() && y >= self.y && y <= self.bottom()
    }
}

/// A line's hit band: the union of its word boxes expanded vertically by
/// `max(2, 0.3 * line_height)` and horizontally by 4 px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineBand {
    pub line: usize,
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl LineBand {
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }

    fn distance(&self, x: f32, y: f32) -> f32 {
        let dx = if x < self.left {
            self.left - x
        } else if x > self.right {
            x - self.right
        } else {
            0.0
        };
        let dy = if y < self.top {
            self.top - y
        } else if y > self.bottom {
            y - self.bottom
        } else {
            0.0
        };
        dx.max(0.0) + dy.max(0.0)
    }

    fn center_y(&self) -> f32 {
        (self.top + self.bottom) * 0.5
    }
}

pub fn line_bands(lines: &[Line]) -> Vec<LineBand> {
    let mut bands = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        let Some((x, y, w, h)) = line.bounds() else {
            continue;
        };
        let pad_y = (h * 0.3).max(2.0);
        bands.push(LineBand {
            line: index,
            left: x - 4.0,
            top: y - pad_y,
            right: x + w + 4.0,
            bottom: y + h + pad_y,
        });
    }
    bands
}

fn nearest_word(line: &Line, x: f32) -> Option<usize> {
    let mut best: Option<(usize, f32)> = None;
    for (index, word) in line.words.iter().enumerate() {
        let center = word.x + word.w * 0.5;
        // Prefer a word whose box contains x; otherwise distance to its span.
        let distance = if x < word.x {
            word.x - x
        } else if x > word.right() {
            x - word.right()
        } else {
            0.0
        };
        let score = distance * 4.0 + (center - x).abs() * 0.001;
        if best.is_none_or(|(_, current)| score < current) {
            best = Some((index, score));
        }
    }
    best.map(|(index, _)| index)
}

/// Start hit: the press must land inside a line band (text or its immediate
/// neighbourhood). Pressing blank space starts nothing.
pub fn hit_start(lines: &[Line], x: f32, y: f32) -> Option<(usize, usize)> {
    let bands = line_bands(lines);
    let mut best: Option<&LineBand> = None;
    for band in &bands {
        if band.contains(x, y)
            && best.is_none_or(|current| {
                (band.center_y() - y).abs() < (current.center_y() - y).abs()
            })
        {
            best = Some(band);
        }
    }
    let band = best?;
    let line = &lines[band.line];
    nearest_word(line, x).map(|word| (band.line, word))
}

/// End hit: snaps to the nearest line band when the pointer leaves the text.
pub fn hit_end(lines: &[Line], x: f32, y: f32) -> Option<(usize, usize)> {
    if let Some(hit) = hit_start(lines, x, y) {
        return Some(hit);
    }
    let bands = line_bands(lines);
    let band = bands.iter().min_by(|a, b| {
        a.distance(x, y)
            .partial_cmp(&b.distance(x, y))
            .unwrap_or(std::cmp::Ordering::Equal)
    })?;
    let line = &lines[band.line];
    nearest_word(line, x).map(|word| (band.line, word))
}

/// Normalizes a drag range so the earlier endpoint comes first.
pub fn normalize_range(
    start: (usize, usize),
    end: (usize, usize),
) -> ((usize, usize), (usize, usize)) {
    if start <= end {
        (start, end)
    } else {
        (end, start)
    }
}

/// Word ranges included by a document-order selection, one entry per line.
pub fn selected_word_ranges(
    lines: &[Line],
    start: (usize, usize),
    end: (usize, usize),
) -> Vec<(usize, usize, usize)> {
    let (start, end) = normalize_range(start, end);
    if start.0 >= lines.len() || end.0 >= lines.len() {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    for line_index in start.0..=end.0 {
        let words = &lines[line_index].words;
        if words.is_empty() {
            continue;
        }
        let (from, to) = if start.0 == end.0 {
            (start.1, end.1)
        } else if line_index == start.0 {
            (start.1, words.len() - 1)
        } else if line_index == end.0 {
            (0, end.1)
        } else {
            (0, words.len() - 1)
        };
        if from <= to && to < words.len() {
            ranges.push((line_index, from, to));
        }
    }
    ranges
}

pub fn selection_bounds(
    lines: &[Line],
    start: (usize, usize),
    end: (usize, usize),
) -> Option<RectF> {
    let ranges = selected_word_ranges(lines, start, end);
    let mut result: Option<RectF> = None;
    for (line_index, from, to) in ranges {
        for word in &lines[line_index].words[from..=to] {
            let rect = RectF {
                x: word.x,
                y: word.y,
                w: word.w,
                h: word.h,
            };
            result = Some(match result {
                Some(current) => current.union(&rect),
                None => rect,
            });
        }
    }
    result
}

pub fn selected_rects(
    lines: &[Line],
    start: (usize, usize),
    end: (usize, usize),
) -> Vec<RectF> {
    let mut rects = Vec::new();
    for (line_index, from, to) in selected_word_ranges(lines, start, end) {
        for word in &lines[line_index].words[from..=to] {
            rects.push(RectF {
                x: word.x,
                y: word.y,
                w: word.w,
                h: word.h,
            });
        }
    }
    rects
}

#[allow(dead_code)]
pub fn word_at<'a>(lines: &'a [Line], index: (usize, usize)) -> Option<&'a Word> {
    lines.get(index.0)?.words.get(index.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(t: &str, x: f32, y: f32, w: f32, h: f32) -> Word {
        Word {
            text: t.into(),
            x,
            y,
            w,
            h,
        }
    }

    fn sample() -> Vec<Line> {
        vec![
            Line {
                words: vec![
                    word("设置", 10.0, 10.0, 40.0, 20.0),
                    word("界面", 55.0, 10.0, 40.0, 20.0),
                ],
            },
            Line {
                words: vec![
                    word("abc", 10.0, 50.0, 30.0, 20.0),
                    word("def", 45.0, 50.0, 30.0, 20.0),
                ],
            },
        ]
    }

    #[test]
    fn start_requires_landing_in_a_line_band() {
        let lines = sample();
        assert_eq!(hit_start(&lines, 12.0, 12.0), Some((0, 0)));
        assert_eq!(hit_start(&lines, 70.0, 20.0), Some((0, 1)));
        assert_eq!(hit_start(&lines, 20.0, 60.0), Some((1, 0)));
        // Blank space between the two lines starts nothing.
        assert_eq!(hit_start(&lines, 20.0, 38.0), None);
        // Far outside horizontal bounds also starts nothing.
        assert_eq!(hit_start(&lines, 300.0, 20.0), None);
    }

    #[test]
    fn end_snaps_to_nearest_line_and_word() {
        let lines = sample();
        assert_eq!(hit_end(&lines, 20.0, 80.0), Some((1, 0)));
        assert_eq!(hit_end(&lines, 80.0, 60.0), Some((1, 1)));
        assert_eq!(hit_end(&lines, 100.0, 20.0), Some((0, 1)));
    }

    #[test]
    fn selection_ranges_cover_first_middle_and_last_lines() {
        let lines = sample();
        let ranges = selected_word_ranges(&lines, (0, 1), (1, 0));
        assert_eq!(ranges, vec![(0, 1, 1), (1, 0, 0)]);
        let reversed = selected_word_ranges(&lines, (1, 0), (0, 1));
        assert_eq!(reversed, ranges);
        let bounds = selection_bounds(&lines, (0, 1), (1, 0)).unwrap();
        assert_eq!(bounds.x, 10.0);
        assert_eq!(bounds.y, 10.0);
        assert_eq!(bounds.right(), 95.0);
        assert_eq!(bounds.bottom(), 70.0);
        assert_eq!(selected_rects(&lines, (0, 0), (0, 1)).len(), 2);
    }
}
