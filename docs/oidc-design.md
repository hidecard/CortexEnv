# OIDC federation — design, implementation-ready (Phase 32)

Checklist item 6 (TODO 229). **OIDC is NOT implemented.** Auth today
is HS256 JWT + API keys. This doc makes the decision + implementation
mechanical once Smith picks an IdP. No inert config scaffolding was
added: a half-wired `CORTEXENV_OIDC_*` surface that silently does
nothing would invite false claims, so code lands together with the
real IdP and its login test.

## Decision Smith must make

| Option | Cost | Ops | Notes |
|---|---|---|---|
| Google | Free | None | Familiar to pilot users; needs Google Cloud project + OAuth client |
| GitHub | Free | None | Developer audience; OAuth app registration |
| Keycloak self-hosted | One small host | Patching, backups, TLS | Full control, works offline/LAN; most work |
| Defer explicitly | — | — | Valid for trusted pilot; record decision, keep HS256 + API keys |

Needed from Smith: chosen IdP, issuer URL, client ID (client secret
goes to the host env / CI secret, never the repo), allowed email
domain(s) or org, and default role for first federated login.

## Implementation plan (code work after the decision)

1. Config surface (env, all-or-nothing, fail-closed at startup):
   `CORTEXENV_OIDC_ISSUER`, `CORTEXENV_OIDC_CLIENT_ID`,
   `CORTEXENV_OIDC_CLIENT_SECRET` (host env only),
   `CORTEXENV_OIDC_REDIRECT_URL`, `CORTEXENV_OIDC_DEFAULT_ROLE`.
   Partial config = refuse to start, same pattern as other
   fail-closed modes.
2. Flow: Authorization Code + PKCE; verify ID token signature via
   issuer JWKS (cache + rotation), `iss`/`aud`/`exp`/`nonce` checks.
   Map `sub` (+ verified email) to a principal; first login creates
   the principal with the default role, later logins reuse it.
   Existing API keys and HS256 JWT keep working unchanged.
3. Session: issue the existing CortexEnv JWT after federated login
   so downstream authz/tenant isolation code is untouched.
4. Tests: unit tests with a fake JWKS/issuer (signature, expiry,
   wrong audience, unknown kid), plus one real login test against
   the chosen IdP — TODO 229 ticks only after that passes.
5. Docs: update `docs/projects.md` with the decision, README auth
   section, and this file's status line.

## Security notes

- Never log ID tokens, codes, or the client secret.
- `email_verified` required before email-based mapping.
- Role elevation stays an operator action; IdP groups are not
  trusted for Operator/Admin in v1.
