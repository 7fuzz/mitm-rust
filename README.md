# MITM

An intercepting HTTP(S) and WebSocket proxy with a native desktop UI, written in Rust with `tokio`, `hyper`/`rustls` and `eframe` (egui). There's no webview, Node.js or npm.

## Download

Release builds are attached to each [GitHub release](../../releases). Each file has a `.sha256` next to it.

| File | Platform |
| --- | --- |
| `mitm-desktop-linux-x64` | Linux x86_64 |
| `mitm-desktop-macos-arm64`, `mitm-desktop-macos-x64` | macOS, Apple silicon and Intel |
| `mitm-desktop-windows-x64.exe` | Windows x86_64 |
| `mitm-mcp-linux-x64`, `mitm-mcp-macos-arm64`, `mitm-mcp-macos-x64` | Agent MCP server (see [Agent access](#agent-access)). Not built for Windows. |

## Run

Requirements: a recent stable Rust toolchain. On Debian/Ubuntu, also:

```bash
sudo apt-get install -y libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libssl-dev
```

```bash
cargo run -p mitm-desktop                   # development
cargo build --release -p mitm-desktop       # ./target/release/mitm-desktop
```

## Install

```bash
cargo install --path crates/mitm-desktop    # puts mitm-desktop in ~/.cargo/bin
```

On Linux, add the launcher entry and icon (the session's `PATH` must include `~/.cargo/bin`):

```bash
install -Dm644 packaging/linux/mitm.desktop ~/.local/share/applications/mitm.desktop
install -Dm644 crates/mitm-desktop/assets/icons/icon.svg ~/.local/share/icons/hicolor/scalable/apps/mitm.svg
install -Dm644 crates/mitm-desktop/assets/icons/icon-512.png ~/.local/share/icons/hicolor/512x512/apps/mitm.png
```

Data lives in your local data directory under `mitm/`. On Linux, `~/.local/share/mitm/` holds `mitm.db` (history, workspaces, rules), `ca/` (the root CA), and `app.ron` (window layout and UI preferences).

Only one instance runs at a time. Launching a second one offers to switch to the running one or take over from it.

## HTTPS: trust the CA

The proxy listens on `127.0.0.1:8080` by default (add or change listeners in **Settings ▸ Proxy**). To read HTTPS traffic, the client has to trust the app's root CA:

1. Open **Settings ▸ Certificate** and use **Save certificate…** (PEM `.crt` or DER `.cer`), **Copy PEM**, or **Open folder**.
2. Trust it on the machine or device that sends the traffic:
   - **Arch / Fedora:** `sudo trust anchor --store mitm-ca.crt`
   - **Debian / Ubuntu:** copy to `/usr/local/share/ca-certificates/mitm-ca.crt`, then `sudo update-ca-certificates`
   - **macOS:** `sudo security add-trusted-cert -d -r trustRoot -k /Library/Keychains/System.keychain mitm-ca.crt`
   - **Windows:** `certutil -addstore -f Root mitm-ca.cer`
   - **Firefox** keeps its own store: Settings ▸ Privacy & Security ▸ Certificates ▸ View Certificates ▸ Import.
   - **Android:** install the `.crt` as a user CA. Apps only trust it if their network security config allows user CAs.
3. Point the client's HTTP and HTTPS proxy at the listener.

**Regenerate CA** in the same section creates a new root; every device then has to trust the new one.

## Modules

Every module is a dock tab. Tabs can be split, moved or floated, and the layout is restored on the next launch. Open one from the tab bar's right-click menu, **Add Panel ▾**, or the command palette (`Ctrl + K`).

| Tab | What it does |
| --- | --- |
| Traffic | Live, virtualized flow table with search, filters and column layout. The Inspector shows headers, params, cookies and bodies (pretty, tree, form, preview, hex, raw), and can pop out into its own window. |
| Intercept | Pause requests or responses by rule, scoped by listener or container. A request can be edited in full (method, URL, headers, body). A response can be edited in status code, headers and body. Forward with edits, forward unmodified, or drop. |
| Rewrite | Rules that modify matching traffic automatically, with a live preview and a hit log. |
| Repeater | Request tabs with `{{var}}` substitution, run history and response view. |
| Collections | Saved requests in folders, per workspace, with pre/post requests and auto-extract rules. |
| Compare | Two captured exchanges side by side (slots A and B), with a diff of headers, params and bodies. Send flows to it from Traffic or Repeater. |
| Fuzzer | Sniper, pitchfork and cluster-bomb attacks over marked `{{variables}}`, with match rules and saved runs. |
| WebSockets | Sessions and frames, with a composer to send text, JSON or binary frames. |
| Webhooks | Local receiver with endpoints, signature verification, and replay to a URL. |
| SSH | Saved servers opened in an in-app terminal with the right key in one click. Servers are credential entries in the `ssh` vault, so keys and passphrases are encrypted with the rest of your credentials; a pasted key is written to a private temp file only while its session runs. Copy with select or `Ctrl + Shift + C`, paste with `Ctrl + Shift + V`. Start it directly with `mitm --open ssh` or `mitm --open ssh:<server>`. |
| Containers | Browser containers (from the Firefork browser fork) with their flows and runs. Clear a container's flows or one run's flows. |
| Environments | Workspaces, environments and variables; import and export. |
| Credentials | Encrypted vaults of entries and fields that requests reference by name. Locks after idle time; entries can be imported from JSON. SSH servers and database connections are stored here too. |
| Settings | Proxy mode and listeners, certificate, appearance, shortcuts, data and a database browser. |
| Utilities ▸ | JSON Diff, JSON Tools, CVSS (3.1 and 4.0), Encoding, Hashing, HMAC signature, TOTP codes and QR, Markdown editor and preview (with Mermaid diagrams), DB Viewer (PostgreSQL, MySQL and MariaDB, optionally over an SSH tunnel; connections are credential entries in the `databases` vault, so passwords are encrypted with the rest of your credentials). |

## Agent access

An AI agent can run commands in an SSH tab you opened, through `mitm-mcp`, a stdio MCP server. It exposes three tools: `ssh_tabs`, `ssh_run` and `ssh_history`. It keeps no state and no secrets; every call goes to the running app over a local control socket, and the app decides what is allowed.

Access is granted per tab, in the app only:

1. Open an SSH tab and enable agent access on it. Pick how long the grant lasts (30 minutes, 2 hours, or until the tab closes).
2. Give the agent the passphrase shown. By default it changes after every command; a grant can instead keep one fixed passphrase.
3. Choose the mode: **read-only** (a fixed list of read commands, the default), **ask** (each command waits for your approval in the app) or **full**.

Five wrong passphrases revoke the grant. Every call is recorded in the tab's journal with the agent's name, never the passphrase. Run history in the app splits into You and Agent.

Register the server with your MCP client. For Claude Code:

```bash
claude mcp add mitm -- /path/to/mitm-mcp
```

The socket is `$XDG_RUNTIME_DIR/mitm/control.sock` (or `~/.local/share/mitm/control.sock`), private to your user. It is Unix only, so agent access is not available on Windows. The methods are documented in [docs/CONTROL_API.md](docs/CONTROL_API.md).

Keyboard shortcuts are listed in [docs/SHORTCUTS.md](docs/SHORTCUTS.md) and under **Settings ▸ Shortcuts**.

## Differences from the Tauri app (0.2.1)

These differences are intentional:

- **No webview.** Images preview inline. HTML, audio, video and PDF bodies show as source and open in an external app or save to a file.
- **Shortcuts use modifiers.** The `Ctrl + /` prefix keys and single-letter keys are gone, because they fire while typing. Tabs switch with `Alt + 1…9` and `Ctrl + Tab`, quick variables open on `Ctrl + E`, and Intercept uses `Ctrl + Enter` / `Ctrl + Backspace`. Shortcuts aren't customizable.
- **Docked tabs instead of pages and drawers.** Utilities are separate tabs, and rule editors sit in splits instead of modals.
- **One status flash instead of toast stacks.**
- **Repeater keeps its own environment**, separate from the workspace environments.
- **Bcrypt always uses a random salt.**
- **Unsaved fuzz runs are discarded on restart.** The fuzzer's setup is kept.

## Workspace layout

```text
crates/
├── dbviewer-core/      # Database sessions, SSH tunnels, profiles (used by Utilities ▸ DB Viewer)
├── mitm-core/          # Headless engine: no UI code
│   ├── lib.rs          # MitmCore, the API the app calls
│   ├── state.rs        # Shared runtime state and types
│   ├── events.rs       # CoreEvent bus the UI subscribes to
│   ├── instance.rs     # Single-instance guard
│   ├── proxy/          # hyper + rustls proxy, TLS interception, intercept and rewrite
│   ├── ca/             # Root CA and per-host certificates (rcgen)
│   ├── db/             # SQLite (WAL) storage and migrations
│   ├── http/           # Request bodies, cURL parsing, pre/post request steps
│   ├── agent_control/  # Per-tab agent grants, modes, read-only checker, journal; control-socket agent methods
│   ├── repeater/  collections/  workspace/  fuzzer/  ws/  webhook/
│   └── utils/          # Encoding, hashing, JSON and CVSS helpers
├── mitm-desktop/       # eframe app
│   ├── main.rs
│   ├── app/            # MitmApp: commands, state, prefs, background jobs
│   ├── shell/          # Window lifecycle: startup, instance conflict, DB recovery
│   ├── ui/             # App-wide chrome: dock, top bar, palette, shortcuts, theme
│   ├── features/       # One module per tab: state, view, prefs (Utilities ▸ tools in utilities/)
│   ├── widgets/        # Shared widgets (code view, diff, message pane, splits, …)
│   └── util/           # File dialogs, copy-as formats
├── mitm-mcp/           # stdio MCP server: ssh_tabs, ssh_run, ssh_history over the control socket
└── mitm-terminal/      # PTY session, VT emulator and egui terminal renderer (used by the SSH tab)
```

More docs: [docs/WORKSPACE_FILE.md](docs/WORKSPACE_FILE.md) (the import/export format), [docs/API.md](docs/API.md) (the `MitmCore` API), [docs/CONTROL_API.md](docs/CONTROL_API.md) (the control socket), [docs/DATABASE_SCHEMA.md](docs/DATABASE_SCHEMA.md), [docs/SHORTCUTS.md](docs/SHORTCUTS.md).
