# Dazzle

> _A group of zebras is called a "dazzle"_

A lightweight, open-source Tauri desktop app for printing ZPL directly to thermal label printers. Cross-platform (Mac, Windows, Linux) and free alternative to QZ Tray.

![Dazzle screenshot](screenshots/image.png)

## Features

- Printer discovery and selection
- Raw ZPL printing to thermal/label printers
- HTTP server for receiving print jobs from web apps
- System tray with status indicator
- Auto-start on login (optional)
- Print queue/history view
- On Windows, a desktop notification when a label gets stuck in the print queue
- Configurable port (default: 29100)
- Prints thermal labels from ups.com with no UPS app installed

## Install

Download the latest release for your platform from [GitHub Releases](https://github.com/StirlingMarketingGroup/dazzle/releases).

- **macOS**: `.dmg`
- **Windows**: `.msi`

Dazzle runs in the system tray. Enable "Launch at login" in the app to start it automatically.

On a Windows PC that several people sign in to, follow [Set up Dazzle on a shared Windows PC](docs/windows-shared-pc.md). It has copy-paste PowerShell that installs Dazzle, keeps it updated and starts it for every user, on one PC or through Group Policy.

## Supported Printers

- Zebra printers (ZPL native)
- Bixolon SRP-770III (ZPL emulation)
- Any thermal printer with ZPL support

## Client Library

Install the TypeScript client for easy integration:

```bash
npm install dazzle-zpl
```

```typescript
import { Dazzle } from 'dazzle-zpl';

const dazzle = new Dazzle();

// CORS-safe status check (no console errors when server is down)
if (await dazzle.isRunning()) {
  // Print a ZPL string
  await dazzle.print('^XA^FO50,50^A0N,50,50^FDHello World^FS^XZ');

  // Print from a URL (fetches as binary, base64-encodes automatically)
  await dazzle.printURL('https://cdn.example.com/label.zpl');

  // Print multiple labels in order
  await dazzle.printURLs([label1Url, label2Url, label3Url]);

  // Print raw bytes (Uint8Array or ArrayBuffer)
  await dazzle.print(uint8Array);

  // Print to a specific printer
  await dazzle.printURL(labelUrl, { printer: 'Zebra_ZD420' });

  // List available printers
  const printers = await dazzle.printers();
}
```

All `print` methods automatically base64-encode data for binary-safe transmission — no manual encoding needed.

## HTTP API

The server listens on `http://localhost:29100` by default (configurable in the app).

### `POST /print`

Send ZPL to a printer.

#### Binary-safe printing with base64 (recommended)

**If your ZPL contains binary image data** (e.g. `^GF` graphic fields, shipping label logos), you **must** use base64 encoding. Sending raw binary through `fetch()` will corrupt image data because the browser encodes the body as UTF-8.

```js
// Fetch ZPL as binary to preserve image data
const response = await fetch('https://example.com/label.zpl');
const buffer = await response.arrayBuffer();

// Base64 encode the raw bytes
const bytes = new Uint8Array(buffer);
const CHUNK_SIZE = 0x8000;
const chunks = [];
for (let i = 0; i < bytes.length; i += CHUNK_SIZE) {
  chunks.push(String.fromCharCode(...bytes.subarray(i, i + CHUNK_SIZE)));
}

// Send to Dazzle with base64 encoding
await fetch('http://localhost:29100/print?encoding=base64', {
  method: 'POST',
  body: btoa(chunks.join('')),
});
```

Or just use the client library which handles all of this:

```js
await dazzle.printURL('https://example.com/label.zpl');
```

#### Plain text ZPL (ASCII only)

If your ZPL is pure ASCII (no binary graphics), you can send it directly:

```js
await fetch('http://localhost:29100/print', {
  method: 'POST',
  body: '^XA^FO50,50^A0N,50,50^FDHello World^FS^XZ',
});
```

#### Query parameters

| Parameter  | Description                                                                                                                                                                                                                                                      |
| ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `encoding` | Set to `base64` to have the server decode the body before printing. **Required for ZPL with binary image data.**                                                                                                                                                 |
| `printer`  | Print to this printer by name (e.g. `?printer=ZebraRaw`). Without it, the job goes to the printer an administrator set for the PC, then the printer chosen in the app, then the label printer Dazzle finds by itself, or the default printer when it finds none. |

#### Responses

- `200` — `{ "job_id": "..." }` — the system's print queue took the job
- `400` — empty body, invalid base64, or no printer found
- `413` — body too large (max 10 MB)
- `500` — print command failed

A `200` does not mean the label came out. On Windows, Dazzle follows the job in the print queue, and its window shows what happened: printed, stuck with the reason Windows gives (such as "Printer offline"), or cancelled. A stuck job also shows a desktop notification. After one, Dazzle stays silent about the same problem on that printer for 10 minutes, so 50 labels sent to a paused printer show one. A label that prints ends the wait: the printer's next problem shows at once. A click on the notification opens Dazzle's window, also later from the Windows notification center. On macOS and Linux, Dazzle does not follow a job after `lp` takes it.

### `GET /status`

Check if the server is running. Use this to detect if Dazzle is installed.

```js
async function isDazzleRunning() {
  try {
    const res = await fetch('http://localhost:29100/status');
    return res.ok;
    // { "status": "running", "version": "0.1.2" }
  } catch {
    return false; // Dazzle is not running
  }
}
```

### `GET /printers`

List available printers.

```js
const res = await fetch('http://localhost:29100/printers');
const printers = await res.json();
// [{ "name": "ZebraRaw", "is_default": true }, ...]
```

## UPS thermal labels from ups.com

ups.com prints a thermal label through UPS's own helper, the UPS Thermal Printing app. That app runs a small server on `127.0.0.1:4349`. Dazzle answers on that port the way version 3.0.0 of the app does, so a computer that runs Dazzle prints ups.com thermal labels with no UPS app installed.

- **Printer.** The label goes to the printer Dazzle uses for a job that names none. Dazzle asks ups.com for a ZPL label.
- **Pop-ups.** ups.com opens a small window on `127.0.0.1:4349` to hand the label over. Allow pop-ups from ups.com. The window closes by itself when the print queue has taken the label.
- **The UPS app.** On a computer that also has the UPS Thermal Printing app, whichever of the two starts first holds port 4349 and prints the ups.com labels. When the UPS app holds it, Dazzle's window says that the port is taken, and Dazzle's own API is not affected.
- **Who can print this way.** The window takes a label only from a page on ups.com, over https. Dazzle refuses a request to port 4349 from any other website.

Dazzle is not affiliated with UPS.

## Tech Stack

- **Tauri 2.0** — Rust backend, tiny binary (~5 MB)
- **React 19** — UI
- **Axum** — HTTP server for print jobs
- **Platform printing:**
  - Mac/Linux: `lp -d <printer> -o raw`
  - Windows: Win32 raw spool API

## Development

### Dependency updates

Dependabot groups routine minor and patch updates separately from major upgrades.
TypeScript 6.1+ and ESLint 10+ are excluded while the current lint plugins do not
support them. Revisit the explicit version exclusions in `.github/dependabot.yml`
when typescript-eslint and eslint-plugin-react add support.

The Tauri CLI builds only when `@tauri-apps/api` and the `tauri` crate are on the same
major and minor version. The same holds for each plugin's npm package and its crate.
Patch versions can differ. So Dependabot puts the Tauri updates of both sides in one
weekly `tauri` pull request.

That pull request cannot move the `tauri` crate to a new minor
([#131](https://github.com/StirlingMarketingGroup/dazzle/issues/131)). Dependabot
updates one crate at a time. `tauri` and `tauri-build` each pin the crates under them,
such as `tauri-utils`, to one minor, so neither moves to a new minor alone. The pull
request then holds the npm side alone. Its dry-run build fails with "Found version
mismatched Tauri packages" and names the pair that differs. To finish it, on that pull
request's branch:

1. Set `tauri` in `src-tauri/Cargo.toml` to the minor that `@tauri-apps/api` is now on,
   such as `2.14.0`.
2. Run `cargo check` in `src-tauri`. Cargo moves `tauri-build` and the rest of the
   crate family in `Cargo.lock`.
3. Commit both files and push.

A Tauri major upgrade needs a migration, so the group leaves it out.

The `windows` and `windows-core` crates build only when both are on the same `0.x`
version. Patch versions can differ. So Dependabot puts both in one `windows` pull
request. When the new version changes an API the app uses, that pull request's Windows
dry-run builds fail and name the lines to change. Fix them on its branch.

Other npm and Cargo packages keep their own weekly groups.

### Prerequisites

- [Node.js](https://nodejs.org/) 22.22.2+, 24.15.0+, or 26+
- [Rust](https://www.rust-lang.org/tools/install), current stable
- Platform-specific Tauri dependencies ([see docs](https://v2.tauri.app/start/prerequisites/))

### Setup

```bash
npm install
npm run tauri dev
```

### Build

```bash
npm run tauri build
```

### Releasing

A release starts by hand, from `master`:

```bash
gh workflow run release.yml
gh workflow run release.yml -f bump=minor
```

The first form releases the next patch version. `.github/workflows/release.yml` picks
the next version from the newest `v1.2.3` tag. No file holds the app's version. A build
outside a release, such as `npm run tauri build`, has the version in
`src-tauri/Cargo.toml`, which stays at 0.1.0.

Whoever starts the release picks the bump by [Semantic Versioning](https://semver.org).
The bump covers every change merged since the last release:

- **Patch**, such as 1.0.1: a fix.
- **Minor**, such as 1.1.0: a new feature that breaks nothing.
- **Major**, such as 2.0.0: a change that breaks something a client or an administrator
  relies on. That is the HTTP API, the `dazzle-zpl` client, or a Group Policy value.

The workflow checks the Apple settings before it creates a release and tag on the
commit the run started from. It builds the installers and publishes the `dazzle-zpl`
client to npm with that same version.

#### Mac signing and verification

Keep all six secrets in the `release` environment on `master`. Use Dazzle’s own
Developer ID Application certificate (`APPLE_CERTIFICATE`), its export password
(`APPLE_CERTIFICATE_PASSWORD`) and its full signing name (`APPLE_SIGNING_IDENTITY`).
Apple notarization uses `APPLE_ID`, the app-specific `APPLE_PASSWORD` and `APPLE_TEAM_ID`.

Check the names without printing values. Only the first command should list any
`APPLE_*` names. A shared secret can take the place of a missing environment secret.

```bash
gh secret list --env release
gh secret list
gh api repos/{owner}/{repo}/actions/organization-secrets --jq '.secrets[].name'
```

Each Mac build checks the app’s Developer ID signature and team, then sends the
disk image to Apple. It uploads both downloads only after Apple accepts the image
and the job validates the tickets attached to the image and the app for the archive.
Use `xcrun stapler validate` on the downloaded DMG and on the app extracted from
the archive. Mount the DMG and check its app with `spctl -a -vv`.

If the settings check fails, fix the secrets and start the workflow again. If a build
fails after the tag exists, rerun the failed jobs. Starting another run on the same
commit reuses the tag. If the fix needs a code change, merge it and start a new release.
The workflow picks the next version. Do not push a `v*` tag or create a release by hand.

Rules a workflow change must keep
([#121](https://github.com/StirlingMarketingGroup/dazzle/issues/121)):

- **Nothing pushes to `master` without a pull request.** The `master` ruleset lets no
  app past it, so no workflow holds a key that could.
- **A secret belongs to the `release` environment, which only `master` can use.** A
  branch brings its own workflow files, so any pushed branch can read a secret of the
  repo or the org.
- **A workflow's token is read-only unless a job asks for more.**
- **Every job runs on a GitHub-hosted runner.** The org's own runner boxes take no job
  from a public repo. They also run the pull request code of the org's other repos, so
  no job that writes a release belongs on them.
- **A job that names the `release` environment, or whose token can write, names a
  third-party action by commit, never by tag.** A tag can move, and the action runs with
  the job's secrets and token. GitHub's own `actions/*` keep their tags.
- **The release restores no cache.** Any run on `master` can write the caches `master`
  restores, so the release job says `cache-mode: write-only`.

## Related

- [Marlin](https://github.com/StirlingMarketingGroup/marlin) — Our Tauri file browser (same pattern)
- [go-zpl](https://github.com/StirlingMarketingGroup/go-zpl) — Our ZPL library

## License

MIT
