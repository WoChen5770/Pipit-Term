use std::sync::LazyLock;

use regex::Regex;

const MAX_CONTEXT_BYTES: usize = 48 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Redaction {
    pub text: String,
    pub replacements: usize,
}

static RULES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (r"(?is)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|\z)", "[REDACTED_PRIVATE_KEY]"),
        (r"(?mi)^(proxy-authorization|authorization)\s*:\s*(?:Bearer|Basic|Token)\s+[^\s]+", "$1: [REDACTED_TOKEN]"),
        (r"(?i)\b(Bearer|Basic|Token)\s+[A-Za-z0-9._/+~=-]{8,}", "$1 [REDACTED_TOKEN]"),
        (r"(?i)\b((?:https?|ssh|sftp|ftp|socks5h?|postgres(?:ql)?|mysql|redis(?:s)?|mongodb(?:\+srv)?|amqps?)://)(?:[^\s/@]+:[^\s/@]*|:[^\s/@]+)@", "$1[REDACTED_CREDENTIALS]@"),
        (r#"(?i)(\b[A-Z0-9_]*(?:PASSWORD|PASSWD|SECRET|TOKEN|API[_-]?KEY|PRIVATE[_-]?KEY|ACCESS[_-]?KEY|_KEY|AUTHORIZATION)\b["']?\s*[=:]\s*)(?P<assigned>\[REDACTED_[A-Z_]+\]|"[^"\r\n]*"|'[^'\r\n]*'|[^\s,;\]}]+)"#, "$1[REDACTED_SECRET]"),
        (r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b|\b(?:gh[pousr]_|github_pat_|sk-ant-|sk-proj-|sk-|xox[baprs]-)[A-Za-z0-9_-]{10,}|\bAIza[0-9A-Za-z_-]{35}\b|\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b", "[REDACTED_KEY]"),
    ]
    .into_iter()
    .map(|(pattern, replacement)| (Regex::new(pattern).expect("redaction pattern"), replacement))
    .collect()
});

pub fn redact(text: &str) -> Redaction {
    let mut text = text.to_owned();
    let mut replacements = 0;
    for (pattern, placeholder) in RULES.iter() {
        text = pattern
            .replace_all(&text, |captures: &regex::Captures<'_>| {
                let matched = captures.get(0).expect("redaction match").as_str();
                if captures.name("assigned").is_some_and(|value| {
                    matches!(
                        value.as_str(),
                        "[REDACTED_TOKEN]"
                            | "[REDACTED_SECRET]"
                            | "[REDACTED_KEY]"
                            | "[REDACTED_PRIVATE_KEY]"
                            | "[REDACTED_CREDENTIALS]"
                    )
                }) {
                    matched.to_owned()
                } else {
                    replacements += 1;
                    let mut text = String::new();
                    captures.expand(placeholder, &mut text);
                    text
                }
            })
            .into_owned();
    }
    Redaction { text, replacements }
}

/// Bound the draft even when a single terminal line is unusually large.
/// Redact before truncating so a window cannot expose the tail of a private key.
pub fn context(text: &str, lines: usize, redact_secrets: bool) -> Redaction {
    let Redaction { text, replacements } = if redact_secrets {
        redact(text)
    } else {
        Redaction {
            text: text.to_owned(),
            replacements: 0,
        }
    };
    let first_line = text
        .strip_suffix('\n')
        .unwrap_or(&text)
        .rmatch_indices('\n')
        .nth(lines.clamp(1, 1000) - 1)
        .map_or(0, |(index, _)| index + 1);
    let lower_bound = first_line.max(text.len().saturating_sub(MAX_CONTEXT_BYTES));
    let boundary = text.ceil_char_boundary(lower_bound);
    Redaction {
        text: text[boundary..].to_owned(),
        replacements,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_removes_credentials_before_cropping_and_reports_count() {
        let source = "-----BEGIN OPENSSH PRIVATE KEY-----\nopaque\n-----END OPENSSH PRIVATE KEY-----\nAuthorization: Bearer sk-secret-12345\nexport GITHUB_TOKEN='my token'\nhttps://test:example@example.invalid/path\nAKIAIOSFODNN7EXAMPLE\nready";
        let result = context(source, 200, true);
        assert_eq!(result.replacements, 5, "{result:?}");
        for secret in [
            "opaque",
            "sk-secret-12345",
            "my token",
            "test:example",
            "AKIAIOS",
        ] {
            assert!(!result.text.contains(secret));
        }
        assert!(result.text.ends_with("ready"));
        assert_eq!(context(source, 1, true).text, "ready");
        assert_eq!(context(source, 200, false).text, source);
    }

    #[test]
    fn assigned_private_key_is_not_double_redacted() {
        let source = "PRIVATE_KEY=-----BEGIN PRIVATE KEY-----\nsecret\n-----END PRIVATE KEY-----";
        let result = redact(source);
        assert_eq!(result.text, "PRIVATE_KEY=[REDACTED_PRIVATE_KEY]");
        assert_eq!(result.replacements, 1);
    }
}
