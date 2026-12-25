//! Secret redaction for server logs, audit details, and error messages.
//!
//! Redaction always applies to *server-side* text: log lines, audit event
//! details, and error messages. Execution stdout, stderr, and artifact
//! bytes are the user's own program output, so they are NOT redacted by
//! default — redacting them would corrupt results. Operators who would
//! rather lose byte-faithfulness than risk a guest echoing a credential
//! into stored output can opt in with `CORTEXENV_REDACT_GUEST_OUTPUT=true`
//! (Phase 27, TODO 238): stdout/stderr and UTF-8 artifact bytes then pass
//! through [`redact_secrets`] before they are returned or persisted.
//! Binary artifacts are never altered.

/// Redact secrets from a string.
///
/// Handles, case-insensitively:
/// - `Authorization: Bearer <token>` and bare `Bearer <token>`
/// - JWT-shaped values (`eyJ.<...>.<...>`)
/// - `password=`, `passwd=`, `api_key=`, `api-key=`, `secret=`, `token=`
///   assignments (value up to a delimiter)
///
/// The earliest redaction candidate in the remaining text is always handled
/// first, so an earlier secret is never swallowed by a later pattern's
/// verbatim prefix.
pub fn redact_secrets(text: &str) -> String {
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
            // `Bearer <non-space run>`.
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
        // No redaction applies at this position (e.g. an empty value):
        // copy one byte through and move on.
        out.push_str(&rest[..pos + 1]);
        rest = &rest[pos + 1..];
    }
    out
}

/// Redact secrets from guest artifact bytes (Phase 27 opt-in path).
///
/// Only valid UTF-8 artifacts are redacted; binary bytes are returned
/// unchanged so compiled programs, images, and archives are never
/// corrupted. Returns the (possibly unchanged) bytes.
pub fn redact_artifact_bytes(bytes: Vec<u8>) -> Vec<u8> {
    match std::str::from_utf8(&bytes) {
        Ok(text) => redact_secrets(text).into_bytes(),
        Err(_) => bytes,
    }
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
    fn redacts_bearer_tokens_jwts_and_assignments() {
        assert_eq!(
            redact_secrets("Authorization: Bearer abc123def456"),
            "Authorization: Bearer [REDACTED]"
        );
        assert_eq!(
            redact_secrets("token=supersecret123 and password=hunter2"),
            "token=[REDACTED] and password=[REDACTED]"
        );
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJhbGljZSJ9.signature-part-here";
        assert_eq!(redact_secrets(jwt), "[REDACTED JWT]");
        assert_eq!(redact_secrets("nothing secret here"), "nothing secret here");
        assert_eq!(
            redact_secrets("API_KEY=xyz and api-key: Bearer tok"),
            "API_KEY=[REDACTED] and api-key: Bearer [REDACTED]"
        );
    }

    #[test]
    fn artifact_bytes_redact_utf8_and_leave_binary_alone() {
        assert_eq!(
            redact_artifact_bytes(b"report api_key=xyz done".to_vec()),
            b"report api_key=[REDACTED] done".to_vec()
        );
        let binary = vec![0x7f, b'E', b'L', b'F', 0x00, 0xff, 0xfe];
        assert_eq!(redact_artifact_bytes(binary.clone()), binary);
        assert_eq!(
            redact_artifact_bytes(b"plain text".to_vec()),
            b"plain text".to_vec()
        );
    }
}
