use std::{path::Path, time::Duration};
use turnforge::acp::AcpEngineConfig;

pub fn config(dir: &Path) -> AcpEngineConfig {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let js = std::env::var_os("ACP_ENGINE_JS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            root.join("tests/fixtures/node_modules/@yitom/acp-client/dist/sidecar.cjs")
        });
    assert!(
        js.exists(),
        "Install the pinned ACP bridge first (see README)"
    );
    let mut cfg = AcpEngineConfig::new(dir);
    cfg.program = "node".into();
    cfg.args = vec![js.into()];
    cfg.engine_runtime = "custom".into();
    cfg.custom_command = Some("node".into());
    cfg.custom_args = vec![
        root.join("tests/fixtures/agent.mjs").display().to_string(),
        dir.display().to_string(),
    ];
    cfg.data_dir = Some(dir.join("engine"));
    cfg.handshake_timeout = Duration::from_secs(10);
    cfg.prompt_timeout = Duration::from_secs(10);
    cfg.inherit_stderr = false;
    cfg
}
