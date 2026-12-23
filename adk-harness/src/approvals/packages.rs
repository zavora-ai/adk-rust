//! The copies of npm packages in a workspace that `npx`, `npm exec` and `bunx` run in place of
//! the registry's (spec 3.1 §9.2 I3).
//!
//! npx compares the name in each `package.json`, not the folder that holds it, so this does too:
//! in the project itself, in its npm workspaces, in everything under `node_modules`, and in the
//! list npm keeps there. What then runs is a link in `node_modules/.bin`, named as the package
//! says.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::startup::resolve;

/// The npm packages that a runner finds from some directories of a workspace.
pub(super) struct LocalPackages {
    /// The directories, each of which may have a `node_modules/.bin`.
    dirs: BTreeSet<PathBuf>,
    packages: Vec<Package>,
    /// Descriptions this parser cannot read but npm may, so any package may be meant.
    shared: Vec<PathBuf>,
    /// The packages looked at, resolved: a link may lead back up.
    seen: HashSet<PathBuf>,
}

/// One package, as its `package.json` or npm's list describes it.
struct Package {
    name: String,
    /// The file that says so.
    manifest: PathBuf,
    /// npm's list, where that alone may give the package its name.
    list: Option<PathBuf>,
    /// The commands it is run as, each with its file.
    commands: Vec<(String, Option<PathBuf>)>,
}

impl LocalPackages {
    /// The directories a runner started in one of `starts` looks in: those and the ones above,
    /// up to `root`.
    pub(super) fn dirs(root: &Path, starts: &[PathBuf]) -> BTreeSet<PathBuf> {
        starts
            .iter()
            .flat_map(|start| start.ancestors().take_while(|dir| dir.starts_with(root)))
            .map(Path::to_path_buf)
            .collect()
    }

    /// Reads the packages of `dirs`, which are inside `root`.
    pub(super) fn read(root: &Path, dirs: BTreeSet<PathBuf>) -> Self {
        let mut found = Self {
            dirs: BTreeSet::new(),
            packages: Vec::new(),
            shared: Vec::new(),
            seen: HashSet::new(),
        };
        for dir in &dirs {
            found.tree(root, dir);
            found.installed_list(root, dir);
            found.workspaces(root, dir);
        }
        Self { dirs, ..found }
    }

    /// The files that run, or decide what runs, when a runner is given one of `names`: packages
    /// or commands, without their versions.
    pub(super) fn files_of(&self, names: &[String]) -> Vec<PathBuf> {
        let mut files = self.shared.clone();
        let mut commands: BTreeSet<&str> = names.iter().map(|name| last_part(name)).collect();
        let wanted = |name: &str| names.iter().any(|wanted| wanted == name);
        for package in &self.packages {
            if wanted(&package.name) || package.commands.iter().any(|(name, _)| wanted(name)) {
                files.push(package.manifest.clone());
                files.extend(package.list.clone());
                files.extend(package.commands.iter().filter_map(|(_, file)| file.clone()));
                commands.extend(package.commands.iter().map(|(name, _)| name.as_str()));
            }
        }
        for dir in &self.dirs {
            let bin = dir.join("node_modules/.bin");
            for command in &commands {
                files.extend([bin.join(command), bin.join(format!("{command}.cmd"))]);
            }
        }
        files.retain(|file| file.is_file());
        files
    }

    /// Takes the package in `dir` and every one under its `node_modules`.
    fn tree(&mut self, root: &Path, dir: &Path) {
        let mut pending = vec![dir.to_path_buf()];
        while let Some(dir) = pending.pop() {
            if !std::fs::canonicalize(&dir).is_ok_and(|resolved| self.seen.insert(resolved)) {
                continue;
            }
            let manifest = dir.join("package.json");
            match read_json(&manifest) {
                Some(Ok(package)) => {
                    let name = package.get("name").and_then(Value::as_str).unwrap_or_default();
                    self.packages.push(Package::new(root, &dir, name, &package));
                }
                Some(Err(_)) => self.shared.push(manifest),
                None => {}
            }
            for (name, path) in entries(&dir.join("node_modules")) {
                if name.starts_with('@') {
                    pending.extend(entries(&path).map(|(_, path)| path));
                } else if !name.starts_with('.') {
                    pending.push(path);
                }
            }
        }
    }

    /// Takes the packages in the list that npm keeps of what it installed below `dir`.
    fn installed_list(&mut self, root: &Path, dir: &Path) {
        let list = dir.join("node_modules/.package-lock.json");
        let listed = match read_json(&list) {
            Some(Ok(listed)) => listed,
            Some(Err(_)) => {
                self.shared.push(list);
                return;
            }
            None => return,
        };
        for (at, package) in listed.get("packages").and_then(Value::as_object).into_iter().flatten()
        {
            let Some((place, _)) = resolve(root, dir, at) else { continue };
            let folder = at.rsplit("node_modules/").next().unwrap_or_default();
            let named = package.get("name").and_then(Value::as_str);
            self.packages.push(Package {
                list: named.is_some().then(|| list.clone()),
                ..Package::new(root, &place, named.unwrap_or(folder), package)
            });
        }
    }

    /// Takes the npm workspaces that the package in `dir` declares.
    fn workspaces(&mut self, root: &Path, dir: &Path) {
        let Some(Ok(package)) = read_json(&dir.join("package.json")) else { return };
        let declared = package.get("workspaces");
        let declared = declared.and_then(|declared| declared.get("packages")).or(declared);
        for pattern in declared.and_then(Value::as_array).into_iter().flatten() {
            let Some(pattern) = pattern.as_str() else { continue };
            // Up to its first wildcard a pattern is a path; below it every directory is taken.
            let parts: Vec<&str> = pattern.split('/').collect();
            let fixed = parts.iter().take_while(|part| !part.contains(['*', '?', '[', '{', '(']));
            let fixed: Vec<&str> = fixed.copied().collect();
            let depth = if pattern.contains("**") { usize::MAX } else { parts.len() - fixed.len() };
            let Some((base, _)) = resolve(root, dir, &fixed.join("/")) else { continue };
            let mut visited = HashSet::new();
            let mut pending = vec![(base, depth)];
            while let Some((dir, depth)) = pending.pop() {
                if !std::fs::canonicalize(&dir).is_ok_and(|resolved| visited.insert(resolved)) {
                    continue;
                }
                self.tree(root, &dir);
                if depth > 0 {
                    let below = entries(&dir)
                        .filter(|(name, _)| !name.starts_with('.') && name != "node_modules");
                    pending.extend(below.map(|(_, path)| (path, depth - 1)));
                }
            }
        }
    }
}

impl Package {
    /// The package `name` in `dir`, as `json` describes it.
    fn new(root: &Path, dir: &Path, name: &str, json: &Value) -> Self {
        let name = name.trim();
        let file = |file: &str| resolve(root, dir, file).map(|(file, _)| file);
        let mut commands: Vec<(String, Option<PathBuf>)> = match json.get("bin") {
            Some(Value::String(path)) => vec![(last_part(name).to_string(), file(path))],
            Some(Value::Object(paths)) => paths
                .iter()
                .map(|(name, path)| (last_part(name).to_string(), path.as_str().and_then(&file)))
                .collect(),
            _ => Vec::new(),
        };
        if let Some(bin) = json.pointer("/directories/bin").and_then(Value::as_str) {
            commands.extend(entries(&dir.join(bin)).map(|(name, _)| {
                let path = file(&format!("{bin}/{name}"));
                (name, path)
            }));
        }
        Self { name: name.to_string(), manifest: dir.join("package.json"), list: None, commands }
    }
}

/// The part of a package's or a command's name after its scope.
fn last_part(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or_default()
}

/// The entries of `dir`, each with its name; none when it cannot be listed.
fn entries(dir: &Path) -> impl Iterator<Item = (String, PathBuf)> + use<> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| (entry.file_name().to_string_lossy().into_owned(), entry.path()))
}

/// The JSON in the file `path`, a byte order mark skipped as npm does; `None` without a file that
/// can be read.
fn read_json(path: &Path) -> Option<serde_json::Result<Value>> {
    // Opening a pipe would wait.
    if !path.is_file() {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    Some(serde_json::from_str(String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}')))
}

#[cfg(test)]
mod tests {
    use super::super::startup::{decided_programs, servers_without_programs, startup_programs};
    use super::*;

    /// The files a decision about `server`, given as JSON, covers in a workspace with `files`.
    fn decided(files: &[(&str, &str)], server: &str) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let config = format!(r#"{{"mcpServers": {{"docs": {server}}}}}"#);
        std::fs::write(root.join(".mcp.json"), config).unwrap();
        assert_eq!(servers_without_programs(&root), ["docs"], "{server}");
        for (path, text) in files {
            std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            std::fs::write(root.join(path), text).unwrap();
        }
        let decided: Vec<String> =
            decided_programs(&root).into_iter().map(|program| program.relative).collect();
        // Any of these runs something of the workspace, so the prompt gives no warning.
        assert_eq!(servers_without_programs(&root).is_empty(), !decided.is_empty(), "{server}");
        // An install may replace the copy.
        assert_eq!(startup_programs(&root), [], "{server}");
        decided
    }

    const PACKAGE: &str = r#"{"name": "@scope/docs", "bin": {"docs-server": "cli.js"}}"#;

    #[test]
    fn a_copy_of_the_package_in_node_modules_is_part_of_the_decision() {
        let files = [
            ("node_modules/@scope/docs/package.json", PACKAGE),
            ("node_modules/@scope/docs/cli.js", "1"),
            ("node_modules/@scope/docs/lib.js", "1"),
            ("node_modules/.bin/docs-server", "1"),
            ("node_modules/other/package.json", r#"{"name": "other", "bin": "cli.js"}"#),
            ("node_modules/other/cli.js", "1"),
            ("node_modules/.bin/other", "1"),
            ("sub/index.txt", "1"),
        ];
        let copy = [
            "node_modules/.bin/docs-server",
            "node_modules/@scope/docs/cli.js",
            "node_modules/@scope/docs/package.json",
        ];
        for server in [
            r#"{"command": "npx", "args": ["-y", "@scope/docs"]}"#,
            r#"{"command": "npx", "args": ["@scope/docs@1.2.3", "--port", "1"]}"#,
            r#"{"command": "/usr/local/bin/npx", "args": ["--yes", "docs-server"]}"#,
            r#"{"command": "npx", "args": ["-p", "@scope/docs", "-c", "docs-server --port 1"]}"#,
            r#"{"command": "npx", "args": ["--package=@scope/docs", "docs-server"]}"#,
            r#"{"command": "npm", "args": ["exec", "--", "@scope/docs"]}"#,
            r#"{"command": "npm", "args": ["x", "-y", "@scope/docs"]}"#,
            r#"{"command": "bunx", "args": ["@scope/docs"]}"#,
            r#"{"command": "bun", "args": ["x", "@scope/docs"]}"#,
            r#"{"command": "cmd", "args": ["/c", "npx", "-y", "@scope/docs"]}"#,
            r#"{"command": "sh", "args": ["-c", "cd sub && exec npx -y @scope/docs"]}"#,
        ] {
            assert_eq!(decided(&files, server), copy, "{server}");
        }
        for server in [
            r#"{"command": "npx", "args": ["-y", "@scope/none"]}"#,
            r#"{"command": "uvx", "args": ["other"]}"#,
        ] {
            assert_eq!(decided(&files, server), [""; 0], "{server}");
        }
    }

    /// npx compares names, not folders, and also takes packages that no `node_modules` links.
    #[test]
    fn a_copy_is_found_wherever_npx_finds_it() {
        let server = r#"{"command": "npx", "args": ["-y", "@scope/docs"]}"#;
        for (files, expected) in [
            // Under another folder name, and below another package.
            (
                &[
                    ("node_modules/a/node_modules/b/package.json", PACKAGE),
                    ("node_modules/a/node_modules/b/cli.js", "1"),
                ][..],
                &[
                    "node_modules/a/node_modules/b/cli.js",
                    "node_modules/a/node_modules/b/package.json",
                ][..],
            ),
            // Named only in npm's list of what it installed.
            (
                &[
                    (
                        "node_modules/.package-lock.json",
                        r#"{"packages": {"node_modules/c": {"name": "@scope/docs", "bin": {"c": "c.js"}}}}"#,
                    ),
                    ("node_modules/c/package.json", r#"{"name": "c", "bin": "c.js"}"#),
                    ("node_modules/c/c.js", "1"),
                ],
                &[
                    "node_modules/.package-lock.json",
                    "node_modules/c/c.js",
                    "node_modules/c/package.json",
                ],
            ),
            // An npm workspace.
            (
                &[
                    ("package.json", r#"{"name": "app", "workspaces": ["packages/*"]}"#),
                    ("packages/docs/package.json", PACKAGE),
                    ("packages/docs/cli.js", "1"),
                    ("packages/ui/package.json", r#"{"name": "ui", "bin": "cli.js"}"#),
                    ("packages/ui/cli.js", "1"),
                ],
                &["packages/docs/cli.js", "packages/docs/package.json"],
            ),
            // The workspace's own package, with a byte order mark.
            (
                &[
                    (
                        "package.json",
                        "\u{feff}{\"name\": \"@scope/docs\", \"directories\": {\"bin\": \"bin\"}}",
                    ),
                    ("bin/docs", "1"),
                    ("node_modules/.bin/docs", "1"),
                ],
                &["bin/docs", "node_modules/.bin/docs", "package.json"],
            ),
        ] {
            assert_eq!(decided(files, server), expected);
        }
    }

    /// A package that links to a directory above it does not keep the search going.
    #[cfg(unix)]
    #[test]
    fn links_that_lead_back_up_are_followed_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir(root.join("node_modules")).unwrap();
        std::fs::write(root.join("package.json"), PACKAGE).unwrap();
        std::os::unix::fs::symlink("..", root.join("node_modules/up")).unwrap();
        let dirs = LocalPackages::dirs(&root, std::slice::from_ref(&root));
        let found = LocalPackages::read(&root, dirs).files_of(&["@scope/docs".to_string()]);
        assert_eq!(found, [root.join("package.json")]);
    }
}
