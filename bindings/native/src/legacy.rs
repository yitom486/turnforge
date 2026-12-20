//! Compatibility entry for the pre-catalog acp-client Git revision.
pub use turnforge::*;
pub mod native;

// The pinned client only supports standard ACP.
#[derive(Default)]
struct AcpRoute {}

impl AcpRoute {
    async fn open(
        self,
        config: native::stdio::AcpAgentConfig,
        cwd: &std::path::Path,
        mode: acp_client::OpenMode<'_>,
        options: native::stdio::SessionOptions,
    ) -> std::result::Result<native::stdio::Connection, native::ClientError> {
        native::stdio::Connection::open(config, cwd, mode, options).await
    }
}
