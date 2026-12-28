//! Native MCP bindings for ClickUpAgents v3 (role-based subagents, memory, old chat sync).
//! No user-specific paths are hardcoded; the script is discovered from config, env, or relative
//! to the executable / working directory.

use crate::project::{App, num, req, s};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value as V, json};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const BRIDGE_PORT: u16 = 38761;
const DEFAULT_CLI_TIMEOUT: Duration = Duration::from_secs(20);

fn is_decimal_id(val: &str) -> bool {
    let bytes = val.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 32
        && bytes[0].is_ascii_digit()
        && bytes[0] != b'0'
        && bytes.iter().all(u8::is_ascii_digit)
}

fn non_empty_str<'a>(v: &'a V, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(V::as_str)
        .map(str::trim)
        .filter(|x| !x.is_empty())
}

fn opt_existing_file(p: PathBuf) -> Option<PathBuf> {
    if p.is_file() { Some(p) } else { None }
}

fn resolve_script(cfg: &V) -> Result<PathBuf> {
    if let Some(raw) = non_empty_str(cfg, "clickup_agents_script") {
        let p = PathBuf::from(raw);
        if p.is_file() {
            return Ok(p);
        }
        bail!("clickup_agents_script does not exist: {}", p.display());
    }
    if let Ok(raw) = std::env::var("CLICKUP_AGENTS_SCRIPT") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Ok(p);
            }
            bail!("CLICKUP_AGENTS_SCRIPT does not exist: {}", p.display());
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent();
        for _ in 0..=4 {
            if let Some(d) = dir {
                if let Some(found) = opt_existing_file(d.join("ClickUpAgents").join("agent.cjs")) {
                    return Ok(found);
                }
                dir = d.parent();
            } else {
                break;
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir()
        && let Some(found) = opt_existing_file(cwd.join("ClickUpAgents").join("agent.cjs"))
    {
        return Ok(found);
    }
    for env_key in ["USERPROFILE", "HOME", "LOCALAPPDATA"] {
        if let Ok(base) = std::env::var(env_key)
            && !base.trim().is_empty()
            && let Some(found) =
                opt_existing_file(PathBuf::from(base).join("ClickUpAgents").join("agent.cjs"))
        {
            return Ok(found);
        }
    }
    bail!(
        "ClickUpAgents/agent.cjs not found. Place ClickUpAgents next to the bridge binary or set CLICKUP_AGENTS_SCRIPT / clickup_agents_script."
    )
}

fn clean_stderr(raw: &str) -> String {
    raw.lines()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.contains("ExperimentalWarning") && !t.contains("--trace-warnings")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse_cli_error(stdout: &str, stderr: &str, code: Option<i32>) -> anyhow::Error {
    for src in [stderr.trim(), stdout.trim()] {
        if let Ok(v) = serde_json::from_str::<V>(src)
            && let Some(msg) = v.get("error").and_then(V::as_str)
        {
            return anyhow::anyhow!("{msg}");
        }
    }
    let clean_err = clean_stderr(stderr);
    let detail = if !clean_err.is_empty() {
        clean_err
    } else {
        stdout.trim().chars().take(600).collect()
    };
    if detail.is_empty() {
        anyhow::anyhow!("ClickUpAgents exited with status {code:?}")
    } else {
        anyhow::anyhow!("{detail}")
    }
}

fn run_agent_cli(
    script: &Path,
    args: &[String],
    stdin_json: Option<&V>,
    timeout: Duration,
    expect_json: bool,
) -> Result<V> {
    let mut cmd = Command::new("node");
    cmd.arg(script)
        .args(args)
        .stdin(if stdin_json.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(parent) = script.parent() {
        cmd.current_dir(parent);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd
        .spawn()
        .context("failed to start Node.js for ClickUpAgents (is `node` on PATH?)")?;

    if let Some(payload) = stdin_json {
        let mut stdin = child
            .stdin
            .take()
            .context("failed to open stdin pipe for ClickUpAgents")?;
        let bytes = serde_json::to_vec(payload)?;
        stdin.write_all(&bytes)?;
        drop(stdin);
    }

    let out_pipe = child.stdout.take().context("missing stdout pipe")?;
    let err_pipe = child.stderr.take().context("missing stderr pipe")?;
    let out_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut r = out_pipe;
        let _ = r.read_to_end(&mut buf);
        buf
    });
    let err_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut r = err_pipe;
        let _ = r.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = out_handle.join();
            let _ = err_handle.join();
            bail!("ClickUpAgents CLI timed out after {}s", timeout.as_secs());
        }
        thread::sleep(Duration::from_millis(40));
    };

    let stdout_bytes = out_handle.join().unwrap_or_default();
    let stderr_bytes = err_handle.join().unwrap_or_default();
    let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();

    if !status.success() {
        return Err(parse_cli_error(&stdout, &stderr, status.code()));
    }
    if !expect_json {
        return Ok(json!({ "markdown": stdout }));
    }
    let trimmed = stdout.trim();
    serde_json::from_str::<V>(trimmed).with_context(|| {
        let preview: String = trimmed.chars().take(240).collect();
        format!("ClickUpAgents returned invalid JSON: {preview}")
    })
}

fn extract_workspace_from_url(val: &str) -> Option<String> {
    let rest = val.trim().strip_prefix("https://app.clickup.com/")?;
    let seg = rest.split(['/', '?', '#']).next()?;
    if is_decimal_id(seg) {
        Some(seg.to_owned())
    } else {
        None
    }
}

fn resolve_workspace(cfg: &V, a: &V, script: &Path) -> Result<String> {
    let mut url_ws: Option<String> = None;
    for key in ["agent", "target", "chat", "admin"] {
        if let Some(val) = non_empty_str(a, key)
            && let Some(found) = extract_workspace_from_url(val)
        {
            if let Some(prev) = &url_ws {
                ensure!(
                    prev == &found,
                    "workspace mismatch: ClickUp URLs refer to different workspaces ({prev} vs {found})"
                );
            } else {
                url_ws = Some(found);
            }
        }
    }
    let explicit_ws = non_empty_str(a, "workspace").map(ToOwned::to_owned);
    if let (Some(exp), Some(from_url)) = (&explicit_ws, &url_ws) {
        ensure!(
            exp == from_url,
            "workspace mismatch: argument workspace ({exp}) differs from ClickUp URL workspace ({from_url})"
        );
    }
    let candidate = explicit_ws
        .or(url_ws)
        .or_else(|| non_empty_str(cfg, "clickup_agents_workspace").map(ToOwned::to_owned))
        .or_else(|| {
            std::env::var("CLICKUP_AGENTS_WORKSPACE")
                .ok()
                .map(|x| x.trim().to_owned())
                .filter(|x| !x.is_empty())
        });
    let ws = match candidate {
        Some(w) => w,
        None => {
            let list = run_agent_cli(
                script,
                &["workspaces".to_owned()],
                None,
                DEFAULT_CLI_TIMEOUT,
                true,
            )?;
            list.get("workspaces")
                .and_then(V::as_array)
                .and_then(|arr| arr.first())
                .and_then(V::as_str)
                .map(ToOwned::to_owned)
                .context("workspace not provided and no existing workspace found in ClickUpAgents DB; pass `workspace`")?
        }
    };
    ensure!(
        is_decimal_id(&ws),
        "workspace must be a decimal digit string (e.g. \"1500560000010452\")"
    );
    Ok(ws)
}

fn bridge_running() -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], BRIDGE_PORT));
    TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok()
}

fn ensure_bridge(script: &Path) -> Result<bool> {
    if bridge_running() {
        return Ok(false);
    }
    if std::env::var("CUA_NO_BRIDGE_AUTOSTART").as_deref() == Ok("1") {
        return Ok(false);
    }
    let mut cmd = Command::new("node");
    cmd.arg(script)
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(parent) = script.parent() {
        cmd.current_dir(parent);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }
    cmd.spawn()
        .context("failed to auto-start ClickUpAgents bridge (`node agent.cjs serve`)")?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if bridge_running() {
            return Ok(true);
        }
        thread::sleep(Duration::from_millis(120));
    }
    Ok(false)
}

/// Best-effort bridge startup when `OpenNotionBridge-Rust.exe` starts serving.
/// Launches `node ClickUpAgents/agent.cjs serve` in the background if port 38761 is not listening.
pub fn ensure_bridge_on_start(cfg: &V) {
    if std::env::var("CUA_NO_BRIDGE_AUTOSTART").as_deref() == Ok("1") {
        return;
    }
    let script = match resolve_script(cfg) {
        Ok(p) => p,
        Err(_) => return,
    };
    match ensure_bridge(&script) {
        Ok(true) => eprintln!("ClickUpAgents bridge: started on 127.0.0.1:{BRIDGE_PORT}"),
        Ok(false) => {
            if bridge_running() {
                eprintln!("ClickUpAgents bridge: already running on 127.0.0.1:{BRIDGE_PORT}");
            } else {
                eprintln!(
                    "ClickUpAgents bridge: failed to bind 127.0.0.1:{BRIDGE_PORT} ({})",
                    script.display()
                );
            }
        }
        Err(e) => eprintln!("ClickUpAgents bridge: autostart error: {e}"),
    }
}

fn fetch_capabilities(script: &Path, ws: &str) -> Result<V> {
    run_agent_cli(
        script,
        &[ws.to_owned(), "capabilities".to_owned()],
        None,
        DEFAULT_CLI_TIMEOUT,
        true,
    )
}

fn check_extension_ready(
    script: &Path,
    ws: &str,
    started_just_now: bool,
    force: bool,
) -> Result<V> {
    if force || std::env::var("CUA_NO_BRIDGE_AUTOSTART").as_deref() == Ok("1") {
        return Ok(json!({ "skipped": true }));
    }
    let deadline = if started_just_now {
        Instant::now() + Duration::from_millis(3500)
    } else {
        Instant::now()
    };
    loop {
        let caps = fetch_capabilities(script, ws)?;
        let ext_ok = caps
            .get("extensionConnected")
            .and_then(V::as_bool)
            .unwrap_or(false);
        if ext_ok {
            let has_cfg = caps.get("config").is_some_and(V::is_object);
            ensure!(
                has_cfg,
                "ClickUpAgents extension is connected for workspace {ws}, but no model/effort has been confirmed yet. Open a ClickUp AI Brain tab with the model picker visible once, or pass force=true."
            );
            return Ok(caps);
        }
        if Instant::now() >= deadline {
            let age = caps
                .get("lastPollMsAgo")
                .and_then(V::as_u64)
                .map(|ms| format!("{}s ago", ms / 1000))
                .unwrap_or_else(|| "never".to_owned());
            let br = caps
                .get("bridgeRunning")
                .and_then(V::as_bool)
                .unwrap_or(false);
            bail!(
                "ClickUpAgents Chrome extension is not actively polling workspace {ws} (bridgeRunning={br}, lastPoll={age}). Click the ClickUp Agents extension icon in Chrome to enable background polling (or pass force=true to queue anyway)."
            );
        }
        thread::sleep(Duration::from_millis(450));
    }
}

fn is_active_status(st: &str) -> bool {
    matches!(st, "queued" | "claimed" | "armed" | "running")
}

pub type ProgressCb<'a> = dyn Fn(u64, u64, &str) + Sync + Send + 'a;

fn wait_for_run(
    script: &Path,
    ws: &str,
    target: &str,
    timeout_sec: u64,
    progress_cb: Option<&ProgressCb<'_>>,
) -> Result<V> {
    let total = timeout_sec.clamp(1, 600);
    let started = Instant::now();
    let deadline = started + Duration::from_secs(total);
    let mut last_progress = Instant::now();
    loop {
        let st = run_agent_cli(
            script,
            &[ws.to_owned(), "status".to_owned(), target.to_owned()],
            None,
            DEFAULT_CLI_TIMEOUT,
            true,
        )?;
        let state = st.get("status").and_then(V::as_str).unwrap_or("");
        if !is_active_status(state) {
            let run_id = st.get("runId").and_then(V::as_str).unwrap_or(target);
            if state == "completed" {
                let mut full = run_agent_cli(
                    script,
                    &[
                        ws.to_owned(),
                        "result".to_owned(),
                        run_id.to_owned(),
                        "0".to_owned(),
                        "16000".to_owned(),
                    ],
                    None,
                    DEFAULT_CLI_TIMEOUT,
                    true,
                )?;
                if let Some(obj) = full.as_object_mut() {
                    obj.insert("done".into(), json!(true));
                }
                return Ok(full);
            }
            let mut out = st;
            if let Some(obj) = out.as_object_mut() {
                obj.insert("done".into(), json!(true));
            }
            return Ok(out);
        }
        if Instant::now() >= deadline {
            let mut out = st;
            if let Some(obj) = out.as_object_mut() {
                obj.insert("done".into(), json!(false));
                obj.insert("still_running".into(), json!(true));
            }
            return Ok(out);
        }
        if let Some(cb) = progress_cb
            && last_progress.elapsed() >= Duration::from_secs(10)
        {
            last_progress = Instant::now();
            cb(
                started.elapsed().as_secs(),
                total,
                &format!("waiting for {target} ({state})"),
            );
        }
        thread::sleep(Duration::from_millis(600));
    }
}

// Keep the whole snapshot: the label only chooses the highest-priority wakeup.
fn inbox_wake_reason(res: &V) -> Option<&'static str> {
    let events = res["events"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if events.iter().any(|e| e["kind"] == "stopper") {
        Some("stopper")
    } else if res["watchedDone"].as_array().is_some_and(|v| !v.is_empty())
        || events
            .iter()
            .any(|e| matches!(e["kind"].as_str(), Some("done" | "failed")))
    {
        Some("run_done")
    } else if !events.is_empty() {
        Some("ping")
    } else {
        None
    }
}

struct InboxWait {
    total: u64,
    slice: Option<u64>,
    spec: V,
}

impl InboxWait {
    fn parse(args: &V) -> Result<Self> {
        let total = num(args, "timeout_sec", 50, 600)? as u64;
        ensure!(total > 0, "timeout_sec must be 1..600");
        let slice = match args.get("slice_sec") {
            None => None,
            Some(v) => Some(
                v.as_u64()
                    .filter(|s| (1..=50).contains(s))
                    .context("slice_sec must be 1..50")?,
            ),
        };
        let mut watch = Vec::new();
        if let Some(items) = args.get("watch") {
            for item in items.as_array().context("watch must be an array")? {
                let target = item.as_str().context("invalid watch target")?.trim();
                ensure!(!target.is_empty(), "empty watch target");
                watch.push(target);
            }
        }
        let peek = match args.get("peek") {
            Some(v) => v.as_bool().context("peek must be a boolean")?,
            None => false,
        };
        let mut spec = json!({"watch": watch, "ack": !peek});
        if let Some(ids) = args.get("ack_ids") {
            let ids = ids.as_array().context("ack_ids must be an array")?;
            ensure!(
                !peek
                    && (1..=100).contains(&ids.len())
                    && ids
                        .iter()
                        .all(|id| id.as_str().is_some_and(|s| s.starts_with("evt_"))),
                "ack_ids requires 1..100 IDs and peek=false"
            );
            spec["ack_ids"] = json!(ids);
        }
        if let Some(v) = args.get("watch_only") {
            let only = v.as_bool().context("watch_only must be a boolean")?;
            ensure!(!only || !watch.is_empty(), "watch_only requires watch");
            spec["watch_only"] = json!(only);
        }
        if let Some(v) = args.get("since_seq") {
            let seq = v
                .as_u64()
                .filter(|x| *x <= 9_007_199_254_740_991)
                .context("invalid since_seq")?;
            spec["since_seq"] = json!(seq);
        }
        for field in ["mission_id", "since_timestamp"] {
            if args.get(field).is_some() {
                spec[field] =
                    json!(non_empty_str(args, field).with_context(|| format!("missing {field}"))?);
            }
        }
        Ok(Self { total, slice, spec })
    }

    fn interval(&self) -> u64 {
        self.slice.unwrap_or(self.total).min(self.total)
    }

    fn finish(&self, ws: &str, mut res: V, slept: u64, reason: Option<&str>) -> V {
        let remaining = if reason.is_none() {
            self.total.saturating_sub(slept)
        } else {
            0
        };
        let more = remaining > 0;
        res["woke"] = json!(reason.is_some());
        res["woke_by"] = json!(reason.unwrap_or(if more { "slice" } else { "timeout" }));
        res["slept_sec"] = json!(slept);
        res["continue_wait"] = json!(more);
        res["remaining_sec"] = json!(remaining);
        if more {
            // Never replay a spawn, send, sync, or a separate ack to resume a wait.
            res["next_call"] = json!({
                "workspace": ws, "timeout_sec": remaining, "slice_sec": self.slice,
                "watch": self.spec["watch"], "peek": self.spec["ack"] == false,
            });
            for key in ["mission_id", "watch_only", "since_seq", "since_timestamp"] {
                if let Some(v) = self.spec.get(key) {
                    res["next_call"][key] = v.clone();
                }
            }
        }
        res
    }
}

fn sleep_wait_inbox(
    script: &Path,
    ws: &str,
    args: &V,
    progress_cb: Option<&ProgressCb<'_>>,
    cancel: Option<&AtomicBool>,
) -> Result<V> {
    let wait = InboxWait::parse(args)?;
    let started = Instant::now();
    let deadline = started + Duration::from_secs(wait.interval());
    let mut last_progress = started;
    let cmd = [ws.to_owned(), "inbox".to_owned(), "-".to_owned()];
    loop {
        ensure!(
            !cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)),
            "sleep_wait stream closed"
        );
        // Leave room for SQLite's busy timeout, not a fresh 20s past a short slice.
        let budget = deadline.saturating_duration_since(Instant::now());
        let cli_timeout = if wait.slice.is_some() {
            DEFAULT_CLI_TIMEOUT.min(budget + Duration::from_secs(6))
        } else {
            DEFAULT_CLI_TIMEOUT
        };
        let res = run_agent_cli(script, &cmd, Some(&wait.spec), cli_timeout, true)?;
        ensure!(res.is_object(), "invalid inbox response");
        if wait.spec.get("ack_ids").is_some() {
            // Selective ACK is a single explicit operation, not a polling loop.
            let mut ack = wait.finish(ws, res, started.elapsed().as_secs(), Some("ack"));
            ack["woke"] = json!(false);
            return Ok(ack);
        }
        let reason = inbox_wake_reason(&res);
        let left = deadline.saturating_duration_since(Instant::now());
        if reason.is_some() || left.is_zero() {
            return Ok(wait.finish(ws, res, started.elapsed().as_secs(), reason));
        }
        if let Some(cb) = progress_cb
            && last_progress.elapsed() >= Duration::from_secs(10)
        {
            last_progress = Instant::now();
            let active_n = res["activeRuns"].as_array().map_or(0, Vec::len);
            cb(
                started.elapsed().as_secs(),
                wait.total,
                &format!("sleeping for subagent pings ({active_n} active)"),
            );
        }
        thread::sleep(left.min(Duration::from_millis(500)));
    }
}

fn push_admin_arg(args: &mut Vec<String>, a: &V) {
    if let Some(admin) = non_empty_str(a, "admin") {
        args.push("--admin".to_owned());
        args.push(admin.to_owned());
    }
}

fn build_role_spec(a: &V, require_name_instr: bool) -> Result<V> {
    let mut m = Map::new();
    if let Some(v) = non_empty_str(a, "name") {
        m.insert("name".into(), json!(v));
    } else if require_name_instr {
        bail!("missing name");
    }
    if let Some(v) = non_empty_str(a, "slug") {
        m.insert("slug".into(), json!(v));
    }
    if let Some(v) = a.get("description").and_then(V::as_str) {
        m.insert("description".into(), json!(v));
    }
    if let Some(v) = non_empty_str(a, "instructions") {
        m.insert("instructions".into(), json!(v));
    } else if require_name_instr {
        bail!("missing instructions");
    }
    if let Some(v) = a.get("constraints").and_then(V::as_str) {
        m.insert("constraints".into(), json!(v));
    }
    if let Some(v) = a.get("output_schema").and_then(V::as_str) {
        m.insert("outputSchema".into(), json!(v));
    }
    if let Some(tags) = a.get("tags") {
        m.insert("tags".into(), tags.clone());
    }
    if let Some(v) = non_empty_str(a, "default_model") {
        m.insert("defaultModel".into(), json!(v));
    }
    if let Some(v) = non_empty_str(a, "default_effort") {
        m.insert("defaultEffort".into(), json!(v));
    }
    Ok(V::Object(m))
}

pub fn handle(app: &App, name: &str, a: &V) -> Result<V> {
    handle_with_cfg(&app.cfg, name, a, None)
}

pub fn handle_with_cfg(
    cfg: &V,
    name: &str,
    a: &V,
    progress_cb: Option<&ProgressCb<'_>>,
) -> Result<V> {
    handle_with_cancel(cfg, name, a, progress_cb, None)
}

pub fn handle_with_cancel(
    cfg: &V,
    name: &str,
    a: &V,
    progress_cb: Option<&ProgressCb<'_>>,
    cancel: Option<&AtomicBool>,
) -> Result<V> {
    let script = resolve_script(cfg)?;
    let ws = resolve_workspace(cfg, a, &script)?;
    match name {
        "clickup_agent_capabilities" => fetch_capabilities(&script, &ws),
        "clickup_sleep_wait" => sleep_wait_inbox(&script, &ws, a, progress_cb, cancel),
        "clickup_notify_parent" => {
            let message = req(a, "message")?;
            let mut spec = Map::new();
            spec.insert("message".into(), json!(message));
            for key in ["run_id", "mission_id"] {
                if let Some(v) = non_empty_str(a, key) {
                    spec.insert(key.into(), json!(v));
                }
            }
            if let Some(ag) = non_empty_str(a, "agent") {
                spec.insert("agent".into(), json!(ag));
            }
            if let Some(k) = non_empty_str(a, "kind") {
                spec.insert("kind".into(), json!(k));
            }
            if let Some(pr) = non_empty_str(a, "priority") {
                spec.insert("priority".into(), json!(pr));
            }
            run_agent_cli(
                &script,
                &[ws, "notify".to_owned(), "-".to_owned()],
                Some(&V::Object(spec)),
                DEFAULT_CLI_TIMEOUT,
                true,
            )
        }
        "clickup_steer_agent" => {
            let target = req(a, "agent")?;
            let message = req(a, "message")?;
            let spec = json!({ "agent": target, "message": message });
            run_agent_cli(
                &script,
                &[ws, "steer".to_owned(), "-".to_owned()],
                Some(&spec),
                DEFAULT_CLI_TIMEOUT,
                true,
            )
        }
        "clickup_mission" => {
            let action = req(a, "action")?;
            match action {
                "start" => {
                    let goal = req(a, "goal")?;
                    let mut spec = Map::new();
                    spec.insert("goal".into(), json!(goal));
                    if a.get("max_minutes").is_some() {
                        ensure!(
                            a.get("max_hours").is_none(),
                            "choose max_minutes or max_hours"
                        );
                        let minutes = num(a, "max_minutes", 480, 10080)?;
                        ensure!(minutes >= 6, "max_minutes must be 6..10080");
                        spec.insert("maxMinutes".into(), json!(minutes));
                    }
                    if a.get("min_minutes").is_some() {
                        spec.insert("minMinutes".into(), json!(num(a, "min_minutes", 0, 10079)?));
                    }
                    if a.get("max_hours").is_some() {
                        spec.insert("maxHours".into(), json!(num(a, "max_hours", 8, 168)?));
                    }
                    if a.get("max_turns").is_some() {
                        spec.insert("maxTurns".into(), json!(num(a, "max_turns", 60, 2000)?));
                    }
                    if a.get("check_interval_sec").is_some() {
                        spec.insert(
                            "checkIntervalSec".into(),
                            json!(num(a, "check_interval_sec", 120, 3600)?),
                        );
                    }
                    if let Some(aw) = a.get("auto_wake_main").and_then(V::as_bool) {
                        spec.insert("autoWakeMain".into(), json!(aw));
                    }
                    if let Some(adm) = non_empty_str(a, "admin") {
                        spec.insert("admin".into(), json!(adm));
                    }
                    run_agent_cli(
                        &script,
                        &[ws, "mission".to_owned(), "start".to_owned(), "-".to_owned()],
                        Some(&V::Object(spec)),
                        DEFAULT_CLI_TIMEOUT,
                        true,
                    )
                }
                "status" | "tick" | "complete" | "stop" | "pause" | "resume" => {
                    let mut args = vec![ws, "mission".to_owned(), action.to_owned()];
                    if let Some(id) = non_empty_str(a, "mission_id") {
                        args.push("--mission-id".to_owned());
                        args.push(id.to_owned());
                    }
                    if let Some(note) = non_empty_str(a, "note") {
                        args.push(note.to_owned());
                    }
                    run_agent_cli(&script, &args, None, DEFAULT_CLI_TIMEOUT, true)
                }
                _ => bail!("unknown clickup_mission action: {action}"),
            }
        }
        "clickup_list_agents" => {
            let mut args = vec![ws, "list".to_owned()];
            let q = s(a, "query", "");
            if !q.is_empty() || a.get("offset").is_some() {
                args.push(q.to_owned());
            }
            if a.get("offset").is_some() {
                let off = num(a, "offset", 0, 100_000_000)?;
                args.push(off.to_string());
            }
            run_agent_cli(&script, &args, None, DEFAULT_CLI_TIMEOUT, true)
        }
        "clickup_close_agent"
        | "clickup_reopen_agent"
        | "clickup_list_tabs"
        | "clickup_spawn_batch"
        | "clickup_wait_all"
        | "clickup_delegate"
        | "clickup_handoff"
        | "clickup_preflight"
        | "clickup_recover"
        | "clickup_diagnostics"
        | "clickup_budget"
        | "clickup_pipeline" => {
            let op = name.trim_start_matches("clickup_");
            if matches!(
                op,
                "spawn_batch" | "delegate" | "handoff" | "close_agent" | "reopen_agent" | "recover"
            ) || (op == "pipeline" && a.get("pipeline_id").is_none())
            {
                let started = ensure_bridge(&script)?;
                check_extension_ready(&script, &ws, started, false)?;
            }
            let args = vec![ws, "dispatch".into(), op.into()];
            let total = if op == "wait_all" {
                num(a, "timeout_sec", 45, 600)? as u64
            } else {
                0
            };
            let start = Instant::now();
            let mut last = start;
            loop {
                ensure!(
                    !cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)),
                    "wait cancelled"
                );
                let out = run_agent_cli(&script, &args, Some(a), DEFAULT_CLI_TIMEOUT, true)?;
                if total == 0 || out["done"] == true || start.elapsed().as_secs() >= total {
                    return Ok(out);
                }
                if let Some(cb) = progress_cb
                    && last.elapsed().as_secs() >= 10
                {
                    cb(
                        start.elapsed().as_secs(),
                        total,
                        "waiting for ClickUp agents",
                    );
                    last = Instant::now();
                }
                thread::sleep(Duration::from_millis(900));
            }
        }
        "clickup_spawn_agent" => {
            let agent_name = req(a, "name")?;
            let prompt = req(a, "prompt")?;
            let wait = a.get("wait").and_then(V::as_bool).unwrap_or(false);
            let force = a.get("force").and_then(V::as_bool).unwrap_or(false);
            let timeout_sec = num(a, "timeout_sec", 90, 180)?.max(1) as u64;
            let started = ensure_bridge(&script)?;
            check_extension_ready(&script, &ws, started, force)?;
            let mut item = Map::new();
            if let Some(v) = a.get("auto_close") {
                item.insert("auto_close".into(), v.clone());
            }
            item.insert("name".into(), json!(agent_name));
            item.insert("prompt".into(), json!(prompt));
            if let Some(role) = non_empty_str(a, "role") {
                item.insert("role".into(), json!(role));
            }
            if let Some(key) = non_empty_str(a, "key") {
                item.insert("key".into(), json!(key));
            }
            let mut args = vec![ws.clone()];
            push_admin_arg(&mut args, a);
            args.push("enqueue".to_owned());
            args.push("-".to_owned());
            let payload = json!([V::Object(item)]);
            let enq = run_agent_cli(&script, &args, Some(&payload), DEFAULT_CLI_TIMEOUT, true)?;
            let run = enq
                .get("runs")
                .and_then(V::as_array)
                .and_then(|arr| arr.first())
                .cloned()
                .unwrap_or(enq);
            if wait && let Some(run_id) = run.get("runId").and_then(V::as_str) {
                return wait_for_run(&script, &ws, run_id, timeout_sec, progress_cb);
            }
            Ok(json!({
                "platform": "clickup",
                "queued": true,
                "bridge_running": bridge_running(),
                "bridge_started": started,
                "run": run
            }))
        }
        "clickup_send_agent" => {
            let target = req(a, "agent")?;
            let prompt = req(a, "prompt")?;
            let wait = a.get("wait").and_then(V::as_bool).unwrap_or(false);
            let force = a.get("force").and_then(V::as_bool).unwrap_or(false);
            let timeout_sec = num(a, "timeout_sec", 55, 600)?.max(1) as u64;
            let started = ensure_bridge(&script)?;
            check_extension_ready(&script, &ws, started, force)?;
            let mut item = Map::new();
            if let Some(v) = a.get("auto_close") {
                item.insert("auto_close".into(), v.clone());
            }
            item.insert("agent".into(), json!(target));
            item.insert("prompt".into(), json!(prompt));
            if let Some(key) = non_empty_str(a, "key") {
                item.insert("key".into(), json!(key));
            }
            if a.get("with_memories").and_then(V::as_bool) == Some(true) {
                item.insert("withMemories".into(), json!(true));
            }
            let mut args = vec![ws.clone()];
            push_admin_arg(&mut args, a);
            args.push("enqueue".to_owned());
            args.push("-".to_owned());
            let payload = json!([V::Object(item)]);
            let enq = run_agent_cli(&script, &args, Some(&payload), DEFAULT_CLI_TIMEOUT, true)?;
            let run = enq
                .get("runs")
                .and_then(V::as_array)
                .and_then(|arr| arr.first())
                .cloned()
                .unwrap_or(enq);
            if wait && let Some(run_id) = run.get("runId").and_then(V::as_str) {
                return wait_for_run(&script, &ws, run_id, timeout_sec, progress_cb);
            }
            Ok(json!({
                "platform": "clickup",
                "queued": true,
                "bridge_running": bridge_running(),
                "bridge_started": started,
                "run": run
            }))
        }
        "clickup_clone_agent" => {
            let target = req(a, "agent")?;
            let wait = a.get("wait").and_then(V::as_bool).unwrap_or(false);
            let force = a.get("force").and_then(V::as_bool).unwrap_or(false);
            let timeout_sec = num(a, "timeout_sec", 55, 600)?.max(1) as u64;
            let has_prompt = non_empty_str(a, "prompt").is_some();
            let started = if has_prompt {
                let s_flag = ensure_bridge(&script)?;
                check_extension_ready(&script, &ws, s_flag, force)?;
                s_flag
            } else {
                false
            };
            let mut spec = Map::new();
            if let Some(v) = a.get("auto_close") {
                spec.insert("auto_close".into(), v.clone());
            }
            spec.insert("agent".into(), json!(target));
            if let Some(n) = non_empty_str(a, "name") {
                spec.insert("name".into(), json!(n));
            }
            if let Some(p) = non_empty_str(a, "prompt") {
                spec.insert("prompt".into(), json!(p));
            }
            if let Some(k) = non_empty_str(a, "key") {
                spec.insert("key".into(), json!(k));
            }
            if let Some(adm) = non_empty_str(a, "admin") {
                spec.insert("admin".into(), json!(adm));
            }
            let args = vec![ws.clone(), "clone".to_owned(), "-".to_owned()];
            let res = run_agent_cli(
                &script,
                &args,
                Some(&V::Object(spec)),
                DEFAULT_CLI_TIMEOUT,
                true,
            )?;
            if wait
                && let Some(run_id) = res
                    .get("run")
                    .and_then(|r| r.get("runId"))
                    .and_then(V::as_str)
            {
                return wait_for_run(&script, &ws, run_id, timeout_sec, progress_cb);
            }
            Ok(json!({
                "platform": "clickup",
                "bridge_running": bridge_running(),
                "bridge_started": started,
                "cloned": res.get("cloned").cloned().unwrap_or(json!(true)),
                "sourceAgentId": res.get("sourceAgentId"),
                "agent": res.get("agent"),
                "run": res.get("run")
            }))
        }
        "clickup_wait_agent" => {
            let target = req(a, "target")?;
            let timeout_sec = num(a, "timeout_sec", 55, 600)?.max(1) as u64;
            wait_for_run(&script, &ws, target, timeout_sec, progress_cb)
        }
        "clickup_get_agent_result" => {
            let target = req(a, "target")?;
            let want_history = a.get("history").and_then(V::as_bool).unwrap_or(false);
            let want_transcript = a.get("transcript").and_then(V::as_bool).unwrap_or(false);
            if want_transcript {
                let off = num(a, "offset", 0, 100_000_000)?;
                let lim = num(a, "length", 50, 200)?.max(1);
                let args = vec![
                    ws,
                    "transcript".to_owned(),
                    target.to_owned(),
                    off.to_string(),
                    lim.to_string(),
                ];
                return run_agent_cli(&script, &args, None, DEFAULT_CLI_TIMEOUT, true);
            }
            if want_history {
                let off = num(a, "offset", 0, 100_000_000)?;
                let args = vec![ws, "history".to_owned(), target.to_owned(), off.to_string()];
                return run_agent_cli(&script, &args, None, DEFAULT_CLI_TIMEOUT, true);
            }
            let off = num(a, "offset", 0, 100_000_000)?;
            let len = num(a, "length", 16_000, 500_000)?.max(1);
            let args = vec![
                ws,
                "result".to_owned(),
                target.to_owned(),
                off.to_string(),
                len.to_string(),
            ];
            run_agent_cli(&script, &args, None, DEFAULT_CLI_TIMEOUT, true)
        }
        "clickup_sync_agent_chat" => {
            let target = req(a, "target")?;
            let wait = a.get("wait").and_then(V::as_bool).unwrap_or(false);
            let force = a.get("force").and_then(V::as_bool).unwrap_or(false);
            let timeout_sec = num(a, "timeout_sec", 45, 180)?.max(1) as u64;
            let started = ensure_bridge(&script)?;
            check_extension_ready(&script, &ws, started, force)?;
            let mut args = vec![ws.clone()];
            push_admin_arg(&mut args, a);
            args.push("sync-enqueue".to_owned());
            args.push(target.to_owned());
            if let Some(n) = non_empty_str(a, "name") {
                args.push("--name".to_owned());
                args.push(n.to_owned());
            }
            if let Some(r) = non_empty_str(a, "role") {
                args.push("--role".to_owned());
                args.push(r.to_owned());
            }
            let enq = run_agent_cli(&script, &args, None, DEFAULT_CLI_TIMEOUT, true)?;
            if wait && let Some(run_id) = enq.get("runId").and_then(V::as_str) {
                return wait_for_run(&script, &ws, run_id, timeout_sec, progress_cb);
            }
            Ok(json!({
                "platform": "clickup",
                "queued": true,
                "bridge_running": bridge_running(),
                "bridge_started": started,
                "sync": enq
            }))
        }
        "clickup_list_agent_roles" => {
            if let Some(role) = non_empty_str(a, "role") {
                let args = vec![ws, "role".to_owned(), "show".to_owned(), role.to_owned()];
                return run_agent_cli(&script, &args, None, DEFAULT_CLI_TIMEOUT, true);
            }
            let mut args = vec![ws, "role".to_owned(), "list".to_owned()];
            let q = s(a, "query", "");
            if !q.is_empty() {
                args.push(q.to_owned());
            }
            run_agent_cli(&script, &args, None, DEFAULT_CLI_TIMEOUT, true)
        }
        "clickup_manage_agent_role" => {
            let action = req(a, "action")?;
            match action {
                "seed" => run_agent_cli(
                    &script,
                    &[ws, "role".to_owned(), "seed".to_owned()],
                    None,
                    DEFAULT_CLI_TIMEOUT,
                    true,
                ),
                "create" => {
                    let spec = build_role_spec(a, true)?;
                    run_agent_cli(
                        &script,
                        &[ws, "role".to_owned(), "create".to_owned(), "-".to_owned()],
                        Some(&spec),
                        DEFAULT_CLI_TIMEOUT,
                        true,
                    )
                }
                "update" => {
                    let role = req(a, "role")?;
                    let spec = build_role_spec(a, false)?;
                    run_agent_cli(
                        &script,
                        &[
                            ws,
                            "role".to_owned(),
                            "update".to_owned(),
                            role.to_owned(),
                            "-".to_owned(),
                        ],
                        Some(&spec),
                        DEFAULT_CLI_TIMEOUT,
                        true,
                    )
                }
                "delete" => {
                    let role = req(a, "role")?;
                    run_agent_cli(
                        &script,
                        &[ws, "role".to_owned(), "delete".to_owned(), role.to_owned()],
                        None,
                        DEFAULT_CLI_TIMEOUT,
                        true,
                    )
                }
                _ => bail!("unknown clickup_manage_agent_role action: {action}"),
            }
        }
        "clickup_search_agent_memory" => {
            let query = req(a, "query")?;
            let lim = num(a, "limit", 25, 100)?.max(1);
            let args = vec![ws, "search".to_owned(), query.to_owned(), lim.to_string()];
            run_agent_cli(&script, &args, None, DEFAULT_CLI_TIMEOUT, true)
        }
        "clickup_manage_agent_memory" => {
            let action = req(a, "action")?;
            match action {
                "list" => {
                    let mut args = vec![ws, "memory".to_owned(), "list".to_owned()];
                    if let Some(t) = non_empty_str(a, "target") {
                        args.push(t.to_owned());
                    }
                    if a.get("include_all").and_then(V::as_bool) == Some(true) {
                        args.push("--all".to_owned());
                    }
                    run_agent_cli(&script, &args, None, DEFAULT_CLI_TIMEOUT, true)
                }
                "add" => {
                    let content = req(a, "content")?;
                    let mut spec = Map::new();
                    spec.insert("scope".into(), json!(s(a, "scope", "workspace")));
                    spec.insert("kind".into(), json!(s(a, "kind", "fact")));
                    spec.insert("content".into(), json!(content));
                    if let Some(t) = non_empty_str(a, "target") {
                        spec.insert("target".into(), json!(t));
                    }
                    if let Some(p) = a.get("pinned").and_then(V::as_bool) {
                        spec.insert("pinned".into(), json!(p));
                    }
                    run_agent_cli(
                        &script,
                        &[ws, "memory".to_owned(), "add".to_owned(), "-".to_owned()],
                        Some(&V::Object(spec)),
                        DEFAULT_CLI_TIMEOUT,
                        true,
                    )
                }
                "pin" | "unpin" => {
                    let id = req(a, "memory_id")?;
                    run_agent_cli(
                        &script,
                        &[ws, "memory".to_owned(), action.to_owned(), id.to_owned()],
                        None,
                        DEFAULT_CLI_TIMEOUT,
                        true,
                    )
                }
                "supersede" => {
                    let id = req(a, "memory_id")?;
                    let content = req(a, "content")?;
                    run_agent_cli(
                        &script,
                        &[
                            ws,
                            "memory".to_owned(),
                            "supersede".to_owned(),
                            id.to_owned(),
                            content.to_owned(),
                        ],
                        None,
                        DEFAULT_CLI_TIMEOUT,
                        true,
                    )
                }
                _ => bail!("unknown clickup_manage_agent_memory action: {action}"),
            }
        }
        "clickup_manage_agent" => {
            let action = req(a, "action")?;
            match action {
                "bridge_status" => fetch_capabilities(&script, &ws),
                "start_bridge" => {
                    let started = ensure_bridge(&script)?;
                    let mut caps = fetch_capabilities(&script, &ws)?;
                    if let Some(obj) = caps.as_object_mut() {
                        obj.insert("bridge_started".into(), json!(started));
                    }
                    Ok(caps)
                }
                "set_config" => {
                    let mut spec = Map::new();
                    if a.get("max_slots").is_some() {
                        let slots = num(a, "max_slots", 0, 1000)?;
                        spec.insert("maxSlots".into(), json!(slots));
                    }
                    run_agent_cli(
                        &script,
                        &[ws, "config".to_owned(), "-".to_owned()],
                        Some(&V::Object(spec)),
                        DEFAULT_CLI_TIMEOUT,
                        true,
                    )
                }
                "sync_archive" => {
                    let mut args = vec![ws, "archive".to_owned()];
                    if let Some(t) = non_empty_str(a, "target") {
                        args.push(t.to_owned());
                    }
                    run_agent_cli(&script, &args, None, DEFAULT_CLI_TIMEOUT, true)
                }
                "link" => {
                    let chat = req(a, "chat")?;
                    let n = req(a, "name")?;
                    let mut args = vec![ws, "link".to_owned(), chat.to_owned(), n.to_owned()];
                    if let Some(note) = non_empty_str(a, "note") {
                        args.push(note.to_owned());
                    }
                    run_agent_cli(&script, &args, None, DEFAULT_CLI_TIMEOUT, true)
                }
                "note" => {
                    let target = req(a, "target")?;
                    let note = req(a, "note")?;
                    run_agent_cli(
                        &script,
                        &[ws, "note".to_owned(), target.to_owned(), note.to_owned()],
                        None,
                        DEFAULT_CLI_TIMEOUT,
                        true,
                    )
                }
                "summary" => {
                    let target = req(a, "target")?;
                    let note = req(a, "note")?;
                    run_agent_cli(
                        &script,
                        &[ws, "summary".to_owned(), target.to_owned(), note.to_owned()],
                        None,
                        DEFAULT_CLI_TIMEOUT,
                        true,
                    )
                }
                "cancel" => {
                    let target = req(a, "target")?;
                    run_agent_cli(
                        &script,
                        &[ws, "cancel".to_owned(), target.to_owned()],
                        None,
                        DEFAULT_CLI_TIMEOUT,
                        true,
                    )
                }
                "review" => {
                    let target = req(a, "target")?;
                    let chat = req(a, "chat")?;
                    let note = req(a, "note")?;
                    run_agent_cli(
                        &script,
                        &[
                            ws,
                            "review".to_owned(),
                            target.to_owned(),
                            chat.to_owned(),
                            note.to_owned(),
                        ],
                        None,
                        DEFAULT_CLI_TIMEOUT,
                        true,
                    )
                }
                "export_md" => {
                    let target = req(a, "target")?;
                    run_agent_cli(
                        &script,
                        &[ws, "export-md".to_owned(), target.to_owned()],
                        None,
                        DEFAULT_CLI_TIMEOUT,
                        false,
                    )
                }
                _ => bail!("unknown clickup_manage_agent action: {action}"),
            }
        }
        _ => bail!("unknown clickup agent tool: {name}"),
    }
}

#[cfg(test)]
mod sleep_tests {
    use super::*;

    #[test]
    fn mission_watch_survives_slices() -> Result<()> {
        let args = json!({"timeout_sec":70,"slice_sec":25,"peek":true,"watch":["r_foo"],
            "mission_id":"mis_abc","watch_only":true,"since_seq":30,"since_timestamp":"2026-12-25T16:00:00Z"});
        let wait = InboxWait::parse(&args)?;
        let out = wait.finish("123", json!({"events":[],"watchedDone":[]}), 25, None);
        assert_eq!(out["next_call"]["timeout_sec"], 45);
        assert_eq!(InboxWait::parse(&out["next_call"])?.spec, wait.spec);
        assert!(InboxWait::parse(&json!({"watch_only":true})).is_err());
        assert!(InboxWait::parse(&json!({"peek":true,"ack_ids":["evt_a"]})).is_err());
        Ok(())
    }

    #[test]
    fn wake_priority_keeps_every_event_and_watch() -> Result<()> {
        let wait = InboxWait::parse(&json!({"timeout_sec":105,"slice_sec":45}))?;
        let mut res = json!({"woke":true,"events":[],"watchedDone":[{"status":"failed"}]});
        assert_eq!(inbox_wake_reason(&res), Some("run_done"));
        res["events"] = json!([{"kind":"question"}]);
        assert_eq!(inbox_wake_reason(&res), Some("run_done"));
        res["events"] = json!([{"kind":"ping"},{"kind":"stopper"}]);
        let reason = inbox_wake_reason(&res);
        let out = wait.finish("1500560000010452", res.clone(), 45, reason);
        assert_eq!(out["woke_by"], "stopper");
        assert_eq!(out["events"], res["events"]);
        assert_eq!(out["watchedDone"], res["watchedDone"]);
        assert_eq!(out["continue_wait"], false);
        assert!(out.get("next_call").is_none());
        for (kind, label) in [
            ("stopper", "stopper"),
            ("done", "run_done"),
            ("failed", "run_done"),
            ("question", "ping"),
            ("ping", "ping"),
        ] {
            let event = json!({"events":[{"kind":kind}],"watchedDone":[]});
            assert_eq!(inbox_wake_reason(&event), Some(label));
        }
        Ok(())
    }

    #[test]
    fn slices_preserve_watch_and_ack_without_shortening_long_calls() -> Result<()> {
        let ws = "1500560000010452";
        let empty = json!({"events":[],"watchedDone":[],"activeRuns":[]});
        assert_eq!(inbox_wake_reason(&empty), None);
        for total in [50_u64, 65, 105, 600] {
            let full = InboxWait::parse(&json!({"timeout_sec":total}))?;
            assert_eq!(full.interval(), total);
            for peek in [false, true] {
                let mut args =
                    json!({"timeout_sec":total,"slice_sec":45,"watch":["r_test"],"peek":peek});
                let mut elapsed = 0_u64;
                loop {
                    let wait = InboxWait::parse(&args)?;
                    assert_eq!(wait.spec, json!({"ack":!peek,"watch":["r_test"]}));
                    assert_eq!(wait.interval(), (total - elapsed).min(45));
                    elapsed += wait.interval();
                    let out = wait.finish(ws, empty.clone(), wait.interval(), None);
                    assert_eq!(out["remaining_sec"], total - elapsed);
                    assert_eq!(out["continue_wait"], elapsed < total);
                    if elapsed == total {
                        assert_eq!(out["woke_by"], "timeout");
                        assert!(out.get("next_call").is_none());
                        break;
                    }
                    assert_eq!(out["woke_by"], "slice");
                    args = out["next_call"].clone();
                    assert_eq!(args["workspace"], ws);
                }
            }
        }
        for bad in [0, 51] {
            assert!(InboxWait::parse(&json!({"slice_sec":bad})).is_err());
        }
        let closed = AtomicBool::new(true);
        let err = sleep_wait_inbox(Path::new(""), ws, &json!({}), None, Some(&closed)).unwrap_err();
        assert!(err.to_string().contains("stream closed"));
        Ok(())
    }
}
