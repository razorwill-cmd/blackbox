//! Unified-diff parsing for the file views. Pure, tested natively.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Context,
    Added,
    Removed,
    Hunk,
    /// `\ No newline at end of file` and other notes.
    Note,
}

/// One line of a unified diff with its old and new line numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub kind: Kind,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
}

/// One row of a side-by-side view. A hunk header fills both sides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pair {
    pub left: Option<Line>,
    pub right: Option<Line>,
}

/// `@@ -a,b +c,d @@` to the first old and new line numbers.
fn hunk_start(header: &str) -> Option<(u32, u32)> {
    let mut parts = header.split_whitespace().skip(1);
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let first = |s: &str| s.split(',').next()?.parse::<u32>().ok();
    Some((first(old)?, first(new)?))
}

/// Parse a unified diff. File headers (`---`, `+++`) are dropped.
pub fn lines(patch: &str) -> Vec<Line> {
    let (mut old, mut new) = (0u32, 0u32);
    let mut in_hunk = false;
    let mut out = Vec::new();
    for text in patch.lines() {
        if !in_hunk && (text.starts_with("--- ") || text.starts_with("+++ ")) {
            continue;
        }
        let (kind, o, n) = match text.as_bytes().first() {
            Some(b'@') if text.starts_with("@@") => {
                in_hunk = true;
                if let Some((a, b)) = hunk_start(text) {
                    (old, new) = (a, b);
                }
                (Kind::Hunk, None, None)
            }
            Some(b'+') => {
                new += 1;
                (Kind::Added, None, Some(new - 1))
            }
            Some(b'-') => {
                old += 1;
                (Kind::Removed, Some(old - 1), None)
            }
            Some(b'\\') => (Kind::Note, None, None),
            _ => {
                old += 1;
                new += 1;
                (Kind::Context, Some(old - 1), Some(new - 1))
            }
        };
        let body = match kind {
            Kind::Added | Kind::Removed | Kind::Context if !text.is_empty() => &text[1..],
            _ => text,
        };
        out.push(Line {
            kind,
            old: o,
            new: n,
            text: body.to_owned(),
        });
    }
    out
}

/// Pair removed and added runs row by row; context appears on both sides.
pub fn pairs(lines: &[Line]) -> Vec<Pair> {
    let mut out = Vec::new();
    let mut removed: Vec<Line> = Vec::new();
    let mut added: Vec<Line> = Vec::new();
    let flush = |out: &mut Vec<Pair>, removed: &mut Vec<Line>, added: &mut Vec<Line>| {
        let n = removed.len().max(added.len());
        let mut r = removed.drain(..);
        let mut a = added.drain(..);
        for _ in 0..n {
            out.push(Pair {
                left: r.next(),
                right: a.next(),
            });
        }
    };
    for line in lines {
        match line.kind {
            Kind::Removed => {
                // A removal after additions starts a new change block.
                if !added.is_empty() {
                    flush(&mut out, &mut removed, &mut added);
                }
                removed.push(line.clone());
            }
            Kind::Added => added.push(line.clone()),
            _ => {
                flush(&mut out, &mut removed, &mut added);
                out.push(Pair {
                    left: Some(line.clone()),
                    right: Some(line.clone()),
                });
            }
        }
    }
    flush(&mut out, &mut removed, &mut added);
    out
}

/// Lines added and removed.
pub fn stats(lines: &[Line]) -> (usize, usize) {
    lines.iter().fold((0, 0), |(a, r), l| match l.kind {
        Kind::Added => (a + 1, r),
        Kind::Removed => (a, r + 1),
        _ => (a, r),
    })
}

/// The lowercase extension of the file name, if it has one.
pub fn extension(path: &str) -> Option<String> {
    let name = path.rsplit('/').next()?;
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty() && !ext.is_empty()).then(|| ext.to_lowercase())
}

/// Group paths by parent directory ("" for the root), directories sorted.
pub fn by_directory<'a>(paths: impl IntoIterator<Item = &'a str>) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in paths {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        out.entry(dir.to_owned()).or_default().push(name.to_owned());
    }
    for names in out.values_mut() {
        names.sort();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,4 +1,5 @@\n fn main() {\n-    old();\n-    gone();\n+    new();\n+    added();\n+    more();\n     same();\n }\n\\ No newline at end of file\n";

    #[test]
    fn line_numbers_follow_the_hunk_header() {
        let lines = lines(PATCH);
        assert_eq!(lines[0].kind, Kind::Hunk);
        assert_eq!(
            (lines[1].old, lines[1].new, lines[1].text.as_str()),
            (Some(1), Some(1), "fn main() {")
        );
        assert_eq!(
            (lines[2].kind, lines[2].old, lines[2].new),
            (Kind::Removed, Some(2), None)
        );
        assert_eq!(
            (
                lines[4].kind,
                lines[4].old,
                lines[4].new,
                lines[4].text.as_str()
            ),
            (Kind::Added, None, Some(2), "    new();")
        );
        assert_eq!((lines[7].old, lines[7].new), (Some(4), Some(5)));
        assert_eq!(lines.last().unwrap().kind, Kind::Note);
        assert_eq!(stats(&lines), (3, 2));
    }

    #[test]
    fn side_by_side_pairs_removed_with_added() {
        let pairs = pairs(&lines(PATCH));
        let row = |i: usize| {
            let p: &Pair = &pairs[i];
            (
                p.left.as_ref().map(|l| l.text.as_str()),
                p.right.as_ref().map(|l| l.text.as_str()),
            )
        };
        assert_eq!(row(2), (Some("    old();"), Some("    new();")));
        assert_eq!(row(3), (Some("    gone();"), Some("    added();")));
        assert_eq!(row(4), (None, Some("    more();")));
        assert_eq!(row(5), (Some("    same();"), Some("    same();")));
    }

    #[test]
    fn additions_before_a_removal_do_not_pair_across_it() {
        let pairs = pairs(&lines("@@ -1,2 +1,2 @@\n+a\n-b\n"));
        assert_eq!(pairs.len(), 3);
        assert!(pairs[1].left.is_none());
        assert!(pairs[2].right.is_none());
    }

    #[test]
    fn extensions_and_directories() {
        assert_eq!(extension("src/main.RS").as_deref(), Some("rs"));
        assert_eq!(extension(".gitignore"), None);
        assert_eq!(extension("Makefile"), None);
        assert_eq!(extension("a.tar.gz").as_deref(), Some("gz"));
        let dirs = by_directory(["src/b.rs", "README.md", "src/a.rs", "src/ui/x.rs"]);
        assert_eq!(dirs.keys().collect::<Vec<_>>(), ["", "src", "src/ui"]);
        assert_eq!(dirs["src"], ["a.rs", "b.rs"]);
    }
}
