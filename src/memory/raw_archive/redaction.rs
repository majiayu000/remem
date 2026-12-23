//! Credential redaction for literal chat recall from the raw archive.
//!
//! Raw search exists to return what was said. The capture heuristics treat any
//! long alphanumeric token as a secret and own the rest of an `auth:` line,
//! which would erase commit hashes, UUIDs and ordinary prose here. This module
//! only replaces values that have a known credential shape or are assigned to a
//! credential-named key.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

const MARKER: &str = "[REDACTED]";

struct Rule {
    pattern: Regex,
    replacement: &'static str,
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    [
        (
            r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY(?: BLOCK)?-----.*?(?:-----END [A-Z ]*PRIVATE KEY(?: BLOCK)?-----|\z)",
            "[REDACTED]",
        ),
        // Tokens with a vendor prefix, and signed JWTs. The boundary is ASCII so
        // a token written directly after Chinese text is still recognized.
        (
            r"(?-u:\b)(?:sk-[A-Za-z0-9_-]{16,}|[rs]k_(?:live|test)_[A-Za-z0-9]{16,}|gh[opsur]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|glpat-[A-Za-z0-9_-]{16,}|xox[abeprs]-[A-Za-z0-9-]{10,}|(?:npm|hf)_[A-Za-z0-9]{30,}|(?:AKIA|ASIA)[0-9A-Z]{16}|AIza[A-Za-z0-9_-]{30,}|eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,})",
            "[REDACTED]",
        ),
        (
            r"(?i)(?-u:\b)(bearer|basic)([ \t]+)[A-Za-z0-9._~+/=-]{16,}",
            "${1}${2}[REDACTED]",
        ),
        // The password runs to the last `@`, so an unescaped `@` stays inside it.
        (
            r#"([A-Za-z][A-Za-z0-9+.-]*://[^\s:/@]*:)[^\s/"'`<>]+@"#,
            "${1}[REDACTED]@",
        ),
    ]
    .into_iter()
    .map(|(pattern, replacement)| Rule {
        pattern: Regex::new(pattern).expect("archive redaction pattern should compile"),
        replacement,
    })
    .collect()
});

/// Key, separator and value of an assignment to a credential-named key, such as
/// `OPENAI_API_KEY=…`, `"client_secret": "…"` or `--password …`. Quotes may be
/// escaped, as in JSON pasted inside a string. A quoted value runs to its
/// closing quote, so spaces and punctuation do not cut it short.
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?ix)
        (?P<key>
            (?: (?:--|(?-u:\b)) [a-z0-9_-]*
                (?: (?:api|access|secret|private|signing|encryption|auth)[_-]?key
                  | token | secret | password | passwd | passphrase )
              | 密码 | 口令 | 密钥 )
            \\*["'`]?
        )
        (?P<separator> [\ \t]* (?: := | => | [=:：] ) [\ \t]* | [\ \t]+ )
        (?: (?P<quoted> \\*"[^"\n]{6,}" | \\*'[^'\n]{6,}' | \\*`[^`\n]{6,}` )
          | (?P<open> \\*["'`]? ) (?P<value> [^\s"'`,;&|]{6,} ) )"#,
    )
    .expect("archive assignment pattern should compile")
});

/// Replace credential values in text recalled from the raw archive.
pub(crate) fn redact_archived_text(text: &str) -> String {
    let mut current = Cow::Borrowed(text);
    for rule in RULES.iter() {
        if let Cow::Owned(next) = rule.pattern.replace_all(&current, rule.replacement) {
            current = Cow::Owned(next);
        }
    }
    ASSIGNMENT
        .replace_all(&current, redact_assignment)
        .into_owned()
}

fn redact_assignment(caps: &regex::Captures<'_>) -> String {
    let (key, separator) = (&caps["key"], &caps["separator"]);
    let (open, value, close) = match caps.name("quoted") {
        Some(quoted) => split_quoted(quoted.as_str()),
        None => (&caps["open"], &caps["value"], ""),
    };
    if is_credential_assignment(key, separator, value, !close.is_empty()) {
        format!("{key}{separator}{open}{MARKER}{close}")
    } else {
        caps[0].to_string()
    }
}

/// Split `"value"` or `\"value\"` into its opening quote, value and closing quote.
fn split_quoted(quoted: &str) -> (&str, &str, &str) {
    let open_len = quoted.len() - quoted.trim_start_matches('\\').len() + 1;
    let (open, rest) = quoted.split_at(open_len);
    let value = rest[..rest.len() - 1].trim_end_matches('\\');
    (open, value, &rest[value.len()..])
}

fn is_credential_assignment(key: &str, separator: &str, value: &str, quoted: bool) -> bool {
    // References and already redacted values carry no secret.
    if value.starts_with(['$', '<', '{', '[', '(']) {
        return false;
    }
    // Whitespace alone separates a value only for command-line options.
    if separator.trim().is_empty() && !key.starts_with("--") {
        return false;
    }
    let shell_style = separator == "=";
    if quoted {
        // A quoted literal is a value, not a type or an expression. Outside
        // `KEY="…"`, leave short words and phrases such as `"field is required"`.
        return shell_style
            || has_letter_and_digit(value)
            || (value.len() >= 8 && value.is_ascii() && !value.contains(' '));
    }
    // `KEY=value` without spaces is how shells and env files set credentials.
    // Elsewhere (`token: String`, `password = required`) ask for a digit too.
    (shell_style && !value.contains(['(', '.']))
        || (has_letter_and_digit(value) && !value.contains('('))
}

fn has_letter_and_digit(value: &str) -> bool {
    value.chars().any(|ch| ch.is_ascii_digit()) && value.chars().any(|ch| ch.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::redact_archived_text;

    #[test]
    fn replaces_known_credentials() {
        for (input, secret) in [
            (
                "export OPENAI_API_KEY=sk-testFAKE1234567890abcdef && ./deploy.sh",
                "sk-testFAKE",
            ),
            ("the key is sk-testFAKE1234567890abcdef.", "sk-testFAKE"),
            ("PGPASSWORD=hunterpass psql -h db", "hunterpass"),
            ("glab auth login --token glpat-FAKE1234567890abcd", "glpat-"),
            ("tool --password hunter2pass", "hunter2pass"),
            ("aws AKIAIOSFODNN7EXAMPLE", "AKIAIOS"),
            (r#"{"client_secret": "abc123def456"}"#, "abc123def456"),
            (
                "Authorization: Bearer abcdefghijklmnop1234",
                "abcdefghijklmnop",
            ),
            ("postgres://app:s3cretpw@db.internal/app", "s3cretpw"),
            (
                "-----BEGIN RSA PRIVATE KEY-----\nMIIabc\n-----END RSA PRIVATE KEY-----",
                "MIIabc",
            ),
            (
                "-----BEGIN PGP PRIVATE KEY BLOCK-----\nlQOYabc\n-----END PGP PRIVATE KEY BLOCK-----",
                "lQOYabc",
            ),
            ("密钥sk-testFAKE1234567890abcdef不要提交", "sk-testFAKE"),
            ("设置OPENAI_API_KEY=abc123xyz", "abc123xyz"),
            ("数据库密码：hunter2pass", "hunter2pass"),
            ("SECRET_KEY=hunterpass", "hunterpass"),
            (
                concat!("stripe sk_", "live_FAKEFAKEFAKEFAKE1234"),
                "FAKEFAKE",
            ),
            (r#"DB_PASSWORD="p@ss, word;tail" ./run"#, "tail"),
            ("PASSWORD='abc123;def456'", "def456"),
            (r#""password": "hunterpass""#, "hunterpass"),
            (r#"password := "hunter2pass""#, "hunter2pass"),
            (r#"{\"api_key\": \"abc123def456\"}"#, "abc123def456"),
            ("postgres://app:p@sstail@db.internal/app", "sstail"),
        ] {
            let output = redact_archived_text(input);
            assert!(!output.contains(secret), "{input} -> {output}");
            assert!(output.contains("[REDACTED]"), "{input} -> {output}");
        }
    }

    #[test]
    fn keeps_text_that_literal_recall_needs() {
        for input in [
            "merged 87da39b7c0ffee1234567890abcdef1234567890 into main",
            "session 41c817cd-6d25-4002-a90e-de49eacd1154",
            "auth: move the JWT check into middleware",
            "user: 把 token 统计改成按天",
            "fn login(token: String, password: &str) -> Result<()>",
            "let token = parse_token2(input);",
            "max_tokens=4096, token usage 12000 today",
            "set OPENAI_API_KEY=$KEY or api_key: <your-key-1>",
            "see https://example.com/a?b=c#L10\n\n  indented line\n",
            "use scikit sk-learn for this",
            r#"password: "field is required", token: "string""#,
            "http://localhost:3000/ and me@example.com",
            r#"["http://localhost:3000","me@example.com"]"#,
            "密码：请联系管理员重置",
        ] {
            assert_eq!(redact_archived_text(input), input);
        }
    }

    #[test]
    fn keeps_the_rest_of_the_line() {
        assert_eq!(
            redact_archived_text("run API_KEY=abc123xyz ./deploy.sh --region us"),
            "run API_KEY=[REDACTED] ./deploy.sh --region us"
        );
        assert_eq!(
            redact_archived_text(r#"{\"token\": \"abc 123\", \"name\": \"app\"} next"#),
            r#"{\"token\": \"[REDACTED]\", \"name\": \"app\"} next"#
        );
    }
}
