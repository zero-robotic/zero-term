# Local terminal integration patches

Sources copied from crates.io releases `vte 0.15.0` and `alacritty_terminal 0.26.0`, retaining their upstream licenses. Only library sources and package metadata are included; upstream benchmark/fixture bundles are not vendored. These packages are dependencies of zero-term, not workspace members.

- `vte/src/lib.rs`: bounded APC parsing (`ESC _` / ST), cancellation, and a default no-op `Perform::apc_dispatch` callback. Normal text keeps the existing parser fast path.
- `vte/src/ansi.rs`: forward APC to `Handler`, add a default no-op handler, make `ClearMode` cloneable for ordered notifications.
- `alacritty_terminal/src/graphics.rs`: optional observer interface with command context, cursor movement and grid lifecycle events.
- `alacritty_terminal/src/lib.rs`: export the interface.
- `alacritty_terminal/src/term/mod.rs`: install observer, dispatch Kitty commands and notify scroll/clear/alternate/reset/resize in terminal byte order.

No renderer or PNG decoder is added to either library. zero-term owns image limits, decoding, placement and GPU resources. Upgrading these libraries requires rebasing these changes and running the root protocol, PTY and GPU tests; deleting `[patch.crates-io]` silently disables image delivery and is not an upgrade procedure.
