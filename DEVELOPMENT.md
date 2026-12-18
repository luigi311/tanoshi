# Development

Tanoshi is a Rust workspace. The pieces that matter for day-to-day work are:

| Crate | What it is |
| ----- | ---------- |
| `crates/tanoshi` | The server: GraphQL API, image proxy, workers, and the embedded web frontend. |
| `crates/tanoshi-web` | The web frontend, a [Dioxus](https://dioxuslabs.com) 0.8 app compiled to WebAssembly. |
| `crates/tanoshi-tauri` | The desktop app: a [Tauri](https://tauri.app) window around the frontend, with the server embedded. |

## Tools

The easiest setup is the devcontainer (`.devcontainer/devcontainer.json`), which
uses the `ghcr.io/luigi311/tanoshi-builder` image that CI uses. It has the Rust
toolchain, the `wasm32-unknown-unknown` target and the Dioxus CLI (`dx`).

To work outside it you need:

- The Rust toolchain pinned in `rust-toolchain.toml`, with the
  `wasm32-unknown-unknown` target. rustup installs both automatically.
- The Dioxus CLI at exactly the version of the `dioxus` crate in
  `crates/tanoshi-web/Cargo.toml` (currently `0.8.0-alpha.4`):

  ```sh
  cargo binstall dioxus-cli@0.8.0-alpha.4
  # or: cargo install dioxus-cli --version 0.8.0-alpha.4 --locked
  ```

- For the server and desktop app, the system libraries listed in
  `UBUNTU_DEPS` in `.github/workflows/ci.yml` (on Ubuntu/Debian), and for the
  desktop app the Tauri CLI: `cargo binstall tauri-cli@2`.

`tanoshi-web` is not a default workspace member, so a plain `cargo build` or
`cargo test` at the root skips it. Check it with:

```sh
cargo check -p tanoshi-web --target wasm32-unknown-unknown
```

## Server tests

```sh
cargo nextest run
```

This needs [cargo-nextest](https://nexte.st): `cargo binstall cargo-nextest`.
`cargo test` runs the same tests, but one file after another, which takes longer.

## How the frontend finds the server

`dx serve` only builds and serves the frontend (wasm, HTML, CSS and static
files). It never starts a tanoshi server. Where the frontend sends its
`/graphql`, `/ws` and `/image` requests depends on how it is running:

| Setup | Frontend served by | Server |
| ----- | ------------------ | ------ |
| `cargo tauri dev` | `dx serve`, started by Tauri | Embedded in the desktop app on a random port |
| Browser + `dx serve` | `dx serve` on `:8080` | One you run yourself on `:3030` |
| Release (Docker or binary) | The server itself (embedded) | The server itself |

The desktop app starts its embedded server on a free port on `127.0.0.1` and
passes that port to the page as `window.__TANOSHI_PORT__`
(`crates/tanoshi-tauri/src/server.rs`). When that is set, the frontend talks to
the embedded server directly. Without it, as in a normal browser tab, the
frontend sends requests to its own origin, and `dx serve` forwards them to
`localhost:3030` (the `[[web.proxy]]` entries in `crates/tanoshi-web/Dioxus.toml`).

A `Proxy error: Backend not ready after 30s` from `dx serve` therefore means a
page without `__TANOSHI_PORT__`, usually a browser tab, made a request and no
server was listening on `:3030`.

## Desktop app

```sh
cd crates/tanoshi-tauri
cargo tauri dev
```

This runs `dx serve --port 8080` for you (`beforeDevCommand` in
`tauri.conf.json`), waits for it on `:8080`, then builds and opens the app. The window shows the Dioxus
"building" page until the frontend is ready, then reloads into the app. The
embedded server provides the data, so nothing else needs to run.

`dx serve`'s logs print in the same terminal. Tauri does not give it a keyboard,
so it runs with `--interactive false` and its shortcuts (`r` to rebuild and so
on) are unavailable. To get them, run `dx serve` yourself and tell Tauri not to
start its own:

```sh
# terminal 1
cd crates/tanoshi-web && dx serve -p tanoshi-web --port 8080 --hot-patch false
# terminal 2
cd crates/tanoshi-tauri && cargo tauri dev --config '{"build":{"beforeDevCommand":""}}'
```

Without that override, Tauri's own `dx serve` fails to bind `:8080` and
`cargo tauri dev` exits. Pass `--port 8080` whenever Tauri should use your
`dx serve`: without it, dx quietly picks another port when `:8080` is taken,
and Tauri would load whatever is already listening there.

## Web frontend in a browser

Run a tanoshi server on port 3030, then `dx serve`:

```sh
# terminal 1: server with its data in ./.tanoshi (git-ignored)
mkdir -p .tanoshi crates/tanoshi-web/dist/public
[ -f .tanoshi/config.yml ] ||
  printf 'port: 3030\nsecret: %s\n' "$(openssl rand -hex 8)" > .tanoshi/config.yml
TANOSHI_HOME="$PWD/.tanoshi" cargo run -p tanoshi

# terminal 2: frontend on http://localhost:8080
cd crates/tanoshi-web
dx serve -p tanoshi-web --hot-patch false
```

The server's default port is 80, hence the `port: 3030` in its config. A saved
`secret` keeps logins valid across server restarts; it is random so that the
dev server, which listens on all network interfaces, does not share a known
signing key. It must be exactly 16 characters, since it is also the AES-128 key
for image URLs: any other length breaks every image. The `[ -f ... ]` check
leaves an existing config alone. The server embeds
`crates/tanoshi-web/dist/public` at build time, so that folder must exist even
before you have built the frontend. See [Configuration](CONFIGURATION.md) for
the other settings.

`dx serve` hot-reloads `rsx!` markup and assets in place. Changes to other Rust
code trigger a rebuild and page reload.

### From another device

To open the dev frontend on a phone or another computer, have dx listen on all
network interfaces instead of only `127.0.0.1`:

```sh
cd crates/tanoshi-web
dx serve -p tanoshi-web --hot-patch false --addr 0.0.0.0 --port 8080
```

dx prints the machine's network address; open `http://<that address>:8080` on
the other device.

- Only port 8080 has to be reachable. The `/graphql`, `/ws` and `/image`
  proxies in `Dioxus.toml` run on the dev machine and forward to
  `localhost:3030`, and hot reload uses the same port. If the device can't
  connect, check the dev machine's firewall.
- `--hot-patch false` matters even more here: iOS browsers all use WebKit, which
  shows a blank page without it (see below).
- It is plain HTTP, so the service worker doesn't register and browser
  notifications don't work; both need HTTPS or `localhost`. The rest of the app
  works.
- Everyone on the network can reach the dev server and, through its proxy, the
  tanoshi server, so avoid this on networks you don't trust.
- `cargo tauri dev` starts dx without `--addr`, so use this command on its own
  rather than through Tauri.

## Things to know about `dx`

- **Always pass `--hot-patch false` to `dx serve`.** dx 0.8 enables Rust
  hot-patching by default, and it relies on WebAssembly JSPI
  (`WebAssembly.Suspending`), which browsers have only recently started to
  support. When this was written it worked in Chromium, while Firefox showed a
  blank page with no error and the Tauri webview (WebKit) failed with
  `undefined is not a constructor (evaluating 'new WebAssembly.Suspending(...)')`.
  `Dioxus.toml` has no setting for this, so it has to be a flag.
- **Always pass `-p tanoshi-web`.** dx 0.8.0-alpha.4 panics when run inside a
  workspace member without it, because it resolves the workspace's
  `default-members` relative to the current directory.
- **Old bundles pile up.** dx never deletes previous hashed files from
  `target/dx`, and `dx bundle` copies into `dist/public` without clearing it
  first, so both keep files from earlier builds, and the server embeds all of
  `dist/public`. Run `rm -rf target/dx crates/tanoshi-web/dist` before a
  release build if you have bundled before. CI starts from a clean checkout
  and clears `target/dx`, and `.dockerignore` keeps a local `dist/` out of
  Docker builds.

## Release build

```sh
rm -rf target/dx crates/tanoshi-web/dist
cd crates/tanoshi-web
dx bundle --web --release -p tanoshi-web --profile wasm-release --debug-symbols false
cd ../..
```

This writes the site to `crates/tanoshi-web/dist/public`. Then, from the
repository root:

- **Server:** `cargo build -p tanoshi --release` embeds that folder in the binary.
- **Desktop app:** `cd crates/tanoshi-tauri && cargo tauri build` bundles it
  (`frontendDist` in `tauri.conf.json`). Packages end up in
  `target/release/bundle/`.

The `wasm-release` cargo profile in the root `Cargo.toml` optimizes the wasm for
size. `--debug-symbols false` matters because dx keeps debug symbols in release
builds by default, which makes the wasm about a third larger.

## Frontend tests

`reader-rendering.test.cjs` and `global-search.test.cjs` in
`crates/tanoshi-web/scripts` load the release bundle in Chromium against mocked
GraphQL responses. Build the bundle first, then:

```sh
node --test crates/tanoshi-web/scripts/reader-rendering.test.cjs \
  crates/tanoshi-web/scripts/global-search.test.cjs
```

They run `chromium` from your `PATH`. Set `CHROMIUM=/path/to/chromium` to use a
different binary, or `TANOSHI_WEB_DIST` to test another build.

`queue-repro.test.cjs` tests the download queue repro script
(`queue-repro.js`) in plain Node and needs neither Chromium nor the bundle:

```sh
node --test crates/tanoshi-web/scripts/queue-repro.test.cjs
```

### Cleaning up after the queue repro script

Administrators can run `queue-repro.js` on a real server to test a slow queue.
`seed()` adds only dummy rows to the download queue, under the manga title
`Queue repro - <run ID>`: up to 5,000 chapters of up to 100 pages each, with no
manga, chapter or library records. Their addresses don't exist, so remove them
before resuming downloads:

```js
await tanoshiQueueRepro.cleanup()
```

The browser that seeded them remembers the run ID. In another browser, or
after its storage was cleared, paste `queue-repro.js` into the console again,
copy the ID from the title in Settings > Download Queue, then run:

```js
localStorage.setItem("tanoshi-queue-repro-run", JSON.stringify({ runId: "<run ID>" }))
await tanoshiQueueRepro.cleanup()
```

## GraphQL schema

The web app's GraphQL types are generated from
`crates/tanoshi-schema/graphql/schema.graphql`, which is the server's own
schema. After changing the API on the server, update the file:

```sh
UPDATE_SCHEMA=1 cargo test -p tanoshi --test web_operations
```

Without `UPDATE_SCHEMA`, the same test fails if the file is out of date or one of
the web app's operations is not valid.
