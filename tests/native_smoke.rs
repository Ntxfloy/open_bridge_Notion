//! Black-box tests call the built Rust executable. They never start Python, a public tunnel or the installed bridge.
use serde_json::{Value, json};
use std::collections::BTreeSet;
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
    let profile = json!({
        "token": TOKEN,
        "mode": "developer",
        "workspaces": {"test": w},
        "default_workspace": "test",
        "mcp_port": port,
        "dashboard_port": dashboard,
        "tunnel_mode": "none",
        "kompas_live": false,
        "open_dashboard_on_start": false,
        "allow_screen_capture": false,
        "allow_shell": false
    });
    fs::write(&f, serde_json::to_vec(&profile).unwrap()).unwrap();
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
            .current_dir(cfg.parent().unwrap())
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
fn native_exe_self_test_runs_to_completion() {
    let temp = tempfile::tempdir().unwrap();
    let out = Command::new(BIN)
        .current_dir(temp.path())
        .arg("--self-test")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "--self-test failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("PASS native self-test"));
}

#[test]
fn stdio_catalog_reports_enabled_unique_tools_and_valid_schemas() {
    let t = tempfile::tempdir().unwrap();
    let cfg = config(t.path(), 18877, 18876);
    // Product additions should not break a hard-coded count. Check the actual names,
    // uniqueness, and consistency of discovery with status, including a filtered profile.
    let mut baseline = None;
    for filtered in [false, true] {
        if filtered {
            let mut profile: Value = serde_json::from_slice(&fs::read(&cfg).unwrap()).unwrap();
            profile["disabled_tools"] = json!(["notify", "find_files"]);
            fs::write(&cfg, serde_json::to_vec(&profile).unwrap()).unwrap();
        }
        let replies = invoke(
            &cfg,
            &[
                rpc(1, "tools/list", json!({})),
                call(2, "get_status", json!({})),
            ],
        );
        assert_eq!(replies.len(), 2);
        let tools = replies[0]["result"]["tools"].as_array().unwrap();
        let status = result(&replies[1]);
        assert_eq!(status["tools"], tools.len());
        let mut names = BTreeSet::new();
        for tool in tools {
            let name = tool["name"].as_str().unwrap();
            assert!(
                !name.trim().is_empty() && names.insert(name.to_owned()),
                "{name}"
            );
            assert!(
                tool["description"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty()),
                "{name}: missing description"
            );
            let schema = &tool["inputSchema"];
            assert_eq!(schema["type"], "object", "{name}");
            let props = schema["properties"].as_object().unwrap();
            for key in schema["required"].as_array().unwrap() {
                assert!(props.contains_key(key.as_str().unwrap()), "{name}: {key}");
            }
        }
        for core in [
            "get_status",
            "read_file",
            "read_document",
            "search_code",
            "resume_work",
        ] {
            assert!(names.contains(core), "missing {core}");
        }
        for added in ["notify", "find_files"] {
            assert_eq!(names.contains(added), !filtered, "{added}");
        }
        if let Some(expected) = &baseline {
            assert_eq!(&names, expected);
        } else {
            names.remove("notify");
            names.remove("find_files");
            baseline = Some(names);
        }
    }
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
    // This small read_to_string client is not a chunked HTTP decoder. Ask
    // tiny_http for identity so framing cannot split a multibyte character.
    write!(
        sock,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json, text/event-stream\r\nContent-Type: application/json\r\nContent-Length: {}\r\nTE: identity\r\nConnection: TE, close\r\n",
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
    let (port, dash, _child) = start_isolated_http(t.path());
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

fn start_isolated_http(t: &Path) -> (u16, u16, ChildGuard) {
    // Two distinct loopback ports per child. A simultaneous test suite may
    // claim one in the release-to-bind gap: only retry explicit bind failures.
    let stderr = t.join("server.log");
    let until = Instant::now() + Duration::from_secs(12);
    let mut retries = 2;
    loop {
        let s = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let d = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = s.local_addr().unwrap().port();
        let dash = d.local_addr().unwrap().port();
        let cfg = config(t, port, dash);
        let mut cmd = Command::new(BIN);
        cmd.args(["--serve", "--config"])
            .arg(cfg)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(&stderr).unwrap())
            .current_dir(t);
        drop((s, d));
        let mut child = ChildGuard(cmd.spawn().unwrap());
        // Never send a request based on the port alone: require this child
        // to confirm it has bound both listeners.
        let banner = format!("MCP: http://127.0.0.1:{port}/mcp");
        loop {
            let status = child.0.try_wait().unwrap();
            let log = fs::read_to_string(&stderr).unwrap();
            if let Some(status) = status {
                if retries > 0
                    && (log.contains(&format!("MCP port {port} unavailable:"))
                        || log.contains(&format!("dashboard port {dash} unavailable:")))
                {
                    retries -= 1;
                    break;
                }
                panic!("service exited ({status}) on {port}/{dash}: {log}");
            }
            if log.contains(&banner)
                && http(port, "/healthz", None, None).is_ok_and(|s| s.starts_with("HTTP/1.1 200"))
            {
                return (port, dash, child);
            }
            assert!(
                Instant::now() < until,
                "startup time limit on {port}/{dash}: {log}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}
#[test]
fn legacy_sse_flushes_endpoint_and_jsonrpc_response() {
    let t = tempfile::tempdir().unwrap();
    let (port, _, _child) = start_isolated_http(t.path());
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
    let (port, _, _child) = start_isolated_http(t.path());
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
