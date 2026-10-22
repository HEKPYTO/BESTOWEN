//! The collector: one walk, one rule.
//!
//! The walk used to live in each binary, and each copy followed symbolic links
//! with no memory of where it had been. A corpus holding a link back to its
//! own parent therefore walked the same tree over and over: every file under
//! the cycle was read once per repeat, and the walk only stopped when the
//! path grew past the operating system's own limit. Two copies of the walk
//! also meant the server and the CLI could disagree about which files a
//! project holds.
//!
//! The rule is one guard over the canonical path of every entry:
//!
//! * a directory is entered only when its canonical path lies under the
//!   canonical root and has not been entered before;
//! * a file is read only when its canonical path has not been read before.
//!
//! A link that points at a directory outside the root is named and not
//! followed: it is not part of this project. A link that points at a file is
//! followed, and the file is read once, because a shared file linked into a
//! project is ordinary. A link that points at nothing is named and not
//! followed.
//!
//! The rule lives here because both binaries walk the same tree and must
//! agree about it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Directories the walk never enters.
///
/// The corpus sweep's exclusions, so the walk sees the population the
/// published file counts were measured over.
const SKIPPED_DIRECTORIES: [&str; 6] = [
    ".git",
    "deps",
    "_build",
    "node_modules",
    ".elixir_ls",
    ".muse",
];

/// What one walk found.
pub struct Collector {
    /// The `.ex` and `.exs` files under the root, each one once.
    pub files: Vec<PathBuf>,
    /// The links the walk did not follow, and why.
    pub refused: Vec<RefusedLink>,
}

/// A link the walk did not follow.
#[derive(Debug)]
pub struct RefusedLink {
    /// The link, as the walk found it.
    pub link: PathBuf,
    /// Why the walk stopped there.
    pub reason: Reason,
}

/// Why a link was not followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The link points at a directory the walk has already entered.
    Cycle,
    /// The link points outside the root.
    OutsideRoot,
    /// The link points at a file the walk has already read.
    AlreadyRead,
    /// The link cannot be resolved: it points at nothing, or at itself.
    Broken,
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Reason::Cycle => "cycle",
            Reason::OutsideRoot => "outside the root",
            Reason::AlreadyRead => "already read",
            Reason::Broken => "broken",
        };
        f.write_str(text)
    }
}

/// Walk `root` and collect the `.ex` and `.exs` files under it.
///
/// Every file comes back once, and every link the walk refused to follow is
/// named, so a caller can say what it did not read and why.
pub fn collect(root: &Path) -> Collector {
    let mut collector = Collector {
        files: Vec::new(),
        refused: Vec::new(),
    };
    let Ok(canonical_root) = root.canonicalize() else {
        return collector;
    };
    let mut seen = HashSet::new();
    seen.insert(canonical_root.clone());
    walk(
        root,
        &canonical_root,
        &canonical_root,
        &mut seen,
        &mut collector,
    );
    collector
}

/// Walk one directory.
///
/// `dir` is the path as the caller named it and `canonical` is the same
/// directory's canonical path. The two differ when the root itself sits
/// behind a link, and the paths handed back must be the caller's: the server
/// matches them against the URIs the editor sends.
fn walk(
    dir: &Path,
    canonical: &Path,
    root: &Path,
    seen: &mut HashSet<PathBuf>,
    out: &mut Collector,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if SKIPPED_DIRECTORIES.contains(&name.as_ref()) || name.ends_with("worktrees") {
            continue;
        }
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let is_link = metadata.file_type().is_symlink();
        // A real entry under a canonical directory is already canonical. A
        // link has to be resolved, and a link that resolves to nothing is
        // named rather than followed.
        let target = if is_link {
            match path.canonicalize() {
                Ok(target) => target,
                Err(_) => {
                    // A link that points at nothing cannot be resolved, and a
                    // link that points at itself cannot either. Both are named
                    // and neither is followed.
                    out.refused.push(RefusedLink {
                        link: path,
                        reason: Reason::Broken,
                    });
                    continue;
                }
            }
        } else {
            canonical.join(&*name)
        };
        let is_dir = if is_link {
            target.is_dir()
        } else {
            metadata.is_dir()
        };
        if is_dir {
            if !target.starts_with(root) {
                if is_link {
                    out.refused.push(RefusedLink {
                        link: path,
                        reason: Reason::OutsideRoot,
                    });
                }
                continue;
            }
            if !seen.insert(target.clone()) {
                if is_link {
                    out.refused.push(RefusedLink {
                        link: path,
                        reason: Reason::Cycle,
                    });
                }
                continue;
            }
            walk(&path, &target, root, seen, out);
        } else {
            if !seen.insert(target) {
                if is_link {
                    out.refused.push(RefusedLink {
                        link: path,
                        reason: Reason::AlreadyRead,
                    });
                }
                continue;
            }
            if path.extension().is_some_and(|e| e == "ex" || e == "exs") {
                out.files.push(path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A root with one file in it, and nothing else.
    fn fixture(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "bestowen-collector-{}-{name}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("lib")).expect("create the fixture root");
        std::fs::write(root.join("lib/x.ex"), "defmodule X do\nend\n").expect("write the fixture");
        root
    }

    #[cfg(unix)]
    #[test]
    fn a_link_back_to_a_parent_ends_the_walk_and_is_named() {
        let root = fixture("cycle");
        std::os::unix::fs::symlink(root.join("lib"), root.join("lib/back")).expect("make the link");

        let collected = collect(&root);

        assert_eq!(
            collected.files.len(),
            1,
            "the file under the cycle is read once, not once per repeat"
        );
        assert!(
            collected
                .refused
                .iter()
                .any(|r| r.link.ends_with("back") && r.reason == Reason::Cycle),
            "the walk names the link it refused: {:?}",
            collected.refused
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_outside_the_root_is_not_walked() {
        let root = fixture("outside");
        let outside = std::env::temp_dir().join(format!(
            "bestowen-collector-outside-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&outside).expect("create the directory outside");
        std::fs::write(outside.join("y.ex"), "defmodule Y do\nend\n").expect("write the file");
        std::os::unix::fs::symlink(&outside, root.join("out")).expect("make the link");

        let collected = collect(&root);

        assert_eq!(
            collected.files.len(),
            1,
            "the file outside the root is not read"
        );
        assert!(
            collected
                .refused
                .iter()
                .any(|r| r.reason == Reason::OutsideRoot),
            "the walk names the link it refused: {:?}",
            collected.refused
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_is_read_once() {
        let root = fixture("file");
        let shared = std::env::temp_dir().join(format!(
            "bestowen-collector-shared-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&shared);
        std::fs::write(&shared, "defmodule S do\nend\n").expect("write the shared file");
        std::os::unix::fs::symlink(&shared, root.join("s.ex")).expect("make the link");

        let collected = collect(&root);

        assert_eq!(
            collected.files.len(),
            2,
            "the shared file is read once, beside the file in the root"
        );
        assert!(
            collected.refused.is_empty(),
            "a link to a file is followed, not refused: {:?}",
            collected.refused
        );
    }
}
