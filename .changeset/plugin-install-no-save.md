---
category: feat
breaking: false
authors: [SharkBaitDLS]
part_of: [ROVER-481]
---

`rover plugin install --no-save` installs a plugin without recording it

`rover plugin install <name>@<version> --no-save` installs the plugin without changing `rover.yaml` or `plugin-versions.lock`, like `npm install --no-save`. It needs at least one plugin named, and it won't create a project for a `--manifest-path` that doesn't exist yet.
