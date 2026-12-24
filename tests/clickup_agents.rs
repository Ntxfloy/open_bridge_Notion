use serde_json::{Value as V, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

fn rpc(id: u64, method: &str, params: V) -> V {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

fn call(id: u64, name: &str, args: V) -> V {
    rpc(id, "tools/call", json!({"name":name,"arguments":args}))
}

fn write_cfg(dir: &Path) -> std::path::PathBuf {
    let p = dir.join("cfg.json");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let cfg = json!({
        "dashboard_port": 19876,
        "mcp_port": 19877,
        "token": "nb_test_clickup_agents_token_0123456789abcdef",
        "mode": "agent",
        "workspaces": { "proj": ws.to_string_lossy() },
        "default_workspace": "proj",
        "tunnel_mode": "none",
        "disabled_tools": []
    });
    std::fs::write(&p, serde_json::to_vec(&cfg).unwrap()).unwrap();
    p
}

fn run_stdio(cfg: &Path, db_path: &Path, script: &Path, reqs: &[V]) -> Vec<V> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_OpenNotionBridge-Rust"))
        .args(["--stdio", "--config"])
        .arg(cfg)
        .env("CUA_DB", db_path)
        .env("CLICKUP_AGENTS_SCRIPT", script)
        .env("CUA_NO_BRIDGE_AUTOSTART", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn OpenNotionBridge-Rust --stdio");

    let mut stdin = child.stdin.take().unwrap();
    for r in reqs {
        writeln!(stdin, "{}", serde_json::to_string(r).unwrap()).unwrap();
    }
    drop(stdin);

    let reader = BufReader::new(child.stdout.take().unwrap());
    let mut out = Vec::new();
    for line in reader.lines() {
        let l = line.unwrap();
        if !l.trim().is_empty() {
            out.push(serde_json::from_str::<V>(&l).unwrap());
        }
    }
    let st = child.wait().unwrap();
    assert!(st.success(), "stdio exited with {st:?}");
    out
}

fn payload(reply: &V) -> V {
    assert_ne!(reply["result"]["isError"], true, "tool error: {reply}");
    let txt = reply["result"]["content"][0]["text"]
        .as_str()
        .expect("missing tool text content");
    serde_json::from_str(txt).expect("tool content should be JSON")
}

#[test]
fn clickup_agents_tools_end_to_end_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = write_cfg(dir.path());
    let db = dir.path().join("test_cua.sqlite");
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("ClickUpAgents")
        .join("agent.cjs");
    assert!(script.is_file(), "missing {}", script.display());
    let ws = "1500560000010452";

    let reqs = vec![
        rpc(
            1,
            "initialize",
            json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}),
        ),
        rpc(2, "tools/list", json!({})),
        rpc(
            3,
            "prompts/get",
            json!({"name":"clickup_subagents","arguments":{"workspace":ws}}),
        ),
        call(
            4,
            "clickup_manage_agent_role",
            json!({"action":"seed","workspace":ws}),
        ),
        call(
            5,
            "clickup_manage_agent_role",
            json!({"action":"create","workspace":ws,"name":"ГОСТ Аудитор","slug":"gost","instructions":"Проверяй ГОСТ 2.311-68","tags":["gost"]}),
        ),
        call(
            6,
            "clickup_manage_agent_role",
            json!({"action":"update","workspace":ws,"role":"gost","constraints":"Только факты"}),
        ),
        call(7, "clickup_list_agent_roles", json!({"workspace":ws})),
        call(
            8,
            "clickup_list_agent_roles",
            json!({"workspace":ws,"role":"gost"}),
        ),
        call(
            9,
            "clickup_manage_agent_memory",
            json!({"action":"add","workspace":ws,"scope":"workspace","kind":"fact","content":"Устаревший порт 1111","pinned":true}),
        ),
        call(
            10,
            "clickup_manage_agent",
            json!({"action":"link","workspace":ws,"chat":"7022000134458279474","name":"Тест связи","note":"Связанный чат"}),
        ),
        call(
            11,
            "clickup_manage_agent",
            json!({"action":"note","workspace":ws,"target":"7022000134458279474","note":"Обновлённая заметка"}),
        ),
        call(
            12,
            "clickup_manage_agent",
            json!({"action":"summary","workspace":ws,"target":"7022000134458279474","note":"Вернул BRG-71-95"}),
        ),
        call(
            13,
            "clickup_manage_agent",
            json!({"action":"export_md","workspace":ws,"target":"gost"}),
        ),
        call(
            14,
            "clickup_manage_agent",
            json!({"action":"set_config","workspace":ws,"max_slots":5}),
        ),
        call(15, "clickup_agent_capabilities", json!({"workspace":ws})),
        call(16, "clickup_list_agents", json!({"workspace":ws})),
        call(
            17,
            "clickup_spawn_agent",
            json!({"workspace":ws,"name":"Исследователь-1","role":"researcher","prompt":"Проверь архитектуру","key":"k-spawn-1","wait":false}),
        ),
    ];

    let replies = run_stdio(&cfg, &db, &script, &reqs);
    assert_eq!(replies.len(), reqs.len());

    let instr = replies[0]["result"]["instructions"].as_str().unwrap();
    assert!(
        instr.contains("clickup_*"),
        "missing clickup_* instructions"
    );
    assert!(instr.contains("clickup_agent_capabilities"));

    let tools = replies[1]["result"]["tools"].as_array().unwrap();
    for expected in [
        "clickup_agent_capabilities",
        "clickup_list_agents",
        "clickup_spawn_agent",
        "clickup_send_agent",
        "clickup_clone_agent",
        "clickup_wait_agent",
        "clickup_get_agent_result",
        "clickup_sync_agent_chat",
        "clickup_list_agent_roles",
        "clickup_manage_agent_role",
        "clickup_search_agent_memory",
        "clickup_manage_agent_memory",
        "clickup_manage_agent",
    ] {
        let t = tools
            .iter()
            .find(|t| t["name"] == expected)
            .unwrap_or_else(|| panic!("missing tool {expected}"));
        assert!(
            t["description"]
                .as_str()
                .unwrap()
                .contains("[ClickUp Brain only]"),
            "tool {expected} missing ClickUp-only tag"
        );
    }

    let prompt_txt = replies[2]["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(prompt_txt.contains("clickup_agent_capabilities"));

    assert_eq!(payload(&replies[3])["created"].as_array().unwrap().len(), 5);
    assert_eq!(payload(&replies[5])["version"], 2);
    assert_eq!(payload(&replies[6])["total"], 6);
    assert_eq!(
        payload(&replies[7])["versions"].as_array().unwrap().len(),
        2
    );

    let mem_id = payload(&replies[8])["id"].as_str().unwrap().to_owned();
    assert!(
        payload(&replies[12])["markdown"]
            .as_str()
            .unwrap()
            .contains("# Роль: ГОСТ Аудитор")
    );
    assert_eq!(payload(&replies[13])["maxSlots"], 5);
    let caps = payload(&replies[14]);
    assert_eq!(caps["platform"], "clickup");
    assert_eq!(caps["workspace"], ws);
    assert_eq!(caps["maxSlots"], 5);
    assert_eq!(caps["schema"], 3);

    let list = payload(&replies[15]);
    assert_eq!(list["platform"], "clickup");
    assert_eq!(list["total"], 1);
    assert_eq!(list["agents"][0]["platform"], "clickup");
    assert_eq!(list["agents"][0]["workspace"], ws);

    let spawned = payload(&replies[16]);
    assert_eq!(spawned["platform"], "clickup");
    assert_eq!(spawned["queued"], true);
    let run_id = spawned["run"]["runId"].as_str().unwrap().to_owned();

    // Second batch: clone busy agent, supersede memory, FTS5 search, wait timeout check, cancel run.
    let reqs2 = vec![
        call(
            20,
            "clickup_clone_agent",
            json!({"workspace":ws,"agent":"Исследователь-1","name":"Исследователь-2"}),
        ),
        call(
            21,
            "clickup_manage_agent_memory",
            json!({"action":"supersede","workspace":ws,"memory_id":mem_id,"content":"Актуальный порт 38761"}),
        ),
        call(
            22,
            "clickup_search_agent_memory",
            json!({"workspace":ws,"query":"1111"}),
        ),
        call(
            23,
            "clickup_search_agent_memory",
            json!({"workspace":ws,"query":"38761"}),
        ),
        call(
            24,
            "clickup_manage_agent_memory",
            json!({"action":"list","workspace":ws}),
        ),
        call(
            25,
            "clickup_wait_agent",
            json!({"workspace":ws,"target":run_id,"timeout_sec":1}),
        ),
        call(
            26,
            "clickup_manage_agent",
            json!({"action":"cancel","workspace":ws,"target":run_id}),
        ),
        call(
            27,
            "clickup_send_agent",
            json!({"workspace":ws,"agent":"https://app.clickup.com/999999999/ai/brain?conversationId=7022033020497764275","prompt":"mismatch"}),
        ),
    ];
    let replies2 = run_stdio(&cfg, &db, &script, &reqs2);
    let cloned = payload(&replies2[0]);
    assert_eq!(cloned["cloned"], true);
    assert_eq!(cloned["platform"], "clickup");
    assert_eq!(cloned["agent"]["roleSlug"], "researcher");
    assert_eq!(payload(&replies2[2])["total"], 0);
    assert!(payload(&replies2[3])["total"].as_u64().unwrap() >= 1);
    assert_eq!(payload(&replies2[4])["total"], 2);
    let waited = payload(&replies2[5]);
    assert_eq!(waited["done"], false);
    assert_eq!(waited["still_running"], true);
    assert_eq!(payload(&replies2[6])["status"], "cancelled");
    assert_eq!(replies2[7]["result"]["isError"], true);
    assert!(
        replies2[7]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("workspace mismatch")
    );
}
