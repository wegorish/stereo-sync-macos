# STEREO Sync

Версия `0.3.5a-by-wegorish` для Windows x64 и macOS на Apple Silicon на основе
[STEREO Sync 0.3.5](https://github.com/stereosam/stereo-sync-public/tree/05cd7f606d22c29d3fb657cb5d84a5ed80d77425)
Сергея Дроздова. Интерфейс на обеих платформах включает темы и цветовые акценты,
панель профиля, таблицу тарифов с Ultimate и раскладку для широких окон.

## Установка и подключение Яндекс.Диска

1. Скачайте установщик Windows x64 или архив macOS ARM64 со [страницы релиза](https://github.com/wegorish/stereo-sync-macos/releases/tag/0.3.5a-by-wegorish).
   На Windows запустите установщик. На Mac распакуйте архив и переместите
   `STEREO Sync.app` в «Программы».
2. Нажмите **«Войти в Яндекс»** и подтвердите доступ к Диску в браузере.
3. Для первой проверки нажмите **«Выбрать папку»** и укажите папку с тестовыми
   файлами. Двусторонняя синхронизация включает удаления. По умолчанию приложение
   создаёт папку внутри `StereoDiskSync` на Яндекс.Диске.
4. Откройте профиль, чтобы увидеть подключённый аккаунт, свободное место и тариф.
   Вход через Telegram и ключ STEREO Sync относятся к тарифу.

На Windows сборка устанавливается отдельно под именем **STEREO Sync by wegorish**
и хранит собственные настройки. Для обеих платформ релизы доступны на GitHub,
автообновление отключено. Установщик Windows без подписи Authenticode,
пакет macOS подписан локальной подписью (ad hoc).

## Сборка

### Windows x64

Понадобятся Node.js, Rust и Visual Studio Build Tools с C++ и Windows SDK.

```powershell
./scripts/fetch-rclone.ps1
npm ci
npm run tauri build -- --target x86_64-pc-windows-msvc --bundles nsis --ci -- --locked
```

Установщик находится в `src-tauri/target/x86_64-pc-windows-msvc/release/bundle/nsis/`.
Процесс **Windows x64 installer** в GitHub Actions собирает установщик и проверяет запуск.

### macOS на Apple Silicon

Понадобятся Node.js, Rust и Xcode Command Line Tools.

```sh
sh scripts/fetch-rclone-macos.sh
npm ci
npm run tauri build -- --target aarch64-apple-darwin --bundles app --ci -- --locked
```

Пакет находится в `src-tauri/target/aarch64-apple-darwin/release/bundle/macos/`.

## Документация исходного проекта

STEREO Sync is a Windows desktop app that keeps a local folder two-way synced with Yandex.Disk.
It is a Tauri 2 (Rust + system webview) GUI over `rclone bisync`: OAuth via PKCE, scheduled
background sync, system tray, autostart, and signed auto-updates. Yandex made desktop sync a
paid feature in June 2026 — this brings it back for free, over the official API.

**Stack:** Rust (Tauri 2) backend · vanilla-JS webview frontend · `rclone` as the sync engine · NSIS installer.
**Target:** Windows 10/11 x64. ~20 MB installer, ~35 MB RAM.
**Status:** v0.3.5 is what production runs, delivered over the built-in signed updater to a small
user base. The tree here also contains one feature that has not shipped in a release yet:
upload-only folder mode.
**Note on language:** code comments are in Russian (the product's users are Russian-speaking).
Identifiers, docs and commit messages are English.

---

## The problem

`rclone bisync` already does two-way sync with Yandex.Disk. What it does not do is survive
contact with a non-technical user: it needs a config, a scheduler, a terminal, and it fails in
ways that are silent unless you read its stderr. This app is the layer that makes it a product —
and most of the code is that layer, not the sync itself.

## How it works

```
┌──────────────────────── PC ─────────────────────────┐
│  STEREO Sync (Tauri 2, Rust)                        │
│  ├─ background thread: sync loop + overlap guard    │
│  ├─ rclone.exe ──── bisync ────►  Yandex.Disk (API) │
│  │    (spawned hidden, CREATE_NO_WINDOW)            │
│  ├─ tray · autostart · single-instance              │
│  ├─ signed updater (waits for sync to finish)       │
│  └─ webview UI (vanilla JS, no framework)           │
└─────────────────────────────────────────────────────┘
```

1. **Login.** OAuth 2.0 authorization code + PKCE, loopback redirect on `127.0.0.1:53682`.
   No client secret exists in the app — the code exchange is secret-less by design.
   The resulting token is written into an app-private `rclone.conf`.
2. **Sync.** `rclone bisync <local> <remote> --resilient --conflict-resolve newer --max-lock 2m`
   on a timer. First run is preceded by an idempotent `rclone mkdir` and a `--resync`.
3. **State.** Settings, per-folder sync state and logs live in
   `%APPDATA%\ru.stereosam.disksync\`. Files never pass through any server of ours.

## Engineering notes

These are the parts that took the time. Each one is a bug that reached a real user first.

- **`bisync` fails if the remote folder does not exist** (`directory not found`) — rclone does not
  create the remote root itself, not even with `--resync`. Fix: idempotent `rclone mkdir` before
  the first sync.
- **"Safety abort: all files were changed."** bisync's own guard: in a folder holding two files,
  editing one means "100% of files changed" and sync silently stops. Fix: retry with `--force`
  **only** for this specific abort, so the guard still protects large folders.
- **Empty prior listing (exit 7).** If the folder was empty at first sync, files added later never
  left the machine. Fix: auto-`--resync` when the listing is empty but the folder is not.
- **Hidden spawns.** Every rclone invocation uses `CREATE_NO_WINDOW` (0x08000000), otherwise a
  console flashes on the user's screen every sync interval.
- **Backoff on repeated failure.** 3+ identical consecutive failures double the interval, up to an
  hour — otherwise an install with an expired token hammers the API every 60 seconds forever.
- **Single instance.** Autostart-minimized plus a manual click used to start two sync loops; two
  rclone processes then fought over one bisync `.lck` and `deletefile .lck` crashed. The second
  instance now just raises the existing window.
- **Updates wait for idle.** Installing an update mid-`bisync` would corrupt the sync baseline, so
  the updater blocks until the current sync finishes. An NSIS hook then kills the old process and
  its rclone child, because Windows will not overwrite locked files.
- **Symlinks and junctions.** rclone silently skips them, so their contents were never synced. The
  app scans the folder and warns instead of losing data quietly.
- **Log hygiene.** A scrubber strips OAuth tokens (`y0_…`) from every captured stderr line before
  it is written or sent, so "collect diagnostics" produces a shareable file.
- **Offline entitlements.** Plan data is an ed25519-signed payload from the server, cached locally
  and verified against a public key baked into the binary, with a 7-day offline grace. The cache
  cannot be forged; the network can be absent.
- **The token exchange goes through the system `curl`, on purpose.** Login failed for users on a
  VPN. The cause was not the network: the request was made with `ureq`/rustls, and the OAuth
  endpoint answered that TLS fingerprint with a 16 KB HTML error page instead of JSON. Switching
  the exchange to `%SystemRoot%\System32\curl.exe` (Schannel) returned clean JSON both directly and
  through a VPN. `ureq` was dropped from the dependency tree entirely.
- **Stale lock recovery.** An orphaned rclone or a second app instance would leave a bisync `.lck`
  behind, and every later sync failed on it. The app clears stale locks on startup and, on a lock
  error, kills *its own* rclone — matched by command line against the app's identifier, so a user's
  unrelated rclone processes are never touched — then retries once.
- **Disk usage query.** `rclone size` walked the entire remote (13 minutes on a real account) and
  crashed on folders whose names contain a TAB. Replaced with `rclone about --json`: 2 seconds, no
  tree walk.
- **Empty-listing recovery has three branches**, not one: both sides empty, local has files, remote
  has files. Collapsing them is how "your files are safe, nothing to sync" gets reported for a
  folder that actually needed a `--resync` in a specific direction.

## Build from source

Requirements: [Rust](https://rustup.rs/), [Node.js](https://nodejs.org/),
[Tauri prerequisites](https://tauri.app/start/prerequisites/) — VS Build Tools **plus the Windows
SDK component**, which VC Tools does not install on its own (missing `kernel32.lib` at link time is
what that looks like).

```powershell
# 1. fetch rclone.exe — the binary is not in this repository
powershell -ExecutionPolicy Bypass -File scripts/fetch-rclone.ps1

# 2. install JS deps
npm install

# 3. run in dev mode
npm run tauri dev

# 4. or build the installer
npm run tauri build     # -> src-tauri/target/release/bundle/
```

No keys, no secrets and no `.env` are needed for either of those — the app has no environment
variables at all. The Yandex client id is public by design (PKCE, there is no client secret), the
user's token arrives at runtime through OAuth.

**One deliberate difference from the production build.** `bundle.createUpdaterArtifacts` is
`false` in `src-tauri/tauri.conf.json` here. Official releases are built with it `true`, and in
that state Tauri sees the updater public key in the config, requires the matching private key in
`TAURI_SIGNING_PRIVATE_KEY`, and fails at the bundling step for anyone who does not have it —
which would mean this repository does not build for you. The application is otherwise identical:
it still checks for and installs updates at runtime; what is not produced is the signed
`.zip` + `.sig` pair that publishing a release needs. To turn it back on, set
`createUpdaterArtifacts` to `true` and give the build a key:

```powershell
npm run tauri signer generate -- -w .tauri/local.key   # once, no passphrase
$env:TAURI_SIGNING_PRIVATE_KEY = Get-Content .tauri/local.key -Raw
npm run tauri build
```

`.tauri/` is gitignored — no signing key belongs in this repository.

## Repository layout

```
src/                     webview frontend (index.html, main.js, styles.css)
src-tauri/src/lib.rs     the app: sync engine, OAuth, entitlements, tray, commands
src-tauri/src/updater.rs background update checks, install-when-idle
src-tauri/installer_hooks.nsh   NSIS hooks (kill running instance before overwrite)
scripts/fetch-rclone.ps1 downloads the rclone binary into src-tauri/binaries/
```

## Roadmap

Ordered roughly by how often the underlying problem shows up in support:

- **Pick an existing cloud folder** when adding a local one, with a union merge on the first run
  instead of a `--resync` that picks a winner. Today every folder is paired with a fresh subfolder,
  which is safe but not what users expect.
- **Confirm destructive runs.** Warn before a sync is about to delete more than N objects remotely.
- **Detect overlap with the official Yandex.Disk client** — syncing a folder that the official
  client already mirrors produces a second copy of everything in the cloud.
- **Timeout and progress for long first runs.** `run_rclone` has no timeout, so a hung rclone can
  hold the "sync in progress" guard until the app restarts; and a multi-gigabyte first `--resync`
  reports nothing but "in progress" for hours.
- **Keep the full per-file rclone output on success**, not just the summary counters — direction
  bugs are invisible in the current log when the run reports OK.
- **CLI and a local API**, so the sync can be driven by scripts and agents rather than only by the
  window.
- **Store the token in the Windows Credential Manager** instead of a plaintext `rclone.conf`.
- **On-demand files via the Windows Cloud Filter API** — real Explorer status icons and freeing
  local space, which is the correct engine for that rather than a shell overlay handler.
- **winget and scoop manifests** published alongside GitHub Releases.
- **macOS and Linux.**

## Known limitations

Stated plainly, because most of these are the reason a support ticket exists:

- **Windows 10/11 x64 only.** Process handling, NSIS hooks and autostart are Windows-specific; the
  webview requirement rules out Windows 7 entirely.
- **Cloud → PC latency equals the polling interval.** Yandex does not push to third-party clients,
  so only PC → cloud is near-instant.
- **A folder is paired with `StereoDiskSync/<name>` in the cloud, not with the Disk root.** Files
  edited elsewhere in the user's Disk are not part of that pair — a frequent and reasonable
  misunderstanding.
- **It is a mirror: deletions propagate.** Removing or moving a file locally removes it in the
  cloud too, silently; only the provider's own 30-day trash saves it. Upload-only mode (in the tree,
  not yet released) exists specifically to give an alternative.
- **Folders whose names contain control characters (a TAB, for example) are skipped by rclone
  without an error**, so part of a tree can silently fail to sync.
- **A hung rclone blocks all further syncs** until the app is restarted, because the invocation has
  no timeout and the overlap guard stays held.
- **The OAuth token is stored in plaintext** in the app's own `rclone.conf`, which is rclone's
  standard behaviour. Any process running as that user can read it.
- **No test suite.** Verification is manual against a live Yandex.Disk account. This is the largest
  known gap in the project.
- **A self-built copy still talks to the official endpoints.** The updater points at
  `disksync.stereosam.ru`, so a locally built app can be replaced by the official signed release on
  its next update check. Change `plugins.updater.endpoints` in `tauri.conf.json` if you do not want
  that. Anonymous usage telemetry (no paths, no filenames) goes to the same host and can be turned
  off in the app's settings.
- **Entitlement checks are client-side.** Plan gating lives in this code and can be patched out by
  rebuilding. That is the accepted trade-off of publishing the client; the server side that issues
  signed licenses is not part of this repository.
- **The crate is still named `yadisk_sync_app`.** It predates the product name. Renaming it would
  change the executable name, which the installer hooks and the autostart registry entry of every
  existing installation depend on, so it stays.

## Privacy

The Yandex token is stored locally only, in `%APPDATA%\ru.stereosam.disksync\rclone.conf`. File
transfers go directly between the machine and Yandex.Disk — there is no intermediary server.

## License

MIT. `rclone` is a separate MIT-licensed project and is not vendored here (see
`scripts/fetch-rclone.ps1`). STEREO Sync is not affiliated with Yandex.
