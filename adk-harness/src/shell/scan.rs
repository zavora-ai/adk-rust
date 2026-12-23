//! The walk that finds a workspace's protected paths and secret files before each sandboxed
//! command (spec 3.1 §9.2 I26, I29).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use adk_devtools::Workspace;

use super::protect::{ProtectedPaths, SANDBOX_PROTECTED_PATHS, push_gitdir, root_protected_paths};
use crate::approvals::matcher::is_protected_path;

/// How deep below the root nested protected paths and secret files are looked for. The walk
/// goes level by level, so a large tree loses its deepest directories to the visit limit first.
const NESTED_DEPTH: usize = 8;
/// At most this many directory entries are visited looking for nested protected paths.
const NESTED_VISIT_LIMIT: usize = 20_000;
/// Build output and dependency trees, never searched for nested protected paths.
const NESTED_SKIP: &[&str] = &["target", "node_modules"];

/// A path the workspace excludes and does not let commands read
/// ([`Workspace::bash_may_read`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unreadable {
    /// The path, resolved: for an excluded symbolic link, the target.
    pub(crate) path: PathBuf,
    /// Whether an exclusion pattern matches it by where it is, or it is a link's target, so
    /// that moving it or a directory above it would take it out of the pattern's reach.
    pub(crate) placed: bool,
}

/// The walk that finds a workspace's protected paths and secret files before a command runs,
/// with what it remembers from the last one.
///
/// Every walk visits every directory, so a path created since the last command is found; what
/// it saves is reading a directory again whose change time says nothing was added, removed or
/// renamed in it. A program can set a directory's modification time but not its change time.
#[derive(Default)]
pub(crate) struct WorkspaceScan {
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    /// The root and the exclusion patterns the listings were made for.
    key: Vec<String>,
    dirs: HashMap<PathBuf, Listing>,
}

/// What one directory holds that the walk acts on.
#[derive(Default)]
struct Listing {
    /// The directory's identity and change time when it was read; `None` reads it again.
    stamp: Option<Stamp>,
    /// How many entries it has.
    entries: usize,
    /// The directories to look in, with whether each is inside a protected one.
    below: Vec<(PathBuf, bool)>,
    gitdirs: Vec<PathBuf>,
    protected: Vec<PathBuf>,
    unreadable: Vec<Unreadable>,
    /// Symbolic links an exclusion pattern matches.
    links: Vec<PathBuf>,
}

/// A directory's device, inode and change time.
type Stamp = (u64, u64, i64, i64);

/// A directory changed within this time of being read is read again by the next walk: a second
/// change within the clock's resolution would leave the same change time.
const SETTLED_SECS: i64 = 2;

/// The stamp of `dir`; `None` where the platform has no change time a program cannot set.
fn stamp(dir: &Path) -> Option<Stamp> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::symlink_metadata(dir).ok()?;
        Some((metadata.dev(), metadata.ino(), metadata.ctime(), metadata.ctime_nsec()))
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

impl WorkspaceScan {
    /// Finds the protected paths of `ws` and the secret files its commands may not read.
    ///
    /// Root-level names are those of [`root_protected_paths`]. Below the root, existing
    /// protected paths and secret files are found up to eight levels deep, skipping `target`
    /// and `node_modules`. A `.git` directory, at the root or below it, contributes what
    /// [`push_gitdir`] finds.
    pub(crate) fn find(&self, ws: &Workspace) -> ProtectedPaths {
        let root = ws.root();
        let mut found = root_protected_paths(root);
        let key: Vec<String> = std::iter::once(root.to_string_lossy().into_owned())
            .chain(ws.exclude_patterns().map(str::to_string))
            .chain(std::iter::once(String::new()))
            .chain(ws.bash_read_patterns().map(str::to_string))
            .collect();
        let mut seen = self.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut before =
            if seen.key == key { std::mem::take(&mut seen.dirs) } else { HashMap::new() };
        let mut dirs = HashMap::new();
        let mut visited = 0;
        let mut pending = VecDeque::from([(root.to_path_buf(), false, 0usize)]);
        while let Some((dir, inside_protected, depth)) = pending.pop_front() {
            if visited >= NESTED_VISIT_LIMIT {
                tracing::debug!(
                    workspace.root = %root.display(),
                    "the workspace is too large to search every directory for protected paths"
                );
                break;
            }
            let now = stamp(&dir);
            let listing = match before.remove(&dir) {
                Some(listing) if listing.stamp.is_some() && listing.stamp == now => listing,
                _ => Listing::read(ws, &dir, inside_protected, now, NESTED_VISIT_LIMIT - visited),
            };
            visited += listing.entries;
            for gitdir in &listing.gitdirs {
                push_gitdir(gitdir, &mut found.present);
            }
            found.present.extend(listing.protected.iter().cloned());
            found.unreadable.extend(listing.unreadable.iter().cloned());
            for link in &listing.links {
                // A target outside the root is not granted, and the root itself has to be; one
                // the workspace names for commands to read stays readable.
                if let Ok(path) = std::fs::canonicalize(link)
                    && path != root
                    && path.starts_with(root)
                    && !(ws.is_excluded(&path) && ws.bash_may_read(&path))
                {
                    found.unreadable.push(Unreadable { path, placed: true });
                }
            }
            if depth + 1 < NESTED_DEPTH {
                pending.extend(
                    listing.below.iter().map(|(dir, inside)| (dir.clone(), *inside, depth + 1)),
                );
            }
            dirs.insert(dir, listing);
        }
        *seen = Seen { key, dirs };
        found
    }
}

impl Listing {
    /// Reads at most `limit` entries of `dir`, whose stamp was `before` just now.
    fn read(
        ws: &Workspace,
        dir: &Path,
        inside_protected: bool,
        before: Option<Stamp>,
        limit: usize,
    ) -> Self {
        let root = ws.root();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(0));
        let mut listing = Self::default();
        let Ok(entries) = std::fs::read_dir(dir) else { return listing };
        for entry in entries.flatten() {
            if listing.entries >= limit {
                return listing;
            }
            listing.entries += 1;
            let path = entry.path();
            let (Ok(file_type), Ok(relative)) = (entry.file_type(), path.strip_prefix(root)) else {
                continue;
            };
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let unreadable = !ws.bash_may_read(relative);
            if file_type.is_symlink() {
                if unreadable {
                    listing.links.push(path);
                }
                continue;
            }
            if unreadable {
                listing.unreadable.push(Unreadable {
                    path: path.clone(),
                    placed: ws.bash_may_read(Path::new(name.as_ref())),
                });
            }
            let mut protected = inside_protected;
            if dir == root && SANDBOX_PROTECTED_PATHS.contains(&name.as_ref()) {
                // `root_protected_paths` found it.
                protected = true;
            } else if !protected && file_type.is_dir() && name.eq_ignore_ascii_case(".git") {
                listing.gitdirs.push(path.clone());
            } else if !protected && is_protected_path(&relative.to_string_lossy()) {
                protected = true;
                listing.protected.push(path.clone());
            }
            if file_type.is_dir()
                && !unreadable
                && !name.eq_ignore_ascii_case(".git")
                && !NESTED_SKIP.contains(&name.as_ref())
            {
                listing.below.push((path, protected));
            }
        }
        let settled = |stamp: &Stamp| stamp.2 + SETTLED_SECS < now;
        listing.stamp = before.filter(settled).filter(|before| stamp(dir) == Some(*before));
        listing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The symlink cases are Unix-only: creating a symlink on Windows needs a privilege the
    /// test runner does not hold.
    #[test]
    fn missing_and_symlinked_root_paths_are_unprotectable_and_nested_ones_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        for sub in [".git/hooks", "crates/a/.git/hooks", "crates/a/.cargo", "target/x/.git"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        for file in ["AGENTS.md", "crates/a/AGENTS.md", "crates/a/.cargo/config.toml"] {
            std::fs::write(root.join(file), "x").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink("AGENTS.md", root.join("CLAUDE.md")).unwrap();

        let found = WorkspaceScan::default().find(&Workspace::new(&root));

        let mut present: Vec<PathBuf> = found
            .present
            .iter()
            .map(|path| path.strip_prefix(&root).unwrap().to_path_buf())
            .collect();
        present.sort();
        let mut expected: Vec<PathBuf> = [
            // Neither gitdir has all of hooks, config and info, so both stay read-only whole.
            ".git",
            "AGENTS.md",
            "crates/a/.cargo/config.toml",
            "crates/a/.git",
            "crates/a/AGENTS.md",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        if cfg!(unix) {
            expected.push(PathBuf::from("CLAUDE.md"));
        }
        expected.sort();
        assert_eq!(present, expected);
        let unprotectable: Vec<&str> =
            found.unprotectable.iter().map(|(name, _)| name.as_str()).collect();
        assert!(unprotectable.contains(&".envrc"));
        assert!(!unprotectable.contains(&".git"));
        if cfg!(unix) {
            assert!(found.unprotectable.contains(&("CLAUDE.md".to_string(), "is a symlink")));
        }
    }

    #[test]
    fn a_full_gitdir_keeps_hooks_config_and_info_of_itself_and_its_submodules() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        for sub in [
            ".git/hooks",
            ".git/info",
            ".git/objects",
            ".git/modules/lib/hooks",
            ".git/modules/lib/info",
            ".git/modules/lib/modules/inner/hooks",
            ".git/modules/vendor/tool/hooks",
            "crates/a/.git/hooks",
            "crates/a/.git/info",
        ] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        for file in [
            ".git/config",
            ".git/index",
            ".git/modules/lib/HEAD",
            ".git/modules/lib/config",
            ".git/modules/lib/modules/inner/HEAD",
            ".git/modules/vendor/tool/HEAD",
            "crates/a/.git/config",
        ] {
            std::fs::write(root.join(file), "x").unwrap();
        }
        #[cfg(unix)]
        {
            std::fs::create_dir_all(root.join("crates/b/.git/hooks")).unwrap();
            std::fs::write(root.join("crates/b/.git/config"), "x").unwrap();
            std::os::unix::fs::symlink(root.join(".git/info"), root.join("crates/b/.git/info"))
                .unwrap();
        }

        let found = WorkspaceScan::default().find(&Workspace::new(&root));

        let mut git: Vec<PathBuf> = found
            .present
            .iter()
            .map(|path| path.strip_prefix(&root).unwrap().to_path_buf())
            .filter(|path| path.iter().any(|part| part == ".git"))
            .collect();
        git.sort();
        let mut expected: Vec<PathBuf> = [
            ".git/config",
            ".git/hooks",
            ".git/info",
            ".git/modules/lib/config",
            ".git/modules/lib/hooks",
            ".git/modules/lib/info",
            // Without config and info, a submodule's gitdir stays read-only whole.
            ".git/modules/lib/modules/inner",
            ".git/modules/vendor/tool",
            "crates/a/.git/config",
            "crates/a/.git/hooks",
            "crates/a/.git/info",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        if cfg!(unix) {
            // A symlinked entry could be replaced, so its gitdir stays read-only whole.
            expected.push(PathBuf::from("crates/b/.git"));
        }
        expected.sort();
        assert_eq!(git, expected);
        assert!(found.unprotectable.iter().all(|(name, _)| name != ".git"));
    }

    #[test]
    fn mcp_files_and_the_programs_they_start_are_kept_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        for sub in ["tools", "dist", "a/b/c"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        assert!(
            root_protected_paths(&root)
                .unprotectable
                .contains(&(".mcp.json".to_string(), "does not exist"))
        );
        std::fs::write(
            root.join(".mcp.json"),
            r#"{"mcpServers": {"a": {"command": "python3", "args": ["tools/server.py"]},
                               "b": {"command": "node", "args": ["dist/index.js"]}}}"#,
        )
        .unwrap();
        for file in ["tools/server.py", "tools/other.py", "dist/index.js", "a/b/c/.mcp.json"] {
            std::fs::write(root.join(file), "x").unwrap();
        }

        let found = WorkspaceScan::default().find(&Workspace::new(&root));

        let mut present: Vec<&Path> =
            found.present.iter().map(|path| path.strip_prefix(&root).unwrap()).collect();
        present.sort();
        let expected = [".mcp.json", "a/b/c/.mcp.json", "tools/server.py"].map(Path::new);
        assert_eq!(present, expected);
        assert!(found.unprotectable.iter().all(|(name, _)| name != ".mcp.json"));
    }

    #[test]
    fn a_git_file_is_kept_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::write(root.join(".git"), "gitdir: /elsewhere/.git/worktrees/w\n").unwrap();
        let found = WorkspaceScan::default().find(&Workspace::new(&root));
        assert!(found.present.contains(&root.join(".git")), "{found:?}");
        assert!(found.unprotectable.iter().all(|(name, _)| name != ".git"));
    }

    #[test]
    fn a_symlink_out_of_the_root_is_never_granted() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("notes.md"), "private").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path().join("notes.md"), root.join("MEMORY.md"))
            .unwrap();
        let found = WorkspaceScan::default().find(&Workspace::new(&root));
        assert!(found.present.iter().all(|path| path.starts_with(&root)), "{found:?}");
    }

    /// The walk finds what the exclusion patterns match, inside protected directories and deep
    /// down too, and the targets of links they match; templates and dependency trees it leaves.
    #[cfg(unix)]
    #[test]
    fn secret_files_are_found_wherever_a_command_could_read_them() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        for sub in ["a/b/c/d/e/f", ".adk/keys", "conf", "node_modules/x", "vault/prod", ".env.d"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        for file in [
            ".env",
            ".env.example",
            ".env.test",
            ".env.d/inner",
            "a/b/c/d/e/f/.ENV.local",
            ".adk/keys/server.key",
            "conf/production",
            "node_modules/x/test.pem",
            "vault/prod/token",
            "src.rs",
        ] {
            std::fs::write(root.join(file), "x").unwrap();
        }
        let outside = tempfile::NamedTempFile::new().unwrap();
        std::os::unix::fs::symlink("production", root.join("conf/.env")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("conf/away.key")).unwrap();
        std::os::unix::fs::symlink("..", root.join("conf/up.key")).unwrap();
        std::os::unix::fs::symlink("../.env.test", root.join("conf/.env.link")).unwrap();
        let ws = Workspace::new(&root)
            .exclude_globs(
                adk_devtools::DEFAULT_EXCLUDE_GLOBS
                    .iter()
                    .map(|glob| (*glob).to_string())
                    .chain(["vault/**".to_string()]),
            )
            .allow_bash_reads([".env.test".to_string()]);

        let mut found: Vec<(String, bool)> = WorkspaceScan::default()
            .find(&ws)
            .unreadable
            .into_iter()
            .map(|found| {
                let relative = found.path.strip_prefix(&root).unwrap();
                (relative.to_string_lossy().into_owned(), found.placed)
            })
            .collect();
        found.sort();
        let expected = [
            (".adk/keys/server.key", false),
            (".env", false),
            (".env.d", false),
            ("a/b/c/d/e/f/.ENV.local", false),
            ("conf/production", true),
            ("vault/prod", true),
        ];
        assert_eq!(found, expected.map(|(path, placed)| (path.to_string(), placed)));
    }

    /// A directory is read again once anything changed in it, even when its modification time
    /// is put back, so nothing created since the last command is missed.
    #[cfg(unix)]
    #[test]
    fn a_path_created_since_the_last_walk_is_found_whatever_the_modification_time_says() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::write(root.join("a/b/main.rs"), "x").unwrap();
        let ws = Workspace::new(&root);
        let scan = WorkspaceScan::default();
        let nested = root.join("a/b");
        assert!(scan.find(&ws).present.is_empty());
        assert!(
            scan.seen.lock().unwrap().dirs[&nested].stamp.is_none(),
            "a directory that changed just now is not remembered"
        );
        std::thread::sleep(std::time::Duration::from_secs(SETTLED_SECS.unsigned_abs() + 2));
        assert!(scan.find(&ws).present.is_empty());
        assert!(scan.seen.lock().unwrap().dirs[&nested].stamp.is_some());

        let modified = std::fs::metadata(&nested).unwrap().modified().unwrap();
        std::fs::write(nested.join("AGENTS.md"), "x").unwrap();
        std::fs::write(nested.join(".env"), "x").unwrap();
        std::fs::File::open(&nested).unwrap().set_modified(modified).unwrap();
        assert_eq!(std::fs::metadata(&nested).unwrap().modified().unwrap(), modified);

        let found = scan.find(&ws);
        assert_eq!(found.present, [nested.join("AGENTS.md")]);
        let secret = Unreadable { path: nested.join(".env"), placed: false };
        assert_eq!(found.unreadable, [secret]);
        // Another set of patterns starts over.
        assert!(scan.find(&ws.clone().exclude_globs([])).unreadable.is_empty());
        assert_eq!(scan.find(&ws), found);
    }
}
