//! Secret redaction for anything fed back to the model.
//!
//! The agent context must never contain API keys, JWTs, or passwords:
//! the user task is redacted before it enters the conversation, and
//! every execution output is redacted (after the injection scan) before
//! it is fed back as tool feedback. This mirrors the server-side
//! redactor in `sandbox-api`, kept as a separate small implementation
//! because the agent crate must not depend on the API crate.

/// Redact secrets from text that will be sent to the model.
///
/// Handles, case-insensitively: `Authorization: Bearer <token>` and bare
/// `Bearer <token>`, JWT-shaped values (`eyJ.<...>.<...>`), and
/// `password=` / `passwd=` / `api_key=` / `api-key=` / `secret=` /
/// `token=` assignments. The earliest candidate is always handled
/// first, so an earlier secret is never swallowed by a later pattern.
pub fn redact_for_model(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let bearer = find_case_insensitive(rest, "bearer ");
        let jwt = rest.find("eyJ").and_then(|pos| {
            let end = rest[pos..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'))
                .map(|i| i + pos)
                .unwrap_or(rest.len());
            let candidate = &rest[pos..end];
            if candidate.matches('.').count() == 2 && candidate.len() > 20 {
                Some((pos, end))
            } else {
                None
            }
        });
        let mut kv: Option<(usize, &str)> = None;
        for key in [
            "password=",
            "passwd=",
            "api_key=",
            "api-key=",
            "secret=",
            "token=",
        ] {
            if let Some(pos) = find_case_insensitive(rest, key) {
                if kv.is_none_or(|(best, _)| pos < best) {
                    kv = Some((pos, key));
                }
            }
        }
        let Some(pos) = [bearer, jwt.map(|(pos, _)| pos), kv.map(|(pos, _)| pos)]
            .into_iter()
            .flatten()
            .min()
        else {
            out.push_str(rest);
            break;
        };
        if Some(pos) == bearer {
            let after = &rest[pos..];
            out.push_str(&rest[..pos]);
            out.push_str("Bearer [REDACTED]");
            let token_end = after["bearer ".len()..]
                .find(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == ',' || c == '}')
                .map(|i| i + "bearer ".len())
                .unwrap_or(after.len());
            rest = &after[token_end..];
            continue;
        }
        if let Some((jwt_pos, jwt_end)) = jwt {
            if jwt_pos == pos {
                out.push_str(&rest[..pos]);
                out.push_str("[REDACTED JWT]");
                rest = &rest[jwt_end..];
                continue;
            }
        }
        if let Some((kv_pos, key)) = kv {
            if kv_pos == pos {
                let value_start = pos + key.len();
                let value_end = rest[value_start..]
                    .find(|c: char| {
                        c.is_whitespace()
                            || c == '"'
                            || c == '\''
                            || c == ','
                            || c == '&'
                            || c == '}'
                    })
                    .map(|i| i + value_start)
                    .unwrap_or(rest.len());
                if value_end > value_start {
                    out.push_str(&rest[..value_start]);
                    out.push_str("[REDACTED]");
                    rest = &rest[value_end..];
                    continue;
                }
            }
        }
        out.push_str(&rest[..pos + 1]);
        rest = &rest[pos + 1..];
    }
    out
}

fn find_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    haystack
        .as_bytes()
        .windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_bearer_jwt_and_assignments_for_the_model() {
        assert_eq!(
            redact_for_model("Authorization: Bearer abc123def456"),
            "Authorization: Bearer [REDACTED]"
        );
        assert_eq!(
            redact_for_model("token=supersecret123 and password=hunter2"),
            "token=[REDACTED] and password=[REDACTED]"
        );
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJhbGljZSJ9.signature-part-here";
        assert_eq!(redact_for_model(jwt), "[REDACTED JWT]");
        assert_eq!(
            redact_for_model("total: 42, mean: 7.5"),
            "total: 42, mean: 7.5"
        );
    }

    #[test]
    fn leaves_benign_analysis_text_untouched() {
        let text = "sum: 1234\nmean: 56.7\nregion, sales\nnorth, 100\n";
        assert_eq!(redact_for_model(text), text);
    }
}
