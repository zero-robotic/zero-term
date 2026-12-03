# Local zui-text patch

Source: zero-robotic/zero-ui, commit 6fb572d76ebf47620d67fe19d4538af17fbbedde, crates/zui-text (MIT OR Apache-2.0).

Adds layout_with_attributes for real font weight and italic selection without changing the shared TextStyle API. This opt-in path retains the nearest real face when synthetic styling would be required; the existing TextService API keeps its strict synthesis error behavior. Remove this patch once upstream provides equivalent attributes.
