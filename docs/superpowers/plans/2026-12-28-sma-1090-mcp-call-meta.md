# SMA-1090: a `_meta` value for each MCP tool call

Source: the approved design SMA-1038, part 2, section 7.4 (row D6), in `paigasus-core`.

All code changes are in `paigasus-helikon-mcp`.

1. Pin the bytes of `tools/call` with a test before the change (`tests/call_meta_wire.rs`).
2. `call_tool_raw` gets a `meta` argument. It is crate-private, so this is not a public change.
3. `McpTool` holds an optional function from the `ToolContext` to the `_meta` object.
4. The new method `McpServerHandle::tools_with_meta` gives the function to the tools. `tools()`
   keeps its signature, so the change is additive.
5. Test parallel `LlmAgent` runs against a stub server on one shared connection, with a control that
   reads a shared variable (`tests/call_meta_concurrency.rs`).
6. Docs: the mdBook page, the crate README and the rustdoc. State that `rmcp` logs `_meta` at
   `TRACE` level.
