//! Exercise a fresh local stdio process, never an installed service or project.
#[path = "support/mcp_stdio.rs"]
mod mcp_stdio;
use serde_json::{Value as V, json};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_OpenNotionBridge-Rust");

fn rpc(id: usize, method: &str, params: V) -> V {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}
fn get(id: usize, name: &str, arguments: V) -> V {
    rpc(
        id,
        "prompts/get",
        json!({"name":name,"arguments":arguments}),
    )
}
fn invoke(requests: Vec<V>, disabled: &[&str]) -> Vec<V> {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.json");
    let ws = dir.path().join("project");
    fs::create_dir(&ws).unwrap();
    let original = json!({
        "mode":"safe","workspaces":{"demo":ws},"default_workspace":"demo",
        "tunnel_mode":"none","disabled_tools":disabled
    })
    .to_string();
    fs::write(&cfg, &original).unwrap();
    let mut child = Command::new(BIN)
        .arg("--stdio")
        .arg("--config")
        .arg(&cfg)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        for request in requests {
            writeln!(input, "{request}").unwrap();
        }
    });
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read_to_string(cfg).unwrap(), original);
    assert_eq!(fs::read_dir(ws).unwrap().count(), 0);
    // Previewing a prompt is not a tool call. Do not retain its arguments.
    let log = dir.path().join(".bridge-rust-state/activity.jsonl");
    assert!(!log.exists() || fs::read(log).unwrap().is_empty());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(!stdout.contains(dir.path().to_str().unwrap()));
    stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn prompt_data(response: &V) -> V {
    assert_eq!(response["result"]["messages"].as_array().unwrap().len(), 1);
    let msg = &response["result"]["messages"][0];
    assert_eq!(msg["role"], "user");
    assert_eq!(msg["content"]["type"], "text");
    let text = msg["content"]["text"].as_str().unwrap();
    assert!(text.starts_with("Только чтение"));
    serde_json::from_str(text.lines().last().unwrap()).unwrap()
}

#[test]
fn prompts_negotiate_only_existing_versions_and_keep_the_catalog_in_one_page() {
    for version in ["2024-11-05", "2025-03-26", "2025-06-18", "future-version"] {
        let out = invoke(
            vec![
                rpc(
                    1,
                    "initialize",
                    json!({"protocolVersion":version,"capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}),
                ),
                json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
                json!({"jsonrpc":"2.0","id":"list","method":"prompts/list"}),
                rpc(3, "prompts/list", json!({"_meta":{"progressToken":1}})),
                rpc(4, "prompts/list", json!({"cursor":"no-next-page"})),
            ],
            &[],
        );
        assert_eq!(out.len(), 4);
        let info = &out[0]["result"];
        assert_eq!(
            info["protocolVersion"],
            if version == "future-version" {
                "2025-06-18"
            } else {
                version
            }
        );
        assert_eq!(info["capabilities"]["prompts"]["listChanged"], false);
        assert_eq!(info["capabilities"]["tools"]["listChanged"], false);
        assert_eq!(out[1]["id"], "list");
        assert_eq!(out[1]["result"], out[2]["result"]);
        assert!(out[1]["result"].get("nextCursor").is_none());
        assert_eq!(out[3]["error"]["code"], -32602);
    }
}

#[test]
fn preview_all_templates_and_check_their_tool_contracts_without_reading_files() {
    let focus = "имена с кавычками: «заказ», \"тест\"";
    let out = invoke(
        vec![
            rpc(1, "prompts/list", json!({})),
            rpc(2, "tools/list", json!({})),
            get(
                3,
                "project_brief",
                json!({"path":"@demo/новый проект","focus":focus}),
            ),
            get(4, "review_changes", json!({"path":".","scope":"staged"})),
            get(
                5,
                "trace_symbol",
                json!({"definition_path":"src\\lib.py","symbol":"Model.load","scan_root":"src"}),
            ),
            get(
                6,
                "review_document",
                json!({"path":"чертёж.PDF","pages":"1,3-5","focus":focus}),
            ),
            get(7, "resume_checkpoint", json!({"query":"графика"})),
            get(8, "review_changes", json!({"path":"."})),
            get(9, "review_document", json!({"path":"file.pdf"})),
            rpc(10, "prompts/get", json!({"name":"resume_checkpoint"})),
            get(11, "review_document", json!({"path":"book.xlsx"})),
            get(
                12,
                "resume_checkpoint",
                json!({"project":"src","item":"регрессия"}),
            ),
        ],
        &[],
    );
    let prompts = out[0]["result"]["prompts"].as_array().unwrap();
    let tools = out[1]["result"]["tools"].as_array().unwrap();
    let mut unique = BTreeSet::new();
    for p in prompts {
        assert!(unique.insert(p["name"].as_str().unwrap()));
        assert!(p["title"].is_string() && p["description"].is_string());
        assert!(
            p["arguments"]
                .as_array()
                .unwrap()
                .iter()
                .all(|arg| arg["name"].is_string()
                    && arg["description"].is_string()
                    && arg["required"].is_boolean())
        );
    }
    for name in [
        "project_brief",
        "review_changes",
        "trace_symbol",
        "review_document",
        "resume_checkpoint",
    ] {
        assert!(unique.contains(name));
    }
    for response in &out[2..] {
        let data = prompt_data(response);
        for (name, args) in data["initial_requests"].as_object().unwrap() {
            let tool = tools.iter().find(|t| t["name"] == name.as_str()).unwrap();
            assert_eq!(tool["annotations"]["readOnlyHint"], true);
            let schema = &tool["inputSchema"];
            for k in args.as_object().unwrap().keys() {
                assert!(schema["properties"].get(k).is_some(), "{name}.{k}");
            }
            for k in schema["required"].as_array().unwrap() {
                assert!(args.get(k.as_str().unwrap()).is_some(), "{name}.{k}");
            }
        }
    }
    assert_eq!(prompt_data(&out[2])["focus"], focus);
    assert_eq!(
        prompt_data(&out[3])["initial_requests"]["git_diff"]["staged"],
        true
    );
    assert_eq!(
        prompt_data(&out[4])["initial_requests"]["find_references"]["definition_path"],
        "@demo/src/lib.py"
    );
    assert_eq!(
        prompt_data(&out[5])["initial_requests"]["read_document"]["pages"],
        "1,3-5"
    );
    assert_eq!(
        prompt_data(&out[6])["initial_requests"]["resume_work"],
        json!({"project":"@demo","compact":true,"query":"графика"})
    );
    assert_eq!(
        prompt_data(&out[7])["initial_requests"]["git_diff"]["staged"],
        false
    );
    assert_eq!(
        prompt_data(&out[8])["initial_requests"]["read_document"]["pages"],
        "1"
    );
    assert_eq!(
        prompt_data(&out[9])["initial_requests"]["resume_work"],
        json!({"project":"@demo","compact":true})
    );
    assert!(
        prompt_data(&out[10])["initial_requests"]["read_document"]
            .get("pages")
            .is_none()
    );
    assert_eq!(
        prompt_data(&out[11])["initial_requests"]["resume_work"]["item"],
        "регрессия"
    );
}

#[test]
fn prompts_honor_disabled_tools_both_during_discovery_and_preview() {
    let out = invoke(
        vec![
            rpc(1, "prompts/list", json!({})),
            get(2, "review_document", json!({"path":"file.pdf"})),
            get(3, "review_changes", json!({"path":"."})),
            get(4, "project_brief", json!({"path":"."})),
        ],
        &["read_document", "git_diff"],
    );
    let list = out[0]["result"]["prompts"].as_array().unwrap();
    assert!(
        !list
            .iter()
            .any(|p| p["name"] == "review_document" || p["name"] == "review_changes")
    );
    assert_eq!(out[1]["error"]["code"], -32602);
    assert_eq!(out[2]["error"]["code"], -32602);
    assert_eq!(
        prompt_data(&out[3])["initial_requests"]["list_directory"]["path"],
        "@demo"
    );
}

#[test]
fn prompt_validation_is_bounded_and_reports_the_request_that_needs_correction() {
    let out = invoke(
        vec![
            rpc(0, "prompts/get", json!({})),
            get(1, "not-a-template", json!({})),
            get(2, "project_brief", json!({})),
            get(
                3,
                "project_brief",
                json!({"path":"." ,"extra":"not-echoed"}),
            ),
            get(4, "project_brief", json!({"path":true})),
            get(5, "review_changes", json!({"path":".","scope":"both"})),
            get(6, "resume_checkpoint", json!({"query":"a","item":"b"})),
            get(7, "resume_checkpoint", json!({"item":"  "})),
            get(8, "review_document", json!({"path":"a.xlsx","pages":"1"})),
            get(9, "review_document", json!({"path":"a.pdf","pages":"5-3"})),
            get(
                10,
                "review_document",
                json!({"path":"a.pdf","pages":"1-200,230"}),
            ),
            get(11, "review_document", json!({"path":"a.pdf","pages":"0"})),
            get(
                12,
                "trace_symbol",
                json!({"definition_path":"lib.py","symbol":"load()","scan_root":"."}),
            ),
            get(
                13,
                "trace_symbol",
                json!({"definition_path":"other/lib.py","symbol":"load","scan_root":"src"}),
            ),
            get(14, "project_brief", json!({"path":"@unknown/path"})),
            get(
                15,
                "project_brief",
                json!({"path":".","focus":"ф".repeat(257)}),
            ),
            get(
                16,
                "project_brief",
                json!({"path":".","focus":"два\nабзаца"}),
            ),
            get(17, "project_brief", json!({"path":"C:\\work"})),
            get(18, "project_brief", json!([])),
            get(19, "review_document", json!({"path":"."})),
            get(20, "review_document", json!({"path":"@demo/"})),
        ],
        &[],
    );
    assert_eq!(out.len(), 21);
    for (i, response) in out.iter().enumerate() {
        assert_eq!(response["id"], i, "{response}");
        assert_eq!(response["error"]["code"], -32602, "{response}");
        let msg = response["error"]["message"].as_str().unwrap();
        assert!(!msg.is_empty() && !msg.contains("not-echoed"));
        assert!(response.get("result").is_none());
    }
}

#[test]
fn read_schemas_explain_offsets_and_bounds_without_changing_execution() {
    let out = invoke(vec![rpc(1, "tools/list", json!({}))], &[]);
    let tools = out[0]["result"]["tools"].as_array().unwrap();
    let props = |name: &str| {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        &tool["inputSchema"]["properties"]
    };
    for (name, field, default, maximum) in [
        ("read_file", "offset", 1, 10_000_000),
        ("read_document", "offset_chars", 0, 16_000_000),
        ("search_code", "offset", 0, 16_777_216),
        ("resume_work", "offset", 0, 1_000_000),
    ] {
        let spec = &props(name)[field];
        assert_eq!(spec["minimum"], 0);
        assert_eq!(spec["default"], default);
        assert_eq!(spec["maximum"], maximum);
        assert!(spec["description"].is_string());
    }
    assert_eq!(props("read_multiple_files")["paths"]["maxItems"], 16);
    let search = props("search_code");
    assert_eq!(search["max_results"]["minimum"], 0);
    assert_eq!(search["max_results"]["maximum"], 1000);
    assert_eq!(search["case"]["default"], "smart");
    assert_eq!(search["path"]["default"], ".");
    assert_eq!(search["regex"]["default"], true);
    assert_eq!(search["compact"]["default"], false);
    let resume = props("resume_work");
    assert_eq!(resume["project"]["default"], ".");
    assert_eq!(resume["item"]["type"], "string");
    assert_eq!(resume["query"]["type"], "string");
    assert_eq!(resume["compact"]["default"], false);
    assert_eq!(resume["limit"]["maximum"], 12);
}

#[test]
fn preview_examples_round_trip_through_read_only_tools_on_an_isolated_project() {
    // Tool names below are fixed by the test. Preview text is never executed.
    let previews = invoke(
        vec![
            get(1, "project_brief", json!({"path":"."})),
            get(
                2,
                "trace_symbol",
                json!({"definition_path":"board.py","symbol":"load","scan_root":"."}),
            ),
            get(3, "review_document", json!({"path":"текст.txt"})),
            get(4, "resume_checkpoint", json!({"query":"задача"})),
        ],
        &[],
    );
    let temp = tempfile::tempdir().unwrap();
    let ws = temp.path().join("demo");
    fs::create_dir(&ws).unwrap();
    let cfg = temp.path().join("config.json");
    fs::write(
        &cfg,
        json!({
            "mode":"safe", "workspaces":{"demo":ws}, "default_workspace":"demo",
            "readonly_workspaces":["demo"], "tunnel_mode":"none", "allow_shell":false
        })
        .to_string(),
    )
    .unwrap();
    let code = "def load(): return 10\nanswer = load()\n";
    let prose = "Пример без запуска кода.";
    fs::write(ws.join("board.py"), code).unwrap();
    fs::write(ws.join("текст.txt"), prose).unwrap();
    let verify = |index: usize, tool: &str| -> V {
        let data = prompt_data(&previews[index]);
        let args = &data["initial_requests"][tool];
        assert!(args.is_object());
        let reply = mcp_stdio::request(&cfg, tool, args.clone());
        assert_eq!(reply["isError"], false, "{reply}");
        serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    assert_eq!(
        verify(0, "list_directory")["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let links = verify(1, "find_references");
    assert_eq!(links["matches"][0]["line"], 2);
    assert_eq!(links["matches"][0]["kind"], "call");
    let document = verify(2, "read_document");
    assert_eq!(document["text"], prose);
    assert_eq!(document["total_chars"], prose.chars().count());
    assert_eq!(document["returned_chars"], prose.chars().count());
    assert_eq!(document["offset_chars"], 0);
    assert_eq!(document["truncated"], false);
    assert_eq!(document["next_offset_chars"], V::Null);
    let doc_preview = previews[2]["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(doc_preview.contains("next_offset_chars"));
    assert!(doc_preview.contains("has_extractable_text"));
    let resume = verify(3, "resume_work");
    assert_eq!(resume["total"], 0);
    assert_eq!(resume["items"], json!([]));
    assert_eq!(fs::read_to_string(ws.join("board.py")).unwrap(), code);
    assert_eq!(fs::read_to_string(ws.join("текст.txt")).unwrap(), prose);
}
