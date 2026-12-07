# Repository Guidelines

Dazzle is a ZPL print server for thermal label printers. It is a Tauri desktop app: a React window, a Rust backend, and a tray icon.

## Project Structure

- **Frontend, `src/`** (React + TypeScript). `App.tsx` is the main layout. Components are in `src/components/` (PascalCase `.tsx`, each with its test beside it), state is in `src/store/index.ts` (Zustand), and types are in `src/types/index.ts`.
- **Styles.** `src/index.css` with Tailwind 4. The theme is the `@theme` block in that file, and `vite.config.ts` loads Tailwind.
- **Backend, `src-tauri/src/`** (Rust, Tauri 2):
  - `main.rs` is the entry point. `lib.rs` sets up the app, the tray icon and the plugins.
  - `commands.rs` holds the Tauri commands: printers and the printer choice, the config, the server's status and restart, launch at login, and the print log.
  - `server.rs` is the HTTP print server (Axum). It also keeps the job list the window shows, and on Windows it follows each job in the print queue until it prints or someone deletes it. A job that gets stuck there shows a desktop notification, then none for the same problem on that printer for 10 minutes or until the printer prints.
  - `ups.rs` answers as the UPS Thermal Printing app's local server on port 4349, so ups.com thermal labels print through Dazzle. `ups_label_window.html` is the page it serves to ups.com's pop-up.
  - `printing.rs` finds printers and sends raw bytes: `lp -o raw` on macOS and Linux, the raw spool API on Windows. On Windows it says what the print queue did with a sent job (`QueuedJob`). It also picks the printer for a job that names none (`choice`): the Group Policy printer, then the user's saved one if it is installed, then one that looks like a ZPL printer, then the system default.
  - `notification_click.rs` makes a click on a notification open the window on Windows, also later from the notification center. Windows calls the COM class it registers.
  - `config.rs` is the saved config. `policy.rs` reads the settings an administrator sets through Group Policy, and `autostart.rs` is "launch at login". Both act on Windows only.
- **Config files.** `src-tauri/tauri.conf.json`, `src-tauri/capabilities/`, `src-tauri/Cargo.toml` and `package.json`.
- **Client library, `packages/client/`.** The release publishes it to npm as `dazzle-zpl`.
- **Build output, `dist/`.** Do not commit artifacts.

## Key Concepts

- **Print server.** An HTTP server on a port the user can change (default 29100) takes ZPL by `POST`. "HTTP API" in `README.md` has the routes.
- **One server per port.** Each user has a config of their own, and every signed-in user shares the PC's loopback ports. So when two users keep the same port, one Dazzle serves and the other stands by. A standby takes the port when the serving one exits.
- **System tray.** The tray icon is always there. Its badge is green when a Dazzle serves this PC and red when none does. A click shows or hides the window, and the menu has Show / Hide and Quit. The printer is chosen in the window.

## Technology Stack

- **Frontend:** React 19, TypeScript, Tailwind CSS, Vite. Icons are Phosphor React.
- **Backend:** Rust, Tauri 2, Tokio, Axum.
- **State:** Zustand.

## Build, Test, and Development Commands

- `npm run tauri dev`: run the full desktop app with hot reload, frontend and backend.
- `npm run dev`: start the Vite dev server for the web UI alone.
- `npm run build`: build the web assets to `dist/`.
- `npm run tauri build`: build the desktop app for this platform.
- `cd src-tauri && cargo build`: build the Rust backend alone. `cargo check` is the fast compile check.
- `npm run check`: lint, format check, typecheck and `cargo check`. The pre-push hook runs it.
- `npm run test:run`: run the frontend tests (Vitest) once.
- `cd src-tauri && cargo test`: run the Rust tests.

You need a current stable Rust toolchain, which is what CI builds with, and a Node.js version that `engines` in `package.json` allows. macOS also needs the Xcode command line tools.

## Development Server

**Do not kill a running `npm run tauri dev`, and do not look for its PID to restart it.**

- A change to a TypeScript or React file reloads at once.
- A change to a Rust file recompiles and restarts the app by itself.
- If you believe a manual restart is needed, ask the developer first.

## Before You Finish

Run the builds, so every error and warning shows before the work is called done:

1. `npm run build`
2. `cd src-tauri && cargo build`, and `cargo test` when you changed Rust.
3. `npm run tauri build`, when the change can affect the bundle.

CI also runs `npm run check` and `npm run test:run`.

## Refactoring

**Be eager to rewrite and refactor. It is encouraged and expected.**

- Slight awkwardness? Consider refactoring.
- Code feels patched together? Rewrite it cleanly.
- Adding a feature requires contortions? Step back and redesign first.
- Delete code aggressively. Less code is better code.

## Coding Style & Naming Conventions

**TypeScript and React**

- Strict mode is on. Keep types precise.
- Use the `@/` path alias, not long relative paths.
- Components are PascalCase (`PrinterSelect.tsx`). Functions and variables are camelCase. Hooks are `useX.ts`.
- Write functional components with hooks. Style with Tailwind utility classes.
- Indent with 2 spaces.

**Rust**

- Follow Rust naming (snake_case).
- A function the window calls is a `#[tauri::command]`.
- Return a `Result` for an error. Use async/await for I/O.

## Commit & Pull Request Guidelines

- Start a commit message with a typed prefix: `feat:`, `fix:`, `refactor:`, `docs:` or `chore:`. A scope is welcome: `fix(ci):`. Name the issue when there is one.
- A pull request has a clear description, its linked issues, and the platforms it was tested on (Windows, macOS, Linux).

## Releasing

- A release starts by hand, from `master`: `gh workflow run release.yml`, or with `-f bump=minor`. The workflow picks the next version from the newest `v1.2.3` tag. Never push a `v*` tag.
- No file holds the app's version. Never add a version line that a pull request has to change.
- Pick the bump by semantic versioning: patch for a fix, minor for a feature, major for a breaking change. "Releasing" in `README.md` says what counts as breaking.
- Before changing a workflow file, read "Releasing" in `README.md` for the rules it must keep.

## Security & Configuration Tips

- Respect Tauri capabilities. Ask only for the permissions you use (`src-tauri/capabilities/`).
- Do not hardcode a user's paths. Use `dirs` in Rust (`dirs::config_dir()`) or `@tauri-apps/api/path` in the window.
- Never commit a secret. Configuration belongs in the environment or the Tauri config.
