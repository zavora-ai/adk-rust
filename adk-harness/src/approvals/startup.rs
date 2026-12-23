//! The programs of a workspace that run at the harness's next start: what its `.mcp.json`
//! starts and its hooks run (spec 3.1 §7.21, §7.22, §9.2 I3, I54).
//!
//! A trust decision covers the content of each, a write to one needs the approval a protected
//! path needs, and a sandboxed command cannot change one outside a build directory.

use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use super::matcher::fold;
use super::packages::LocalPackages;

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

/// Extensions of files that say how something is built or set up. Where a server's command names
/// only such a file, what the server runs is elsewhere.
const SETTINGS_EXTENSIONS: &[&str] = &[
    "cfg",
    "conf",
    "csproj",
    "fsproj",
    "ini",
    "json",
    "json5",
    "jsonc",
    "properties",
    "toml",
    "vbproj",
    "xml",
    "yaml",
    "yml",
];

/// Programs that run a package, by name, with the subcommands that do so where not all do, and
/// whether they run a copy of an npm package in the workspace rather than fetch it.
const PACKAGE_RUNNERS: &[(&str, &[&str], bool)] = &[
    ("npx", &[], true),
    ("bunx", &[], true),
    ("npm", &["exec", "x"], true),
    ("bun", &["x"], true),
    ("uvx", &[], false),
    ("pipx", &["run"], false),
];

/// Options of those that take no value, so the word after one may be the package.
const RUNNER_FLAGS: &[&str] = &[
    "--",
    "--bun",
    "--isolated",
    "--no",
    "--no-cache",
    "--no-install",
    "--offline",
    "--prefer-offline",
    "--quiet",
    "--refresh",
    "--silent",
    "--verbose",
    "--yes",
    "-q",
    "-s",
    "-v",
    "-y",
];

/// What a runtime adds to a name without an extension when it looks for the file.
const IMPLIED_EXTENSIONS: &[&str] =
    &["js", "json", "node", "mjs", "cjs", "ts", "mts", "cts", "tsx", "jsx", "py"];

/// Programs that run the file or the directory given to them, by name without a version.
const INTERPRETERS: &[&str] = &[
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
/// An argument of a server counts whatever its file is called, but for documents and databases.
/// A variable a server gets, or an argument that `npx`, `bunx`, `uvx` or `pipx` hands to its
/// package, counts when it is a script, is executable or has no extension. In a hook a script
/// counts only as the command, after an interpreter or after `-m`, since hooks are given the
/// sources they check. So a file that a command only reads may be listed. A file that a program
/// loads in turn is not known here. A configuration file that does not parse names none: nothing
/// starts from it.
pub(crate) fn startup_programs(root: &Path) -> Vec<StartupProgram> {
    programs(root, Count::Protected)
}

/// What a trust decision covers: the [`startup_programs`], and the workspace's copies of the
/// packages that `npx`, `npm exec` and `bunx` are given.
///
/// Commands may write those copies, as an install does, so only the decision asks about them.
pub(crate) fn decided_programs(root: &Path) -> Vec<StartupProgram> {
    programs(root, Count::Decided)
}

/// Which files of a server count.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Count {
    /// Those that no sandboxed command may change.
    Protected,
    /// Those too that a trust decision covers: the workspace's copies of npm packages.
    Decided,
    /// Those known for certain to run. A directory in the command counts only after an
    /// interpreter, and a package's copy only without a version: npx may fetch another one.
    Certain,
}

fn programs(root: &Path, count: Count) -> Vec<StartupProgram> {
    let mut found: Vec<StartupProgram> =
        servers(root, count).into_iter().flat_map(|(_, programs)| programs).collect();
    if let Ok(text) = std::fs::read_to_string(root.join(HOOKS_CONFIG_FILE))
        && let Ok(config) = toml::from_str::<toml::Table>(&text)
    {
        for hook in config.get("hooks").and_then(toml::Value::as_array).into_iter().flatten() {
            let command = hook.get("command").and_then(toml::Value::as_str).unwrap_or_default();
            let mut search = Search::new(root, true, vec![root.to_path_buf()]);
            search.text(command, Reach::Operand);
            search.run();
            found.extend(search.found);
        }
    }
    found.sort_by(|a, b| (&a.relative, a.hook).cmp(&(&b.relative, b.hook)));
    found.dedup();
    found
}

/// The servers of `.mcp.json` that would start although no file of the workspace is known for
/// certain to be what they run, by name: a change to what they run may ask for no new decision. A
/// manifest or a settings file is covered, and does not tell what runs.
pub(crate) fn servers_without_programs(root: &Path) -> Vec<String> {
    let runs = |program: &StartupProgram| {
        let hidden = program.path.file_name().is_some_and(|name| {
            program.path.extension().is_none() && name.to_string_lossy().starts_with('.')
        });
        !hidden
            && !has_extension(&program.path, SETTINGS_EXTENSIONS)
            && std::fs::metadata(&program.path).is_ok_and(|metadata| {
                metadata.is_file()
                    && (stands_alone(&program.path, &metadata)
                        || has_extension(&program.path, SCRIPT_EXTENSIONS))
            })
    };
    let mut names: Vec<String> = servers(root, Count::Certain)
        .into_iter()
        .filter(|(_, programs)| !programs.iter().any(runs))
        .map(|(name, _)| name)
        .collect();
    names.sort_unstable();
    names
}

/// The enabled servers of `.mcp.json`, each with the programs of the workspace that `count`.
fn servers(root: &Path, count: Count) -> Vec<(String, Vec<StartupProgram>)> {
    let Ok(text) = std::fs::read_to_string(root.join(MCP_CONFIG_FILE)) else { return Vec::new() };
    let Ok(config) = serde_json::from_str::<Value>(&text) else { return Vec::new() };
    // A server starts in the directory the harness was started in.
    let started_in = std::env::current_dir()
        .and_then(std::fs::canonicalize)
        .ok()
        .filter(|dir| dir != root && dir.starts_with(root));
    let starts: Vec<PathBuf> = std::iter::once(root.to_path_buf()).chain(started_in).collect();
    // Most servers start in the same directories, and reading what npm installed takes a while.
    let mut installed: HashMap<BTreeSet<PathBuf>, LocalPackages> = HashMap::new();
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
        search.certain = count == Count::Certain;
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
        search.run();
        // npx looks for a command under the package's name and version before it reads them.
        let mut packages = std::mem::take(&mut search.packages);
        let plain: Vec<String> = packages.iter().filter_map(|word| package_name(word)).collect();
        match count {
            Count::Certain if plain != packages => packages.retain(|word| !plain.contains(word)),
            Count::Certain => {}
            Count::Decided => packages.extend(plain),
            Count::Protected => packages.clear(),
        }
        if !packages.is_empty() {
            let dirs = LocalPackages::dirs(root, &search.bases);
            let local =
                installed.entry(dirs.clone()).or_insert_with(|| LocalPackages::read(root, dirs));
            for file in local.files_of(&packages) {
                search.push(file);
            }
        }
        found.push((name.clone(), search.found));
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
    /// An executable file or one without an extension: what a hook's command is given is what it
    /// works on.
    Operand,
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
    /// The packages and commands that a runner of npm packages is given, as they are written.
    packages: Vec<String>,
    /// Whether only files known to run count.
    certain: bool,
    found: Vec<StartupProgram>,
}

impl<'a> Search<'a> {
    fn new(root: &'a Path, hook: bool, bases: Vec<PathBuf>) -> Self {
        Self {
            root,
            hook,
            starts: bases.len(),
            bases,
            words: Vec::new(),
            packages: Vec::new(),
            certain: false,
            found: Vec::new(),
        }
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
        let runner = package_runner(line);
        if let Some((package, true)) = &runner {
            let words = line[package.clone()].iter();
            let words = words.flat_map(|word| word.split(|c: char| c.is_whitespace() || c == '='));
            let named = words.filter(|word| package_name(word).is_some());
            self.packages.extend(named.map(str::to_string));
        }
        if reach == Reach::Operand
            && let Some(command) = line.iter().find(|word| !is_assignment(word))
        {
            self.pieces(command, Reach::Word);
        }
        // A server's package gets what it works on after its own name.
        let to_package = |reach: Reach| if reach == Reach::Argument { Reach::Word } else { reach };
        for (at, word) in line.iter().enumerate() {
            let after = runner.as_ref().is_some_and(|(package, _)| at >= package.end);
            let mut reach = if after { to_package(reach) } else { reach };
            // A script given to a shell is one word that holds others.
            if depth < 4 && word.contains(char::is_whitespace) {
                let commands = shell_commands(word);
                for command in &commands {
                    self.line(command, reach, depth + 1);
                }
                if commands.iter().any(|command| package_runner(command).is_some()) {
                    reach = to_package(reach);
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
        for (run, reach) in run_by_interpreter(line) {
            self.words.push(Word::new(run, reach));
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

    /// Finds the programs the words name.
    fn run(&mut self) {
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
            let given = reach == Reach::Argument && dir != self.root && !self.certain;
            if reach == Reach::Program || given {
                self.directory(&dir);
            }
        }
    }

    /// Adds the files `word` names from `base`; `start` says whether the command starts there.
    fn try_word(&mut self, base: &Path, word: &Word, start: bool) {
        if let Some((path, exact)) = resolve(self.root, base, &word.text) {
            match std::fs::metadata(&path) {
                Ok(metadata) if metadata.is_file() => {
                    let counts = match word.reach {
                        Reach::Program => true,
                        Reach::Argument => !has_extension(&path, DATA_EXTENSIONS),
                        Reach::Word => has_extension(&path, SCRIPT_EXTENSIONS),
                        Reach::Operand => false,
                    };
                    if counts || stands_alone(&path, &metadata) {
                        self.push(path);
                    }
                }
                Ok(_) => {}
                Err(_) if word.reach == Reach::Operand => {}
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
        let dotted = parts.len() > 1 && word.reach != Reach::Operand;
        if (word.module || dotted) && parts.iter().all(identifier) {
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
        let reach = if self.hook { Reach::Operand } else { Reach::Word };
        for script in scripts.into_iter().flat_map(|scripts| scripts.values()) {
            search.text(script.as_str().unwrap_or_default(), reach);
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
pub(super) fn resolve(root: &Path, base: &Path, word: &str) -> Option<(PathBuf, bool)> {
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

/// Whether an existing file is a program whatever stands before its name: an executable, or a
/// file whose name says nothing about what it holds.
fn stands_alone(path: &Path, metadata: &std::fs::Metadata) -> bool {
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
    executable || path.extension().is_none()
}

/// The name of the program that `word` starts, without its directory and a Windows extension.
fn program_name(word: &str) -> String {
    let name = word.rsplit(['/', '\\']).next().unwrap_or_default().to_ascii_lowercase();
    let plain = name.strip_suffix(".exe").or_else(|| name.strip_suffix(".cmd"));
    plain.map(str::to_string).unwrap_or(name)
}

/// Whether `word` sets a variable for the command after it.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Where the package runner in `line`, if there is one, is told what to run: the words from its
/// options to the package. Also whether a copy in the workspace goes before the registry's.
fn package_runner(line: &[String]) -> Option<(std::ops::Range<usize>, bool)> {
    let (start, copies) = line.iter().enumerate().find_map(|(at, word)| {
        let name = program_name(word);
        let (_, subcommands, copies) =
            PACKAGE_RUNNERS.iter().find(|(runner, ..)| *runner == name)?;
        let start = if subcommands.is_empty() {
            at + 1
        } else {
            at + 1 + line[at..].iter().position(|word| subcommands.contains(&word.as_str()))?
        };
        Some((start, *copies))
    })?;
    let mut value = false;
    for (at, word) in line.iter().enumerate().skip(start) {
        if word.starts_with('-') {
            value = !word.contains('=') && !RUNNER_FLAGS.contains(&word.as_str());
        } else if value {
            value = false;
        } else {
            return Some((start..at + 1, copies));
        }
    }
    Some((start..line.len(), copies))
}

/// The npm package or command that `word` names, without its version.
fn package_name(word: &str) -> Option<String> {
    if word.is_empty() || word.starts_with(['-', '.', '/', '~']) {
        return None;
    }
    let version = word.char_indices().skip(1).find(|(_, c)| *c == '@');
    Some(word[..version.map_or(word.len(), |(at, _)| at)].to_string())
}

/// The words of `line` that an interpreter in it runs: the first that is no option, and one that
/// may be the value of the option before it. A module or a script in the line itself ends them.
/// What follows `run`, as in `uv run` and `deno run`, may be a script or the name of a task.
fn run_by_interpreter(line: &[String]) -> Vec<(&str, Reach)> {
    let mut run = Vec::new();
    for (at, word) in line.iter().enumerate() {
        let name = program_name(word);
        let version = |c: char| c.is_ascii_digit() || c == '.';
        let reach = if name == "run" {
            Reach::Word
        } else if (name == "." && at == 0) || INTERPRETERS.contains(&name.trim_end_matches(version))
        {
            Reach::Program
        } else {
            continue;
        };
        let mut after_option = false;
        for word in &line[at + 1..] {
            if word == "-m" || word == "-c" || word == "--module" {
                break;
            }
            if word.starts_with('-') {
                after_option = true;
                continue;
            }
            run.push((word.as_str(), reach));
            if !after_option {
                break;
            }
            after_option = false;
        }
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
            (r#"{"command": "npx", "args": ["-y", "@scope/files", "./server"]}"#, &[]),
            (r#"{"command": "npx", "args": ["@scope/files", "--store", "memory.json"]}"#, &[]),
            (r#"{"command": "bunx", "args": ["@scope/files", "server", "memory.json"]}"#, &[]),
            (r#"{"command": "npm", "args": ["exec", "--", "@scope/files", "tools/mcp"]}"#, &[]),
            (r#"{"command": "pipx", "args": ["run", "files", "server"]}"#, &[]),
            (r#"{"command": "sh", "args": ["-c", "exec npx -y @scope/files ./server"]}"#, &[]),
            // But a package may be a directory, and what it is given may be a program.
            (r#"{"command": "npx", "args": ["-y", "./tools/mcp"]}"#, &node),
            (
                r#"{"command": "uvx", "args": ["--from", "./server", "my-server", "tools/py"]}"#,
                &["server/main.py", "server/pyproject.toml"],
            ),
            (
                r#"{"command": "npx", "args": ["-y", "@scope/proxy", "tools/server.py"]}"#,
                &["tools/server.py"],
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
            ("prettier --write src/index.ts", &[]),
            ("npx prettier --write ./src/index.ts", &[]),
            ("ruff check src/main.py && git add src/main.py", &[]),
            ("CI=1 uv run ruff check src/main.py", &[]),
            ("uv run tools/fmt.py src/main.py", &["tools/fmt.py"]),
            ("CI=1 tools/fmt.sh src/main.py", &["tools/fmt.sh"]),
            ("python3 tools/fmt.py src/main.py", &["tools/fmt.py"]),
            // This one runs the file.
            ("node --test src/index.ts", &["src/index.ts"]),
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
                "gone": {"command": "./tools/gone"},
                "uv": {"command": "uv", "args": ["--directory", "py", "run", "my-server"]},
                "uvx": {"command": "uvx", "args": ["--from", "./py", "my-server"]},
                "cargo": {"command": "cargo", "args": ["run", "--manifest-path", "rs/Cargo.toml"]},
                "dotnet": {"command": "dotnet", "args": ["run", "--project", "cs/x.csproj"]},
                "npm": {"command": "npm", "args": ["run", "mcp", "--", "--config", "config/mcp.json"]},
                "rc": {"command": "mcp-proxy", "args": ["--config", "config/.mcprc"]},
                "script": {"command": "uv", "args": ["--directory", "py", "run", "tools/run"]},
                "given": {"command": "uv", "args": ["--directory", "app", "run", "my-server"]},
                "main": {"command": "uv", "args": ["--directory", "app", "run", "main.py"]},
                "folder": {"command": "python3", "args": ["-u", "app"]}
            }}"#,
            "",
        );
        let manifests = [
            "py/pyproject.toml",
            "rs/Cargo.toml",
            "cs/x.csproj",
            "config/mcp.json",
            "config/.mcprc",
        ];
        write_all(&root, &manifests);
        write_all(&root, &["tools/run", "app/main.py"]);
        assert_eq!(
            servers_without_programs(&root),
            ["cargo", "docs", "dotnet", "given", "gone", "npm", "rc", "uv", "uvx"]
        );
        let found: Vec<String> =
            startup_programs(&root).into_iter().map(|program| program.relative).collect();
        for manifest in manifests {
            assert!(found.iter().any(|file| file == manifest), "{manifest} is covered: {found:?}");
        }
    }

    /// On Windows a configuration names `npx` as the file it is.
    #[test]
    fn a_package_runner_is_known_by_its_windows_name_too() {
        for (command, package) in [
            ("npx.cmd -y @scope/docs@1.2.3 src", Some("@scope/docs")),
            (r"'C:\Program Files\nodejs\NPX.CMD' docs", Some("docs")),
            ("npm.cmd exec -- docs", Some("docs")),
            ("npm.cmd start", None),
        ] {
            let line = shell_commands(command).remove(0);
            let found = package_runner(&line).and_then(|(words, copies)| {
                line[words].iter().find_map(|word| package_name(word).filter(|_| copies))
            });
            assert_eq!(found.as_deref(), package, "{command}");
        }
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
