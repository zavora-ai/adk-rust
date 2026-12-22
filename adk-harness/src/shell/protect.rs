//! Protected paths a read-write sandbox keeps read-only (spec 3.1 §9.2 I26, I29; §10 S3).

use std::path::{Path, PathBuf};

use crate::approvals::startup::startup_programs;

/// Paths at the workspace root that a read-write sandbox keeps read-only
/// (spec 3.1 §9.1 "Shell", §9.2 I26).
///
/// They are the protected names of spec 3.1 §9.1 as they appear at the root, with `.cargo`
/// standing for `.cargo/config` and `.cargo/config.toml`. A sandboxed command cannot write,
/// create, remove or rename anything beneath one that exists (adk-sandbox S3). Seatbelt also
/// refuses writes to one that does not exist or is a symbolic link by its name, so the command
/// cannot create the one or replace the other. bubblewrap and a container bind-mount what
/// exists, so there `auto_allow_sandboxed` turns on only when all of them exist and none is a
/// symbolic link.
///
/// A `.git` directory stands for its `hooks`, `config` and `info` when all three exist and
/// none is a symlink: they decide which commands git runs, and the index, refs and objects
/// stay writable, so `git add` and `git commit` work inside the sandbox (spec 3.1 §7.33
/// fix 7). Otherwise the whole directory is kept read-only. In a linked worktree or a
/// submodule checkout `.git` is a file naming the gitdir, and the file is kept read-only.
///
/// # Example
///
/// ```rust
/// assert!(adk_harness::SANDBOX_PROTECTED_PATHS.contains(&".git"));
/// assert!(adk_harness::SANDBOX_PROTECTED_PATHS.contains(&"AGENTS.md"));
/// ```
pub const SANDBOX_PROTECTED_PATHS: &[&str] = &[
    ".git",
    ".adk",
    ".skills",
    ".claude",
    ".cargo",
    "AGENTS.md",
    "AGENT.md",
    "CLAUDE.md",
    "MEMORY.md",
    ".mcp.json",
    ".envrc",
    "lefthook.yml",
    "lefthook.yaml",
];

/// Names a program the workspace launches runs or takes its programs from, beyond
/// [`SANDBOX_PROTECTED_PATHS`]: other hook managers' files, tool managers' files, and the
/// configuration of the coding agents that can be members.
///
/// One that exists is kept read-only like any protected path. Seatbelt also refuses to create
/// one at the root; bubblewrap and a container cannot, and `auto_allow_sandboxed` does not ask
/// for them to exist.
#[cfg(feature = "sandbox")]
pub(crate) const GUARDED_NAMES: &[&str] = &[
    ".codex",
    ".cursor",
    ".gemini",
    ".kiro",
    ".husky",
    "lefthook.toml",
    "lefthook.json",
    ".lefthook.yml",
    ".lefthook.yaml",
    ".lefthook.toml",
    ".lefthook.json",
    "lefthook-local.yml",
    "lefthook-local.yaml",
    "lefthook-local.toml",
    "lefthook-local.json",
    ".lefthook-local.yml",
    ".lefthook-local.yaml",
    ".lefthook-local.toml",
    ".lefthook-local.json",
    ".pre-commit-config.yaml",
    ".pre-commit-config.yml",
    "mise.toml",
    ".mise.toml",
    "mise.local.toml",
    ".mise.local.toml",
    ".mise",
    ".tool-versions",
    "rust-toolchain",
    "rust-toolchain.toml",
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
];

/// The entries of a gitdir a read-write sandbox keeps read-only in place of the whole
/// gitdir.
const GITDIR_PROTECTED: &[&str] = &["hooks", "config", "info"];
/// How many levels below a gitdir's `modules` submodule gitdirs are looked for; a
/// submodule's name may contain slashes.
const MODULES_DEPTH: usize = 8;
/// The protected paths of one workspace, as the sandbox can and cannot keep them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ProtectedPaths {
    /// Existing protected paths to grant read-only, inside the root once resolved.
    pub(crate) present: Vec<PathBuf>,
    /// Root-level protected paths the sandbox cannot keep read-only, with the reason.
    pub(crate) unprotectable: Vec<(String, &'static str)>,
    /// Existing secret files and directories no sandboxed command may read.
    #[cfg(any(feature = "sandbox", feature = "docker"))]
    pub(crate) unreadable: Vec<super::scan::Unreadable>,
    /// Directories that are kept whole although only something in them is protected or secret,
    /// each with whether commands also cannot read what it holds.
    #[cfg(any(feature = "sandbox", feature = "docker"))]
    pub(crate) whole: Vec<(PathBuf, bool)>,
}

impl ProtectedPaths {
    /// The unprotectable paths as `name (reason)`, for a refusal message.
    #[cfg(any(feature = "sandbox", feature = "docker"))]
    pub(crate) fn describe_unprotectable(&self) -> String {
        self.unprotectable
            .iter()
            .map(|(name, reason)| format!("{name} ({reason})"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Finds the root-level protected paths of the workspace at `root` (canonical), from
/// [`SANDBOX_PROTECTED_PATHS`], and the programs that `.mcp.json` and the workspace's hooks
/// run, but for a server's program in a build directory, which a build has to replace.
///
/// A symlinked protected path protects its target only when the target is inside the
/// root, and is reported unprotectable, since the link itself can be replaced.
pub(crate) fn root_protected_paths(root: &Path) -> ProtectedPaths {
    let mut found = ProtectedPaths::default();
    for name in SANDBOX_PROTECTED_PATHS {
        let path = root.join(name);
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            found.unprotectable.push(((*name).to_string(), "does not exist"));
            continue;
        };
        if metadata.file_type().is_symlink() {
            found.unprotectable.push(((*name).to_string(), "is a symlink"));
        }
        // A read-only grant of a target outside the root would let the sandbox read it.
        if !std::fs::canonicalize(&path).is_ok_and(|resolved| resolved.starts_with(root)) {
            continue;
        }
        if *name == ".git" && metadata.is_dir() {
            push_gitdir(&path, &mut found.present);
        } else {
            found.present.push(path);
        }
    }
    for program in startup_programs(root) {
        if program.is_build_output() {
            continue;
        }
        if let Ok(resolved) = std::fs::canonicalize(&program.path)
            && resolved.starts_with(root)
            && !found.present.iter().any(|path| resolved.starts_with(path))
        {
            found.present.push(resolved);
        }
    }
    found
}

/// Adds what a read-write sandbox keeps read-only of the gitdir at `gitdir`: its `hooks`,
/// `config` and `info` when all three exist and none is a symlink, and then the same for
/// each submodule gitdir under its `modules`; otherwise the whole gitdir. A directory holding
/// a `HEAD` file is a gitdir; symlinks are not followed. A directory of `modules` that cannot
/// be listed, or lies deeper than a submodule's name reaches, stays read-only whole.
pub(super) fn push_gitdir(gitdir: &Path, present: &mut Vec<PathBuf>) {
    let mut gitdirs = vec![(gitdir.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = gitdirs.pop() {
        let entries: Vec<PathBuf> = GITDIR_PROTECTED.iter().map(|name| dir.join(name)).collect();
        if !entries.iter().all(|entry| {
            std::fs::symlink_metadata(entry).is_ok_and(|metadata| !metadata.is_symlink())
        }) {
            present.push(dir);
            continue;
        }
        present.extend(entries);
        let mut pending = vec![(dir.join("modules"), depth)];
        while let Some((parent, depth)) = pending.pop() {
            let children = match std::fs::read_dir(&parent) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Ok(children) if depth < MODULES_DEPTH => children,
                Ok(_) | Err(_) => {
                    present.push(parent);
                    continue;
                }
            };
            for child in children.flatten() {
                if !child.file_type().is_ok_and(|kind| kind.is_dir()) {
                    continue;
                }
                let path = child.path();
                if path.join("HEAD").is_file() {
                    gitdirs.push((path, depth + 1));
                } else {
                    pending.push((path, depth + 1));
                }
            }
        }
    }
}

#[cfg(all(test, feature = "sandbox"))]
mod tests {
    use super::*;
    use crate::approvals::matcher::is_protected_path;

    #[test]
    fn every_guarded_name_needs_approval_too() {
        for name in GUARDED_NAMES.iter().filter(|name| **name != ".mise") {
            assert!(is_protected_path(name), "{name}");
        }
        assert!(is_protected_path(".mise/config.toml"));
        for name in SANDBOX_PROTECTED_PATHS.iter().filter(|name| **name != ".cargo") {
            assert!(is_protected_path(name), "{name}");
        }
    }
}
