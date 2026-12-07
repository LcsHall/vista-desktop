# Vista Platform — desktop app

Tauri 2 shell that hosts the live Vista Platform
(`https://platform.vistainterface.com`) inside a borderless native
window with a custom title bar and tabs, auto-updates, and a path to
the Microsoft Store.

## Architecture

One borderless window: a title-bar webview on top and one content
webview per open TAB below it. Only the active tab is shown; the others
stay loaded, so switching is instant. (Full detail in the header of
`src-tauri/src/lib.rs`.)

```
┌─────────────────────────────────────────────┐
│ ⛵ │ Platform │ POS ✕ │ Messaging ✕ │ – ☐ ✕ │  ← title bar + tabs (this repo)
├─────────────────────────────────────────────┤
│                                             │
│   https://platform.vistainterface.com       │  ← active tab's content webview
│   (the live production app, on AWS)         │
│                                             │
└─────────────────────────────────────────────┘
```

- **Title bar** — HTML/CSS/JS in `/src`, served locally from the
  Tauri bundle. Drag region + Vista mark + window controls (min /
  max / close). Lives in this repo so the shell stays self-contained.

- **Content** — points at production. The first tab ("Platform")
  loads `platform.vistainterface.com` — deliberately NOT
  `app.vistainterface.com`: sign-in happens on Interface, and only the
  Platform-first redirect sets the cookie that hands the session back
  to Platform afterwards (see the `PRODUCTION_URL` comment in
  `lib.rs`). Opening POS / Messaging / any `/manage/*` page from the
  web app spawns a new tab; genuinely external links open in the
  system browser. The Platform tab can't be closed, so it only ever
  shows Platform (0.3.9, `platform_nav.rs`): a same-window link to
  any other site opens in the system browser instead; the Interface
  sign-in round trip, Connect sign-in and the Stripe / Instagram
  connect flows still run in place. Every production deploy of vista-platform (AWS)
  updates the content for every installed desktop user, instantly.
  The only time we ship a new desktop binary is when something
  native changes (title bar, tabs, menus, tray, updater wiring, etc.).

This split is the whole point: **content updates without app
rebuilds**, **native chrome without coupling to web code**.

## What you need to install once (Windows)

1. **Rust** — `rustup-init.exe` from https://rustup.rs/. Tauri builds
   the native shell in Rust. Stable channel is fine. ~10 min install,
   ~1.5 GB on disk.
2. **WebView2 runtime** — already present on Windows 10 1809+ and all
   Windows 11. The Tauri installer falls back to bootstrapping it on
   older systems.
3. **Visual Studio Build Tools** with the **"Desktop development with
   C++"** workload — Tauri's Windows linker needs `link.exe`. Installer
   at https://visualstudio.microsoft.com/visual-cpp-build-tools/.
4. **Node.js 20+** — you already have this for vista-platform.

For Mac builds: Xcode (full IDE, not just CLI tools) once you want to
target macOS.

## Run it locally

```bash
npm install
npm run tauri dev
```

First launch downloads + compiles ~300 crates — budget ~5–10 min on
the first run, ~30 sec on subsequent runs (Cargo caches everything).

The window opens, loads the title bar, then loads
`platform.vistainterface.com` (which bounces to the Interface sign-in
the first time). Sign in normally; auth + cookies persist in WebView2's
cookie store between launches and are shared by every tab.

## Generate app icons

Drop a 1024×1024 PNG of the Vista mark somewhere, then:

```bash
npm run tauri icon path/to/vista-source.png
```

This generates the full set under `src-tauri/icons/`. See
`src-tauri/icons/README.md` for source-image requirements.

## Auto-updater setup (one-time)

The updater plugin pings a `latest.json` manifest on launch + downloads
any newer signed build. Signing prevents an attacker who compromises
your CDN from pushing a malicious "update."

**1. Generate the signing keypair:**

```bash
npm run tauri signer generate -- -w ~/.tauri/vista-platform.key
```

> **The live key (checked 2026-09-28):** `vista-platform.key` (minisign key ID `B6A6FDED515C1A2B`) — its `.pub` is exactly the `plugins.updater.pubkey` in `src-tauri/tauri.conf.json`. Backed up in Bitwarden. The older `vista.key` was retired 2026-07-17; a release signed with any other key is refused by every installed app. Don't generate a new key unless you mean to strand every install.

This emits two files:
- `~/.tauri/vista-platform.key` — **private key**. Keeps releases signable.
  **NEVER commit this.** It belongs in the GitHub Actions secret
  `TAURI_SIGNING_PRIVATE_KEY` and on your offline backup.
- `~/.tauri/vista-platform.key.pub` — **public key**. Goes into
  `src-tauri/tauri.conf.json` under `plugins.updater.pubkey`. Safe
  to commit; the app uses it to verify update signatures.

**2. Set GitHub secrets:**

In repo settings → Secrets and variables → Actions, add:
- `TAURI_SIGNING_PRIVATE_KEY` — the contents of `~/.tauri/vista-platform.key`
- `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` — the password you set when
  generating the key (empty if you skipped it)

**3. Paste the pubkey into tauri.conf.json:**

Replace `REPLACE_WITH_PUBLIC_KEY_FROM_TAURI_SIGNER_GENERATE` in
`plugins.updater.pubkey` with the contents of `~/.tauri/vista-platform.key.pub`
(one line).

## Cut a release

Bump the version in **four** places, keeping them identical:
`package.json`, `src-tauri/tauri.conf.json`, `src-tauri/Cargo.toml`, and
the `vista-platform` entry in `src-tauri/Cargo.lock` (committed since
2026-09-28; the test build runs `--locked`, which fails on a stale one, and
a `cargo check` in `src-tauri` updates that entry for you).
`scripts/check-versions.mjs` compares all four, and `release.yml` runs it
before the slow Rust build.

```bash
node scripts/check-versions.mjs v0.2.0   # verify locally first
git add -A && git commit -m "Release v0.2.0"
git tag v0.2.0
git push origin master
git push origin v0.2.0
```

The `release.yml` workflow runs on tag push. ~10 min later you'll have
a draft GitHub Release with:
- Windows: `Vista Platform_0.2.0_x64_en-US.msi` + `Vista Platform_0.2.0_x64-setup.exe`
- `latest.json` — the updater manifest

Mac builds are commented out in `release.yml` until Apple signing and
notarization are set up; without a cert the build fails every release.
Re-enabling them is an owner decision (it adds macOS runner minutes to
every release as well as the Apple Developer signing setup).

Edit the draft, add release notes, publish. Every installed user gets
an auto-update prompt on next launch.

## Microsoft Store submission (when ready)

1. **Microsoft Partner Center account** — $19 one-time for individual,
   $99 one-time for company. https://partner.microsoft.com/dashboard
2. **Reserve the app name** — "Vista Platform" or similar
3. **Build the MSIX** — Tauri's `msi` target produces an MSI, but the
   Store wants MSIX. Convert with the **MSIX Packaging Tool** (free
   from Microsoft) or rebuild with `tauri build --bundles msix` once
   we add that target.
4. **Microsoft signs the package for you** when you upload through
   Partner Center — no EV cert needed.
5. **Submit** — fill in the listing (description, screenshots, age
   rating, price = free or paid), upload the MSIX, wait ~7 days for
   review.
6. **Updates** — every new MSIX you upload triggers a Store-managed
   update for all installed users. The built-in Tauri updater becomes
   redundant for Store users (still useful for sideloaded installs).

The $300 EV cert this whole architecture lets you skip is only needed
if you distribute the `.exe` directly from your own website without
going through the Store.

## Project layout

```
.
├── src/                              # Title-bar frontend (HTML/CSS/TS)
│   ├── index.html                    # Title bar markup + drag region
│   ├── styles.css                    # Chrome styling — champagne ground,
│   │                                   matches the iPad app palette
│   └── main.ts                       # Wires the min/max/close buttons
│                                       to Rust IPC commands
├── src-tauri/
│   ├── src/
│   │   ├── main.rs                   # Entry point — calls lib.rs::run()
│   │   ├── lib.rs                    # ★ The whole shell:
│   │   │                               #   - borderless window
│   │   │                               #   - two child webviews (title
│   │   │                               #     bar + content)
│   │   │                               #   - resize handler
│   │   │                               #   - window-control IPC commands
│   │   ├── phone_recovery.rs         # Phone-tab self-recovery (0.3.3+):
│   │   │                               #   WebView2 load events, the
│   │   │                               #   watchdog, rebuilds, the safe
│   │   │                               #   restart, phone-tab.log
│   │   └── phone_recovery/logic.rs   # Its pure rules + unit tests
│   ├── tests/phone_recovery_logic.rs # Runs those tests (no Tauri linked)
│   ├── capabilities/default.json     # Tauri 2 IPC permissions whitelist
│   ├── icons/                        # Generated by `npm run tauri icon`
│   ├── tauri.conf.json               # App metadata, window config,
│   │                                   updater endpoint, bundle targets
│   ├── Cargo.toml                    # Rust dependencies
│   └── build.rs                      # Tauri build-time codegen
├── .github/workflows/release.yml     # Tag-driven build → draft release
│                                       (Windows; macOS disabled)
├── package.json                      # Tauri CLI + JS API deps
├── tsconfig.json                     # For the title-bar TS file
└── README.md                         # You are here
```

## Phone-tab self-recovery (0.3.3; payment-screen guard 0.3.4)

All of the Phone tab's own repair logic is JavaScript in the voice page, so a
load that fails (a load balancer 502 page, a load cut off inside the app,
Chromium's error page, a blank tab) used to leave the tab dead until the app
was restarted. `src-tauri/src/phone_recovery.rs` is the shell's safety net:

- It reads every Phone web view's own load events (status code, error,
  error page, renderer exit) and asks the tab every minute, with a tiny
  read-only script, whether a VISTA page is actually running in it. A VISTA
  page that answers is never touched, whatever its path. One that stops
  answering is rebuilt after 2 minutes only with no call flagged, and only
  if its softphone never came up.
- A tab confirmed dead is rebuilt for its owner from
  `/manage/<company>/voice` (pinned, same place), backing off 10 s, 30 s,
  60 s, 2 min, then every 5 min. Never while a call may be live in it (a
  call flag on a page with no app in it counts as stale after 3 minutes, or
  15 for a navigation that never commits).
- Only the first softphone of an app run comes up, so after a dead tab the
  app restarts itself (the 0.3.1 restart path), but only when it is safe: no
  call, nobody at the computer for 10 minutes, and, when the failure points
  at the server or the network, only after a page has answered again; at
  most once per 30 minutes and 3 times in 6 hours (`phone-restarts.json`). A
  softphone that reports ready cancels it, and so do sign-out and quitting.
- 0.3.4: while any VISTA tab or window is on the POS
  (`/manage/<company>/pos`) or an appointment checkout
  (`/manage/<company>/checkout/<appointment>`), the two screens that can start
  a card-reader charge, the restart needs an hour without keyboard or mouse
  input instead of 10 minutes (log: `restart held reason=payment-page`). A
  charge still waiting on the reader is recorded only by that page, so
  closing it mid-charge would leave a charged card on an unpaid sale. It
  only ever postpones a restart.
- No UI. The log, with path templates only (no addresses, ids or names), is
  `%LOCALAPPDATA%\com.vistainterface.platform\phone-tab.log`.

The rules are unit-tested (`cargo test --test phone_recovery_logic` in
`src-tauri`); the CI test build runs them before the release build.

## Updates never close VISTA during a call (0.3.4)

Install on the "Update available" box used to close VISTA at once (on
Windows the updater starts the installer and ends the app), cutting off a live
call. Since 0.3.4 Install downloads the update first (VISTA keeps working).
If no call is live or ringing when the download finishes, it hands over to
the installer at once, as the person asked. If one is, the install no longer
happens the moment the call ends (that could close a POS or checkout screen
still waiting on the card reader, leaving a charged card on an unpaid sale,
and would drop whatever was typed during the call). It waits instead for the
automatic restart's own safety test: no call and no ring, nobody at the
computer for 10 minutes (an hour while any VISTA tab or window is on the POS
or an appointment checkout), Windows not shutting down. Then it hands the
Phone tab to the copy the installer starts (the restart's hand-off file,
honoured for two minutes), so the Phone tab reopens even behind the idle
lock. Only the per-user install (the `setup.exe`, NSIS `currentUser`) waits
like that, because it never asks Windows for admin rights; a copy installed
from the `.msi` (per-machine, a UAC prompt nobody would answer) drops the
update instead. Quitting meanwhile drops it too; the box comes back at the
next launch. The box itself (wording, buttons) is unchanged. The install that
runs is always the installed version's own code, so the update TO 0.3.4 still
closes at once; updates after it are the first ones that wait. Log lines:
`update install now waited=0s` (no call),
`update install dropped reason=call installer=<msi|other|unknown>`,
`update install waiting reason=call`,
`update install held reason=<call|active|payment-page|idle-unknown|shutdown> idle=<s>s`
(at most once per reason per 10 minutes),
`update install now waited=<s>s idle=<s>s handoff=<0|1>`,
`update install dropped reason=quit`, `update install failed`.

## Things to think about before the Store submission

- **Branding**: confirm the Vista mark works at 16×16 (title bar
  logo) and 256×256 (taskbar / dock). The current placeholder is a
  blue rounded square with a "V" — replace before shipping.
- **Custom URL scheme** — register `vista://` so password-reset emails
  open in the desktop app instead of the system browser. Tauri has a
  deep-link plugin (`tauri-plugin-deep-link`) for this.
- **Crash + usage telemetry** — Sentry has an official Tauri SDK.
  Worth wiring before public launch so you see real-world crashes
  with stack traces.
- **System tray** — useful for "minimize to tray + still notify on
  new messages." Tauri supports it via the `tray-icon` feature
  (already enabled in `Cargo.toml`). The Rust code is ~30 lines.
- **Offline behavior** — when the user has no network, WebView2 shows
  its default "no internet" page. A nicer experience: detect via
  the content webview's `error` event and show a branded "we're
  offline" overlay from the title-bar layer. ~half-day add-on.
- **Auto-launch on system startup** — `tauri-plugin-autostart`. Some
  medspas may want this for the kiosk/front-desk machine.

## Versioning

Four version strings need to stay in lockstep (same list as "Cut a
release" above):
- `package.json` → `"version"`
- `src-tauri/tauri.conf.json` → `"version"`
- `src-tauri/Cargo.toml` → `version`
- `src-tauri/Cargo.lock` → the `vista-platform` package's `version`

`scripts/check-versions.mjs` compares all four against the tag, and
`release.yml` runs it before the Rust build — a mismatch FAILS the
release rather than producing confusingly-named artifacts. The bundle
name and the GitHub Release tag come from `tauri.conf.json`.
