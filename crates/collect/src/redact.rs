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

fn looks_like_token(word: &str) -> bool {
    let word = word.trim_matches(|c: char| c == '"' || c == '\'');
    word.len() >= MIN_TOKEN_LENGTH && TOKEN_PREFIXES.iter().any(|prefix| word.starts_with(prefix))
}

/// Replaces secrets and leaves the rest of the command line intact.
pub fn redact(command: &str) -> String {
    let mut output = String::with_capacity(command.len());
    let mut hide_next = false;
    for (index, word) in split_keep_whitespace(command).into_iter().enumerate() {
        if word.trim().is_empty() {
            output.push_str(word);
            continue;
        }
        if hide_next {
            // In `Authorization: Bearer abc`, preserve the scheme and redact the value.
            if word.eq_ignore_ascii_case("bearer") {
                output.push_str(word);
                continue;
            }
            output.push_str(REPLACEMENT);
            hide_next = false;
            continue;
        }
        if looks_like_token(word) {
            output.push_str(REPLACEMENT);
            continue;
        }
        if let Some((name, value)) = word.split_once(['=', ':'])
            && is_secret_name(name)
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
    use super::redact;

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
