---
category: fix
breaking: false
authors: [SharkBaitDLS]
fixes: ["#4272"]
---

`rover supergraph compose` no longer leaves a temporary directory behind on every run

Each run left a directory holding the resolved `supergraph.yaml` in the system temp directory, whether composition succeeded or failed. It's now removed when composition finishes.
