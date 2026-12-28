//! `McpServerHandle` — connection handle to an external MCP server.

use std::sync::Arc;

use paigasus_helikon_core::{Tool, ToolContext, ToolSource, ToolSourceError};
use rmcp::model::{CallToolRequestParams, JsonObject, MetaObject, RequestMetaObject};
use rmcp::service::{RoleClient, RunningService};
use rmcp::ServiceExt;
use tokio_util::sync::CancellationToken;

use crate::client::search::SearchTool;
use crate::client::tool::{CallMeta, McpTool};
use crate::error::McpError;

/// Options applied at connect time.
#[derive(Debug, Clone, Default)]
pub struct McpConnectOptions {
    pub(crate) lazy: bool,
    pub(crate) tool_prefix: Option<String>,
}

impl McpConnectOptions {
    /// Default options: eager schemas, no prefix.
    pub fn new() -> Self {
        Self::default()
    }

    /// Lazy mode: tools advertise placeholder schemas; a `search_tools`
    /// meta-tool serves the real schemas on demand. See the crate docs.
    pub fn lazy(mut self, lazy: bool) -> Self {
        self.lazy = lazy;
        self
    }

    /// Prefix prepended to every exposed tool name (and the `search_tools`
    /// meta-tool), to avoid collisions when one agent uses several servers.
    pub fn tool_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.tool_prefix = Some(prefix.into());
        self
    }
}

/// Which transport `connect()` should build.
enum TransportKind {
    Stdio(tokio::process::Command),
    ChildProcess(rmcp::transport::TokioChildProcess),
    StreamableHttp(rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig),
}

/// Builder returned by [`McpServerHandle::stdio`] /
/// [`McpServerHandle::child_process`] / [`McpServerHandle::streamable_http`].
pub struct McpConnectBuilder {
    kind: TransportKind,
    options: McpConnectOptions,
}

impl McpConnectBuilder {
    /// See [`McpConnectOptions::lazy`].
    pub fn lazy(mut self, lazy: bool) -> Self {
        self.options = self.options.lazy(lazy);
        self
    }

    /// See [`McpConnectOptions::tool_prefix`].
    pub fn tool_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.options = self.options.tool_prefix(prefix);
        self
    }

    /// Spawn/dial the transport, run the MCP `initialize` handshake, and
    /// fetch the tool list (one paginated `tools/list` sweep).
    pub async fn connect(self) -> Result<McpServerHandle, McpError> {
        match self.kind {
            TransportKind::Stdio(cmd) => {
                let transport = rmcp::transport::TokioChildProcess::new(cmd)?;
                McpServerHandle::connect_transport(transport, self.options).await
            }
            TransportKind::ChildProcess(transport) => {
                McpServerHandle::connect_transport(transport, self.options).await
            }
            TransportKind::StreamableHttp(config) => {
                let transport = rmcp::transport::StreamableHttpClientTransport::from_config(config);
                McpServerHandle::connect_transport(transport, self.options).await
            }
        }
    }
}

struct HandleInner {
    service: RunningService<RoleClient, ()>,
    tools: Vec<rmcp::model::Tool>,
    options: McpConnectOptions,
    cancel: CancellationToken,
}

impl Drop for HandleInner {
    fn drop(&mut self) {
        // Tear the connection task (and any child process) down with the
        // last handle clone. rmcp's `RunningService` holds its own DropGuard
        // on this same token, so this impl is belt-and-braces, not
        // load-bearing.
        self.cancel.cancel();
    }
}

/// A live connection to an external MCP server. Cheap to clone; the
/// connection (and a stdio child process) lives until the last clone —
/// including clones held by the tools themselves — is dropped, or
/// [`McpServerHandle::close`] is called.
#[derive(Clone)]
pub struct McpServerHandle {
    inner: Arc<HandleInner>,
}

impl McpServerHandle {
    /// Spawn `command` as a child process speaking MCP over stdio.
    /// `configure` mutates the command (args, env, cwd) before spawning.
    ///
    /// # Runtime note
    ///
    /// Connect child-process transports from a **multi-thread** tokio runtime
    /// (`#[tokio::main]`'s default). Under a current-thread runtime the
    /// `initialize` handshake can stall against the child's pipe I/O
    /// (observed as `Connect(ConnectionClosed("initialize response"))`).
    pub fn stdio(
        mut command: tokio::process::Command,
        configure: impl FnOnce(&mut tokio::process::Command),
    ) -> McpConnectBuilder {
        configure(&mut command);
        McpConnectBuilder {
            kind: TransportKind::Stdio(command),
            options: McpConnectOptions::default(),
        }
    }

    /// Bring a fully configured [`rmcp::transport::TokioChildProcess`]
    /// (built via its `builder()`) for explicit lifecycle control.
    ///
    /// # Runtime note
    ///
    /// See [`McpServerHandle::stdio`] for the multi-thread runtime requirement
    /// that applies to all child-process transports.
    pub fn child_process(transport: rmcp::transport::TokioChildProcess) -> McpConnectBuilder {
        McpConnectBuilder {
            kind: TransportKind::ChildProcess(transport),
            options: McpConnectOptions::default(),
        }
    }

    /// Connect to a streamable-HTTP MCP server at `uri`. For auth headers or
    /// retry tuning, build an
    /// [`rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig`]
    /// and use [`McpServerHandle::streamable_http_with_config`].
    pub fn streamable_http(uri: impl Into<std::sync::Arc<str>>) -> McpConnectBuilder {
        let config =
            rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig::with_uri(
                uri.into(),
            );
        Self::streamable_http_with_config(config)
    }

    /// Streamable-HTTP with a caller-built transport config (auth header,
    /// custom headers, retry policy).
    pub fn streamable_http_with_config(
        config: rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig,
    ) -> McpConnectBuilder {
        McpConnectBuilder {
            kind: TransportKind::StreamableHttp(config),
            options: McpConnectOptions::default(),
        }
    }

    /// Escape hatch: connect over any rmcp client transport (used by tests
    /// for in-process duplex transports, and available for custom
    /// transports such as unix sockets).
    pub async fn connect_transport<T, E, A>(
        transport: T,
        options: McpConnectOptions,
    ) -> Result<Self, McpError>
    where
        T: rmcp::transport::IntoTransport<RoleClient, E, A>,
        E: std::error::Error + Send + Sync + 'static,
    {
        let cancel = CancellationToken::new();
        let service =
            ().serve_with_ct(transport, cancel.clone())
                .await
                .map_err(|e| McpError::Connect(Box::new(e)))?;
        let tools = service.list_all_tools().await?;
        Ok(Self {
            inner: Arc::new(HandleInner {
                service,
                tools,
                options,
                cancel,
            }),
        })
    }

    /// The tools this server exposes, adapted to core's `Tool<Ctx>`.
    ///
    /// Synchronous: discovery already happened at connect. In lazy mode the
    /// returned tools advertise placeholder schemas and a `search_tools`
    /// meta-tool is appended.
    pub fn tools<Ctx>(&self) -> Vec<Arc<dyn Tool<Ctx>>>
    where
        Ctx: Send + Sync + 'static,
    {
        self.adapt_tools(None)
    }

    /// As [`McpServerHandle::tools`], but each `tools/call` also sends the
    /// `_meta` value that `meta` returns for that call.
    ///
    /// The client calls `meta` one time for each tool call, with the
    /// [`ToolContext`] of the run that makes the call. Read the value from
    /// that context, for example from
    /// [`ToolContext::user_ctx`]. Then runs that are active at the same time
    /// each send their own value. Do not read a variable that runs share: a
    /// run can then send the value of a different run.
    ///
    /// If `meta` returns `None`, the call is the same as a call of a tool from
    /// [`McpServerHandle::tools`]. The `rmcp` library sets
    /// `_meta.progressToken` itself and replaces a value of the same name.
    ///
    /// The `search_tools` meta-tool of lazy mode makes no server call, so it
    /// does not use `meta`. [`ToolSource`] registration (`.mcp_servers`) has
    /// no place for the function: pass these tools to `.tools(...)`.
    ///
    /// # Secrets
    ///
    /// The value can be a secret, such as a delegation token. Do not write it
    /// to a log. This crate does not log it, but **`rmcp` does at `TRACE`
    /// level**: it logs each request with its `_meta`. Keep the `rmcp` log
    /// level at `debug` or higher, for example with the filter
    /// `trace,rmcp=debug`. A server that receives the value can log it, so
    /// send a secret only to a server that you trust with it.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use paigasus_helikon_mcp::McpServerHandle;
    ///
    /// /// The user context of one run. It has no `Debug`, so the token cannot
    /// /// get into a log through it.
    /// struct RunData {
    ///     delegation: Option<String>,
    /// }
    ///
    /// # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
    /// let server = McpServerHandle::streamable_http("https://example.com/agents/mcp")
    ///     .connect()
    ///     .await?;
    ///
    /// let tools = server.tools_with_meta::<RunData, _>(|ctx| {
    ///     let token = ctx.user_ctx().delegation.clone()?;
    ///     let mut meta = serde_json::Map::new();
    ///     meta.insert("io.paigasus/delegation".to_owned(), token.into());
    ///     Some(meta)
    /// });
    /// # let _ = tools;
    /// # Ok(())
    /// # }
    /// ```
    pub fn tools_with_meta<Ctx, F>(&self, meta: F) -> Vec<Arc<dyn Tool<Ctx>>>
    where
        Ctx: Send + Sync + 'static,
        F: Fn(&ToolContext<Ctx>) -> Option<serde_json::Map<String, serde_json::Value>>
            + Send
            + Sync
            + 'static,
    {
        self.adapt_tools(Some(Arc::new(meta)))
    }

    fn adapt_tools<Ctx>(&self, meta: Option<Arc<dyn CallMeta<Ctx>>>) -> Vec<Arc<dyn Tool<Ctx>>>
    where
        Ctx: Send + Sync + 'static,
    {
        let lazy = self.inner.options.lazy;
        let mut out: Vec<Arc<dyn Tool<Ctx>>> = self
            .inner
            .tools
            .iter()
            .map(|t| {
                Arc::new(McpTool::new(self.clone(), t, lazy, meta.clone())) as Arc<dyn Tool<Ctx>>
            })
            .collect();
        if lazy {
            out.push(Arc::new(SearchTool::new(self.clone())) as Arc<dyn Tool<Ctx>>);
        }
        out
    }

    /// Close the connection (cancels the rmcp task; kills a stdio child).
    /// Outstanding and subsequent tool calls fail with a transport error.
    /// Teardown is asynchronous and fire-and-forget: if the tokio runtime is
    /// shutting down immediately afterwards, a child process may be reaped by
    /// the OS rather than gracefully; close handles well before runtime
    /// shutdown.
    pub fn close(&self) {
        self.inner.cancel.cancel();
    }

    /// Prefix a wire name with the configured tool prefix.
    pub(crate) fn prefixed(&self, wire_name: &str) -> String {
        match &self.inner.options.tool_prefix {
            Some(p) => format!("{p}{wire_name}"),
            None => wire_name.to_owned(),
        }
    }

    /// The cached remote tool descriptors (wire names, unprefixed).
    pub(crate) fn cached_tools(&self) -> &[rmcp::model::Tool] {
        &self.inner.tools
    }

    /// Issue a raw `tools/call` for `wire_name` (unprefixed).
    pub(crate) async fn call_tool_raw(
        &self,
        wire_name: &str,
        arguments: Option<JsonObject>,
        meta: Option<JsonObject>,
    ) -> Result<rmcp::model::CallToolResult, McpError> {
        let mut params = CallToolRequestParams::new(wire_name.to_owned());
        if let Some(args) = arguments {
            params = params.with_arguments(args);
        }
        params.meta = meta.map(|m| RequestMetaObject(MetaObject(m)));
        Ok(self.inner.service.call_tool(params).await?)
    }
}

#[async_trait::async_trait]
impl<Ctx> ToolSource<Ctx> for McpServerHandle
where
    Ctx: Send + Sync + 'static,
{
    /// Resolve this server's tools. Discovery already happened at `connect()`,
    /// so the inherent `McpServerHandle::tools` adapter is cheap and
    /// infallible — this wrapper always returns `Ok`.
    async fn tools(&self) -> Result<Vec<Arc<dyn Tool<Ctx>>>, ToolSourceError> {
        Ok(<McpServerHandle>::tools::<Ctx>(self))
    }
}
