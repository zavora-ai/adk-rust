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

/// Extensions of files that hold what a program reads or writes, so a server's argument naming
/// one is no program: a database a server keeps would need a new decision after every run.
const DATA_EXTENSIONS: &[&str] = &[
    "csv", "db", "db3", "duckdb", "gif", "jpeg", "jpg", "jsonl", "log", "md", "ndjson", "pdf",
    "png", "sqlite", "sqlite3", "svg", "tsv", "txt",
];

/// What a runtime adds to a name without an extension when it looks for the file.
const IMPLIED_EXTENSIONS: &[&str] =
    &["js", "json", "node", "mjs", "cjs", "ts", "mts", "cts", "tsx", "jsx", "py"];

/// Programs that run the file or the directory given to them, by name without a version.
const INTERPRETERS: &[&str] = &[
    ".",
    "ash",
    "bash",
    "bun",
    "cmd",
    "dash",
    "deno",
    "electron",
    "fish",
    "java",
    "ksh",
    "lua",
    "node",
    "nodejs",
    "perl",
    "php",
    "powershell",
    "pwsh",
    "pypy",
    "python",
    "pythonw",
    "ruby",
    "sh",
    "source",
    "ts-node",
    "tsx",
    "zsh",
];

/// The names, without their extension, of the file a runtime starts in a directory.
const DIRECTORY_ENTRIES: &[&str] = &["index", "main", "__main__", "__init__"];

/// The files that say how the package in a directory starts.
const PACKAGE_FILES: &[&str] = &["package.json", "pyproject.toml"];

/// At most this many directories of one command are searched, and this many of its words.
const MAX_BASES: usize = 16;
const MAX_WORDS: usize = 4096;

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
    pub(crate) hook: bool,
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
/// A command is not interpreted. Each of its words, those of a script given to `sh -c` and
/// those joined to an option or a variable included, is tried as every file it can name:
///
/// | A word | Names |
/// |--------|-------|
/// | A path | The file, from the root and from every directory another word names, with the extensions a runtime adds |
/// | A Python module | Its file, and the packages above it |
/// | A directory an interpreter runs, or a server is given | Its `index`, `main`, `__main__` and `__init__` files, its package file, and what that names |
///
/// An argument of a server counts whatever its file is called, but for documents and databases;
/// a word of a hook, or of a variable a server gets, counts when it is a script, is executable,
/// has no extension, or follows an interpreter. So a file that a command only reads may be
/// listed. A file that a program loads in turn, and a program a package runner such as `npx`
/// finds, are not known here. A configuration file that does not parse names none: nothing
/// starts from it.
pub(crate) fn startup_programs(root: &Path) -> Vec<StartupProgram> {
    let mut found: Vec<StartupProgram> =
        servers(root).into_iter().flat_map(|(_, programs)| programs).collect();
    if let Ok(text) = std::fs::read_to_string(root.join(HOOKS_CONFIG_FILE))
        && let Ok(config) = toml::from_str::<toml::Table>(&text)
    {
        for hook in config.get("hooks").and_then(toml::Value::as_array).into_iter().flatten() {
            let command = hook.get("command").and_then(toml::Value::as_str).unwrap_or_default();
            let mut search = Search::new(root, true, vec![root.to_path_buf()]);
            search.text(command, Reach::Word);
            found.extend(search.run());
        }
    }
    found.sort_by(|a, b| (&a.relative, a.hook).cmp(&(&b.relative, b.hook)));
    found.dedup();
    found
}

/// The servers of `.mcp.json` that would start although no file of the workspace is known to be
/// what they run, by name: a change to one of those files asks for no new decision.
pub(crate) fn servers_without_programs(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = servers(root)
        .into_iter()
        .filter(|(_, programs)| !programs.iter().any(|program| program.path.is_file()))
        .map(|(name, _)| name)
        .collect();
    names.sort_unstable();
    names
}

/// The enabled servers of `.mcp.json`, each with the programs of the workspace it runs.
fn servers(root: &Path) -> Vec<(String, Vec<StartupProgram>)> {
    let Ok(text) = std::fs::read_to_string(root.join(MCP_CONFIG_FILE)) else { return Vec::new() };
    let Ok(config) = serde_json::from_str::<Value>(&text) else { return Vec::new() };
    // A server starts in the directory the harness was started in.
    let started_in = std::env::current_dir()
        .and_then(std::fs::canonicalize)
        .ok()
        .filter(|dir| dir != root && dir.starts_with(root));
    let starts: Vec<PathBuf> = std::iter::once(root.to_path_buf()).chain(started_in).collect();
    let mut found = Vec::new();
    for (name, server) in config.get("mcpServers").and_then(Value::as_object).into_iter().flatten()
    {
        if server.get("disabled").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let command = server.get("command").and_then(Value::as_str).unwrap_or_default();
        let args = server.get("args").and_then(Value::as_array).into_iter().flatten();
        let env = server.get("env").and_then(Value::as_object).into_iter().flatten();
        let mut search = Search::new(root, false, starts.clone());
        if command.contains(['/', '\\']) {
            search.words.push(Word::new(command, Reach::Program));
        }
        let line: Vec<String> = std::iter::once(command)
            .chain(args.filter_map(Value::as_str))
            .map(str::to_string)
            .collect();
        search.line(&line, Reach::Argument, 0);
        for (_, value) in env {
            search.text(value.as_str().unwrap_or_default(), Reach::Word);
        }
        found.push((name.clone(), search.run()));
    }
    found
}

/// Which files a word counts for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// Any: the word stands where a program does.
    Program,
    /// Any but documents and databases.
    Argument,
    /// A script, an executable file, or a file without an extension.
    Word,
}

/// Something a command line may name.
struct Word {
    text: String,
    reach: Reach,
    /// Whether it is a Python module although it has no dot.
    module: bool,
}

impl Word {
    fn new(text: &str, reach: Reach) -> Self {
        Self { text: text.to_string(), reach, module: false }
    }
}

/// The search for the files that one command line runs.
struct Search<'a> {
    root: &'a Path,
    hook: bool,
    /// Where a relative word is resolved from; the first `starts` are where the command starts.
    bases: Vec<PathBuf>,
    starts: usize,
    words: Vec<Word>,
    found: Vec<StartupProgram>,
}

impl<'a> Search<'a> {
    fn new(root: &'a Path, hook: bool, bases: Vec<PathBuf>) -> Self {
        let starts = bases.len();
        Self { root, hook, bases, starts, words: Vec::new(), found: Vec::new() }
    }

    /// Adds the words of `text`, a shell command or a value.
    fn text(&mut self, text: &str, reach: Reach) {
        for command in shell_commands(text) {
            self.line(&command, reach, 0);
        }
        self.pieces(text, reach);
    }

    /// Adds the words of `line`, the arguments of one command.
    fn line(&mut self, line: &[String], reach: Reach, depth: usize) {
        for (at, word) in line.iter().enumerate() {
            // A script given to a shell is one word that holds others.
            if depth < 4 && word.contains(char::is_whitespace) {
                for command in shell_commands(word) {
                    self.line(&command, reach, depth + 1);
                }
            }
            self.pieces(word, reach);
            let module = match word.as_str() {
                "-m" | "--module" => line.get(at + 1).map(String::as_str),
                glued => glued.strip_prefix("-m").filter(|_| !glued.starts_with("--")),
            };
            if let Some(module) = module {
                self.words.push(Word { module: true, ..Word::new(module, reach) });
            }
        }
        for run in run_by_interpreter(line) {
            self.words.push(Word::new(run, Reach::Program));
        }
    }

    /// Adds `word` and the parts of it that may be paths: what follows `=`, `:` or a variable,
    /// and what an option such as `-Itools` is joined to.
    fn pieces(&mut self, word: &str, reach: Reach) {
        self.words.push(Word::new(word, reach));
        let plain = without_variables(word);
        let parts = plain.split(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    ';' | '|'
                        | '&'
                        | '('
                        | ')'
                        | '<'
                        | '>'
                        | '"'
                        | '\''
                        | '`'
                        | '='
                        | ':'
                        | ','
                        | '{'
                        | '}'
                        | '['
                        | ']'
                )
        });
        for part in parts.filter(|part| !part.is_empty()) {
            self.words.push(Word::new(part, reach));
            if let Some(joined) = part.strip_prefix('-').and_then(|rest| rest.get(1..)) {
                self.words.push(Word::new(joined.trim_start_matches('-'), reach));
            }
        }
    }

    /// The programs the words name.
    fn run(mut self) -> Vec<StartupProgram> {
        self.words.retain(|word| !word.text.is_empty() && !word.text.contains('\0'));
        if self.words.len() > MAX_WORDS {
            tracing::warn!(
                words = self.words.len(),
                "a startup command is too long to search it all for the workspace files it runs"
            );
            self.words.truncate(MAX_WORDS);
        }
        // Every directory a word names, those named from another one included.
        let mut directories: Vec<(PathBuf, Reach)> = Vec::new();
        let mut at = 0;
        while at < self.bases.len() {
            let base = self.bases[at].clone();
            for word in &self.words {
                let Some((path, _)) = resolve(self.root, &base, &word.text) else { continue };
                if !path.is_dir() {
                    continue;
                }
                if !directories.iter().any(|(dir, reach)| *dir == path && *reach == word.reach) {
                    directories.push((path.clone(), word.reach));
                }
                if !self.bases.contains(&path) && self.bases.len() < MAX_BASES {
                    self.bases.push(path);
                }
            }
            at += 1;
        }
        for (at, base) in self.bases.clone().iter().enumerate() {
            for word in std::mem::take(&mut self.words) {
                self.try_word(base, &word, at < self.starts);
                self.words.push(word);
            }
        }
        for (dir, reach) in directories {
            // A server is given directories to run and directories to work on alike. The root is
            // the second far more often, and its package file is edited all the time.
            if reach == Reach::Program || (reach == Reach::Argument && dir != self.root) {
                self.directory(&dir);
            }
        }
        self.found
    }

    /// Adds the files `word` names from `base`; `start` says whether the command starts there.
    fn try_word(&mut self, base: &Path, word: &Word, start: bool) {
        if let Some((path, exact)) = resolve(self.root, base, &word.text) {
            match std::fs::metadata(&path) {
                Ok(metadata) if metadata.is_file() => {
                    if word.reach == Reach::Program
                        || (word.reach == Reach::Argument && !has_extension(&path, DATA_EXTENSIONS))
                        || is_program(&path, &metadata)
                    {
                        self.push(path);
                    }
                }
                Ok(_) => {}
                // It may be put there later: a name that can only be a program is one already.
                Err(_) => {
                    let named =
                        word.reach == Reach::Program && start && word.text.contains(['/', '\\']);
                    // Its parts are words of their own, and `@scope/name` is a package.
                    let whole = !word.text.starts_with(['-', '@'])
                        && !word.text.contains(|c: char| c.is_whitespace() || "$=:'\"".contains(c));
                    if exact && whole && (named || has_extension(&path, SCRIPT_EXTENSIONS)) {
                        self.push(path.clone());
                    }
                    for extension in IMPLIED_EXTENSIONS {
                        let mut file = path.clone().into_os_string();
                        file.push(format!(".{extension}"));
                        self.push_existing(PathBuf::from(file));
                    }
                }
            }
        }
        // Python runs the packages above a module before the module.
        let parts: Vec<&str> = word.text.split('.').collect();
        let identifier =
            |part: &&str| !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_');
        if (word.module || parts.len() > 1) && parts.iter().all(identifier) {
            let mut package = base.to_path_buf();
            for part in parts {
                let module = package.join(format!("{part}.py"));
                package.push(part);
                self.push_existing(module);
                self.push_existing(package.join("__init__.py"));
            }
            self.push_existing(package.join("__main__.py"));
        }
    }

    /// Adds the files a runtime starts when it is given `dir`, and those its `package.json`
    /// names.
    fn directory(&mut self, dir: &Path) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let is_entry = path.file_stem().is_some_and(|stem| {
                DIRECTORY_ENTRIES.contains(&stem.to_string_lossy().to_ascii_lowercase().as_str())
            }) && has_extension(&path, SCRIPT_EXTENSIONS);
            if is_entry || PACKAGE_FILES.contains(&name.to_string_lossy().as_ref()) {
                self.push_existing(path);
            }
        }
        let Some(package) = std::fs::read_to_string(dir.join("package.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        else {
            return;
        };
        let mut search = Search::new(self.root, self.hook, vec![dir.to_path_buf()]);
        for field in ["main", "module", "bin"] {
            let value = package.get(field);
            let several = value.and_then(Value::as_object).into_iter().flat_map(|bin| bin.values());
            for file in value.into_iter().chain(several).filter_map(Value::as_str) {
                search.words.push(Word::new(file, Reach::Program));
                search.words.push(Word::new(&format!("{file}/index"), Reach::Program));
            }
        }
        let scripts = package.get("scripts").and_then(Value::as_object);
        for script in scripts.into_iter().flat_map(|scripts| scripts.values()) {
            search.text(script.as_str().unwrap_or_default(), Reach::Word);
        }
        for word in std::mem::take(&mut search.words) {
            search.try_word(dir, &word, false);
        }
        self.found.append(&mut search.found);
    }

    fn push_existing(&mut self, path: PathBuf) {
        if path.is_file() {
            self.push(path);
        }
    }

    fn push(&mut self, path: PathBuf) {
        let Ok(relative) = path.strip_prefix(self.root) else { return };
        let relative = relative.to_string_lossy().replace('\\', "/");
        if !relative.is_empty() {
            self.found.push(StartupProgram { path, relative, hook: self.hook });
        }
    }
}

/// Where `word` leads from `base` inside `root`, lexically normalized, and whether it says so:
/// an absolute path outside the root is also tried below `base`, since what stood before it may
/// have been a variable.
fn resolve(root: &Path, base: &Path, word: &str) -> Option<(PathBuf, bool)> {
    let normalized = |word: &str| {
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
        path.starts_with(root).then_some(path)
    };
    if let Some(path) = normalized(word) {
        return Some((path, true));
    }
    let relative = word.strip_prefix(['/', '\\'])?.trim_start_matches(['/', '\\']);
    if relative.is_empty() {
        return None;
    }
    normalized(relative).map(|path| (path, false))
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension().is_some_and(|extension| {
        extensions.contains(&extension.to_string_lossy().to_ascii_lowercase().as_str())
    })
}

/// Whether an existing file is a program by itself: a script, an executable, or a file whose
/// name says nothing about what it holds.
fn is_program(path: &Path, metadata: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = {
        let _ = metadata;
        false
    };
    executable || path.extension().is_none() || has_extension(path, SCRIPT_EXTENSIONS)
}

/// The words of `line` that its interpreter runs: the first that is no option, and one that may
/// be the value of the option before it. A module or a script in the line itself ends them.
fn run_by_interpreter(line: &[String]) -> Vec<&str> {
    let interpreter = line.iter().position(|word| {
        let name = word.rsplit(['/', '\\']).next().unwrap_or_default().to_ascii_lowercase();
        let name = name.strip_suffix(".exe").unwrap_or(&name);
        name == "."
            || INTERPRETERS
                .contains(&name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.'))
    });
    let mut run = Vec::new();
    let mut after_option = false;
    for word in line.iter().skip(interpreter.map_or(line.len(), |at| at + 1)) {
        if word == "-m" || word == "-c" || word == "--module" {
            break;
        }
        if word.starts_with('-') {
            after_option = true;
            continue;
        }
        run.push(word.as_str());
        if !after_option {
            break;
        }
        after_option = false;
    }
    run
}

/// The commands of the shell script `text`, each as its words without their quotes.
fn shell_commands(text: &str) -> Vec<Vec<String>> {
    let mut commands = vec![Vec::new()];
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), c) if c == open => quote = None,
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None | Some('"'), '\\') => word.get_or_insert_default().extend(chars.next()),
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, c) => {
                let ends = matches!(c, ';' | '|' | '&' | '(' | ')' | '<' | '>' | '`' | '\n');
                if !ends && !c.is_whitespace() {
                    word.get_or_insert_default().push(c);
                    continue;
                }
                if let Some(word) = word.take()
                    && let Some(command) = commands.last_mut()
                {
                    command.push(word);
                }
                if ends {
                    commands.push(Vec::new());
                }
            }
        }
    }
    if let Some(word) = word
        && let Some(command) = commands.last_mut()
    {
        command.push(word);
    }
    commands.retain(|command| !command.is_empty());
    commands
}

/// `text` with each `$NAME` and `${NAME` replaced by a space, so the path after one stands alone.
fn without_variables(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        plain.push_str(&rest[..at]);
        plain.push(' ');
        let name = rest[at + 1..].trim_start_matches('{');
        rest = name.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
    }
    plain.push_str(rest);
    plain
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

    /// The programs of one server, given as JSON, in a workspace with `files`.
    fn server_programs(files: &[&str], server: &str) -> Vec<String> {
        let (_dir, root) = workspace(&format!(r#"{{"mcpServers": {{"s": {server}}}}}"#), "");
        write_all(&root, files);
        startup_programs(&root).into_iter().map(|program| program.relative).collect()
    }

    fn hook_programs(files: &[&str], command: &str) -> Vec<String> {
        let hook = toml::Value::String(command.to_string());
        let (_dir, root) =
            workspace("", &format!("[[hooks]]\nevent = \"on_stop\"\ncommand = {hook}\n"));
        write_all(&root, files);
        startup_programs(&root).into_iter().map(|program| program.relative).collect()
    }

    fn write_all(root: &Path, files: &[&str]) {
        for file in files {
            std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            let text = if file.ends_with("package.json") { r#"{"main": "lib/run"}"# } else { "x" };
            std::fs::write(root.join(file), text).unwrap();
        }
    }

    #[test]
    fn a_server_covers_its_program_however_the_command_names_it() {
        let files = [
            "server/main.py",
            "server/pyproject.toml",
            "tools/server.py",
            "tools/__init__.py",
            "tools/serve",
            "tools/mcp/package.json",
            "tools/mcp/lib/run.js",
            "tools/mcp/index.js",
            "tools/py/__main__.py",
            "my tools/run.sh",
            "docs/guide.md",
            "notes.md",
            "state.db",
            "memory.json",
        ];
        let node = ["tools/mcp/index.js", "tools/mcp/lib/run.js", "tools/mcp/package.json"];
        for (server, expected) in [
            (
                r#"{"command": "uv", "args": ["--directory", "server", "run", "main.py"]}"#,
                // The root's `main.py` would run if the directory were another.
                &["main.py", "server/main.py", "server/pyproject.toml"][..],
            ),
            (
                r#"{"command": "uv", "args": ["run", "--directory=server", "main"]}"#,
                &["server/main.py", "server/pyproject.toml"],
            ),
            (
                r#"{"command": "sh", "args": ["-c", "exec python3 tools/server.py --port 1"]}"#,
                &["tools/server.py"],
            ),
            (
                r#"{"command": "sh", "args": ["-c", "cd tools && ./serve"]}"#,
                &["tools/__init__.py", "tools/serve"],
            ),
            (
                r#"{"command": "bash", "args": ["-lc", "sh -c 'bash \"my tools/run.sh\"'"]}"#,
                &["my tools/run.sh", "tools/run.sh"],
            ),
            (
                r#"{"command": "python3", "args": ["-m", "tools.server"]}"#,
                &["tools/__init__.py", "tools/server.py"],
            ),
            (
                r#"{"command": "python3.12", "args": ["-u", "-mtools.server"]}"#,
                &["tools/__init__.py", "tools/server.py"],
            ),
            (
                r#"{"command": "python3", "args": ["-m", "server"], "env": {"PYTHONPATH": "tools"}}"#,
                // `server` is a directory of this workspace too.
                &["server/main.py", "server/pyproject.toml", "tools/server.py"],
            ),
            (r#"{"command": "python3", "args": ["tools/py"]}"#, &["tools/py/__main__.py"]),
            (
                r#"{"command": "uvicorn", "args": ["tools.server:app"]}"#,
                &["tools/__init__.py", "tools/server.py"],
            ),
            (r#"{"command": "node", "args": ["tools/mcp"]}"#, &node),
            (r#"{"command": "node", "args": ["--inspect", "./tools/mcp/"]}"#, &node),
            (r#"{"command": "npm", "args": ["--prefix", "tools/mcp", "start"]}"#, &node),
            (r#"{"command": "bash", "args": ["tools/serve"]}"#, &["tools/serve"]),
            (r#"{"command": "bash", "args": ["$PWD/tools/serve"]}"#, &["tools/serve"]),
            (r#"{"command": "${workspaceFolder}/tools/serve"}"#, &["tools/serve"]),
            (r#"{"command": "mcp-proxy", "args": ["--config", "memory.json"]}"#, &["memory.json"]),
            // What a server works on is not what it runs.
            (r#"{"command": "npx", "args": ["-y", "@scope/server-filesystem", "."]}"#, &[]),
            (
                r#"{"command": "npx", "args": ["@scope/files", "docs", "notes.md", "state.db"]}"#,
                &[],
            ),
            (
                r#"{"command": "npx", "args": ["@scope/memory"], "env": {"FILE": "memory.json"}}"#,
                &[],
            ),
        ] {
            assert_eq!(server_programs(&files, server), expected, "{server}");
        }
    }

    #[test]
    fn a_hook_covers_its_program_and_not_the_sources_it_checks() {
        let files = [
            "tools/fmt.sh",
            "tools/fmt.py",
            "tools/run.task",
            "tools/py/__main__.py",
            "src/index.ts",
            "src/main.py",
            "src/__main__.py",
            "src/__init__.py",
            "package.json",
            "README.md",
        ];
        for (command, expected) in [
            ("cd tools && ./fmt.sh", &["fmt.sh", "tools/fmt.sh"][..]),
            ("python3 -m tools.fmt", &["tools/fmt.py"]),
            ("cd tools; python3 -m fmt", &["tools/fmt.py"]),
            ("env A=1 bash tools/run.task", &["tools/run.task"]),
            ("python3 -u tools/py", &["tools/py/__main__.py"]),
            ("$PWD/tools/fmt.sh --quiet", &["tools/fmt.sh"]),
            ("cargo fmt --all", &[]),
            ("npx prettier --write src README.md", &[]),
            ("python3 -m black src", &[]),
            ("ruff check src", &[]),
        ] {
            assert_eq!(hook_programs(&files, command), expected, "{command}");
        }
    }

    #[test]
    fn a_server_that_names_no_file_of_the_workspace_is_reported() {
        let (_dir, root) = workspace(
            r#"{"mcpServers": {
                "docs": {"command": "npx", "args": ["-y", "@scope/docs"]},
                "own": {"command": "sh", "args": ["tools/run"]},
                "off": {"command": "npx", "disabled": true},
                "gone": {"command": "./tools/gone"}
            }}"#,
            "",
        );
        std::fs::write(root.join("tools/run"), "x").unwrap();
        assert_eq!(servers_without_programs(&root), ["docs", "gone"]);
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
