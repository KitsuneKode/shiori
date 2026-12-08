use regex::Regex;
use std::borrow::Cow;
use std::sync::LazyLock;

pub const MARK: &str = "[redacted]";

static RULES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (
            r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----.*?(?:-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----|\z)",
            "[redacted private key]",
        ),
        (r"(?i)\b(bearer)\s+[A-Za-z0-9\-._~+/]{12,}=*", "$1 [redacted]"),
        (r"\beyJ[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}", MARK),
        (r"\bsk-[A-Za-z0-9_-]{20,}", MARK),
        (r"\bgh[pousr]_[A-Za-z0-9]{20,}", MARK),
        (r"\bgithub_pat_[A-Za-z0-9_]{22,}", MARK),
        (r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b", MARK),
        (r"\bxox[abposr]-[A-Za-z0-9-]{10,}", MARK),
        (r"\bAIza[0-9A-Za-z_-]{35}", MARK),
        (
            r#"(?i)\b(api[_-]?key|secret[_-]?key|client[_-]?secret|access[_-]?token|auth[_-]?token|password|passwd)(["']?\s*[:=]\s*["']?)[^\s"']{6,}"#,
            "$1$2[redacted]",
        ),
    ]
    .into_iter()
    .map(|(pattern, with)| (Regex::new(pattern).expect("redaction pattern"), with))
    .collect()
});

pub fn redact_secrets(text: &str) -> Cow<'_, str> {
    let mut out = Cow::Borrowed(text);
    for (re, with) in RULES.iter() {
        if let Cow::Owned(next) = re.replace_all(&out, *with) {
            out = Cow::Owned(next);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_common_secret_shapes() {
        let cases = [
            "key sk-proj-abcdefghijklmnopqrstuvwx1234 here",
            "anthropic sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAA",
            "token ghp_0123456789abcdefghijABCDEFGHIJ012345",
            "pat github_pat_11ABCDEFG0123456789_abcdefghijklmnop",
            "aws AKIAIOSFODNN7EXAMPLE id",
            "slack xoxb-123456789012-abcdefghij",
            "google AIzaSyA-1234567890abcdefghijklmnopqrstu",
        ];
        for case in cases {
            let out = redact_secrets(case);
            assert!(out.contains(MARK), "not redacted: {case} -> {out}");
        }
        assert_eq!(
            redact_secrets("aws AKIAIOSFODNN7EXAMPLE id"),
            "aws [redacted] id"
        );
    }

    #[test]
    fn redacts_jwts_bearer_tokens_and_assignments() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";
        assert_eq!(
            redact_secrets(&format!("session {jwt} end")),
            "session [redacted] end"
        );
        assert_eq!(
            redact_secrets("Authorization: Bearer abc123DEF456ghi789"),
            "Authorization: Bearer [redacted]"
        );
        assert_eq!(
            redact_secrets("password = hunter2hunter2"),
            "password = [redacted]"
        );
        assert_eq!(
            redact_secrets("API_KEY: \"s3cr3tvalue\""),
            "API_KEY: \"[redacted]\""
        );
    }

    #[test]
    fn redacts_whole_pem_private_key_blocks() {
        let pem = "before\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\nQUJDREVGRw==\n-----END OPENSSH PRIVATE KEY-----\nafter";
        let out = redact_secrets(pem);
        assert_eq!(out, "before\n[redacted private key]\nafter");
        let cut = "-----BEGIN RSA PRIVATE KEY-----\nMIIEow truncated by ocr";
        assert_eq!(redact_secrets(cut), "[redacted private key]");
    }

    #[test]
    fn leaves_ordinary_text_alone() {
        let text =
            "Invoice #4411 for Cursor Pro, total $20. Ask the desk for the password reset link.";
        assert!(matches!(redact_secrets(text), Cow::Borrowed(_)));
        assert_eq!(redact_secrets("sk-short"), "sk-short");
        assert_eq!(
            redact_secrets("task-management-board"),
            "task-management-board"
        );
    }
}
