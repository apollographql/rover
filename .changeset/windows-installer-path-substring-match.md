---
category: fix
breaking: false
authors: [SharkBaitDLS]
pr: 4282
---

The Windows installer adds Rover's `bin` directory to `PATH` when only a similar-looking entry is already there

Before, the installer skipped updating `PATH` if Rover's `bin` directory appeared anywhere inside the existing value, even as part of a longer entry such as `...\bin-extra`. It now compares whole `PATH` entries, so it only skips the update when the exact directory is already listed.
