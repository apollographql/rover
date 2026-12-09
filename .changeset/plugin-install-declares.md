---
category: feat
breaking: false
authors: [SharkBaitDLS]
part_of: [ROVER-481]
---

`rover plugin install <name>@<version>` declares the plugin in `rover.yaml`

A named install now writes the plugin and its requested version to the target level's `rover.yaml`, as well as to `plugin-versions.lock`, as `npm install <pkg>` saves to `package.json`. An existing entry is replaced where it stands, a new one goes at the end of `plugins:`, and the rest of the file is left as written. Rover prints `Declared <plugin> as <version>` when the file changes. A `rover.yaml` that Rover can't edit, such as one with `plugins:` written as a flow mapping, stops the install before anything downloads. Pass `--no-save` to install without declaring. `rover plugin install` with no plugin named and the deprecated `rover install --plugin` don't write `rover.yaml`.
