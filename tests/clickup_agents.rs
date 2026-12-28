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

fn run_stdio(cfg: &Path, db_path: &Path, archive_dir: &Path, script: &Path, reqs: &[V]) -> Vec<V> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_OpenNotionBridge-Rust"))
        .args(["--stdio", "--config"])
        .arg(cfg)
        .env("CUA_DB", db_path)
        .env("CUA_ARCHIVE_DIR", archive_dir)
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
    let arch = dir.path().join("archive");
    std::fs::create_dir_all(&arch).unwrap();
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

    let replies = run_stdio(&cfg, &db, &arch, &script, &reqs);
    assert_eq!(replies.len(), reqs.len());

    let instr = replies[0]["result"]["instructions"].as_str().unwrap();
    assert!(
        instr.contains("clickup_*"),
        "missing clickup_* instructions"
    );
    assert!(instr.contains("clickup_agent_capabilities"));
    assert!(instr.contains("clickup_sleep_wait"));

    let tools = replies[1]["result"]["tools"].as_array().unwrap();
    for expected in [
        "clickup_agent_capabilities",
        "clickup_sleep_wait",
        "clickup_notify_parent",
        "clickup_steer_agent",
        "clickup_mission",
        "clickup_list_agents",
        "clickup_close_agent",
        "clickup_reopen_agent",
        "clickup_list_tabs",
        "clickup_spawn_batch",
        "clickup_wait_all",
        "clickup_delegate",
        "clickup_handoff",
        "clickup_preflight",
        "clickup_recover",
        "clickup_diagnostics",
        "clickup_budget",
        "clickup_pipeline",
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

    for (tool, fields) in [
        (
            "clickup_sleep_wait",
            &[
                "mission_id",
                "watch_only",
                "since_seq",
                "since_timestamp",
                "ack_ids",
            ][..],
        ),
        ("clickup_notify_parent", &["mission_id", "run_id"][..]),
        (
            "clickup_mission",
            &["admin", "min_minutes", "max_minutes", "mission_id"][..],
        ),
    ] {
        let schema =
            &tools.iter().find(|t| t["name"] == tool).unwrap()["inputSchema"]["properties"];
        for &field in fields {
            assert!(schema.get(field).is_some(), "missing {tool}.{field}");
        }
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
    assert_eq!(caps["schema"], 7);
    assert!(caps["resources"]["holdNew"].is_boolean());

    let list = payload(&replies[15]);
    assert_eq!(list["platform"], "clickup");
    assert_eq!(list["total"], 1);
    assert_eq!(list["agents"][0]["platform"], "clickup");
    assert_eq!(list["agents"][0]["workspace"], ws);

    let spawned = payload(&replies[16]);
    assert_eq!(spawned["platform"], "clickup");
    assert_eq!(spawned["queued"], true);
    let run_id = spawned["run"]["runId"].as_str().unwrap().to_owned();

    let dispatch = run_stdio(&cfg, &db, &arch, &script, &[
        call(80,"clickup_preflight",json!({"workspace":ws})),
        call(81,"clickup_budget",json!({"workspace":ws,"credits_per_run":3})),
        call(82,"clickup_wait_all",json!({"workspace":ws,"run_ids":[run_id],"timeout_sec":0})),
    ]);
    assert_eq!(payload(&dispatch[0])["fresh"], false);
    assert_eq!(payload(&dispatch[1])["credits_per_run"], 3);
    assert_eq!(payload(&dispatch[2])["done"], false);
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
        call(
            28,
            "clickup_manage_agent",
            json!({"action":"set_config","workspace":ws,"max_slots":0}),
        ),
        call(
            29,
            "clickup_notify_parent",
            json!({"workspace":ws,"agent":"Исследователь-1","kind":"ping","priority":"high","message":"PING-CHECK-99"}),
        ),
        call(
            30,
            "clickup_sleep_wait",
            json!({"workspace":ws,"timeout_sec":2}),
        ),
        call(
            31,
            "clickup_steer_agent",
            json!({"workspace":ws,"agent":"Исследователь-1","message":"Добавь ещё проверку границ"}),
        ),
        call(
            32,
            "clickup_mission",
            json!({"action":"start","workspace":ws,"goal":"Ночной прогон","admin":"101","max_minutes":90,"min_minutes":0,"max_turns":10,"check_interval_sec":30}),
        ),
        call(
            33,
            "clickup_mission",
            json!({"action":"tick","workspace":ws}),
        ),
        call(
            34,
            "clickup_mission",
            json!({"action":"complete","workspace":ws,"note":"Готово"}),
        ),
        call(
            35,
            "clickup_manage_agent",
            json!({"action":"sync_archive","workspace":ws}),
        ),
    ];
    let replies2 = run_stdio(&cfg, &db, &arch, &script, &reqs2);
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
    assert_eq!(payload(&replies2[8])["unlimitedSlots"], true);
    assert_eq!(payload(&replies2[9])["kind"], "ping");
    let sleep_res = payload(&replies2[10]);
    assert_eq!(sleep_res["woke_by"], "ping");
    assert!(
        sleep_res["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["message"] == "PING-CHECK-99")
    );
    assert_eq!(payload(&replies2[11])["state"], "pending");
    let mission = payload(&replies2[12]);
    assert_eq!(mission["state"], "active");
    assert_eq!(mission["adminChat"], "101");
    assert_eq!(mission["maxHours"], 1.5);
    assert_eq!(mission["wakeState"], "waiting");
    assert_eq!(payload(&replies2[13])["turnsUsed"], 1);
    assert_eq!(payload(&replies2[14])["state"], "completed");
    let arch_res = payload(&replies2[15]);
    assert_eq!(arch_res["ok"], true);
    assert!(arch.join(ws).join("INDEX.md").is_file());
}

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn http_post_mcp(port: u16, token: &str, body: &V) -> V {
    use std::io::Read;
    let payload = serde_json::to_vec(body).unwrap();
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(20)))
        .unwrap();
    let req = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    stream.write_all(req.as_bytes()).unwrap();
    stream.write_all(&payload).unwrap();
    stream.flush().unwrap();
    let mut resp = String::new();
    stream.read_to_string(&mut resp).unwrap();
    let (_, body_txt) = resp.split_once("\r\n\r\n").expect("valid HTTP response");
    serde_json::from_str(body_txt.trim()).expect("valid JSON-RPC HTTP response")
}

#[test]
fn concurrent_http_sleep_wait_wakes_on_ping_without_deadlock() {
    let dir = tempfile::tempdir().unwrap();
    let ws_dir = dir.path().join("ws");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let dash_port = free_port();
    let mcp_port = free_port();
    let token = "nb_test_concurrent_clickup_token_0123456789abcdef";
    let cfg = dir.path().join("cfg.json");
    std::fs::write(
        &cfg,
        serde_json::to_vec(&json!({
            "dashboard_port": dash_port,
            "mcp_port": mcp_port,
            "token": token,
            "mode": "agent",
            "workspaces": { "proj": ws_dir.to_string_lossy() },
            "default_workspace": "proj",
            "tunnel_mode": "none",
            "disabled_tools": []
        }))
        .unwrap(),
    )
    .unwrap();
    let db = dir.path().join("concurrent.sqlite");
    let arch = dir.path().join("arch");
    std::fs::create_dir_all(&arch).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("ClickUpAgents")
        .join("agent.cjs");
    let mut child = Command::new(env!("CARGO_BIN_EXE_OpenNotionBridge-Rust"))
        .args(["--serve", "--config"])
        .arg(&cfg)
        .env("CUA_DB", &db)
        .env("CUA_ARCHIVE_DIR", &arch)
        .env("CLICKUP_AGENTS_SCRIPT", &script)
        .env("CUA_NO_BRIDGE_AUTOSTART", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn --serve");
    let start = std::time::Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", mcp_port)).is_err() {
        assert!(start.elapsed().as_secs() < 5, "server failed to bind");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let ws = "1500560000010452";
    let sleeper = std::thread::spawn(move || {
        let t0 = std::time::Instant::now();
        let rep = http_post_mcp(
            mcp_port,
            token,
            &call(
                1,
                "clickup_sleep_wait",
                json!({"workspace":ws,"timeout_sec":12}),
            ),
        );
        (t0.elapsed(), rep)
    });
    std::thread::sleep(std::time::Duration::from_millis(900));
    let ping = http_post_mcp(
        mcp_port,
        token,
        &call(
            2,
            "clickup_notify_parent",
            json!({"workspace":ws,"kind":"milestone","priority":"high","message":"WAKE-NOW-777"}),
        ),
    );
    let _ = payload(&ping);
    let (elapsed, sleep_rep) = sleeper.join().unwrap();
    let _ = child.kill();
    let _ = child.wait();
    let sleep_data = payload(&sleep_rep);
    assert_eq!(sleep_data["woke_by"], "ping", "sleep reply: {sleep_data}");
    assert!(
        elapsed.as_secs_f32() < 8.0,
        "sleep_wait took too long ({elapsed:?}), likely blocked!"
    );
}
