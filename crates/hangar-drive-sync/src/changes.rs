//! Recent changes of a folder (UX 9.5, ADR 0001, amendment "recent changes per folder"): what
//! differs between two consecutive heads, file by file, and the pages of that list.
//!
//! Pure: the engine hands in the trees and maps the rows onto the window's types. No new record
//! is kept; the list is one more reading of the signed history the timeline and the trash read.

use hangar_drive_protocol::ids::{CommitId, ItemId};

use crate::api::ChangeKind;
use crate::tree::{Node, NodeKind, Tree, ROOT};

/// How much one page may hold and cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Rows of one page.
    pub rows: usize,
    /// Pairs of heads one page compares, so a quiet history does not decode every tree in one
    /// call: at most `pairs + 1` trees per page.
    pub pairs: usize,
}

/// The limits the window's list uses.
pub const PAGE: Limits = Limits {
    rows: 100,
    pairs: 20,
};

/// One difference between two trees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// The item.
    pub item: ItemId,
    /// What happened to it.
    pub kind: ChangeKind,
    /// A directory (only renamed or moved ones have rows).
    pub dir: bool,
    /// The path in the newer tree; for a deleted item the path in the older one.
    pub path: String,
    /// Its name at `path`.
    pub name: String,
    /// The old name of a renamed item, the old parent path of a moved one ("" for the top).
    pub from: Option<String>,
    /// The old name of a moved item that was renamed in the same step; `None` otherwise.
    pub from_name: Option<String>,
}

/// What happened to an item, with what the row names of its old place.
struct Was {
    kind: ChangeKind,
    from: Option<String>,
    from_name: Option<String>,
}

impl Was {
    fn just(kind: ChangeKind) -> Self {
        Self {
            kind,
            from: None,
            from_name: None,
        }
    }
}

/// What changed from `before` to `now`, sorted by path and then item ID, so pages continue in
/// a stable order.
///
/// Files: added, changed (content), deleted, renamed, moved; a file whose content changed
/// counts as changed even when it moved too. Directories: renamed or moved only, since their
/// files carry additions and deletions. A difference in the modification time, the execute
/// flag or the conflict link alone is no row: the person sees nothing of it in the file.
pub fn diff(before: &Tree, now: &Tree) -> Vec<Change> {
    let mut out = Vec::new();
    for (id, node) in now.iter() {
        let was = match before.get(id) {
            None if node.is_dir() => continue,
            None => Was::just(ChangeKind::Added),
            Some(old) => match moved_or_changed(old, node, before) {
                Some(was) => was,
                None => continue,
            },
        };
        out.push(row(now, id, node, was));
    }
    for (id, node) in before.iter() {
        if !node.is_dir() && !now.contains(id) {
            out.push(row(before, id, node, Was::just(ChangeKind::Deleted)));
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path).then(a.item.cmp(&b.item)));
    out
}

fn moved_or_changed(old: &Node, node: &Node, before: &Tree) -> Option<Was> {
    let content = match (&old.kind, &node.kind) {
        (NodeKind::File(a), NodeKind::File(b)) => !a.same_content(b),
        (NodeKind::Directory, NodeKind::Directory) => false,
        // A file that became a directory or back is new content at that place.
        _ => !node.is_dir(),
    };
    if content {
        return Some(Was::just(ChangeKind::Changed));
    }
    let renamed = old.name != node.name;
    if old.parent != node.parent {
        let from = if old.parent == ROOT {
            String::new()
        } else {
            before.path_string(&old.parent).unwrap_or_default()
        };
        // Moved and renamed in one step: without the old name the person could not tell which
        // file this was before.
        return Some(Was {
            kind: ChangeKind::Moved,
            from: Some(from),
            from_name: renamed.then(|| old.name.clone()),
        });
    }
    renamed.then(|| Was {
        kind: ChangeKind::Renamed,
        from: Some(old.name.clone()),
        from_name: None,
    })
}

fn row(tree: &Tree, id: &ItemId, node: &Node, was: Was) -> Change {
    Change {
        item: *id,
        kind: was.kind,
        dir: node.is_dir(),
        path: tree.path_string(id).unwrap_or_else(|| node.name.clone()),
        name: node.name.clone(),
        from: was.from,
        from_name: was.from_name,
    }
}

/// Where a page starts: the newer head of the pair it stopped in and how many rows of that pair
/// were sent already. In the window it is `<commit hex>:<count>`, opaque.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    /// The newer head of the pair.
    pub head: CommitId,
    /// Rows of the pair sent before.
    pub skip: usize,
}

impl Cursor {
    /// Reads a cursor the window got from an earlier page; `None` for anything else.
    pub fn parse(text: &str) -> Option<Self> {
        let (head, skip) = text.split_once(':')?;
        Some(Self {
            head: CommitId::from_hex(head).ok()?,
            skip: skip.parse().ok()?,
        })
    }

    /// The window's form.
    pub fn encode(&self) -> String {
        format!("{}:{}", self.head.to_hex(), self.skip)
    }
}

/// One page in head indices: newest head first, a pair is `(i, i + 1)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPage {
    /// The rows with the index of the newer head of their pair.
    pub rows: Vec<(usize, Change)>,
    /// Where the next page starts (newer head index, rows of it to skip); `None` at the end.
    pub next: Option<(usize, usize)>,
    /// Pairs skipped because one of their trees is no longer held.
    pub expired: u64,
}

/// Reads one page from `count` heads, starting at the pair of head `start` after `skip` of its
/// rows. `tree_of(i)` gives the tree of head `i`, `Ok(None)` when it expired; an error (offline)
/// ends the page. Every tree is read at most once per page.
pub fn page<E>(
    count: usize,
    start: usize,
    skip: usize,
    limits: Limits,
    mut tree_of: impl FnMut(usize) -> Result<Option<Tree>, E>,
) -> Result<RawPage, E> {
    let rows_limit = limits.rows.max(1);
    let pairs_limit = limits.pairs.max(1);
    let mut rows = Vec::new();
    let mut expired = 0;
    let mut pairs = 0;
    let mut skip = skip;
    let mut newer: Option<Option<Tree>> = None;
    let mut i = start;
    while i + 1 < count {
        if pairs == pairs_limit {
            return Ok(RawPage {
                rows,
                next: Some((i, 0)),
                expired,
            });
        }
        let now = match newer.take() {
            Some(tree) => tree,
            None => tree_of(i)?,
        };
        let before = tree_of(i + 1)?;
        pairs += 1;
        if let (Some(now), Some(before)) = (&now, &before) {
            let room = rows_limit - rows.len();
            let mut rest = diff(before, now).into_iter().skip(skip).peekable();
            rows.extend(rest.by_ref().take(room).map(|c| (i, c)));
            if rest.peek().is_some() {
                return Ok(RawPage {
                    rows,
                    next: Some((i, skip + room)),
                    expired,
                });
            }
        } else {
            expired += 1;
        }
        skip = 0;
        newer = Some(before);
        i += 1;
        if rows.len() == rows_limit {
            return Ok(RawPage {
                rows,
                next: (i + 1 < count).then_some((i, 0)),
                expired,
            });
        }
    }
    Ok(RawPage {
        rows,
        next: None,
        expired,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::tests::{file, id};

    fn kinds(changes: &[Change]) -> Vec<(&str, ChangeKind, Option<&str>)> {
        changes
            .iter()
            .map(|c| (c.path.as_str(), c.kind, c.from.as_deref()))
            .collect()
    }

    fn base() -> Tree {
        let mut t = Tree::new();
        t.insert(id(1), Node::dir(ROOT, "Projekte"));
        t.insert(id(2), Node::file(id(1), "Bericht.docx", file(2)));
        t.insert(id(3), Node::file(id(1), "Plan.xlsx", file(3)));
        t.insert(id(4), Node::file(ROOT, "Notizen.txt", file(4)));
        t.insert(id(5), Node::dir(ROOT, "Alt"));
        t
    }

    #[test]
    fn each_kind_of_change_is_one_row_in_path_order() {
        let before = base();
        let mut now = base();
        now.insert(id(2), Node::file(id(1), "Bericht.docx", file(9)));
        now.insert(id(3), Node::file(id(1), "Plan 2.xlsx", file(3)));
        now.remove(&id(4));
        now.insert(id(6), Node::file(id(5), "Neu.md", file(6)));
        now.insert(id(5), Node::dir(id(1), "Alt"));
        assert_eq!(
            kinds(&diff(&before, &now)),
            vec![
                ("Notizen.txt", ChangeKind::Deleted, None),
                ("Projekte/Alt", ChangeKind::Moved, Some("")),
                ("Projekte/Alt/Neu.md", ChangeKind::Added, None),
                ("Projekte/Bericht.docx", ChangeKind::Changed, None),
                (
                    "Projekte/Plan 2.xlsx",
                    ChangeKind::Renamed,
                    Some("Plan.xlsx")
                ),
            ]
        );
    }

    #[test]
    fn metadata_alone_and_empty_directories_give_no_rows() {
        let before = base();
        let mut now = base();
        let mut touched = file(2);
        touched.mtime_ms += 5_000;
        touched.executable = true;
        now.insert(id(2), Node::file(id(1), "Bericht.docx", touched));
        now.insert(id(7), Node::dir(ROOT, "Leer"));
        now.remove(&id(5));
        assert!(diff(&before, &now).is_empty());
    }

    #[test]
    fn a_changed_file_that_moved_counts_as_changed_and_a_moved_one_names_its_old_place() {
        let before = base();
        let mut now = base();
        now.insert(id(2), Node::file(ROOT, "Bericht.docx", file(8)));
        now.insert(id(3), Node::file(id(5), "Plan.xlsx", file(3)));
        assert_eq!(
            kinds(&diff(&before, &now)),
            vec![
                ("Alt/Plan.xlsx", ChangeKind::Moved, Some("Projekte")),
                ("Bericht.docx", ChangeKind::Changed, None),
            ]
        );
    }

    #[test]
    fn a_file_moved_and_renamed_at_once_names_its_old_place_and_its_old_name() {
        let before = base();
        let mut now = base();
        now.insert(id(3), Node::file(id(5), "Plan 2025.xlsx", file(3)));
        now.insert(id(4), Node::file(id(1), "Notizen.txt", file(4)));
        let rows = diff(&before, &now);
        let both = rows.iter().find(|c| c.item == id(3)).unwrap();
        assert_eq!(both.kind, ChangeKind::Moved);
        assert_eq!(both.path, "Alt/Plan 2025.xlsx");
        assert_eq!(both.from.as_deref(), Some("Projekte"));
        assert_eq!(both.from_name.as_deref(), Some("Plan.xlsx"));
        // Moved alone keeps its name, so the row names no old one.
        let moved = rows.iter().find(|c| c.item == id(4)).unwrap();
        assert_eq!(moved.kind, ChangeKind::Moved);
        assert_eq!(moved.from.as_deref(), Some(""));
        assert_eq!(moved.from_name, None);
        assert!(rows
            .iter()
            .all(|c| c.kind != ChangeKind::Renamed || c.from_name.is_none()));
    }

    #[test]
    fn a_deleted_directory_lists_its_files_at_their_old_paths() {
        let before = base();
        let mut now = base();
        now.remove(&id(2));
        now.remove(&id(3));
        now.remove(&id(1));
        assert_eq!(
            kinds(&diff(&before, &now)),
            vec![
                ("Projekte/Bericht.docx", ChangeKind::Deleted, None),
                ("Projekte/Plan.xlsx", ChangeKind::Deleted, None),
            ]
        );
    }

    #[test]
    fn the_cursor_reads_back_what_it_wrote_and_refuses_anything_else() {
        let cursor = Cursor {
            head: CommitId::from_bytes([7; 32]),
            skip: 42,
        };
        assert_eq!(Cursor::parse(&cursor.encode()), Some(cursor));
        assert_eq!(Cursor::parse("nonsense"), None);
        assert_eq!(Cursor::parse(&format!("{}:-1", "07".repeat(32))), None);
        assert_eq!(Cursor::parse("zz:1"), None);
    }

    /// Head `i` (newest first) of a history where every older head held one more file, so each
    /// pair adds exactly `per_pair` files.
    fn history(count: usize, per_pair: usize) -> Vec<Tree> {
        (0..count)
            .map(|i| {
                let mut t = Tree::new();
                for n in 0..(count - 1 - i) * per_pair {
                    let n = u16::try_from(n).unwrap();
                    let mut bytes = [0u8; 16];
                    bytes[..2].copy_from_slice(&n.to_be_bytes());
                    bytes[15] = 1;
                    t.insert(
                        ItemId::from_bytes(bytes),
                        Node::file(ROOT, format!("f{n:05}"), file(1)),
                    );
                }
                t
            })
            .collect()
    }

    fn read_all(trees: &[Tree], limits: Limits) -> (Vec<(usize, Change)>, usize, Vec<usize>) {
        let mut all = Vec::new();
        let mut pages = 0;
        let mut loads = Vec::new();
        let mut at = Some((0, 0));
        while let Some((start, skip)) = at {
            let mut loaded = 0;
            let page = page::<()>(trees.len(), start, skip, limits, |i| {
                loaded += 1;
                Ok(trees.get(i).cloned())
            })
            .unwrap();
            assert!(page.rows.len() <= limits.rows);
            all.extend(page.rows);
            at = page.next;
            pages += 1;
            loads.push(loaded);
        }
        (all, pages, loads)
    }

    #[test]
    fn pages_split_a_large_pair_and_continue_exactly_where_they_stopped() {
        let trees = history(4, 7);
        let whole = read_all(
            &trees,
            Limits {
                rows: 1000,
                pairs: 100,
            },
        );
        assert_eq!(whole.0.len(), 21);
        assert_eq!(whole.1, 1);
        let paged = read_all(
            &trees,
            Limits {
                rows: 5,
                pairs: 100,
            },
        );
        assert_eq!(paged.0, whole.0, "same rows in the same order");
        assert_eq!(paged.1, 5);
    }

    #[test]
    fn a_page_compares_at_most_its_pairs_and_reads_each_tree_once() {
        let trees = history(10, 0);
        let (rows, pages, loads) = read_all(
            &trees,
            Limits {
                rows: 100,
                pairs: 3,
            },
        );
        assert!(rows.is_empty());
        assert_eq!(pages, 3);
        assert!(loads.iter().all(|&n| n <= 4), "{loads:?}");
    }

    #[test]
    fn expired_pairs_are_counted_and_an_error_ends_the_page() {
        let trees = history(4, 1);
        let page = page::<()>(4, 0, 0, PAGE, |i| Ok((i != 1).then(|| trees[i].clone()))).unwrap();
        assert_eq!(page.expired, 2);
        assert_eq!(page.rows.len(), 1);
        assert_eq!(page.rows[0].0, 2);
        assert_eq!(page.next, None);
        assert_eq!(
            super::page::<&str>(4, 0, 0, PAGE, |_| Err("offline")),
            Err("offline")
        );
    }

    #[test]
    fn the_oldest_head_alone_gives_no_rows() {
        let trees = history(1, 3);
        let page = page::<()>(1, 0, 0, PAGE, |i| Ok(trees.get(i).cloned())).unwrap();
        assert!(page.rows.is_empty());
        assert_eq!(page.next, None);
    }
}
