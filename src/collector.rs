use std::collections::HashSet;
use std::path::{Path, PathBuf};

const SKIPPED_DIRECTORIES: [&str; 3] = ["deps", "_build", "node_modules"];

pub struct Collector {
    pub files: Vec<PathBuf>,
    pub refused: Vec<RefusedLink>,
}

#[derive(Debug)]
pub struct RefusedLink {
    pub link: PathBuf,
    pub reason: Reason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Cycle,
    OutsideRoot,
    AlreadyRead,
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

impl std::fmt::Display for RefusedLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.link.display(), self.reason)
    }
}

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
        root,
        &mut seen,
        &mut collector,
    );
    collector
}

pub fn collect_dependencies(root: &Path) -> Collector {
    let mut collector = Collector {
        files: Vec::new(),
        refused: Vec::new(),
    };
    let Ok(canonical_root) = root.canonicalize() else {
        return collector;
    };
    let Ok(entries) = std::fs::read_dir(root.join("deps")) else {
        return collector;
    };
    let mut seen = HashSet::new();
    seen.insert(canonical_root.clone());
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || SKIPPED_DIRECTORIES.contains(&name.as_ref()) {
            continue;
        }
        let lib = entry.path().join("lib");
        let Ok(metadata) = std::fs::symlink_metadata(&lib) else {
            continue;
        };
        let is_link = metadata.file_type().is_symlink();
        let canonical_lib = match lib.canonicalize() {
            Ok(target) => target,
            Err(_) => {
                if is_link {
                    refuse(&mut collector, lib, Reason::Broken);
                }
                continue;
            }
        };
        if !canonical_lib.is_dir() {
            continue;
        }
        if !canonical_lib.starts_with(&canonical_root) {
            if is_link {
                refuse(&mut collector, lib, Reason::OutsideRoot);
            }
            continue;
        }
        if !seen.insert(canonical_lib.clone()) {
            if is_link {
                refuse(&mut collector, lib, Reason::Cycle);
            }
            continue;
        }
        let Ok(relative) = canonical_lib.strip_prefix(&canonical_root) else {
            continue;
        };
        let reported = root.join(relative);
        walk(
            &reported,
            &canonical_lib,
            &canonical_root,
            root,
            &mut seen,
            &mut collector,
        );
    }
    collector
}

fn walk(
    dir: &Path,
    canonical: &Path,
    canonical_root: &Path,
    caller_root: &Path,
    seen: &mut HashSet<PathBuf>,
    found: &mut Collector,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || SKIPPED_DIRECTORIES.contains(&name.as_ref()) {
            continue;
        }
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let is_link = metadata.file_type().is_symlink();
        let target = if is_link {
            match path.canonicalize() {
                Ok(target) => target,
                Err(_) => {
                    refuse(found, path, Reason::Broken);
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
        let reported = if is_link {
            match target.strip_prefix(canonical_root) {
                Ok(relative) => caller_root.join(relative),
                Err(_) => path.clone(),
            }
        } else {
            path.clone()
        };
        if is_dir {
            if !target.starts_with(canonical_root) {
                if is_link {
                    refuse(found, path, Reason::OutsideRoot);
                }
                continue;
            }
            if !seen.insert(target.clone()) {
                if is_link {
                    refuse(found, path, Reason::Cycle);
                }
                continue;
            }
            walk(&reported, &target, canonical_root, caller_root, seen, found);
        } else {
            if is_link && !target.starts_with(canonical_root) {
                refuse(found, path, Reason::OutsideRoot);
                continue;
            }
            if !seen.insert(target) {
                if is_link {
                    refuse(found, path, Reason::AlreadyRead);
                }
                continue;
            }
            if reported
                .extension()
                .is_some_and(|e| e == "ex" || e == "exs")
            {
                found.files.push(reported);
            }
        }
    }
}

fn refuse(found: &mut Collector, link: PathBuf, reason: Reason) {
    found.refused.push(RefusedLink { link, reason });
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn linked_fixture(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "bestowen-collector-{}-{name}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("deps/lib")).expect("create the fixture root");
        std::fs::write(root.join("deps/lib/x.ex"), "defmodule X do\nend\n")
            .expect("write the fixture");
        std::fs::write(root.join("deps/real.ex"), "defmodule R do\nend\n")
            .expect("write the fixture");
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
    fn a_link_to_a_file_outside_the_root_is_refused() {
        let root = fixture("fileoutside");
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
            collected.files,
            vec![root.join("lib/x.ex")],
            "the file outside the root is not read"
        );
        assert!(
            collected
                .refused
                .iter()
                .any(|r| r.link.ends_with("s.ex") && r.reason == Reason::OutsideRoot),
            "the walk names the link it refused: {:?}",
            collected.refused
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_inside_the_root_is_read_once() {
        let root = fixture("fileinside");
        std::fs::write(root.join("shared.ex"), "defmodule S do\nend\n")
            .expect("write the shared file");
        std::os::unix::fs::symlink(root.join("shared.ex"), root.join("alias.ex"))
            .expect("make the link");

        let collected = collect(&root);

        assert_eq!(
            collected
                .files
                .iter()
                .filter(|path| path.ends_with("shared.ex"))
                .count(),
            1,
            "the shared file is read once, beside the file in the root: {:?}",
            collected.files
        );
        assert_eq!(collected.files.len(), 2, "only the fixture file joins it");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_directory_reports_the_real_path() {
        let root = linked_fixture("dirlink");
        std::os::unix::fs::symlink(root.join("deps/lib"), root.join("cur")).expect("make the link");

        let collected = collect(&root);

        assert_eq!(
            collected.files,
            vec![root.join("deps/lib/x.ex")],
            "the file is reported under its own path, not under the link's"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_reports_the_real_path() {
        let root = linked_fixture("filelink");
        std::os::unix::fs::symlink(root.join("deps/real.ex"), root.join("alias.ex"))
            .expect("make the link");

        let collected = collect(&root);

        assert_eq!(
            collected.files,
            vec![root.join("deps/real.ex")],
            "the file is reported under its own path, not under the link's"
        );
    }

    #[test]
    fn dependencies_collect_only_lib_elixir_files() {
        let root = fixture("depscollect");
        for relative in [
            "deps/dep/lib/dep.ex",
            "deps/dep/lib/nested/deep.exs",
            "deps/dep/test/dep_test.exs",
            "deps/dep/lib/notes.txt",
            "deps/dep/lib/_build/skip.ex",
            "deps/dep/lib/node_modules/skip.ex",
            "deps/dep/lib/deps/skip.ex",
            "deps/dep/mix.exs",
            "deps/.hidden/lib/hidden.ex",
            "deps/other/lib/other.ex",
        ] {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().expect("a parent directory"))
                .expect("create the fixture directory");
            std::fs::write(&path, "defmodule Skip do\nend\n").expect("write the fixture");
        }

        let mut collected = collect_dependencies(&root).files;
        collected.sort();

        assert_eq!(
            collected,
            vec![
                root.join("deps/dep/lib/dep.ex"),
                root.join("deps/dep/lib/nested/deep.exs"),
                root.join("deps/other/lib/other.ex"),
            ]
        );
        assert!(
            !collect(&root)
                .files
                .iter()
                .any(|path| path.starts_with(root.join("deps"))),
            "project collection still skips deps"
        );
    }
}
