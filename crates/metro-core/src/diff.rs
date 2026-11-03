//! Unified diff generation.
//!
//! This is deliberately small: v0.1 diffs whole blobs as text and falls back
//! to `Binary` or `TooLarge` instead of trying to be clever.

pub const DEFAULT_CONTEXT: usize = 3;
const MAX_LCS_CELLS: usize = 4_000_000;
const MAX_DIFF_BYTES: usize = 16 * 1024 * 1024;
const BINARY_SNIFF_BYTES: usize = 8_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffOutput {
    Text(String),
    Binary,
    TooLarge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

/// Produce a unified diff. Returns `Binary` for NUL / invalid UTF-8 input and
/// `TooLarge` when the line matrix would be too big.
pub fn unified_diff(
    old_label: &str,
    new_label: &str,
    old: &[u8],
    new: &[u8],
    context: usize,
) -> DiffOutput {
    let sniff = old.len().min(BINARY_SNIFF_BYTES);
    if old[..sniff].contains(&0) {
        return DiffOutput::Binary;
    }
    let sniff = new.len().min(BINARY_SNIFF_BYTES);
    if new[..sniff].contains(&0) {
        return DiffOutput::Binary;
    }

    let old_text = match std::str::from_utf8(old) {
        Ok(text) => text,
        Err(_) => return DiffOutput::Binary,
    };
    let new_text = match std::str::from_utf8(new) {
        Ok(text) => text,
        Err(_) => return DiffOutput::Binary,
    };

    if old.len() > MAX_DIFF_BYTES || new.len() > MAX_DIFF_BYTES {
        return DiffOutput::TooLarge;
    }
    let old_count = count_lines(old);
    let new_count = count_lines(new);
    if old_count.saturating_mul(new_count) > MAX_LCS_CELLS {
        return DiffOutput::TooLarge;
    }

    let old_lines: Vec<&str> = old_text.split_inclusive('\n').collect();
    let new_lines: Vec<&str> = new_text.split_inclusive('\n').collect();

    let ops = lcs_ops(&old_lines, &new_lines);
    let tagged = tag_lines(&ops, &old_lines, &new_lines);
    let hunks = build_hunks(&tagged, context);

    let mut out = String::new();
    if hunks.is_empty() {
        return DiffOutput::Text(out);
    }
    out.push_str(&format!("--- {old_label}\n+++ {new_label}\n"));
    for hunk in hunks {
        out.push_str(&hunk);
    }
    DiffOutput::Text(out)
}

#[derive(Clone, Debug)]
struct Tagged {
    tag: char,
    line: String,
}

fn count_lines(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    bytes.iter().filter(|byte| **byte == b'\n').count() + 1
}

fn lcs_ops(old: &[&str], new: &[&str]) -> Vec<Op> {
    let n = old.len();
    let m = new.len();
    let width = m + 1;
    let mut table = vec![0u32; (n + 1) * width];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i * width + j] = if old[i] == new[j] {
                table[(i + 1) * width + (j + 1)] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + (j + 1)])
            };
        }
    }
    let mut ops = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if old[i] == new[j] {
            ops.push(Op::Equal(i, j));
            i += 1;
            j += 1;
        } else if table[(i + 1) * width + j] >= table[i * width + (j + 1)] {
            ops.push(Op::Delete(i));
            i += 1;
        } else {
            ops.push(Op::Insert(j));
            j += 1;
        }
    }
    while i < n {
        ops.push(Op::Delete(i));
        i += 1;
    }
    while j < m {
        ops.push(Op::Insert(j));
        j += 1;
    }
    ops
}

fn tag_lines(ops: &[Op], old: &[&str], new: &[&str]) -> Vec<Tagged> {
    ops.iter()
        .map(|op| match *op {
            Op::Equal(i, _) => Tagged {
                tag: ' ',
                line: old[i].to_owned(),
            },
            Op::Delete(i) => Tagged {
                tag: '-',
                line: old[i].to_owned(),
            },
            Op::Insert(j) => Tagged {
                tag: '+',
                line: new[j].to_owned(),
            },
        })
        .collect()
}

fn build_hunks(tagged: &[Tagged], context: usize) -> Vec<String> {
    let changes: Vec<usize> = tagged
        .iter()
        .enumerate()
        .filter(|(_, item)| item.tag != ' ')
        .map(|(index, _)| index)
        .collect();
    if changes.is_empty() {
        return Vec::new();
    }

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for &change in &changes {
        let start = change.saturating_sub(context);
        let end = (change + context + 1).min(tagged.len());
        match ranges.last_mut() {
            Some(last) if start <= last.1 => {
                last.1 = last.1.max(end);
            }
            _ => ranges.push((start, end)),
        }
    }

    let mut hunks = Vec::new();
    for (start, end) in ranges {
        let old_before = tagged[..start]
            .iter()
            .filter(|item| item.tag != '+')
            .count();
        let new_before = tagged[..start]
            .iter()
            .filter(|item| item.tag != '-')
            .count();
        let old_count = tagged[start..end]
            .iter()
            .filter(|item| item.tag != '+')
            .count();
        let new_count = tagged[start..end]
            .iter()
            .filter(|item| item.tag != '-')
            .count();

        let mut body = String::new();
        body.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            if old_count == 0 {
                old_before
            } else {
                old_before + 1
            },
            old_count,
            if new_count == 0 {
                new_before
            } else {
                new_before + 1
            },
            new_count
        ));
        for item in &tagged[start..end] {
            body.push(item.tag);
            body.push_str(&item.line);
            if !item.line.ends_with('\n') {
                body.push('\n');
                body.push_str("\\ No newline at end of file\n");
            }
        }
        hunks.push(body);
    }
    hunks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(output: DiffOutput) -> String {
        match output {
            DiffOutput::Text(text) => text,
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn identical_input_has_no_hunks() {
        assert_eq!(text(unified_diff("a", "b", b"same\n", b"same\n", 3)), "");
    }

    #[test]
    fn simple_change() {
        let diff = text(unified_diff(
            "a/f",
            "b/f",
            b"one\ntwo\nthree\n",
            b"one\nTWO\nthree\n",
            3,
        ));
        assert!(diff.contains("--- a/f\n+++ b/f\n"));
        assert!(diff.contains("-two\n+TWO\n"));
    }

    #[test]
    fn detects_binary_and_large() {
        assert_eq!(unified_diff("a", "b", b"a\0b", b"c", 3), DiffOutput::Binary);
        let big_old = "x\n".repeat(3000);
        let big_new = "y\n".repeat(3000);
        assert_eq!(
            unified_diff("a", "b", big_old.as_bytes(), big_new.as_bytes(), 3),
            DiffOutput::TooLarge
        );
    }

    #[test]
    fn missing_trailing_newline_is_marked() {
        let diff = text(unified_diff("a", "b", b"one", b"two", 3));
        assert!(diff.contains("\\ No newline at end of file\n"));
    }
}
