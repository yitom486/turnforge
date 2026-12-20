//! Native CLI execution, discovery and durable session groups.
pub use turnforge::*;
pub mod native;
pub mod runtime;
pub mod tracked;

#[derive(Default)]
struct AcpRoute(runtime::Dialect);

impl AcpRoute {
    async fn open(
        self,
        config: native::stdio::AcpAgentConfig,
        cwd: &std::path::Path,
        mode: acp_client::OpenMode<'_>,
        options: native::stdio::SessionOptions,
    ) -> std::result::Result<native::stdio::Connection, native::ClientError> {
        let services = native::stdio::ClientServices::default().dialect(self.0);
        native::stdio::Connection::open_with_services(config, cwd, mode, options, None, services)
            .await
    }
}
