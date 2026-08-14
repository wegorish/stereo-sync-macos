# AGENTS.md

Notes that are not visible from the code itself.

- **Fetch the binary first.** `src-tauri/binaries/rclone.exe` is gitignored. Nothing runs until
  `scripts/fetch-rclone.ps1` has been executed once.
- **`bundle.createUpdaterArtifacts` is `false` here, `true` in the production build.** With it
  `true` the config's updater public key makes Tauri demand `TAURI_SIGNING_PRIVATE_KEY` and the
  build fails at the bundling step, not at compile time. Leave it `false` unless you are producing
  a signed release and hold the key.
- **The Windows SDK is a separate VS Build Tools component.** Without it linking fails on
  `kernel32.lib`. Installing "C++ build tools" alone is not enough.
- **Do not rename the `yadisk_sync_app` crate.** The executable name is referenced by
  `installer_hooks.nsh` and by the autostart registry entry written on every existing user's
  machine. Renaming it breaks upgrades in the field.
- **`(24-NN)` and `T-NN` in comments** are internal backlog and ticket ids from the private
  tracker. They are markers of why a line exists, not links to anything public.
- **Do not replace the system `curl` calls with a Rust HTTP client.** It looks like an obvious
  cleanup and it is not: the OAuth endpoint answers rustls fingerprints with an HTML error page
  instead of JSON, which breaks login for anyone behind a VPN. This was diagnosed once already.
- **`Cargo.toml` says 0.3.5, the tree is slightly ahead of it.** Upload-only folder mode landed
  after that release and has not shipped yet.
- **There are no tests.** Changes to the sync path are verified by hand against a real Yandex.Disk
  account. Treat `sync_pair` and the bisync error classification in `lib.rs` as the risky area.
