//! Redacts secrets in command lines before display or recording.
//!
//! Agents often pass tokens as arguments. Match known patterns while preserving ordinary paths and
//! arguments.

const REPLACEMENT: &str = "[entfernt]";

/// Argument or variable names whose values are secret.
const SECRET_NAMES: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "pwd",
    "apikey",
    "api-key",
    "api_key",
    "access-key",
    "access_key",
    "auth",
    "authorization",
    "credential",
    "credentials",
    "private-key",
    "private_key",
    "bearer",
];

/// Prefixes of known token formats.
const TOKEN_PREFIXES: &[&str] = &[
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "sk-",
    "xoxb-",
    "xoxp-",
    "glpat-",
    "AKIA",
    "ASIA",
    "AIza",
    "eyJ",
];
const MIN_TOKEN_LENGTH: usize = 16;

fn is_secret_name(name: &str) -> bool {
    let name = name.trim_start_matches('-').trim_start_matches('/');
    let lowered = name.to_ascii_lowercase();
    SECRET_NAMES.iter().any(|secret| {
        lowered == *secret
            || lowered.ends_with(&format!("_{secret}"))
            || lowered.ends_with(&format!("-{secret}"))
    })
}

/// Schemes that stand before the credentials in an `Authorization` header.
const SCHEMES: &[&str] = &[
    "bearer",
    "basic",
    "token",
    "digest",
    "negotiate",
    "ntlm",
    "apikey",
    "api-key",
    "aws4-hmac-sha256",
];

/// Value of an `Authorization` header. It can span several words: a scheme, credentials and
/// parameters. Everything except a known scheme is hidden, up to the closing quote if there is one.
struct Header {
    quote: Option<Quote>,
    part: Part,
}

/// Quote around a value. Inside another quoted text it is escaped: `\"`.
#[derive(Clone, Copy)]
struct Quote {
    mark: char,
    escaped: bool,
}

impl Quote {
    /// The quote `text` ends with.
    fn ending(text: &str) -> Option<Self> {
        let mark = text.chars().next_back().filter(|mark| is_quote(*mark))?;
        Some(Self {
            mark,
            escaped: text[..text.len() - 1].ends_with('\\'),
        })
    }

    /// Position of the same quote in `word`, including its backslash.
    fn find(self, word: &str) -> Option<usize> {
        word.match_indices(self.mark)
            .find(|(at, _)| word[..*at].ends_with('\\') == self.escaped)
            .map(|(at, _)| at - usize::from(self.escaped))
    }

    fn write(self, output: &mut String) {
        if self.escaped {
            output.push('\\');
        }
        output.push(self.mark);
    }
}

#[derive(PartialEq)]
enum Part {
    Start,
    Credentials,
    /// The replacement stands in the output, the rest is dropped.
    Rest,
}

impl Header {
    /// Recognizes a header name in `word`. Also returns the position of its value.
    fn find(word: &str) -> Option<(Self, usize)> {
        word.match_indices([':', '=']).find_map(|(at, _)| {
            let name = trailing_name(word[..at].trim_end_matches(['"', '\'', '\\']));
            if !name.to_ascii_lowercase().ends_with("authorization") {
                return None;
            }
            // `"Authorization: …"` ends at the quote before the name, `"Authorization":` does not.
            let start = name.as_ptr() as usize - word.as_ptr() as usize;
            let quote = Quote::ending(&word[..start]).filter(|_| start + name.len() == at);
            let part = Part::Start;
            Some((Self { quote, part }, at + 1))
        })
    }

    /// Writes what may be shown of the next word. Returns whether the value ends with it.
    fn take(&mut self, word: &str, output: &mut String) -> bool {
        let mut word = word;
        if self.part == Part::Start && self.quote.is_none() {
            let value = word.trim_start_matches('\\');
            if value.starts_with(is_quote) {
                let (opening, rest) = word.split_at(word.len() - value.len() + 1);
                self.quote = Quote::ending(opening);
                output.push_str(opening);
                word = rest;
            }
        }
        let end = self.quote.and_then(|quote| quote.find(word));
        let value = &word[..end.unwrap_or(word.len())];
        let bare = value.trim_matches('\\');
        let mut done = end.is_some();
        if self.part == Part::Start && bare.is_empty() {
            output.push_str(value);
        } else if self.part == Part::Start
            && !done
            && SCHEMES.contains(&bare.to_ascii_lowercase().as_str())
        {
            output.push_str(value);
            self.part = Part::Credentials;
        } else {
            // Parameters follow after a comma. A plain word may be an unknown scheme.
            let more = value.ends_with(',')
                || (self.part == Part::Start
                    && bare
                        .chars()
                        .all(|character| character.is_ascii_alphabetic() || character == '-'));
            if self.part != Part::Rest {
                output.push_str(REPLACEMENT);
            }
            self.part = Part::Rest;
            done |= self.quote.is_none() && !more;
        }
        if let (Some(quote), Some(_)) = (self.quote, end) {
            quote.write(output);
        }
        done
    }

    /// Continues over all words of a text.
    fn pass(header: &mut Option<Self>, word: &str, output: &mut String) -> bool {
        let Some(open) = header else {
            return false;
        };
        if word.trim().is_empty() {
            if open.part != Part::Rest {
                output.push_str(word);
            }
        } else if open.take(word, output) {
            *header = None;
        }
        true
    }

    /// Starts at a word containing the header name.
    fn open(word: &str, output: &mut String) -> Option<Option<Self>> {
        let (mut header, at) = Self::find(word)?;
        output.push_str(&word[..at]);
        let done = at < word.len() && header.take(&word[at..], output);
        Some((!done).then_some(header))
    }
}

fn is_quote(character: char) -> bool {
    matches!(character, '"' | '\'')
}

/// Name at the end of `text`, without quotes, brackets or a `$` before it.
fn trailing_name(text: &str) -> &str {
    let start = text
        .char_indices()
        .rev()
        .take_while(|(_, character)| character.is_ascii_alphanumeric() || "_-".contains(*character))
        .last()
        .map_or(text.len(), |(at, _)| at);
    &text[start..]
}

fn looks_like_token(word: &str) -> bool {
    let word = word.trim_matches(|c: char| c == '"' || c == '\'');
    word.len() >= MIN_TOKEN_LENGTH && TOKEN_PREFIXES.iter().any(|prefix| word.starts_with(prefix))
}

/// Replaces secrets and leaves the rest of the command line intact.
pub fn redact(command: &str) -> String {
    let mut output = String::with_capacity(command.len());
    let mut hide_next = false;
    let mut header = None;
    for (index, word) in split_keep_whitespace(command).into_iter().enumerate() {
        if Header::pass(&mut header, word, &mut output) {
            continue;
        }
        if word.trim().is_empty() {
            output.push_str(word);
            continue;
        }
        if hide_next {
            // In `--auth Bearer abc`, preserve the scheme and redact the value.
            if word.eq_ignore_ascii_case("bearer") {
                output.push_str(word);
                continue;
            }
            output.push_str(REPLACEMENT);
            hide_next = false;
            continue;
        }
        if let Some(open) = Header::open(word, &mut output) {
            header = open;
            continue;
        }
        if looks_like_token(word) {
            output.push_str(REPLACEMENT);
            continue;
        }
        if let Some((name, value)) = word.split_once(['=', ':'])
            && is_secret_name(name.trim_start_matches(is_quote))
            && !name.contains('\\')
            && index > 0
        {
            if value.is_empty() {
                output.push_str(word);
                hide_next = true;
                continue;
            }
            let separator = if word.as_bytes()[name.len()] == b'=' {
                '='
            } else {
                ':'
            };
            output.push_str(name);
            output.push(separator);
            output.push_str(REPLACEMENT);
            continue;
        }
        if word.starts_with('-') && is_secret_name(word) {
            output.push_str(word);
            hide_next = true;
            continue;
        }
        if word.eq_ignore_ascii_case("bearer") {
            output.push_str(word);
            hide_next = true;
            continue;
        }
        output.push_str(word);
    }
    output
}

/// Names that announce a secret in prose and in variables, in addition to [`SECRET_NAMES`].
const SECRET_WORDS: &[&str] = &[
    "secret-key",
    "secret_key",
    "passphrase",
    "passwort",
    "kennwort",
];
/// Random-looking values from this length on count as secrets even without a name.
const MIN_RANDOM_LENGTH: usize = 32;

/// Like [`redact`], for free text such as requests, scripts and shell commands. It also finds
/// secrets inside quotes, JSON, URLs and assignments at the beginning, and prefers hiding a
/// harmless word over showing a secret.
pub fn redact_text(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut hide = Hide::No;
    let mut previous = "";
    let mut header = None;
    for word in split_keep_whitespace(text) {
        if Header::pass(&mut header, word, &mut output) {
            continue;
        }
        if word.trim().is_empty() {
            output.push_str(word);
            continue;
        }
        let before = std::mem::replace(&mut previous, word);
        match hide {
            Hide::No => {}
            Hide::Until(quote) => {
                if word.contains(quote) {
                    hide = Hide::No;
                }
                continue;
            }
            Hide::Next if matches!(word, "=" | ":") || word.eq_ignore_ascii_case("bearer") => {
                output.push_str(word);
                continue;
            }
            Hide::Next => {
                output.push_str(REPLACEMENT);
                hide = quoted(word);
                continue;
            }
            Hide::Login => {
                hide = Hide::No;
                if word.contains(':') {
                    output.push_str(REPLACEMENT);
                    continue;
                }
            }
        }
        if let Some(open) = Header::open(word, &mut output) {
            header = open;
            continue;
        }
        if matches!(word, "=" | ":")
            && trailing_name(before)
                .to_ascii_lowercase()
                .ends_with("authorization")
        {
            output.push_str(word);
            header = Some(Header {
                quote: None,
                part: Part::Start,
            });
            continue;
        }
        if let Some(value) = secret_value(word) {
            output.push_str(&word[..value]);
            if word[value..].trim_matches(['"', '\'', ',']).is_empty() {
                hide = Hide::Next;
            } else {
                output.push_str(REPLACEMENT);
                hide = quoted(&word[value..]);
            }
        } else if has_token(word) || has_login(word) {
            output.push_str(REPLACEMENT);
        } else {
            output.push_str(word);
            if word.eq_ignore_ascii_case("bearer")
                || (matches!(word, "=" | ":") && is_secret_word(trailing_name(before)))
                || (word.starts_with('-') && is_secret_word(word))
            {
                hide = Hide::Next;
            } else if matches!(word, "-u" | "--user") {
                hide = Hide::Login;
            }
        }
    }
    output
}

/// What to hide after the current word.
enum Hide {
    No,
    Next,
    /// The next word if it has the form `user:password`.
    Login,
    /// The rest of a quoted value.
    Until(char),
}

/// Whether a value begins with a quote that its first word does not close.
fn quoted(value: &str) -> Hide {
    match value.chars().next() {
        Some(quote @ ('"' | '\'')) if !value[1..].contains(quote) => Hide::Until(quote),
        _ => Hide::No,
    }
}

fn is_secret_word(name: &str) -> bool {
    let lowered = name.trim_start_matches('-').to_ascii_lowercase();
    is_secret_name(name) || SECRET_WORDS.iter().any(|word| lowered.ends_with(word))
}

/// Position of the value in `name=value` or `"name":"value"` if the name announces a secret.
fn secret_value(word: &str) -> Option<usize> {
    word.match_indices(['=', ':']).find_map(|(at, _)| {
        let before = word[..at].trim_end_matches(['"', '\'', '\\']);
        is_secret_word(trailing_name(before)).then_some(at + 1)
    })
}

fn has_token(word: &str) -> bool {
    word.split(|character: char| !character.is_ascii_alphanumeric() && !"_-".contains(character))
        .any(|part| {
            looks_like_token(part)
                || (part.len() >= MIN_RANDOM_LENGTH
                    && part.contains(|character: char| character.is_ascii_uppercase())
                    && part.contains(|character: char| character.is_ascii_lowercase())
                    && part.contains(|character: char| character.is_ascii_digit()))
        })
}

/// `scheme://user:password@host`
fn has_login(word: &str) -> bool {
    word.split_once("://").is_some_and(|(_, rest)| {
        let host = rest.split('/').next().unwrap_or(rest);
        host.split_once('@')
            .is_some_and(|(login, _)| login.contains(':'))
    })
}

fn split_keep_whitespace(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut in_space = None;
    for (position, character) in text.char_indices() {
        let space = character.is_whitespace();
        if in_space != Some(space) {
            if position > start {
                parts.push(&text[start..position]);
            }
            start = position;
            in_space = Some(space);
        }
    }
    if start < text.len() {
        parts.push(&text[start..]);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::{redact, redact_text};

    #[test]
    fn authorization_headers_show_only_their_scheme() {
        for (text, shown) in [
            (
                r#"curl -H "Authorization: Basic s3cret" https://shop.test"#,
                r#"curl -H "Authorization: Basic [entfernt]" https://shop.test"#,
            ),
            (
                "curl -H 'Authorization: Token s3cret' -v",
                "curl -H 'Authorization: Token [entfernt]' -v",
            ),
            (
                "curl -H Authorization: ApiKey s3cret -v",
                "curl -H Authorization: ApiKey [entfernt] -v",
            ),
            (
                r#"curl -H "Authorization:Basic s3cret" -v"#,
                r#"curl -H "Authorization:Basic [entfernt]" -v"#,
            ),
            (
                r#"curl --header="Proxy-Authorization: Negotiate s3cret" -v"#,
                r#"curl --header="Proxy-Authorization: Negotiate [entfernt]" -v"#,
            ),
            (
                r#"curl -H "Authorization: Digest username=\"a\", response=\"s3cret\"" -v"#,
                r#"curl -H "Authorization: Digest [entfernt]" -v"#,
            ),
            (
                r#"curl -H Authorization: Digest username="a", response="s3cret" -v"#,
                "curl -H Authorization: Digest [entfernt] -v",
            ),
            (
                r#"pwsh -c "curl -H \"Authorization: Basic s3cret\" -v""#,
                r#"pwsh -c "curl -H \"Authorization: Basic [entfernt]\" -v""#,
            ),
            (
                "curl -H 'Authorization: Digest username=\"a\", response=\"s3cret\"' -v",
                "curl -H 'Authorization: Digest [entfernt]' -v",
            ),
            (
                "curl -H Authorization: Digest username=a, response=s3cret -v",
                "curl -H Authorization: Digest [entfernt] -v",
            ),
            (
                "curl -H 'Authorization: Custom s3cret' -v",
                "curl -H 'Authorization: [entfernt]' -v",
            ),
            (
                "curl -H Authorization: Custom s3cret -v",
                "curl -H Authorization: [entfernt] -v",
            ),
            (
                "curl -H 'Authorization: s3cret' -v",
                "curl -H 'Authorization: [entfernt]' -v",
            ),
            (
                r"curl -H Authorization:\ Basic\ s3cret -v",
                r"curl -H Authorization:\ Basic\ [entfernt] -v",
            ),
            (
                r#"{"Authorization": "Basic s3cret", "a": 1}"#,
                r#"{"Authorization": "Basic [entfernt]" "a": 1}"#,
            ),
            (
                r#"{\"Authorization\":\"Basic s3cret\"} -v"#,
                r#"{\"Authorization\":\"Basic [entfernt]\" -v"#,
            ),
        ] {
            assert_eq!(redact_text(text), shown);
            let line = redact(text);
            assert!(!line.contains("s3cret"), "{text} -> {line}");
            assert!(line.starts_with(&text[..4]), "{text} -> {line}");
        }
        // Without a value, nothing else disappears.
        for text in [
            "curl -H \"Authorization:\" -v",
            "Authorization:",
            "é\"Authorization",
        ] {
            assert_eq!(redact_text(text), text);
            assert_eq!(redact(text), text);
        }
        let assigned = r#"$headers = @{ Authorization = "Basic s3cret" }"#;
        assert!(!redact_text(assigned).contains("s3cret"));
        assert!(!redact_text(r#"$token = "s3cret""#).contains("s3cret"));
        assert!(!redact(r#"curl -H "X-Api-Key: s3cret" -v"#).contains("s3cret"));
    }

    #[test]
    fn free_text_hides_secrets_in_every_position() {
        for text in [
            "SHOP_TOKEN=s3cret cargo test",
            "$env:API_KEY='s3cret'; pnpm dev",
            r#"export DB_PASSWORD="two s3cret words" && make"#,
            r#"curl -d '{"password":"s3cret"}' localhost"#,
            r#"send {"password": "s3cret"} to it"#,
            "curl -u admin:s3cret https://shop.test",
            "git clone https://admin:s3cret@git.test/shop.git",
            "Das Passwort: s3cret bitte nutzen",
            "use token = s3cret here",
            "login --client-secret s3cret now",
            "Authorization: Bearer s3cret",
            "key (sk-s3cret0000000000000) works",
            "value s3cretAAAAbbbb1111CCCCdddd2222EEEE",
        ] {
            let shown = redact_text(text);
            assert!(!shown.contains("s3cret"), "{text} -> {shown}");
            assert!(shown.contains("[entfernt]"), "{text} -> {shown}");
        }
        assert_eq!(
            redact_text("SHOP_TOKEN=s3cret cargo test"),
            "SHOP_TOKEN=[entfernt] cargo test"
        );
        assert_eq!(
            redact_text(r#"PASSWORD="two s3cret words" make"#)
                .split_whitespace()
                .collect::<Vec<_>>(),
            ["PASSWORD=[entfernt]", "make"]
        );
    }

    #[test]
    fn free_text_keeps_ordinary_sentences_and_commands() {
        for text in [
            "Fix the login: the token refresh fails after 5 minutes",
            r#"cargo test -p shop --features "a b" -- --test-threads=2"#,
            r"C:\dev\web-shop\node_modules\.bin\vitest run src/a.test.ts",
            "see https://shop.test/a?b=c and commit 0123456789abcdef0123456789abcdef01234567",
            "sort -u names.txt",
            "Überprüfe die Größe: 5 MB",
        ] {
            assert_eq!(redact_text(text), text);
        }
    }

    #[test]
    fn keeps_normal_command_lines_untouched() {
        for line in [
            r#""C:\Program Files\nodejs\node.exe" script.js --port 3000"#,
            "cargo test --workspace --locked",
            "python -m pytest tests/test_auth.py -k login",
            "git log --author=example",
            r"code.exe D:\dev\secret-project\main.rs",
            "node --token-limit=5 app.js",
        ] {
            assert_eq!(redact(line), line);
        }
    }

    #[test]
    fn removes_named_secrets_in_all_forms() {
        assert_eq!(redact("app --token=abc123"), "app --token=[entfernt]");
        assert_eq!(
            redact("app --token abc123 --x 1"),
            "app --token [entfernt] --x 1"
        );
        assert_eq!(redact("app --api-key=abc"), "app --api-key=[entfernt]");
        assert_eq!(
            redact("app --password hunter2"),
            "app --password [entfernt]"
        );
        assert_eq!(
            redact("env GITHUB_TOKEN=abc run"),
            "env GITHUB_TOKEN=[entfernt] run"
        );
        assert_eq!(
            redact("env OPENAI_API_KEY=abc run"),
            "env OPENAI_API_KEY=[entfernt] run"
        );
        assert_eq!(
            redact("curl -H Authorization: Bearer abc.def"),
            "curl -H Authorization: Bearer [entfernt]"
        );
    }

    #[test]
    fn removes_known_token_formats_anywhere() {
        let github = format!("gh auth ghp_{}", "a".repeat(36));
        let anthropic = format!("tool sk-ant-{}", "b".repeat(20));
        assert_eq!(redact(&github), "gh auth [entfernt]");
        assert_eq!(redact(&anthropic), "tool [entfernt]");
    }

    #[test]
    fn keeps_whitespace_and_short_lookalikes() {
        assert_eq!(redact("a  b\tc"), "a  b\tc");
        assert_eq!(redact("tool sk-learn"), "tool sk-learn");
        assert_eq!(redact(""), "");
    }
}
