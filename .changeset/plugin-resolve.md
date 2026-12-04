---
category: feat
breaking: false
authors: [SharkBaitDLS]
fixes: [ROVER-481]
---

`rover plugin resolve` rebuilds the lockfile from `rover.yaml`

`rover plugin resolve` re-resolves every plugin that the target level's `rover.yaml` declares, installs the results, and rewrites `plugin-versions.lock` to match. It runs even when the lockfile has drifted from `rover.yaml`, so it's how you fix drift. It removes lockfile entries that `rover.yaml` doesn't declare and warns about each one, naming the install that would keep it. A plugin that fails keeps its old entry. It needs the plugin registry, so it fails when `APOLLO_ROVER_NO_DOWNLOAD` is set.
