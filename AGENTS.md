# open-ipcam

Turns Android devices, PCs and routers into network cameras for Home Assistant.

- `crates/core`: all server logic, no platform code, no `unsafe`. Must build for
  32-bit MIPS, so no `AtomicU64`.
- `crates/cli`: `open-ipcam` binary for PCs and routers.
- `crates/android` and `android/`: JNI bridge and the thin Kotlin app.
- Untrusted network input must never panic, allocate without limit or block.
- Permissive dependencies only (MIT, Apache-2.0, BSD). No Google Play services.
- Write original code. Do not copy the IP Webcam app's text, name or artwork.
- `docs/protocol.md` is the wire contract.
- Checks: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.
