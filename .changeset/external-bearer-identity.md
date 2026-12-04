---
category: feat
breaking: false
authors: [dotdat]
---

Show the identity behind an application-supplied token in `whoami`

`rover auth whoami` and `rover config whoami` now work in CI with only
`--access-token-file` or `APOLLO_ACCESS_TOKEN_FILE`; no stored login is needed.
`rover auth whoami` reports the token in the same shape as an OAuth login, and
`rover config whoami` in the same shape as its other output, except that the token is
`access_token` in JSON and `Access Token` in text instead of `api_key` and `API Key`.
Both show the token as `[REDACTED]` unless you pass `--insecure-unmask-key`.
