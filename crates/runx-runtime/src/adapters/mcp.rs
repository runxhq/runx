//! The `runx mcp` server: runx skills, and a run's agent turns, served as
//! MCP tools.
//!
//! - `types`: server options, tools, and results.
//! - `stdio_transport`: MCP's bounded newline-delimited stdio framing, shared
//!   with the connector driver's stdio client.
//! - `server`: `serve_mcp_json_rpc` and host-result projections.
//! - `server_skill`: server-side skill and workflow execution.
//! - `server_turn`: an open agent turn served as MCP tools.
//! - `server_session`: an attached host's session, one run's one turn served
//!   as its projection.
//! - `http_server`: the server over streamable HTTP.
//! - `control`: runx's views and commands, served to every client of the
//!   always-on runx.

#[cfg(feature = "mcp-http-server")]
mod control;
#[cfg(feature = "mcp-http-server")]
mod http_server;
mod server;
mod server_session;
mod server_skill;
mod server_turn;
mod stdio_transport;
mod types;

#[cfg(feature = "mcp-http-server")]
pub use control::{
    Control, ControlCatalog, ControlCommand, ControlPort, ControlView, serve_control_port,
};
#[cfg(feature = "mcp-http-server")]
pub use http_server::{
    DEFAULT_MCP_HTTP_LISTEN_ADDR, McpHttpServerSecurity, PlainRequest, PlainResponse, PlainRoutes,
    generate_mcp_http_bearer_token, serve_mcp_http_server, serve_mcp_http_server_blocking,
};
pub use server::{mcp_tool_result_from_run_result, serve_mcp_json_rpc};
pub use server_session::{McpSession, McpSessionTool, SESSION_ANSWER_WITHIN};
pub(crate) use stdio_transport::{StdioJsonRpcTransport, TransportErrorState};
pub use types::{
    McpContent, McpServerError, McpServerExecutionOptions, McpServerOptions,
    McpServerSkillExecution, McpServerTool, McpServerToolBehavior, McpToolResult, McpTurnAction,
    McpTurnTool,
};
