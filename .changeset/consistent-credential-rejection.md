---
category: fix
breaking: false
authors: [dotdat]
---

Report a credential the Platform API rejects the same way on every command

Studio can reject a credential with either `406: Not Acceptable` or an "unauthorized" or
"invalid credentials" message in a GraphQL response. Some commands recognized only one form, so
the same rejection could surface as a generic GraphQL error instead of a rejected key. Every
command now recognizes both. A customer's own endpoint saying "unauthorized" during
introspection is reported as that endpoint's error, not as a problem with your Apollo key.
