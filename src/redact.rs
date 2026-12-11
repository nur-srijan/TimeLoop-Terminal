use regex::Regex;
use std::sync::OnceLock;

const SENSITIVE_ENV_KEYWORDS: &[&str] = &[
    "KEY",
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "CREDENTIAL",
    "AUTH",
];

const REDACTED: &str = "[REDACTED]";

struct CompiledPatterns {
    pem_private_key: Regex,
    credentialed_uri: Regex,
    aws_access_key: Regex,
    github_classic: Regex,
    github_pat: Regex,
    openai_anthropic: Regex,
    slack_token: Regex,
    bearer_basic: Regex,
    key_value: Regex,
}

fn patterns() -> &'static CompiledPatterns {
    static PATTERNS: OnceLock<CompiledPatterns> = OnceLock::new();
    PATTERNS.get_or_init(|| CompiledPatterns {
        pem_private_key: Regex::new(
            r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        )
        .expect("valid PEM regex"),
        credentialed_uri: Regex::new(r"[a-zA-Z][a-zA-Z0-9+.-]*://[^\s:@/]+:[^\s@/]+@[^\s/]+")
            .expect("valid credentialed URI regex"),
        aws_access_key: Regex::new(r"\b(AKIA|ASIA)[0-9A-Z]{16}\b").expect("valid AWS key regex"),
        github_classic: Regex::new(r"\bgh[pousr]_[A-Za-z0-9_]{20,255}\b")
            .expect("valid GitHub classic token regex"),
        github_pat: Regex::new(r"\bgithub_pat_[A-Za-z0-9_]{22,255}\b")
            .expect("valid GitHub PAT regex"),
        openai_anthropic: Regex::new(r"\bsk-(?:proj-|ant-)?[A-Za-z0-9_-]{20,}\b")
            .expect("valid sk- key regex"),
        slack_token: Regex::new(r"\bxox[baprs]-[0-9A-Za-z-]{10,}\b")
            .expect("valid Slack token regex"),
        bearer_basic: Regex::new(r"(?i)\b(bearer|basic)(\s+)[A-Za-z0-9\-._~+/]+=*")
            .expect("valid bearer/basic auth regex"),
        key_value: Regex::new(
            r#"(?i)\b(password|passwd|pwd|secret|token|api_key|apikey|access_key|secret_key|private_key)\b(\s*[:=]\s*)(?:"([^"\r\n]+)"|'([^'\r\n]+)'|([^\s\r\n,;]+))"#,
        )
        .expect("valid key-value secret regex"),
    })
}

#[derive(Debug, Clone)]
pub struct Redactor {
    enabled: bool,
    env_literals: Vec<String>,
}

impl Redactor {
    pub fn new(enabled: bool) -> Self {
        if !enabled {
            return Self {
                enabled: false,
                env_literals: Vec::new(),
            };
        }

        Self {
            enabled: true,
            env_literals: Self::collect_env_literals(std::env::vars()),
        }
    }

    fn collect_env_literals<I>(vars: I) -> Vec<String>
    where
        I: IntoIterator<Item = (String, String)>,
    {
        let mut env_literals: Vec<String> = vars
            .into_iter()
            .filter_map(|(key, value)| {
                let upper = key.to_uppercase();
                let matches_keyword = SENSITIVE_ENV_KEYWORDS.iter().any(|kw| upper.contains(kw));
                if matches_keyword && value.len() >= 8 {
                    Some(value)
                } else {
                    None
                }
            })
            .collect();

        Self::sort_and_dedup(&mut env_literals);
        env_literals
    }

    pub fn with_literals(enabled: bool, literals: Vec<String>) -> Self {
        if !enabled {
            return Self {
                enabled: false,
                env_literals: Vec::new(),
            };
        }

        let mut env_literals: Vec<String> =
            literals.into_iter().filter(|s| !s.is_empty()).collect();
        Self::sort_and_dedup(&mut env_literals);

        Self {
            enabled: true,
            env_literals,
        }
    }

    fn sort_and_dedup(literals: &mut Vec<String>) {
        literals.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        literals.dedup();
    }

    pub fn redact(&self, text: &str) -> String {
        if !self.enabled || text.is_empty() {
            return text.to_string();
        }

        let p = patterns();

        let out = p.pem_private_key.replace_all(text, REDACTED);
        let out = p.credentialed_uri.replace_all(&out, REDACTED);
        let out = p.aws_access_key.replace_all(&out, REDACTED);
        let out = p.github_classic.replace_all(&out, REDACTED);
        let out = p.github_pat.replace_all(&out, REDACTED);
        let out = p.openai_anthropic.replace_all(&out, REDACTED);
        let out = p.slack_token.replace_all(&out, REDACTED);
        let out = p.bearer_basic.replace_all(&out, "${1}${2}[REDACTED]");
        let out = p.key_value.replace_all(&out, "${1}${2}[REDACTED]");

        let mut result = out.into_owned();
        for lit in &self.env_literals {
            if !lit.is_empty() && result.contains(lit.as_str()) {
                result = result.replace(lit.as_str(), REDACTED);
            }
        }

        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_redactor() -> Redactor {
        Redactor::with_literals(true, Vec::new())
    }

    #[test]
    fn disabled_redactor_returns_input_unchanged() {
        let r = Redactor::with_literals(false, vec!["super-secret-value".to_string()]);
        let input = "AKIAIOSFODNN7EXAMPLE password=secret super-secret-value";
        assert_eq!(r.redact(input), input);
    }

    #[test]
    fn redacts_aws_access_keys() {
        let r = test_redactor();
        assert_eq!(
            r.redact("aws_key=AKIAIOSFODNN7EXAMPLE and ASIA1234567890ABCDEF"),
            "aws_key=[REDACTED] and [REDACTED]"
        );
    }

    #[test]
    fn redacts_github_tokens() {
        let r = test_redactor();
        let classic = "ghp_1234567890abcdef1234567890abcdef1234";
        let pat = "github_pat_11ABCDEFG0123456789_abcdefghijklmnopqrstuvwxyz";
        let input = format!("classic={classic} pat={pat}");
        let out = r.redact(&input);
        assert!(!out.contains(classic));
        assert!(!out.contains(pat));
        assert_eq!(out, "classic=[REDACTED] pat=[REDACTED]");
    }

    #[test]
    fn redacts_openai_and_anthropic_keys() {
        let r = test_redactor();
        let openai = "sk-proj-abcdefghijklmnopqrstuvwxyz123456";
        let anthropic = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz123456";
        let legacy = "sk-abcdefghijklmnopqrstuvwxyz123456";
        let input = format!("{openai} {anthropic} {legacy}");
        let out = r.redact(&input);
        assert_eq!(out, "[REDACTED] [REDACTED] [REDACTED]");
    }

    #[test]
    fn redacts_slack_tokens() {
        let r = test_redactor();
        let slack = "xoxb-123456789012-1234567890123-abcdefghijklmnopqrstuvwx";
        let out = r.redact(&format!("SLACK={slack}"));
        assert_eq!(out, "SLACK=[REDACTED]");
    }

    #[test]
    fn redacts_bearer_and_basic_auth() {
        let r = test_redactor();
        let out = r.redact("Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.abc.def==");
        assert_eq!(out, "Authorization: Bearer [REDACTED]");

        let out_basic = r.redact("Authorization: basic dXNlcjpwYXNzd29yZA==");
        assert_eq!(out_basic, "Authorization: basic [REDACTED]");
    }

    #[test]
    fn redacts_pem_private_keys() {
        let r = test_redactor();
        let pem = "prefix\n-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA12345\nline2\n-----END RSA PRIVATE KEY-----\nsuffix";
        let out = r.redact(pem);
        assert_eq!(out, "prefix\n[REDACTED]\nsuffix");
    }

    #[test]
    fn redacts_credentialed_uris() {
        let r = test_redactor();
        let out = r.redact("git clone https://alice:s3cr3tPass@github.com/org/repo.git");
        assert_eq!(out, "git clone [REDACTED]/org/repo.git");
    }

    #[test]
    fn redacts_key_value_secrets_preserving_key_and_separator() {
        let r = test_redactor();
        assert_eq!(r.redact("password=hunter2"), "password=[REDACTED]");
        assert_eq!(
            r.redact("API_KEY: \"my secret value\""),
            "API_KEY: [REDACTED]"
        );
        assert_eq!(
            r.redact("token = 'abc12345', ok=1"),
            "token = [REDACTED], ok=1"
        );
        assert_eq!(
            r.redact("secret_key: val123; done"),
            "secret_key: [REDACTED]; done"
        );
    }

    #[test]
    fn redacts_literals_longest_first() {
        let r = Redactor::with_literals(
            true,
            vec![
                "my_secret".to_string(),
                "my_secret_longer_token".to_string(),
            ],
        );
        assert_eq!(
            r.redact("using my_secret_longer_token and my_secret"),
            "using [REDACTED] and [REDACTED]"
        );
    }

    #[test]
    fn does_not_redact_git_shas_or_sha256_digests() {
        let r = test_redactor();
        let git_sha = "4a8f2c1b9e0d7a6f5e4c3b2a1d0f9e8d7c6b5a4f";
        let sha256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let input = format!("commit {git_sha}\nsha256: {sha256}\nblob {git_sha}");
        assert_eq!(r.redact(&input), input);
    }

    #[test]
    fn collect_env_literals_filters_and_sorts_descending() {
        let vars = vec![
            ("PATH".to_string(), "/usr/local/bin:/usr/bin".to_string()),
            ("PWD".to_string(), "/home/user/workspace".to_string()),
            ("MY_API_KEY".to_string(), "short".to_string()),
            ("db_password".to_string(), "pass1234".to_string()),
            ("SERVICE_TOKEN".to_string(), "tok_abcdefgh1234".to_string()),
            ("APP_SECRET".to_string(), "sec_12345678".to_string()),
            ("LDAP_PASSWD".to_string(), "passwd_987654".to_string()),
            (
                "AWS_CREDENTIAL".to_string(),
                "cred_long_secret_value".to_string(),
            ),
            ("OAUTH_AUTH_HEADER".to_string(), "auth_12345678".to_string()),
        ];

        let collected = Redactor::collect_env_literals(vars);
        assert_eq!(
            collected,
            vec![
                "cred_long_secret_value".to_string(),
                "tok_abcdefgh1234".to_string(),
                "auth_12345678".to_string(),
                "passwd_987654".to_string(),
                "sec_12345678".to_string(),
                "pass1234".to_string(),
            ]
        );
    }
}
