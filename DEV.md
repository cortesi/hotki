# Developer Notes

## Contributor Docs

- [Testing Principles](docs/testing-principles.md) – relay/HUD guidance, budgets, skip semantics,
  and message format rules.

## Validation

- Run `cargo xtask luau` to validate the Luau corpus: API declarations, embedded default and
  example styles, top-level examples, nested `config.luau` graphs, documentation fences in
  `README.md` and `CONFIG.md`. Alternatively run:
  `cargo run --locked -p config --bin hotki-check-luau -- .`.
- Run `cargo xtask edev` after changing `.edev.toml` or the app's package, binary, feature, flags,
  or fixture config.
- Run `ncode test` (or `cargo test --locked --all`) for the workspace Rust test suite.
- Run `cargo clippy --locked --workspace --all-targets --all-features -- -D warnings` for
  comprehensive linting across all feature configurations.
- Format code with `cargo +nightly fmt --all` (or via `ncode tidy`).
- For UI‑path changes, run: `cargo run --locked --bin smoketest -- all`.

## Eguidev Automation

Hotki can be launched with an embedded eguidev MCP runtime for interactive and
scripted egui inspection. Install `edev` from crates.io, then use the repo-local
`.edev.toml`:

```bash
edev fixtures
edev fixture hotki.basic.default
edev smoke
edev mcp
```

The eguidev launch command builds `hotki-app` with `--features devtools` and runs
the checked-in `examples/eguidev-demo.luau` config with `--disable-event-tap`.
Style is loaded from an optional `style.luau` sibling of the active config; keep eguidev fixtures
aligned with that split when adding style-sensitive checks.
Use eguidev input for egui-native windows such as the main window, logs, and Permissions. HUD,
selector, and notifications are server-driven surfaces; drive those through
fixtures/server actions and inspect the rendered widgets. Synthetic input
(clicks, key presses, etc.) reaches immediate viewports automatically through
eguidev's egui plugin; no app-side wiring is required.

The main window has state-specific fixtures for ready-empty, populated, permission-required,
invalid-config, Secure Input blocked, and Secure Input recovered layouts. `hotki.logs` opens the
dedicated diagnostic window and exposes the instrumented `Copy Diagnostics` action.
Use `edev fixtures` for the complete inventory generated from the app's live fixture catalog.

`hotki.state` and `Copy Diagnostics` render the same privacy-bounded snapshot. Secure Input is
sampled once by the server heartbeat; UI tests should use `hotki.main.secure_input_blocked` and
`hotki.main.secure_input_recovered` rather than attempting to enable the live macOS facility. The
reported owner is best effort and must never become part of the blocking decision. Diagnostic
changes must retain the exclusions for typed or raw key data, binding identifiers, configuration
source and paths, and notification text.

Treat `edev smoke` as a local macOS automation suite for now. Do not add it to
CI until a macOS runner has `edev` and the required windowing permissions
configured explicitly.

## Screenshot Gallery

`edev gallery` captures the pages of `smoketest/eguidev/gallery/` and publishes a viewer at
`gallery/index.html`. Each page is a fixture and the window that shows it: the HUD, the selector,
one notification of each kind, the main window states, the logs, and Permissions. A second run
marks each page as new, changed, or unchanged, so a reviewer can see what a UI change altered.

```bash
edev gallery           # capture, publish, and export the README screenshots
edev gallery --check   # run each page with its assertions, and capture nothing
edev gallery --open    # open the viewer when the run ends
```

The run also writes the README screenshots in `assets/screenshots/`, as the `[[gallery.export]]`
entries of `.edev.toml` set. They are transparent PNGs at the window's own size, so capture them
on a Retina display to keep their 2x size. The README pages use fixtures with the embedded default
style: `hotki.hud.default`, `hotki.selector.matches`, and `hotki.notifications.single` with its
`kind` param.

Git tracks `gallery/gallery.json` and `gallery/index.html`, but not the JPEG images. `edev smoke`
runs the gallery pages too, as checks. A page must show the same image on each run, or each run
marks it as changed: give it a fixture that fixes its state, and keep clocks and animations out of
the capture. For example, the populated and invalid-config fixtures show one fixed activity time.
