//! Black-box tests call the built Rust executable. They never start Python, a public tunnel or the installed bridge.
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_OpenNotionBridge-Rust");
const TOKEN: &str = "this-is-a-generated-test-fixture-token-not-used-by-any-server";
fn config(t: &Path, port: u16, dashboard: u16) -> PathBuf {
    let w = t.join("work");
    fs::create_dir_all(&w).unwrap();
    let f = t.join("bridge-rust.json");
    fs::write(&f, serde_json::to_vec(&json!({"token":TOKEN,"mode":"developer","workspaces":{"test":w},"default_workspace":"test","mcp_port":port,"dashboard_port":dashboard,"tunnel_mode":"none","kompas_live":false})).unwrap()).unwrap();
    f
}
struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn invoke(cfg: &Path, messages: &[Value]) -> Vec<Value> {
    let mut ch = ChildGuard(
        Command::new(BIN)
            .args(["--stdio", "--config"])
            .arg(cfg)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    {
        let mut input = ch.0.stdin.take().unwrap();
        for msg in messages {
            serde_json::to_writer(&mut input, msg).unwrap();
            writeln!(input).unwrap();
        }
    }
    let output = BufReader::new(ch.0.stdout.take().unwrap())
        .lines()
        .map(|s| serde_json::from_str(&s.unwrap()).unwrap())
        .collect();
    assert!(ch.0.wait().unwrap().success());
    output
}
fn rpc(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}
fn call(id: u64, name: &str, a: Value) -> Value {
    rpc(id, "tools/call", json!({"name":name,"arguments":a}))
}
fn result(x: &Value) -> Value {
    assert_eq!(x["result"]["isError"], false, "{x}");
    serde_json::from_str(x["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}
#[test]
fn native_exe_stdio_undo_and_resume_after_restart() {
    let t = tempfile::tempdir().unwrap();
    let cfg = config(t.path(), 18877, 18876);
    let x = invoke(
        &cfg,
        &[
            rpc(
                1,
                "initialize",
                json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"cargo-smoke","version":"1"}}),
            ),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            rpc(2, "tools/list", json!({})),
            call(
                3,
                "write_file",
                json!({"path":"a.txt","content":"before\n","mode":"create"}),
            ),
            call(
                4,
                "save_checkpoint",
                json!({"item":"one","goal":"verify native edit","next_step":"review file","files":["a.txt"]}),
            ),
            call(
                5,
                "edit_file",
                json!({"path":"a.txt","old_text":"before","new_text":"after"}),
            ),
        ],
    );
    assert_eq!(x.len(), 5);
    assert_eq!(x[0]["result"]["protocolVersion"], "2025-03-26");
    let tools = x[1]["result"]["tools"].as_array().unwrap();
    for n in [
        "read_file",
        "apply_patch",
        "undo_change",
        "resume_work",
        "find_references",
    ] {
        assert!(tools.iter().any(|t| t["name"] == n), "missing {n}");
    }
    assert_eq!(tools.len(), if cfg!(feature = "kompas") { 48 } else { 42 });
    assert_eq!(
        tools.iter().any(|t| t["name"] == "kompas_document_info"),
        cfg!(feature = "kompas")
    );
    assert_eq!(
        tools.iter().any(|t| t["name"] == "kompas_edit_copy"),
        cfg!(feature = "kompas")
    );
    result(&x[2]);
    assert_eq!(result(&x[3])["revision"], 1);
    let id = result(&x[4])["change_id"].as_u64().unwrap();
    let x = invoke(
        &cfg,
        &[
            call(6, "resume_work", json!({"item":"one"})),
            call(7, "undo_change", json!({"change_id":id})),
            call(8, "read_file", json!({"path":"a.txt"})),
        ],
    );
    assert_eq!(result(&x[0])["items"][0]["status"], "stale");
    result(&x[1]);
    assert_eq!(result(&x[2])["text"], "before");
    assert_eq!(fs::read(t.path().join("work/a.txt")).unwrap(), b"before\n");
}
fn http(
    port: u16,
    path: &str,
    token: Option<&str>,
    body: Option<&Value>,
) -> std::io::Result<String> {
    let mut sock = TcpStream::connect(("127.0.0.1", port))?;
    sock.set_read_timeout(Some(Duration::from_secs(4)))?;
    let text = body.map(|v| v.to_string()).unwrap_or_default();
    let method = if body.is_some() { "POST" } else { "GET" };
    write!(
        sock,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json, text/event-stream\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        text.len()
    )?;
    if let Some(v) = token {
        write!(sock, "Authorization: Bearer {v}\r\n")?;
    }
    write!(sock, "\r\n{text}")?;
    let mut out = String::new();
    sock.take(1024 * 1024).read_to_string(&mut out)?;
    Ok(out)
}
#[test]
fn native_loopback_http_mcp_auth_and_dashboard_isolation() {
    let t = tempfile::tempdir().unwrap();
    let s = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let d = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = s.local_addr().unwrap().port();
    let dash = d.local_addr().unwrap().port();
    let cfg = config(t.path(), port, dash);
    drop((s, d));
    let mut ch = ChildGuard(
        Command::new(BIN)
            .args(["--serve", "--config"])
            .arg(&cfg)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let until = Instant::now() + Duration::from_secs(12);
    loop {
        if http(port, "/healthz", None, None).is_ok_and(|s| s.starts_with("HTTP/1.1 200")) {
            break;
        }
        assert!(
            ch.0.try_wait().unwrap().is_none(),
            "service exited before ready"
        );
        assert!(Instant::now() < until, "service failed to become ready");
        std::thread::sleep(Duration::from_millis(30));
    }
    let msg = rpc(1, "tools/list", json!({}));
    assert!(
        http(port, "/mcp", None, Some(&msg))
            .unwrap()
            .starts_with("HTTP/1.1 401")
    );
    let ok = http(port, "/mcp", Some(TOKEN), Some(&msg)).unwrap();
    assert!(ok.starts_with("HTTP/1.1 200") && ok.contains("find_references"));
    assert!(!ok.contains(TOKEN));
    assert!(
        !http(port, "/api/status", Some(TOKEN), None)
            .unwrap()
            .starts_with("HTTP/1.1 200")
    );
    let dashboard = http(dash, "/", None, None).unwrap();
    assert!(dashboard.starts_with("HTTP/1.1 200"));
    assert!(!dashboard.contains(TOKEN));
}

fn start_isolated_http(t: &Path) -> (u16, ChildGuard) {
    let s = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let d = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = s.local_addr().unwrap().port();
    let dash = d.local_addr().unwrap().port();
    let cfg = config(t, port, dash);
    drop((s, d));
    let mut child = ChildGuard(
        Command::new(BIN)
            .args(["--serve", "--config"])
            .arg(cfg)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let until = Instant::now() + Duration::from_secs(12);
    loop {
        if http(port, "/healthz", None, None).is_ok_and(|s| s.starts_with("HTTP/1.1 200")) {
            return (port, child);
        }
        assert!(child.0.try_wait().unwrap().is_none(), "early exit");
        assert!(Instant::now() < until, "startup time limit");
        std::thread::sleep(Duration::from_millis(25));
    }
}
#[test]
fn legacy_sse_flushes_endpoint_and_jsonrpc_response() {
    let t = tempfile::tempdir().unwrap();
    let (port, _child) = start_isolated_http(t.path());
    let mut sock = TcpStream::connect(("127.0.0.1", port)).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
    write!(sock,"GET /sse HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: text/event-stream\r\nAuthorization: Bearer {TOKEN}\r\n\r\n").unwrap();
    sock.flush().unwrap();
    let mut reader = BufReader::new(sock);
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    assert!(first.starts_with("HTTP/1.1 200"));
    let mut endpoint = None;
    for _ in 0..20 {
        let mut l = String::new();
        assert_ne!(reader.read_line(&mut l).unwrap(), 0);
        if let Some(v) = l.trim().strip_prefix("data: /messages/") {
            endpoint = Some(format!("/messages/{v}"));
            break;
        }
    }
    let endpoint = endpoint.expect("first SSE event must flush without another request");
    let posted = http(
        port,
        &endpoint,
        Some(TOKEN),
        Some(&rpc(42, "ping", json!({}))),
    )
    .unwrap();
    assert!(posted.starts_with("HTTP/1.1 202"));
    for _ in 0..8 {
        let mut l = String::new();
        assert_ne!(reader.read_line(&mut l).unwrap(), 0);
        if let Some(v) = l.trim().strip_prefix("data: ") {
            let val: Value = serde_json::from_str(v).unwrap();
            assert_eq!(val["id"], 42);
            assert!(val["result"].is_object());
            return;
        }
    }
    panic!("no SSE result")
}
#[test]
fn file_link_is_single_file_and_pinned_to_contents() {
    let t = tempfile::tempdir().unwrap();
    let (port, _child) = start_isolated_http(t.path());
    let f = t.path().join("work/data.txt");
    fs::write(&f, "release-specific content").unwrap();
    let out = http(
        port,
        "/mcp",
        Some(TOKEN),
        Some(&call(1, "get_file_url", json!({"path":"data.txt"}))),
    )
    .unwrap();
    let body = out.split_once("\r\n\r\n").unwrap().1;
    let msg: Value = serde_json::from_str(body).unwrap();
    let result = result(&msg);
    let url = result["url"].as_str().unwrap();
    let path = url
        .strip_prefix(&format!("http://127.0.0.1:{port}"))
        .unwrap();
    let get = http(port, path, None, None).unwrap();
    assert!(get.starts_with("HTTP/1.1 200") && get.ends_with("release-specific content"));
    fs::write(&f, "different version").unwrap();
    assert!(
        http(port, path, None, None)
            .unwrap()
            .starts_with("HTTP/1.1 404")
    );
}
