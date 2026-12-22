//! A line-by-line comparison of a pending pair, and its three-way merge, in this process.
//!
//! `piko merge` runs `$DIFFPROG` and `$MERGEPROG` (`diff3 -m`) on files. A frontend that runs as
//! an ordinary user cannot: the files can be readable by root alone, and the service never
//! starts a program for a caller. So the service sends the bytes, and the frontend compares
//! them with [`merge_lines`]. The result is a list of [`Block`]s the frontend shows, and
//! [`Merged::resolve`] builds the contents the frontend sends back, from the side the user
//! chose for each conflict.
//!
//! # The rule
//!
//! The rule is `diff3`'s. Each side is compared with the base, line by line. A run of base lines
//! that both sides keep is a stable point. Between two stable points, a side whose lines equal
//! the base's did not change them, and the merge takes the other side. Two sides that made the
//! same change agree. Anything else is a conflict. With no base, every difference between the
//! two sides is a conflict, which is what a two-way view offers.
//!
//! The comparison of each pair is Myers' algorithm, bounded by [`DIFF_DEADLINE`]. Past the
//! deadline, the comparison is still correct but no longer the shortest. A conflict can then be
//! larger than it needs to be, never wrong.

use std::time::{Duration, Instant};

use similar::{Algorithm, DiffOp, capture_diff_slices_deadline};

/// How long one comparison may search for the shortest difference.
///
/// Two files of 8 MiB with nothing in common take Myers' algorithm a time that grows with the
/// product of their sizes. Past this, the comparison takes the first difference it has.
pub const DIFF_DEADLINE: Duration = Duration::from_secs(2);

/// The most differences a frontend asks the user about one at a time.
///
/// A pair with more is not merged block by block: it is kept or replaced as a whole, or merged
/// by a program. Past this, a side per conflict is no longer a review a user can follow.
pub const MAX_DIFFERENCES: usize = 200;

/// The most shared lines [`Merged::context`] gives on each side of a block.
pub const CONTEXT_LINES: usize = 3;

/// One run of lines of a merged file. Each text holds whole lines, with their line ends.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Block {
    /// Lines the two sides share, and the base too when there is one.
    Same {
        /// The lines.
        lines: String,
    },
    /// Lines only the installed file changed. The merge keeps them.
    Ours {
        /// The lines of the base.
        base: String,
        /// The lines of the installed file.
        ours: String,
    },
    /// Lines only the package changed. The merge takes them.
    Theirs {
        /// The lines of the base.
        base: String,
        /// The lines of the package's version.
        theirs: String,
    },
    /// Lines both sides changed the same way.
    Both {
        /// The lines of the base.
        base: String,
        /// The lines both sides hold.
        lines: String,
    },
    /// Lines the two sides changed differently. The user chooses one side.
    Conflict {
        /// The lines of the base. Empty in a two-way comparison.
        base: String,
        /// The lines of the installed file.
        ours: String,
        /// The lines of the package's version.
        theirs: String,
    },
}

/// The side a conflict takes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Side {
    /// The installed file's lines.
    Ours,
    /// The package's lines.
    Theirs,
}

/// A pair compared line by line, and merged where it can be.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Merged {
    /// The blocks, in the order of the files.
    pub blocks: Vec<Block>,
    /// Whether a base was given, so that a change is told from a conflict.
    pub three_way: bool,
}

/// The lines around a block that the two files share. Each text holds whole lines.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct Context<'a> {
    /// The lines just before the block. Empty at the start of the files.
    pub before: &'a str,
    /// The lines just after the block. Empty at the end of the files.
    pub after: &'a str,
}

/// How many blocks of each kind a merge holds.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct Tally {
    /// The conflicts: [`Block::Conflict`].
    pub conflicts: usize,
    /// The changes of the package alone: [`Block::Theirs`].
    pub theirs: usize,
    /// The changes of the installed file alone: [`Block::Ours`].
    pub ours: usize,
    /// The changes both sides made alike: [`Block::Both`].
    pub both: usize,
}

impl Merged {
    /// How many conflicts the user must choose a side for.
    #[must_use]
    pub fn conflicts(&self) -> usize {
        self.blocks.iter().filter(|block| matches!(block, Block::Conflict { .. })).count()
    }

    /// How many blocks differ between the two files: every block but [`Block::Same`].
    #[must_use]
    pub fn differences(&self) -> usize {
        self.blocks.iter().filter(|block| !matches!(block, Block::Same { .. })).count()
    }

    /// Whether a frontend asks about this pair block by block: it has at most
    /// [`MAX_DIFFERENCES`] differences.
    #[must_use]
    pub fn reviewable(&self) -> bool {
        self.differences() <= MAX_DIFFERENCES
    }

    /// How many blocks of each kind the merge holds.
    #[must_use]
    pub fn tally(&self) -> Tally {
        let mut tally = Tally::default();
        for block in &self.blocks {
            let count = match block {
                Block::Conflict { .. } => &mut tally.conflicts,
                Block::Theirs { .. } => &mut tally.theirs,
                Block::Ours { .. } => &mut tally.ours,
                Block::Both { .. } => &mut tally.both,
                Block::Same { .. } => continue,
            };
            *count = count.saturating_add(1);
        }
        tally
    }

    /// The line each block starts at in the installed file, counting from 1, in block order.
    ///
    /// A block the package alone changed starts where its base lines stand in the installed
    /// file, which still holds them.
    #[must_use]
    pub fn first_lines(&self) -> Vec<usize> {
        let mut line = 1_usize;
        self.blocks
            .iter()
            .map(|block| {
                let first = line;
                let ours = match block {
                    Block::Same { lines } | Block::Both { lines, .. } => lines,
                    Block::Ours { ours, .. } | Block::Conflict { ours, .. } => ours,
                    Block::Theirs { base, .. } => base,
                };
                line = line.saturating_add(ours.matches('\n').count());
                first
            })
            .collect()
    }

    /// The lines around the block at `index`, at most [`CONTEXT_LINES`] on each side.
    ///
    /// They stop at the next difference, so every line is in the merged file whatever side each
    /// conflict takes.
    #[must_use]
    pub fn context(&self, index: usize) -> Context<'_> {
        let shared = |index: Option<usize>| match index.and_then(|index| self.blocks.get(index)) {
            Some(Block::Same { lines }) => lines.as_str(),
            _ => "",
        };
        Context {
            before: last_lines(shared(index.checked_sub(1))),
            after: first_lines(shared(index.checked_add(1))),
        }
    }

    /// The merged contents: each block as the merge takes it, and each conflict as `choices`
    /// says, in order.
    ///
    /// `None` when `choices` does not hold exactly one side per conflict.
    #[must_use]
    pub fn resolve(&self, choices: &[Side]) -> Option<String> {
        self.resolved_blocks(choices).map(|blocks| blocks.concat())
    }

    /// The lines [`Merged::resolve`] writes for each block, in block order. A block whose lines
    /// the merge deletes gives an empty text.
    ///
    /// `None` when `choices` does not hold exactly one side per conflict.
    #[must_use]
    pub fn resolved_blocks(&self, choices: &[Side]) -> Option<Vec<&str>> {
        let mut choices = choices.iter();
        let mut resolved = Vec::with_capacity(self.blocks.len());
        for block in &self.blocks {
            let lines = match block {
                Block::Same { lines } | Block::Both { lines, .. } => lines,
                Block::Ours { ours, .. } => ours,
                Block::Theirs { theirs, .. } => theirs,
                Block::Conflict { ours, theirs, .. } => match choices.next()? {
                    Side::Ours => ours,
                    Side::Theirs => theirs,
                },
            };
            resolved.push(lines.as_str());
        }
        choices.next().is_none().then_some(resolved)
    }
}

/// The first [`CONTEXT_LINES`] lines of `text`.
fn first_lines(text: &str) -> &str {
    let length = text.split_inclusive('\n').take(CONTEXT_LINES).map(str::len).sum();
    text.get(..length).unwrap_or(text)
}

/// The last [`CONTEXT_LINES`] lines of `text`.
fn last_lines(text: &str) -> &str {
    let length: usize = text.split_inclusive('\n').rev().take(CONTEXT_LINES).map(str::len).sum();
    text.get(text.len().saturating_sub(length)..).unwrap_or(text)
}

/// `contents` as text, when it is one: valid UTF-8, with no NUL byte.
///
/// A file that is not text has no lines to compare. A frontend offers it the whole-file
/// resolutions alone.
#[must_use]
pub fn as_text(contents: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(contents).ok()?;
    (!text.contains('\0')).then_some(text)
}

/// Compares `ours` and `theirs`, and merges them against `base` when it is given.
#[must_use]
pub fn merge_lines(base: Option<&str>, ours: &str, theirs: &str) -> Merged {
    let ours: Vec<&str> = ours.split_inclusive('\n').collect();
    let theirs: Vec<&str> = theirs.split_inclusive('\n').collect();
    let mut blocks = Blocks::default();
    match base {
        Some(base) => {
            let base: Vec<&str> = base.split_inclusive('\n').collect();
            three_way(&base, &ours, &theirs, &mut blocks);
        }
        None => two_way(&ours, &theirs, &mut blocks),
    }
    Merged { blocks: blocks.0, three_way: base.is_some() }
}

/// The blocks being built. A block of the same kind as the last one joins it.
#[derive(Default)]
struct Blocks(Vec<Block>);

impl Blocks {
    /// Adds lines both sides share.
    fn same(&mut self, lines: &[&str]) {
        if lines.is_empty() {
            return;
        }
        if let Some(Block::Same { lines: last }) = self.0.last_mut() {
            last.push_str(&lines.concat());
        } else {
            self.0.push(Block::Same { lines: lines.concat() });
        }
    }

    /// Adds a difference of a two-way comparison, which is always a conflict.
    fn differ(&mut self, ours: &[&str], theirs: &[&str]) {
        if let Some(Block::Conflict { ours: last_ours, theirs: last_theirs, .. }) =
            self.0.last_mut()
        {
            last_ours.push_str(&ours.concat());
            last_theirs.push_str(&theirs.concat());
        } else {
            self.0.push(Block::Conflict {
                base: String::new(),
                ours: ours.concat(),
                theirs: theirs.concat(),
            });
        }
    }

    /// Adds the lines between two stable points of a three-way merge.
    fn chunk(&mut self, base: &[&str], ours: &[&str], theirs: &[&str]) {
        let block = if ours == theirs {
            if ours == base {
                return self.same(base);
            }
            Block::Both { base: base.concat(), lines: ours.concat() }
        } else if ours == base {
            Block::Theirs { base: base.concat(), theirs: theirs.concat() }
        } else if theirs == base {
            Block::Ours { base: base.concat(), ours: ours.concat() }
        } else {
            Block::Conflict { base: base.concat(), ours: ours.concat(), theirs: theirs.concat() }
        };
        self.0.push(block);
    }
}

/// The lines of `old` and `new` that a comparison pairs: for each line of `old`, the index of
/// the line of `new` it is the same as.
fn pairing(old: &[&str], new: &[&str]) -> Vec<Option<usize>> {
    let mut pairs = vec![None; old.len()];
    let deadline = Instant::now().checked_add(DIFF_DEADLINE);
    for op in capture_diff_slices_deadline(Algorithm::Myers, old, new, deadline) {
        if let DiffOp::Equal { old_index, new_index, len } = op {
            for offset in 0..len {
                let paired = new_index.checked_add(offset);
                if let Some(slot) =
                    old_index.checked_add(offset).and_then(|index| pairs.get_mut(index))
                {
                    *slot = paired;
                }
            }
        }
    }
    pairs
}

/// A two-way comparison: the shared lines, and a conflict for each difference.
fn two_way(ours: &[&str], theirs: &[&str], blocks: &mut Blocks) {
    let deadline = Instant::now().checked_add(DIFF_DEADLINE);
    for op in capture_diff_slices_deadline(Algorithm::Myers, ours, theirs, deadline) {
        let (_, old, new) = op.as_tag_tuple();
        let ours = ours.get(old).unwrap_or_default();
        let theirs = theirs.get(new).unwrap_or_default();
        if matches!(op, DiffOp::Equal { .. }) {
            blocks.same(ours);
        } else {
            blocks.differ(ours, theirs);
        }
    }
}

/// `diff3`'s merge of `ours` and `theirs` against `base`.
fn three_way(base: &[&str], ours: &[&str], theirs: &[&str], blocks: &mut Blocks) {
    let to_ours = pairing(base, ours);
    let to_theirs = pairing(base, theirs);
    let paired = |index: usize| {
        let ours = to_ours.get(index).copied().flatten()?;
        let theirs = to_theirs.get(index).copied().flatten()?;
        Some((ours, theirs))
    };
    let (mut at_base, mut at_ours, mut at_theirs) = (0_usize, 0_usize, 0_usize);
    loop {
        // A base line both sides keep, where each side is: a stable point.
        if paired(at_base) == Some((at_ours, at_theirs)) {
            blocks.same(base.get(at_base..=at_base).unwrap_or_default());
            at_base = at_base.saturating_add(1);
            at_ours = at_ours.saturating_add(1);
            at_theirs = at_theirs.saturating_add(1);
            continue;
        }
        // The next stable point, or the end of the three files.
        let next = (at_base..base.len()).find_map(|index| Some((index, paired(index)?)));
        let (end_base, (end_ours, end_theirs)) =
            next.unwrap_or((base.len(), (ours.len(), theirs.len())));
        if (end_base, end_ours, end_theirs) == (at_base, at_ours, at_theirs) {
            break;
        }
        blocks.chunk(
            base.get(at_base..end_base).unwrap_or_default(),
            ours.get(at_ours..end_ours).unwrap_or_default(),
            theirs.get(at_theirs..end_theirs).unwrap_or_default(),
        );
        (at_base, at_ours, at_theirs) = (end_base, end_ours, end_theirs);
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    fn same(lines: &str) -> Block {
        Block::Same { lines: lines.to_owned() }
    }

    /// The case `piko merge` exists for: the user changed one line, the package another, and a
    /// third line was changed by both, differently.
    #[test]
    fn each_side_keeps_its_own_change_and_a_shared_line_is_a_conflict() {
        let base = "a\nb\nc\nd\ne\n";
        let ours = "a\nB\nc\nd\nE1\n";
        let theirs = "a\nb\nc\nD\nE2\n";
        let merged = merge_lines(Some(base), ours, theirs);
        assert_eq!(
            merged.blocks,
            [
                same("a\n"),
                Block::Ours { base: "b\n".to_owned(), ours: "B\n".to_owned() },
                same("c\n"),
                Block::Conflict {
                    base: "d\ne\n".to_owned(),
                    ours: "d\nE1\n".to_owned(),
                    theirs: "D\nE2\n".to_owned(),
                },
            ]
        );
        assert_eq!(merged.conflicts(), 1);
        assert_eq!(merged.resolve(&[Side::Theirs]).unwrap(), "a\nB\nc\nD\nE2\n");
        assert_eq!(merged.resolve(&[Side::Ours]).unwrap(), ours);
    }

    /// A line the package adds where the user changed nothing is taken, and a change both
    /// sides made alike is no conflict.
    #[test]
    fn a_change_of_one_side_is_taken_and_an_equal_change_agrees() {
        let base = "[options]\n#Color\nArch = auto\nCheckSpace\nHoldPkg = pacman\n";
        let ours = "[options]\nColor\nArch = auto\nCheckSpace\nHoldPkg = pacman glibc\n";
        let theirs =
            "[options]\nColor\nArch = auto\nDownloadUser = alpm\nCheckSpace\nHoldPkg = pacman\n";
        let merged = merge_lines(Some(base), ours, theirs);
        assert_eq!(merged.conflicts(), 0);
        assert!(
            merged.blocks.contains(&Block::Both {
                base: "#Color\n".to_owned(),
                lines: "Color\n".to_owned(),
            })
        );
        assert_eq!(
            merged.resolve(&[]).unwrap(),
            "[options]\nColor\nArch = auto\nDownloadUser = alpm\nCheckSpace\nHoldPkg = pacman glibc\n"
        );
    }

    /// Changes on two adjacent lines are one conflict, as `diff3` reports them: no line both
    /// sides keep stands between them.
    #[test]
    fn changes_on_adjacent_lines_are_one_conflict() {
        let merged = merge_lines(Some("a\nb\nc\n"), "a\nB\nc\n", "a\nb\nC\n");
        assert_eq!(merged.conflicts(), 1);
    }

    /// With no base, every difference is a conflict, and choosing a side per conflict
    /// rebuilds either file.
    #[test]
    fn without_a_base_each_difference_is_a_conflict() {
        let ours = "a\nb\nc\n";
        let theirs = "a\nB\nc\nd\n";
        let merged = merge_lines(None, ours, theirs);
        assert!(!merged.three_way);
        assert_eq!(merged.conflicts(), 2);
        assert_eq!(merged.resolve(&[Side::Ours, Side::Ours]).unwrap(), ours);
        assert_eq!(merged.resolve(&[Side::Theirs, Side::Theirs]).unwrap(), theirs);
        assert_eq!(merged.resolve(&[Side::Theirs]), None, "one side per conflict");
    }

    /// A last line with no line end is a line like the others.
    #[test]
    fn a_last_line_without_a_line_end_is_kept_as_it_is() {
        let merged = merge_lines(Some("a\nb"), "a\nb", "a\nc");
        assert_eq!(merged.resolve(&[]).unwrap(), "a\nc");
        let merged = merge_lines(Some(""), "", "x");
        assert_eq!(merged.resolve(&[]).unwrap(), "x");
    }

    /// Identical files are one block, with nothing to choose.
    #[test]
    fn identical_files_are_one_shared_block() {
        let merged = merge_lines(Some("a\n"), "a\nb\n", "a\nb\n");
        assert_eq!(merged.conflicts(), 0);
        assert_eq!(merged.resolve(&[]).unwrap(), "a\nb\n");
        assert_eq!(merge_lines(None, "x\ny\n", "x\ny\n").blocks, [same("x\ny\n")]);
    }

    /// A block's line is where it starts in the installed file, and the tally counts each kind
    /// of block.
    #[test]
    fn each_block_names_its_first_line_in_the_installed_file() {
        let merged = merge_lines(Some("a\nb\nc\nd\n"), "a\nB\nc\nd\n", "a\nb\nc\nD\n");
        assert_eq!(merged.blocks.len(), 4);
        assert_eq!(merged.first_lines(), [1, 2, 3, 4]);
        assert_eq!(merged.tally(), Tally { conflicts: 0, theirs: 1, ours: 1, both: 0 });
        assert_eq!(merged.differences(), 2);
    }

    /// The context of a conflict is what the two files share around it: at most `CONTEXT_LINES`
    /// lines, none past the next difference, and none at an end of the files.
    #[test]
    fn the_context_of_a_block_stops_at_the_bound_and_at_the_next_difference() {
        let ours = "1\n2\n3\n4\nA\n5\nB\n6";
        let theirs = "1\n2\n3\n4\nX\n5\nY\n6";
        let merged = merge_lines(None, ours, theirs);
        assert_eq!(merged.blocks.len(), 5);
        assert_eq!(merged.context(1), Context { before: "2\n3\n4\n", after: "5\n" });
        assert_eq!(merged.context(3), Context { before: "5\n", after: "6" });
        let whole = merge_lines(None, "a\n", "b\n");
        assert_eq!(whole.context(0), Context::default());
        assert_eq!(whole.context(9), Context::default());
    }

    /// Each block gives the lines the merge writes for it, so a frontend can say where each line
    /// of the result comes from.
    #[test]
    fn each_block_gives_the_lines_the_merge_writes_for_it() {
        let merged = merge_lines(Some("a\nb\nc\nd\ne\n"), "a\nc\nD\ne\n", "a\nb\nc\nX\ne\n");
        let resolved = merged.resolved_blocks(&[Side::Theirs]).unwrap();
        assert_eq!(resolved, ["a\n", "", "c\n", "X\n", "e\n"]);
        assert_eq!(merged.resolved_blocks(&[]), None, "one side per conflict");
    }

    /// A pair with more than `MAX_DIFFERENCES` differences is not reviewed block by block.
    #[test]
    fn a_pair_past_the_bound_of_differences_is_not_reviewable() {
        let lines = |every: usize| -> String {
            (0..MAX_DIFFERENCES.saturating_mul(2).saturating_add(4))
                .map(|index| if index % 2 == 0 && index / 2 < every { "x\n" } else { "-\n" })
                .collect()
        };
        let plain = lines(0);
        let at_bound = merge_lines(None, &plain, &lines(MAX_DIFFERENCES));
        assert_eq!(at_bound.differences(), MAX_DIFFERENCES);
        assert!(at_bound.reviewable());
        let past = merge_lines(None, &plain, &lines(MAX_DIFFERENCES.saturating_add(1)));
        assert_eq!(past.differences(), MAX_DIFFERENCES.saturating_add(1));
        assert!(!past.reviewable());
    }

    #[test]
    fn only_utf8_without_a_nul_byte_is_text() {
        assert_eq!(as_text(b"a = 1\n"), Some("a = 1\n"));
        assert_eq!(as_text(b"a\0b"), None);
        assert_eq!(as_text(&[0xff, 0xfe]), None);
    }
}
