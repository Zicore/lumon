//! Recognizes what a shell command or program does, to name the work of an agent: tests, a build,
//! a render. Agents run long command lines that change folders and set variables first. Only the
//! part that does the work is shown.

use crate::theme::icon;

/// Kind of work, most telling first. A chain is named after its first kind in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Tests,
    Rendering,
    Build,
    Checks,
    Server,
    Install,
    /// Another agent, or a part of the same one that works on its own.
    Subagent,
    Git,
    Script,
    Search,
    Program,
    Waiting,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tests => "Tests",
            Self::Rendering => "Rendering",
            Self::Build => "Build",
            Self::Checks => "Checks",
            Self::Server => "Server",
            Self::Install => "Installation",
            Self::Subagent => "Subagent",
            Self::Git => "Git",
            Self::Script => "Script",
            Self::Search => "Search",
            Self::Program => "Command",
            Self::Waiting => "Waiting",
        }
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Self::Tests => icon::TESTS,
            Self::Rendering => icon::RENDER,
            Self::Build => icon::BUILD,
            Self::Checks => icon::CHECKS,
            Self::Server => icon::SERVER,
            Self::Install => icon::INSTALL,
            Self::Subagent => icon::SUBAGENT,
            Self::Git => icon::BRANCH,
            Self::Script => icon::SCRIPT,
            Self::Search => icon::SEARCH,
            Self::Program => icon::CONSOLE,
            Self::Waiting => icon::CLOCK,
        }
    }
}

/// The telling part of a command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Work {
    pub kind: Kind,
    pub text: String,
    /// Purpose stated in the command itself.
    pub label: Option<String>,
}

const SHELLS: &[&str] = &[
    "bash",
    "sh",
    "zsh",
    "fish",
    "dash",
    "cmd",
    "pwsh",
    "powershell",
];

/// Commands that only prepare the next one.
const PREPARATION: &[&str] = &[
    "cd",
    "pushd",
    "popd",
    "export",
    "set",
    "unset",
    "source",
    ".",
    "echo",
    "printf",
    "true",
    "false",
    "pwd",
    "local",
    "read",
    "shopt",
    "trap",
    "exit",
    "done",
    "fi",
    "for",
    "break",
    "[",
    "[[",
    "test",
    "set-location",
    "write-host",
    "write-output",
];

/// Words before the program that starts the work.
const PREFIXES: &[&str] = &[
    "env", "time", "nohup", "sudo", "exec", "command", "do", "then", "else", "if", "elif", "while",
    "until", "!", "{", "&", "start", "eval",
];

/// Programs that run a named task.
const RUNNERS: &[&str] = &[
    "cargo",
    "pnpm",
    "npm",
    "yarn",
    "bun",
    "deno",
    "go",
    "dotnet",
    "mvn",
    "gradle",
    "gradlew",
    "make",
    "just",
    "task",
    "swift",
    "zig",
    "mix",
    "bundle",
    "docker",
    "cmake",
    "ninja",
    "msbuild",
    "mingw32-make",
    "bazel",
    "turbo",
    "nx",
];

pub fn is_shell(name: &str) -> bool {
    SHELLS.contains(&program(name).as_str())
}

/// Program name without folder and extension, in lowercase.
fn program(word: &str) -> String {
    let name = unquoted(word)
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    for extension in [".exe", ".cmd", ".bat", ".ps1", ".js", ".mjs", ".cjs"] {
        if let Some(stem) = name.strip_suffix(extension) {
            return stem.to_string();
        }
    }
    name
}

fn unquoted(word: &str) -> &str {
    word.trim_matches(['"', '\''])
}

/// Splits a script into commands and each command into words. Quotes keep text together.
fn commands(script: &str) -> Vec<Vec<&str>> {
    let mut commands = Vec::new();
    let mut words = Vec::new();
    let mut start = None;
    let mut quote = None;
    let mut escaped = false;
    for (at, character) in script.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(open) = quote {
            if character == open {
                quote = None;
            }
            continue;
        }
        let separator = matches!(character, ';' | '|' | '\n' | '(' | ')')
            || (character == '&'
                && !script[..at].ends_with('>')
                && !script[at + 1..].starts_with('>'));
        if separator || character.is_whitespace() {
            if let Some(start) = start.take() {
                words.push(&script[start..at]);
            }
            if separator && !words.is_empty() {
                commands.push(std::mem::take(&mut words));
            }
            continue;
        }
        start.get_or_insert(at);
        match character {
            '"' | '\'' => quote = Some(character),
            // A backslash separates folders on Windows. Only before a quote it escapes.
            '\\' => escaped = script[at + 1..].starts_with(['"', '\'']),
            _ => {}
        }
    }
    if let Some(start) = start {
        words.push(&script[start..]);
    }
    if !words.is_empty() {
        commands.push(words);
    }
    commands
}

/// Tool a script file belongs to: `…/vite/bin/vite.js` is `vite`, `…/playwright/cli.js` is
/// `playwright`.
fn script_tool(path: &str) -> String {
    let stem = program(path);
    if !matches!(stem.as_str(), "cli" | "index" | "main" | "bin") {
        return stem;
    }
    unquoted(path)
        .rsplit(['/', '\\'])
        .skip(1)
        .find(|folder| !matches!(*folder, "bin" | "dist" | "lib" | "build" | "src"))
        .map_or(stem, str::to_ascii_lowercase)
}

/// Splits off the interpreter in front of a tool: `node …/vitest.mjs run` is `vitest run`.
fn without_interpreter<'a>(words: &'a [&'a str]) -> Option<(String, &'a [&'a str])> {
    let interpreter = program(words.first()?);
    if !matches!(
        interpreter.as_str(),
        "node" | "python" | "python3" | "bun" | "deno"
    ) {
        return None;
    }
    let at = words
        .iter()
        .skip(1)
        .position(|word| !word.starts_with("--"))?
        + 1;
    let tool = script_tool(words[at]);
    (known_tool(&tool).is_some() || RUNNERS.contains(&tool.as_str()))
        .then(|| (tool, &words[at + 1..]))
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '_')
            && !name.starts_with(|character: char| character.is_ascii_digit())
    })
}

/// Script passed to a shell, if its command line shows one.
fn shell_script(command: &str) -> Option<&str> {
    // Claude Code wraps the command: `source <snapshot> && eval '<command>' < /dev/null && …`.
    if command.contains("shell-snapshots") {
        let (_, script) = command.split_once("eval ")?;
        let end = ["< /dev/null", "\\< /dev/null", "&& pwd -P"]
            .iter()
            .filter_map(|mark| script.find(mark))
            .min()
            .unwrap_or(script.len());
        return Some(unquoted(script[..end].trim()));
    }
    let lowered = command.to_ascii_lowercase();
    [" -lc ", " -c ", " -command ", " /c ", " /d /s /c "]
        .iter()
        .filter_map(|flag| Some(lowered.find(flag)? + flag.len()))
        .min()
        .and_then(|at| command.get(at..))
        .map(|script| unquoted(script.trim()))
}

/// Names the work of a script an agent runs.
pub fn describe(script: &str) -> Option<Work> {
    commands(script)
        .iter()
        .filter_map(|words| work(words))
        .reduce(|best, next| {
            let label = best.label.clone().or_else(|| next.label.clone());
            let chosen = if next.kind < best.kind { next } else { best };
            Work { label, ..chosen }
        })
}

/// Names the work of a running program by its command line.
pub fn describe_process(name: &str, command: Option<&str>) -> Option<Work> {
    let Some(command) = command.filter(|command| !command.trim().is_empty()) else {
        return (!is_shell(name)).then(|| Work {
            kind: classify(&[name]),
            text: program(name),
            label: None,
        });
    };
    if is_shell(name) {
        return describe(shell_script(command)?);
    }
    // One program, so separators inside its arguments have no meaning.
    let words = arguments(command);
    work(&words)
}

fn arguments(command: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut start = None;
    let mut quoted = false;
    for (at, character) in command.char_indices() {
        if character == '"' {
            quoted = !quoted;
        }
        if character.is_whitespace() && !quoted {
            if let Some(start) = start.take() {
                words.push(&command[start..at]);
            }
        } else {
            start.get_or_insert(at);
        }
    }
    if let Some(start) = start {
        words.push(&command[start..]);
    }
    words
}

fn work(words: &[&str]) -> Option<Work> {
    let mut words = words;
    let mut label = None;
    loop {
        let first = program(words.first()?);
        if is_assignment(words[0]) || PREFIXES.contains(&first.as_str()) {
            words = &words[1..];
        } else if matches!(first.as_str(), "timeout" | "nice") {
            words = &words[1..];
            while words.first().is_some_and(|word| {
                word.starts_with('-') || word.starts_with(|digit: char| digit.is_ascii_digit())
            }) {
                words = &words[1..];
            }
        } else if first == "studio-run"
            && let Some(end) = words.iter().position(|word| *word == "--")
        {
            // A queue for heavy runs that states their purpose.
            label = words[..end]
                .iter()
                .position(|word| *word == "--for")
                .and_then(|at| words.get(at + 1))
                .map(|text| unquoted(text).to_string());
            words = &words[end + 1..];
        } else {
            break;
        }
    }
    let name = program(words[0]);
    if PREPARATION.contains(&name.as_str()) || name.is_empty() || name.starts_with(['#', '$']) {
        return None;
    }
    // Redirections say where the output goes, not what runs.
    let end = words
        .iter()
        .skip(1)
        .position(|word| {
            let word = word.trim_start_matches(|digit: char| digit.is_ascii_digit());
            word.starts_with(['>', '<']) || word.starts_with("&>")
        })
        .map_or(words.len(), |at| at + 1);
    let words = &words[..end];
    if is_shell(&name) {
        // A shell in a script runs another script or a file.
        let inner = words
            .iter()
            .position(|word| {
                matches!(
                    word.to_ascii_lowercase().as_str(),
                    "-c" | "-lc" | "-command" | "/c"
                )
            })
            .and_then(|at| words.get(at + 1))
            .and_then(|script| describe(unquoted(script)));
        if let Some(inner) = inner {
            return Some(Work {
                label: label.or(inner.label),
                ..inner
            });
        }
    }
    if let Some((tool, rest)) = without_interpreter(words) {
        let words: Vec<&str> = std::iter::once(tool.as_str())
            .chain(rest.iter().copied())
            .collect();
        return Some(Work {
            kind: classify(&words),
            text: words.join(" "),
            label,
        });
    }
    let mut text = name;
    for word in &words[1..] {
        text.push(' ');
        text.push_str(word);
    }
    Some(Work {
        kind: classify(words),
        text,
        label,
    })
}

fn classify(words: &[&str]) -> Kind {
    let mut words = words;
    // Look through runners to the tool: `pnpm exec playwright test`, `python -m pytest`.
    loop {
        let name = program(words.first().copied().unwrap_or_default());
        let skip = match (name.as_str(), words.get(1).copied()) {
            ("npx" | "bunx" | "uvx", Some(_)) => 1,
            ("pnpm" | "npm" | "yarn" | "bun", Some("exec" | "dlx" | "x")) => 2,
            ("uv" | "poetry", Some("run")) => 2,
            ("python" | "python3" | "py", Some("-m")) => 2,
            _ => break,
        };
        words = &words[skip.min(words.len())..];
        while words.first().is_some_and(|word| word.starts_with('-')) {
            words = &words[1..];
        }
        if words.is_empty() {
            return Kind::Program;
        }
    }
    let name = program(words[0]);
    if let Some(kind) = known_tool(&name) {
        return match (name.as_str(), words.get(1).copied()) {
            ("vite" | "next" | "astro", Some("build")) => Kind::Build,
            ("vite" | "next" | "astro", _) => Kind::Server,
            _ => kind,
        };
    }
    // Test programs of Cargo: `target/debug/deps/shop-1a2b3c4d5e6f7a8b`.
    if words[0].replace('\\', "/").contains("/deps/") {
        return Kind::Tests;
    }
    let runner = RUNNERS.contains(&name.as_str());
    if runner {
        let builds = matches!(
            name.as_str(),
            "make" | "ninja" | "cmake" | "msbuild" | "mingw32-make" | "bazel"
        );
        // Options such as `-p shop-tests` name packages, so only plain words count. The first
        // telling one decides.
        let mut after_option = false;
        for word in &words[1..] {
            if *word == "--" {
                break;
            }
            if word.starts_with('-') {
                after_option = !word.contains('=') && word.len() == 2;
                continue;
            }
            if std::mem::take(&mut after_option) {
                continue;
            }
            if let Some(kind) = task(word) {
                return kind;
            }
        }
        return if builds { Kind::Build } else { Kind::Program };
    }
    if name.contains("test") {
        return Kind::Tests;
    }
    match name.as_str() {
        "git" | "gh" => Kind::Git,
        "rg" | "grep" | "find" | "fd" | "findstr" | "select-string" => Kind::Search,
        "sleep" | "start-sleep" | "wait" => Kind::Waiting,
        "python" | "python3" | "py" | "node" | "deno" | "ruby" | "perl" | "php" => Kind::Script,
        name if is_shell(name) => Kind::Script,
        name if words[0].ends_with(".sh") || words[0].ends_with(".ps1") => {
            task(name).unwrap_or(Kind::Script)
        }
        _ => Kind::Program,
    }
}

/// Programs with a single purpose.
fn known_tool(name: &str) -> Option<Kind> {
    Some(match name {
        "pytest" | "vitest" | "jest" | "playwright" | "mocha" | "ctest" | "nextest" | "tox"
        | "cypress" | "phpunit" | "rspec" => Kind::Tests,
        "blender" | "ffmpeg" | "manim" | "remotion" => Kind::Rendering,
        "rustc" | "cl" | "link" | "lld-link" | "ld" | "gcc" | "g++" | "cc" | "cc1" | "cc1plus"
        | "clang" | "clang++" | "clang-cl" | "esbuild" | "webpack" | "rollup" | "tsup"
        | "javac" | "kotlinc" | "vite" | "next" | "astro" => Kind::Build,
        "tsc" | "eslint" | "biome" | "prettier" | "mypy" | "ruff" | "pyright" | "rustfmt"
        | "clippy-driver" | "clang-tidy" | "clang-format" => Kind::Checks,
        "pip" | "pip3" | "winget" | "apt" | "apt-get" | "brew" => Kind::Install,
        "http-server" | "serve" | "uvicorn" | "gunicorn" | "nginx" => Kind::Server,
        _ => return None,
    })
}

/// Meaning of a task name such as `test:e2e` or `build-release`.
fn task(word: &str) -> Option<Kind> {
    let word = unquoted(word).to_ascii_lowercase();
    let mut parts = word.split([':', '-', '_', '.', '/']);
    parts.find_map(|part| {
        Some(match part {
            "test" | "tests" | "e2e" | "nextest" | "bench" | "spec" => Kind::Tests,
            "clippy" | "fmt" | "lint" | "typecheck" | "check" | "checks" | "format" | "vet"
            | "verify" => Kind::Checks,
            "build" | "compile" | "bundle" | "release" | "dist" | "package" | "rustc" => {
                Kind::Build
            }
            "render" => Kind::Rendering,
            "dev" | "serve" | "server" | "preview" | "start" | "watch" => Kind::Server,
            "install" | "ci" | "add" | "fetch" | "restore" | "update" => Kind::Install,
            _ => return None,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(script: &str) -> Option<(Kind, String)> {
        describe(script).map(|work| (work.kind, work.text))
    }

    #[test]
    fn the_working_part_of_a_script_is_named() {
        for (script, kind, text) in [
            (
                "cd /work/shop && export CI=1; pnpm test --run 2>&1 | tail -20",
                Kind::Tests,
                "pnpm test --run",
            ),
            (
                "S=/tmp/x TEMP=\"$S/a b\" timeout 110 pnpm exec playwright test cart --workers=2 --output=out",
                Kind::Tests,
                "pnpm exec playwright test cart --workers=2 --output=out",
            ),
            (
                "cargo build --release && git status",
                Kind::Build,
                "cargo build --release",
            ),
            ("make -j4 > log.txt", Kind::Build, "make -j4"),
            (
                "cmake --build build -j 4",
                Kind::Build,
                "cmake --build build -j 4",
            ),
            (
                "cargo run -p shop-tests",
                Kind::Program,
                "cargo run -p shop-tests",
            ),
            (
                "cargo clippy --all-targets",
                Kind::Checks,
                "cargo clippy --all-targets",
            ),
            (
                "blender -b scene.blend -a",
                Kind::Rendering,
                "blender -b scene.blend -a",
            ),
            (
                "python -m http.server 8000",
                Kind::Program,
                "python -m http.server 8000",
            ),
            (
                "/c/tools/python.exe build.py",
                Kind::Script,
                "python build.py",
            ),
            (
                "npx vite preview --port 5000",
                Kind::Server,
                "npx vite preview --port 5000",
            ),
            ("vite build", Kind::Build, "vite build"),
            (
                "until grep -q done log; do sleep 5; done",
                Kind::Search,
                "grep -q done log",
            ),
            ("sleep 30", Kind::Waiting, "sleep 30"),
            ("bash -c 'cd shop && yarn lint'", Kind::Checks, "yarn lint"),
            ("rg \"a && b\" src", Kind::Search, "rg \"a && b\" src"),
        ] {
            assert_eq!(seen(script), Some((kind, text.to_string())), "{script}");
        }
        for script in ["", "cd /work", "echo done", "X=1", "&& ;"] {
            assert_eq!(seen(script), None, "{script}");
        }
    }

    #[test]
    fn a_queued_run_states_its_purpose() {
        let work = describe(
            "cd shop; studio-run cpu --minutes 20 --for \"Shop tests\" -- cargo test -p shop",
        )
        .unwrap();
        assert_eq!(work.label.as_deref(), Some("Shop tests"));
        assert_eq!(
            (work.kind, work.text.as_str()),
            (Kind::Tests, "cargo test -p shop")
        );
    }

    #[test]
    fn running_programs_are_named_by_their_command_line() {
        let process = |name, command| {
            describe_process(name, Some(command)).map(|work| (work.kind, work.text))
        };
        assert_eq!(
            process(
                "bash.exe",
                r#""C:\Git\bin\bash.exe" -c "source /home/u/.claude/shell-snapshots/snapshot-1.sh 2>/dev/null || true && eval 'cd shop && pnpm test' < /dev/null && pwd -P""#
            ),
            Some((Kind::Tests, "pnpm test".to_string()))
        );
        assert_eq!(
            process("pwsh.exe", r#"pwsh.exe -NoProfile -Command "cargo build""#),
            Some((Kind::Build, "cargo build".to_string()))
        );
        assert_eq!(process("bash.exe", "bash.exe --login"), None);
        assert_eq!(
            process(
                "node.exe",
                r#""C:\Program Files\nodejs\node.exe" C:\shop\node_modules\vitest\vitest.mjs run"#
            ),
            Some((Kind::Tests, "vitest run".to_string()))
        );
        assert_eq!(
            process(
                "node.exe",
                r"node --no-warnings C:\shop\node_modules\playwright\cli.js test cart"
            ),
            Some((Kind::Tests, "playwright test cart".to_string()))
        );
        assert_eq!(
            process(
                "node.exe",
                r"node C:\shop\node_modules\pnpm\bin\pnpm.cjs exec tsc --noEmit"
            ),
            Some((Kind::Checks, "pnpm exec tsc --noEmit".to_string()))
        );
        assert_eq!(
            process(
                "shop-1a2b.exe",
                r"C:\shop\target\debug\deps\shop-1a2b.exe --test-threads=2"
            ),
            Some((Kind::Tests, "shop-1a2b --test-threads=2".to_string()))
        );
        assert_eq!(
            describe_process("rustc.exe", None).map(|work| work.kind),
            Some(Kind::Build)
        );
        assert_eq!(describe_process("bash.exe", None), None);
    }

    #[test]
    fn unfinished_quotes_and_other_alphabets_are_safe() {
        for script in [
            "echo \"offen",
            "größe='ü",
            "\\",
            "'\\'",
            "a\\\"b ä|ß",
            "studio-run --for",
            "timeout",
            "bash -c",
        ] {
            let _ = describe(script);
            let _ = describe_process("bash", Some(script));
            let _ = describe_process("node", Some(script));
        }
    }
}
