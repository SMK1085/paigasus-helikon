# MCP Integration

The `paigasus-helikon-mcp` crate (facade feature `mcp`, re-exported as `paigasus_helikon::mcp`) wraps [`rmcp`](https://crates.io/crates/rmcp), the official Rust MCP SDK, in both directions:

- **Client** — connect to an external MCP server and re-expose its tools to an agent as core [`Tool<Ctx>`](./tools.md) implementations.
- **Server** — wrap any `Agent<Ctx>` and serve it as a single MCP tool.

Two transports are supported: a stdio child process and streamable HTTP. SSE transports are not supported — rmcp removed them in `0.11.0` and the 2025-03-26 MCP spec revision deprecated HTTP+SSE in favor of streamable HTTP.

The whole crate is published on [crates.io](https://crates.io/crates/paigasus-helikon-mcp) / [docs.rs](https://docs.rs/paigasus-helikon-mcp). `McpServerHandle` implements the core `ToolSource<Ctx>` trait, so you can register handles directly on the agent builder with `.mcp_servers([fs, ...])` (or `.tool_source(handle)`) and finalize with `.build_resolved().await?`, which discovers and merges the remote tools in one step. A duplicate tool name across sources fails the build with `ToolSourceError::DuplicateName`. The explicit `.tools(handle.tools::<Ctx>())` path remains valid as a lower-level alternative when you need direct access to the `Vec<Arc<dyn Tool<Ctx>>>`.

## Client: external tools into an agent

`McpServerHandle` is the connection handle. Construct it with one of three transport entry points, each returning an `McpConnectBuilder`:

- `McpServerHandle::stdio(command, configure)` — spawn a child process speaking MCP over stdio. `configure` is an `FnOnce(&mut tokio::process::Command)` that sets args, env, and cwd before the spawn.
- `McpServerHandle::child_process(transport)` — bring a fully built `rmcp::transport::TokioChildProcess` for explicit lifecycle control.
- `McpServerHandle::streamable_http(uri)` — dial a streamable-HTTP server. For auth headers or retry tuning, build a `StreamableHttpClientTransportConfig` and use `McpServerHandle::streamable_http_with_config`.

`McpConnectBuilder` carries two options — `.tool_prefix(prefix)` and `.lazy(bool)` (see below) — and `.connect()` runs the MCP `initialize` handshake and fetches the tool list in one paginated sweep.

```rust,no_run
# async fn demo() -> Result<(), Box<dyn std::error::Error>> {
use paigasus_helikon_mcp::McpServerHandle;

let fs = McpServerHandle::stdio(tokio::process::Command::new("npx"), |cmd| {
    cmd.args(["-y", "@modelcontextprotocol/server-filesystem", "/data"]);
})
.tool_prefix("fs_")
.connect()
.await?;

// Discovery already happened at connect, so `tools()` is synchronous.
let tools = fs.tools::<()>(); // Vec<Arc<dyn Tool<()>>>
// .tools(tools) on an LlmAgent::builder, then run the agent.
# let _ = tools;
# Ok(())
# }
```

**Ergonomic alternative — register the handle directly on the builder:**

```rust,no_run
# async fn demo() -> Result<(), Box<dyn std::error::Error>> {
use paigasus_helikon_core::LlmAgent;
use paigasus_helikon_mcp::McpServerHandle;

let fs = McpServerHandle::stdio(tokio::process::Command::new("npx"), |cmd| {
    cmd.args(["-y", "@modelcontextprotocol/server-filesystem", "/data"]);
})
.connect()
.await?;

// `.mcp_servers([...])` accepts any `ToolSource<Ctx>` — `McpServerHandle` implements it.
// `.build_resolved().await?` resolves all sources and merges their tools.
// A duplicate tool name across sources returns `ToolSourceError::DuplicateName`.
let _agent = LlmAgent::builder::<()>()
    .name("assistant")
    .model(/* any Model impl */)
    .mcp_servers([fs])
    .build_resolved()
    .await?;
# Ok(())
# }
```

`tools::<Ctx>()` adapts each remote tool to a `McpTool<Ctx>`. `Ctx` is a phantom — MCP tools never read the user context, so one handle serves agents of any context type. Each adapted tool reports the remote tool's name (with the configured prefix), description, input schema, and an effect derived from the server's annotations: a `read_only_hint == true` becomes `ToolEffect::ReadOnly`, everything else `ToolEffect::SideEffect`. Server-declared annotations are untrusted metadata, so `ToolEffect::Write` is never produced — an MCP tool can never unlock `AcceptEdits` auto-approval (see [Permissions, Guardrails & Hooks](./permissions-guardrails-hooks.md)).

When invoked, a tool issues an MCP `tools/call` and maps the result into a `ToolOutput`: a server's `structured_content` is passed through as-is; a single text result becomes a JSON string; multiple content blocks become a JSON array. An MCP error result (`is_error`) surfaces as `ToolError`. Calls race the run's `CancellationToken`, so a hung server can't outlive a cancelled agent run.

`McpServerHandle` is cheap to clone; the connection (and any stdio child process) lives until the last clone is dropped — including the clones held inside the tools themselves — or `handle.close()` is called.

### Lazy mode

`McpConnectOptions::new().lazy(true)` (via the builder's `.lazy(true)`) trades eager schemas for a smaller initial prompt. In lazy mode every adapted tool advertises a placeholder schema (`{"type": "object", "additionalProperties": true}`) and an extra `search_tools` meta-tool is appended to the returned list. `search_tools` takes `{"query": string}`, matches the query case-insensitively against the cached tool names and descriptions, and returns `{"tools": [...], "total_matches": N}` — each entry carrying the matched tool's real name, description, and full input schema. The list is capped at 20 entries; `total_matches` always reports the pre-cap count, and `"truncated": true` is added to the envelope only when more than 20 matched. The prefix applies to the meta-tool too, so a `"fs_"` prefix yields `fs_search_tools`. This keeps a server with thousands of tools from flooding the agent's tool list.

### A value for each call: `_meta`

The HTTP headers of a connection are fixed when you build it, and all runs share the connection. To send a value that belongs to one run, use `tools_with_meta` in place of `tools`. Its function gets the `ToolContext` of the run that makes the call, and returns the `_meta` object of that `tools/call`, or `None`.

```rust,no_run
# async fn demo() -> Result<(), Box<dyn std::error::Error>> {
use paigasus_helikon_mcp::McpServerHandle;

/// The user context of one run. It has no `Debug`, so the token cannot get
/// into a log through it.
struct RunData {
    delegation: Option<String>,
}

let server = McpServerHandle::streamable_http("https://example.com/agents/mcp")
    .connect()
    .await?;

let tools = server.tools_with_meta::<RunData, _>(|ctx| {
    let token = ctx.user_ctx().delegation.clone()?;
    let mut meta = serde_json::Map::new();
    meta.insert("io.paigasus/delegation".to_owned(), token.into());
    Some(meta)
});
# let _ = tools;
# Ok(())
# }
```

If the function returns `None`, the call is the same as a call of a tool from `tools()`. The `rmcp` library sets `_meta.progressToken` itself and replaces a value of the same name. Register these tools with `.tools(...)`: `.mcp_servers([...])` has no place for the function. The `search_tools` tool of lazy mode makes no server call, so it does not use the function.

#### Copy the delegation token of a run

A Paigasus agent gets the delegation token of a run in the HTTP request header `paigasus-delegation`. The agent sends it back to the agent tool server in `_meta["io.paigasus/delegation"]`. Copy the token, and do not read it: its format can change.

The token goes from the request into the user context of the run, and from there into `_meta`. No module variable and no shared cell holds it, so runs that are active at the same time cannot get the token of a different run. With [`paigasus-helikon-runtime-axum`](https://docs.rs/paigasus-helikon-runtime-axum), a `ContextProvider` does the first step:

```rust,ignore
#[async_trait]
impl ContextProvider<RunData> for DelegationContext {
    async fn build(
        &self,
        parts: &axum::http::request::Parts,
        session: Arc<dyn Session>,
        cancel: CancellationToken,
    ) -> Result<RunContext<RunData>, ServerError> {
        let delegation = parts
            .headers
            .get("paigasus-delegation")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        Ok(RunContext::ephemeral(RunData { delegation })
            .with_session(session)
            .with_cancel(cancel))
    }
}
```

Give the agent the tools from `tools_with_meta` above, and give the server the `DelegationContext`.

#### Keep the value out of logs

The token is a secret of the run.

- **Set the log level of `rmcp` to `debug` or higher.** At `TRACE` level, `rmcp` writes each request to the log, and `_meta` is part of it. With `tracing_subscriber::EnvFilter`, add `rmcp=debug` to a filter that enables `trace`, for example `trace,rmcp=debug`. This crate does not log the value.
- Do not log the value or the `_meta` object in your code. Do not derive `Debug` on the type that holds it.
- Keep it in the user context. Do not put it into the messages, the session or the `SessionState`.
- A server that receives the value can log it. Send it only to the server that it is for. A function of `tools_with_meta` applies to the tools of one server, so give the token only to the agent tool server.

## Server: an agent over MCP

`McpAgentServer<Ctx>` wraps one `Agent<Ctx>` and serves it as a single MCP tool. The tool's name is the agent's name (sanitized to `[a-zA-Z0-9_-]+`), its description is the agent's description, and its input schema is `{"input": string}`; calling it runs the agent and returns the final text output.

Each request needs a fresh user context, so a context factory is required before serving:

- `McpAgentServer::new(agent)` then `.with_ctx(factory)`, where `factory: Fn() -> Ctx`, or
- `McpAgentServer::with_default_ctx(agent)` when `Ctx: Default`.

Builder methods configure the rest: `.name(..)` and `.version(..)` set the MCP `Implementation` reported at initialize, `.instructions(..)` sets the optional MCP `instructions`, and `.with_run_config(RunConfig)` configures each request's agent run. `RunConfig::timeout` is enforced at this boundary (core's `collect()` has no timer); on expiry the call returns an MCP error result rather than hanging. A client disconnect or `notifications/cancelled` propagates into the run's `CancellationToken`.

```rust,no_run
# use async_trait::async_trait;
# use futures_core::stream::BoxStream;
# use paigasus_helikon_core::{Agent, AgentError, AgentEvent, AgentInput, RunContext};
# struct MyAgent;
# #[async_trait]
# impl Agent<()> for MyAgent {
#     fn name(&self) -> &str { "assistant" }
#     fn description(&self) -> &str { "answers questions" }
#     async fn run(&self, _ctx: RunContext<()>, _input: AgentInput)
#         -> Result<BoxStream<'static, AgentEvent>, AgentError> {
#         Ok(Box::pin(futures_util::stream::empty()))
#     }
# }
# async fn demo() -> Result<(), Box<dyn std::error::Error>> {
use paigasus_helikon_mcp::McpAgentServer;

let server = McpAgentServer::with_default_ctx(MyAgent)
    .name("my-agent-server")
    .version("0.1.0");

// Block on stdio until the client disconnects:
server.serve_stdio().await?;
# Ok(())
# }
```

For HTTP, `serve_streamable_http(addr)` binds a port and mounts the MCP endpoint at `/mcp`. To embed the agent in an existing hyper/axum router instead, `streamable_http_service()` returns a tower `StreamableHttpService<AgentMcpHandler<Ctx>, LocalSessionManager>` you can `nest_service` yourself. `serve_transport(transport)` is the escape hatch for any other rmcp server transport (in-process duplex transports, custom sockets).

## Errors

The crate's own error type is `McpError` (`#[non_exhaustive]`): variants cover the connect/`initialize` handshake (`Connect`), child-process spawn (`Spawn`), in-flight requests (`Service`), HTTP bind (`Bind`), and abnormal server termination (`Serve`), plus an `Other` (`#[error(transparent)]`) catch-all for anything else. Client-side *tool* failures never surface as `McpError` — they map to core's `ToolError`, because an agent only ever sees the `Tool` trait. (rmcp's own protocol-error type, which it aliases `McpError`, is referred to here as `ErrorData` to avoid the name clash.)

## Runtime note

Connect child-process transports from a multi-thread tokio runtime (`#[tokio::main]`'s default). Under a current-thread runtime the `initialize` handshake can stall against the child's pipe I/O.

See [Tools](./tools.md) for the `Tool<Ctx>` trait these adapters implement, and the [crate reference](../reference/crates.md) for ownership and feature details.
