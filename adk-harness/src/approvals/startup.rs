//! The programs of a workspace that run at the harness's next start: what its `.mcp.json`
//! starts and its hooks run (spec 3.1 §7.21, §7.22, §9.2 I3, I54).
//!
//! A trust decision covers the content of each, a write to one needs the approval a protected
//! path needs, and a sandboxed command cannot change one outside a build directory.

use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use super::matcher::fold;

/// The workspace file that declares MCP servers.
pub(crate) const MCP_CONFIG_FILE: &str = ".mcp.json";
/// The workspace file that declares hooks.
pub(crate) const HOOKS_CONFIG_FILE: &str = ".adk/harness.toml";

/// Extensions of files an interpreter runs, so an argument naming one is a program.
const SCRIPT_EXTENSIONS: &[&str] = &[
    "bash", "bat", "cjs", "cmd", "cts", "exe", "fish", "jar", "js", "jsx", "ksh", "lua", "mjs",
    "mts", "php", "pl", "ps1", "py", "pyz", "rb", "sh", "ts", "tsx", "wasm", "zsh",
];

/// Directories builds write, where a sandboxed command may replace a server's program: the
/// change still needs a new trust decision before the program runs.
const BUILD_DIRS: &[&str] = &["target", "node_modules", "dist", "build", "out"];

/// One program of the workspace that a server or a hook runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StartupProgram {
    /// Where the configuration names it, inside the workspace root and lexically normalized.
    /// It may not exist yet, or be a symbolic link.
    pub(crate) path: PathBuf,
    /// The same, relative to the root with `/` separators.
    pub(crate) relative: String,
    /// Whether a hook runs it; otherwise an MCP server does.
    hook: bool,
}

impl StartupProgram {
    /// Whether the root-relative `path`, as written or resolved, is this program's file.
    pub(crate) fn is(&self, root: &Path, path: &Path) -> bool {
        let folded = |path: &Path| -> Vec<String> {
            path.components().map(|part| fold(&part.as_os_str().to_string_lossy())).collect()
        };
        let path = folded(path);
        folded(Path::new(&self.relative)) == path
            || std::fs::canonicalize(&self.path).is_ok_and(|target| {
                target.strip_prefix(root).is_ok_and(|target| folded(target) == path)
            })
    }

    /// Whether a sandboxed command may replace it: a server's program in a build directory.
    pub(crate) fn is_build_output(&self) -> bool {
        !self.hook
            && Path::new(&self.relative)
                .parent()
                .into_iter()
                .flat_map(Path::components)
                .any(|part| BUILD_DIRS.contains(&part.as_os_str().to_string_lossy().as_ref()))
    }
}

/// The programs inside the workspace at `root` (canonical) that `.mcp.json` starts and the
/// hooks of `.adk/harness.toml` run.
///
/// A server's `command` counts when it names a path; its arguments, its environment values and
/// the words of a hook's command count when they name a script or an executable file. A file
/// that a program loads in turn, and a program a package runner such as `npx` finds, are not
/// known here. A configuration file that does not parse names none: nothing starts from it.
pub(crate) fn startup_programs(root: &Path) -> Vec<StartupProgram> {
    let mut found = Vec::new();
    if let Ok(text) = std::fs::read_to_string(root.join(MCP_CONFIG_FILE))
        && let Ok(config) = serde_json::from_str::<Value>(&text)
    {
        // A server starts in the directory the harness was started in.
        let started_in = std::env::current_dir()
            .and_then(std::fs::canonicalize)
            .ok()
            .filter(|dir| dir != root && dir.starts_with(root));
        let bases: Vec<&Path> = std::iter::once(root).chain(started_in.as_deref()).collect();
        for server in config.get("mcpServers").and_then(Value::as_object).into_iter().flatten() {
            let server = server.1;
            if server.get("disabled").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let command = server.get("command").and_then(Value::as_str).unwrap_or_default();
            let args = server.get("args").and_then(Value::as_array).into_iter().flatten();
            let env = server.get("env").and_then(Value::as_object).into_iter().flatten();
            for base in &bases {
                if command.contains(['/', '\\']) {
                    push(root, base, command, true, false, &mut found);
                }
                for word in args.clone().chain(env.clone().map(|(_, value)| value)) {
                    for part in word.as_str().unwrap_or_default().split('=') {
                        push(root, base, part, false, false, &mut found);
                    }
                }
            }
        }
    }
    if let Ok(text) = std::fs::read_to_string(root.join(HOOKS_CONFIG_FILE))
        && let Ok(config) = toml::from_str::<toml::Table>(&text)
    {
        for hook in config.get("hooks").and_then(toml::Value::as_array).into_iter().flatten() {
            let command = hook.get("command").and_then(toml::Value::as_str).unwrap_or_default();
            // The characters that end a word of a shell command, quotes included.
            let words = command.split(|c: char| {
                c.is_whitespace()
                    || matches!(c, ';' | '|' | '&' | '(' | ')' | '<' | '>' | '"' | '\'' | '`' | '=')
            });
            for word in words {
                push(root, root, word, false, true, &mut found);
            }
        }
    }
    found.sort_by(|a, b| (&a.relative, a.hook).cmp(&(&b.relative, b.hook)));
    found.dedup();
    found
}

/// Adds the file `word` names from `base`, when it lies inside `root` and is a program:
/// always when it is the `command` itself, else when it is a script or an executable file.
fn push(
    root: &Path,
    base: &Path,
    word: &str,
    command: bool,
    hook: bool,
    found: &mut Vec<StartupProgram>,
) {
    if word.is_empty() || word.contains('\0') {
        return;
    }
    let mut path = PathBuf::new();
    for component in base.join(word).components() {
        match component {
            Component::ParentDir => {
                path.pop();
            }
            Component::CurDir => {}
            other => path.push(other.as_os_str()),
        }
    }
    // An absolute path may spell the root another way, such as `/tmp` for `/private/tmp`.
    if !path.starts_with(root)
        && let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(parent) = std::fs::canonicalize(parent)
    {
        path = parent.join(name);
    }
    let Ok(relative) = path.strip_prefix(root) else { return };
    let metadata = std::fs::metadata(&path).ok();
    if relative.as_os_str().is_empty() || metadata.as_ref().is_some_and(std::fs::Metadata::is_dir) {
        return;
    }
    #[cfg(unix)]
    let executable = metadata.as_ref().is_some_and(|metadata| {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    });
    #[cfg(not(unix))]
    let executable = false;
    let script = path.extension().is_some_and(|extension| {
        SCRIPT_EXTENSIONS.contains(&extension.to_string_lossy().to_ascii_lowercase().as_str())
    });
    if command || executable || script {
        let relative = relative.to_string_lossy().replace('\\', "/");
        found.push(StartupProgram { path, relative, hook });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(mcp: &str, hooks: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(root.join(".adk")).unwrap();
        std::fs::create_dir_all(root.join("tools/data")).unwrap();
        std::fs::write(root.join(MCP_CONFIG_FILE), mcp).unwrap();
        std::fs::write(root.join(HOOKS_CONFIG_FILE), hooks).unwrap();
        (dir, root)
    }

    #[test]
    fn the_programs_of_servers_and_hooks_are_found_whether_or_not_they_exist() {
        let (_dir, root) = workspace(
            r#"{"mcpServers": {
                "a": {"command": "./tools/server", "args": ["--db", "tools/state.db", "tools/data"]},
                "b": {"command": "python3", "args": ["-u", "tools/../tools/main.py"]},
                "c": {"command": "node", "args": ["--import=./tools/hook.mjs", "@scope/pkg"],
                      "env": {"PYTHONSTARTUP": "tools/init.py", "TOKEN": "abc"}},
                "d": {"command": "./tools/off", "disabled": true},
                "e": {"command": "/usr/bin/true", "args": ["../outside.py"]}
            }}"#,
            "[[hooks]]\nevent = \"post_edit\"\ncommand = \"cd . && 'tools/fmt.sh' --quiet; git status\"\n",
        );
        std::fs::write(root.join("tools/state.db"), "x").unwrap();
        let found: Vec<(String, bool)> = startup_programs(&root)
            .into_iter()
            .map(|program| (program.relative, program.hook))
            .collect();
        let expected = [
            ("tools/fmt.sh", true),
            ("tools/hook.mjs", false),
            ("tools/init.py", false),
            ("tools/main.py", false),
            ("tools/server", false),
        ]
        .map(|(path, hook)| (path.to_string(), hook));
        assert_eq!(found, expected);
    }

    #[test]
    fn configuration_that_does_not_parse_names_no_program() {
        let (_dir, root) = workspace("{", "hooks = [");
        assert_eq!(startup_programs(&root), []);
        let (_dir, root) = workspace("", "");
        assert_eq!(startup_programs(&root), []);
    }

    #[cfg(unix)]
    #[test]
    fn an_executable_argument_and_the_target_of_a_link_are_programs() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let (_dir, root) = workspace(
            r#"{"mcpServers": {"a": {"command": "env", "args": ["tools/run", "tools/link.sh"]}}}"#,
            "",
        );
        std::fs::write(root.join("tools/run"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(root.join("tools/run"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::fs::write(root.join("real.sh"), "").unwrap();
        symlink("../real.sh", root.join("tools/link.sh")).unwrap();
        let found = startup_programs(&root);
        let is = |path: &str| found.iter().any(|program| program.is(&root, Path::new(path)));
        assert!(is("tools/run") && is("Tools/RUN") && is("tools/link.sh") && is("real.sh"));
        assert!(!is("tools/other.sh"));
    }
}
