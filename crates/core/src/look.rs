//! Bold, italic and similar formatting of typed text, kept beside the text.
use std::ops::Range;

pub const BOLD: u8 = 1;
pub const ITALIC: u8 = 2;
pub const UNDERLINE: u8 = 4;
pub const STRIKE: u8 = 8;
/// The text is a picture's name in brackets. The picture replaces it.
pub const PICTURE: u8 = 16;

/// One part of the text with the same formatting. Offsets are bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub range: Range<usize>,
    pub look: u8,
}

/// Formatted parts in order, without overlaps or parts that could be joined.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Looks(Vec<Run>);

impl Looks {
    pub fn runs(&self) -> &[Run] {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Adds a part after all others.
    pub fn push(&mut self, range: Range<usize>, look: u8) {
        if range.is_empty() || look == 0 {
            return;
        }
        match self.0.last_mut() {
            // Two pictures side by side stay two pictures.
            Some(last)
                if last.range.end == range.start && last.look == look && look & PICTURE == 0 =>
            {
                last.range.end = range.end;
            }
            _ => self.0.push(Run { range, look }),
        }
    }

    /// The formatting of the character that starts at a position.
    pub fn at(&self, position: usize) -> u8 {
        self.0
            .iter()
            .find(|run| run.range.contains(&position))
            .map_or(0, |run| run.look)
    }

    /// The picture that a position is strictly inside of.
    pub fn picture(&self, position: usize) -> Option<Range<usize>> {
        self.0
            .iter()
            .find(|run| {
                run.look & PICTURE != 0 && run.range.start < position && position < run.range.end
            })
            .map(|run| run.range.clone())
    }

    /// Follows a replacement in the text.
    pub fn replace(&mut self, range: Range<usize>, len: usize, look: u8) {
        let mut next = Self::default();
        for run in &self.0 {
            next.push(run.range.start..run.range.end.min(range.start), run.look);
        }
        next.push(range.start..range.start + len, look);
        for run in &self.0 {
            let start = run.range.start.max(range.end);
            if start < run.range.end {
                let moved = |at: usize| at - range.end + range.start + len;
                next.push(moved(start)..moved(run.range.end), run.look);
            }
        }
        *self = next;
    }

    /// Turns one kind of formatting on or off. Pictures stay as they are.
    pub fn set(&mut self, range: Range<usize>, look: u8, on: bool) {
        let mut next = Self::default();
        let mut at = 0;
        let mut part = |part: Range<usize>, old: u8| {
            let inside = part.start.max(range.start)..part.end.min(range.end);
            if inside.is_empty() || old & PICTURE != 0 {
                next.push(part, old);
                return;
            }
            let new = if on { old | look } else { old & !look };
            next.push(part.start..inside.start, old);
            next.push(inside.clone(), new);
            next.push(inside.end..part.end, old);
        };
        for run in &self.0 {
            part(at..run.range.start, 0);
            part(run.range.clone(), run.look);
            at = run.range.end;
        }
        part(at..range.end.max(at), 0);
        *self = next;
    }

    /// Whether every character has this formatting, besides pictures.
    pub fn all(&self, range: Range<usize>, look: u8) -> bool {
        let mut rest = range.start;
        for run in &self.0 {
            if run.range.end <= rest || run.range.start > rest || rest >= range.end {
                continue;
            }
            if run.look & (look | PICTURE) == 0 {
                return false;
            }
            rest = run.range.end;
        }
        !range.is_empty() && rest >= range.end
    }

    /// Names of the pictures in the text, in order.
    pub fn pictures<'a>(&'a self, text: &'a str) -> impl Iterator<Item = &'a str> {
        self.0
            .iter()
            .filter(|run| run.look & PICTURE != 0)
            .filter_map(|run| picture_name(text.get(run.range.clone())?))
    }
}

/// The name inside the brackets, if this editor could have made it.
pub fn picture_name(text: &str) -> Option<&str> {
    let name = text.strip_prefix('[')?.strip_suffix(']')?;
    pasted_picture(name).then_some(name)
}

/// Whether a file name is one this editor gives to a pasted picture.
pub fn pasted_picture(name: &str) -> bool {
    let Some((id, kind)) = name
        .strip_prefix("picture-")
        .and_then(|rest| rest.split_once('.'))
    else {
        return false;
    };
    (4..=32).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_hexdigit())
        && matches!(kind, "png" | "jpg" | "gif")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn looks(runs: &[(Range<usize>, u8)]) -> Looks {
        let mut looks = Looks::default();
        for (range, look) in runs {
            looks.push(range.clone(), *look);
        }
        looks
    }

    #[test]
    fn formatting_follows_edits_and_joins_again() {
        let mut one = Looks::default();
        one.set(2..6, BOLD, true);
        one.set(4..8, ITALIC, true);
        assert_eq!(
            one,
            looks(&[(2..4, BOLD), (4..6, BOLD | ITALIC), (6..8, ITALIC)])
        );
        assert!(one.all(2..6, BOLD) && !one.all(2..7, BOLD) && !one.all(0..3, BOLD));
        one.set(0..9, ITALIC, false);
        assert_eq!(one, looks(&[(2..6, BOLD)]));
        one.replace(4..4, 3, BOLD);
        assert_eq!(one, looks(&[(2..9, BOLD)]));
        one.replace(3..5, 0, 0);
        assert_eq!(one, looks(&[(2..7, BOLD)]));
        one.replace(0..1, 4, 0);
        assert_eq!(one, looks(&[(5..10, BOLD)]));
        one.replace(6..7, 2, 0);
        assert_eq!(one, looks(&[(5..6, BOLD), (8..11, BOLD)]));
        one.replace(0..20, 0, 0);
        assert!(one.is_empty());
    }

    #[test]
    fn pictures_stay_separate_and_only_known_names_count() {
        let text = "[picture-00ff.png][picture-00fe.jpg] x";
        let mut both = looks(&[(0..18, PICTURE), (18..36, PICTURE)]);
        assert_eq!(
            both.pictures(text).collect::<Vec<_>>(),
            ["picture-00ff.png", "picture-00fe.jpg"]
        );
        both.set(0..text.len(), BOLD, true);
        assert_eq!(both.at(0), PICTURE);
        assert!(both.all(0..text.len(), BOLD));
        assert_eq!(both.picture(5), Some(0..18));
        assert!(both.picture(18).is_none());
        for name in [
            "picture-1.png",
            "picture-00ff.svg",
            "../picture-00ff.png",
            "a.png",
        ] {
            assert!(!pasted_picture(name), "{name}");
        }
    }
}
