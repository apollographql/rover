---
category: feat
breaking: false
authors: [dotdat]
---

Show the identity behind an application-supplied token in `whoami`

`rover auth whoami` and `rover config whoami` now work in CI with only
`--access-token-file` or `APOLLO_ACCESS_TOKEN_FILE`; no stored login is needed.
The output uses the same `key_type`, `user_id`, `graph_id`, and `graph_title` fields
as other `whoami` output, and shows the token as `[REDACTED]` unless you pass
`--insecure-unmask-key`.
