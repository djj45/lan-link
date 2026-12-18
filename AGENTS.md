# AGENTS.md — LAN Control

Track A iterative repository: Rust **Host** (`host/`) + zero-install TypeScript PWA **Remote** (`web/`).
Domain vocabulary lives in [GLOSSARY.md](./GLOSSARY.md); architecture & open-source rationale live in [docs/research-and-proposal.md](./docs/research-and-proposal.md).

## Commands

- Run all Web/PWA tests: `npm test`
- Run all Rust Host tests: `cargo test`
- Start Host in dev mode: `cargo run -p lan-control-host`
- Start Host and open local **Host Console**: `cargo run -p lan-control-host -- --open`

## Module Seams & Test Placement

- Add new Host **Capabilities** as sibling files under `host/src/capabilities/<name>.rs` implementing the `Capability` trait and register them in `host/src/capabilities/mod.rs`.
- Add new Remote panels/gesture controllers under `web/src/capabilities/<name>.ts` and register them in `web/src/capabilities/registry.ts`.
- Split tests by domain under `host/tests/<domain>.rs` (Rust) and `web/tests/<domain>.test.ts` (TypeScript); keep individual files under 1,500 lines.

## Project Invariants

- **Zero-warning LAN pairing**: Serve the initial **Remote** bootstrap over plain LAN HTTP + URL-fragment **Pairing Ticket** (`#ticket=...`), avoiding self-signed HTTPS browser warnings; apply payload encryption in user space when needed.
- **Dual-channel wire protocol**: Route high-frequency **Pointer Frames** through the 9-byte binary fast path (`[opcode:u8, dx:i16be, dy:i16be, dt_ms:u32be]`) and discrete **Commands** through JSON envelopes `{ id, cap, action, payload }`.
- **Smart NIC selection**: Filter out loopback, link-local (`169.254.0.0/16`), proxy fake-IP (`198.18.0.0/15`), and virtual tunnel interfaces (`utun`, `docker`, `veth`, `vmnet`) before generating QR pairing URLs.
- **Dual-mode mobile keyboard**: Route IME/Chinese text through `compositionend`/`input` Unicode text injection, keeping modifier combos (`Cmd`/`Ctrl`/`Alt`/`Esc`) on a separate key bar.
- **Loopback-only Host Console**: Restrict `/host` and `/api/host/*` strictly to loopback TCP peers (`127.0.0.1` / `::1`) and persist paired device state with `0600` file permissions.
