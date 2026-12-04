---
category: feat
breaking: false
---

`rover subgraph publish --async` publishes without holding the request open during the build

The new `--async` flag, hidden from `--help` for now, publishes with `publishSubgraphsAsyncBuild`, which returns as soon as the launch starts, and polls the launch until the build finishes, for up to `--checks-timeout` or 30 minutes, whichever is longer. Output, JSON and exit codes match a publish without it. Publishing synchronously stays the default.
