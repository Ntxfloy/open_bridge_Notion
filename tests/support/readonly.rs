//! A single temporary workspace; never start the HTTP bridge.
#[path = "mcp_stdio.rs"]
mod mcp_stdio;
pub use mcp_stdio::request;
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;

pub struct Fixture {
    _temp: tempfile::TempDir,
    pub ws: PathBuf,
    pub cfg: PathBuf,
}
impl Fixture {
    pub fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let ws = temp.path().join("project");
        fs::create_dir(&ws).unwrap();
        let cfg = temp.path().join("config.json");
        fs::write(
            &cfg,
            json!({
                "mode":"safe", "workspaces":{"demo":ws}, "default_workspace":"demo",
                "tunnel_mode":"none","kompas_live":false,"allow_shell":false
            })
            .to_string(),
        )
        .unwrap();
        Self {
            _temp: temp,
            ws,
            cfg,
        }
    }
    pub fn call(&self, tool: &str, args: Value) -> Value {
        let res = request(&self.cfg, tool, args);
        assert_eq!(res["isError"], false, "{res}");
        serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap()
    }
}
