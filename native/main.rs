//! Open Notion Bridge, native Rust edition. Build: cargo build --release --locked.
//! Startup creates a separate local configuration, never reuses the production credentials or ports implicitly.
#[cfg(feature = "kompas")]
mod cad;
mod os;
mod project;
use anyhow::{Context, Result, anyhow, bail, ensure};
use project::{App, num, req, s};
use serde_json::{Value as V, json};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};
const VER: &str = env!("CARGO_PKG_VERSION");
const BODY: usize = 2 * 1024 * 1024;
const PROTO: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
type Spec = (&'static str, &'static str, &'static str, bool);
const TOOLS: &[Spec] = &[
    (
        "get_status",
        "Native bridge version, capabilities and configured project aliases.",
        "",
        true,
    ),
    (
        "read_file",
        "Read bounded text and its SHA-256 version.",
        "path!:s offset:i max_lines:i line_numbers:b",
        true,
    ),
    (
        "read_multiple_files",
        "Read several versioned files in a bounded response.",
        "paths!:as max_lines_each:i",
        true,
    ),
    (
        "get_file_info",
        "File type, size, modification time, permissions, text encoding and version.",
        "path!:s",
        true,
    ),
    (
        "read_document",
        "Read DOCX, XLSX, PPTX or selected PDF pages; no Office or Python needed.",
        "path!:s pages:s offset_chars:i max_chars:i",
        true,
    ),
    (
        "list_directory",
        "List bounded workspace descendants; never follow links.",
        "path:s depth:i show_hidden:b max_entries:i",
        true,
    ),
    (
        "find_files",
        "Find paths by name or glob.",
        "pattern:s path:s max_results:i sort:s include_ignored:b",
        true,
    ),
    (
        "search_code",
        "Search bounded workspace text with regex, glob exclusions and context.",
        "query!:s path:s glob:s regex:b case:s context:i max_results:i encoding:s include_ignored:b",
        true,
    ),
    (
        "write_file",
        "Create, rewrite or append through the journal. Unknown modes fail closed.",
        "path!:s content!:s mode:s encoding:s expected_version:s dry_run:b expected_preview:s",
        false,
    ),
    (
        "edit_file",
        "Replace exact text. Preserve untouched mixed EOL and reject ambiguous edits.",
        "path!:s old_text:s new_text:s expected_replacements:i edits:ao dry_run:b encoding:s expected_version:s expected_preview:s",
        false,
    ),
    (
        "edit_lines",
        "Insert, replace or delete a range of lines.",
        "path!:s start_line!:i end_line!:i new_content!:s expected_version:s dry_run:b expected_preview:s",
        false,
    ),
    (
        "apply_patch",
        "Apply/preview one unified or Begin Patch batch; verify all inputs before any write.",
        "patch!:s dry_run:b expected_preview:s",
        false,
    ),
    (
        "create_directory",
        "Create project folders and register undo.",
        "path!:s",
        false,
    ),
    (
        "copy_path",
        "Copy files or a bounded project tree, undoable.",
        "source!:s destination!:s overwrite:b dry_run:b expected_preview:s",
        false,
    ),
    (
        "move_path",
        "Move within configured workspaces with a tracked before-image.",
        "source!:s destination!:s overwrite:b dry_run:b expected_preview:s",
        false,
    ),
    (
        "delete_path",
        "Recoverable deletion. Refuse if a before-image cannot be kept.",
        "path!:s recursive:b dry_run:b expected_preview:s",
        false,
    ),
    (
        "list_changes",
        "Inspect durable history and pending/recovery records.",
        "limit:i path:s change_id:i",
        true,
    ),
    (
        "undo_change",
        "Undo a tracked batch without overwriting external edits.",
        "change_id:i force:b",
        false,
    ),
    (
        "git_status",
        "Read the Git status for a project repository.",
        "path:s",
        true,
    ),
    (
        "git_diff",
        "Read staged or working Git diff without external diff programs.",
        "path:s staged:b ref:s context:i stat_only:b",
        true,
    ),
    (
        "git_log",
        "Bounded Git commit history.",
        "path:s max_count:i ref:s",
        true,
    ),
    (
        "git_show",
        "Show a reference or a permitted file at a reference.",
        "ref:s path:s stat_only:b repo_path:s",
        true,
    ),
    (
        "git_add",
        "Stage explicitly selected project paths.",
        "paths!:as repo_path:s",
        false,
    ),
    (
        "git_commit",
        "Commit specified or previously staged paths. No push.",
        "message!:s paths:as repo_path:s",
        false,
    ),
    (
        "git_restore",
        "Unstage or restore explicitly selected paths.",
        "paths!:as staged:b repo_path:s",
        false,
    ),
    (
        "git_branch",
        "List, create or switch Git branches.",
        "action:s name:s repo_path:s",
        false,
    ),
    (
        "get_outline",
        "Outline Python with tree-sitter, or headings in Markdown/TeX.",
        "path!:s",
        true,
    ),
    (
        "find_symbol",
        "Find Python definitions in a file or project without importing it.",
        "name!:s path:s include_body:b max_results:i",
        true,
    ),
    (
        "find_references",
        "Conservative static references using imports, aliases, receivers and lexical scopes.",
        "definition_path!:s symbol!:s scan_root:s max_results:i",
        true,
    ),
    (
        "replace_symbol",
        "Replace exactly one Python definition and reparse before publication.",
        "path!:s symbol!:s new_code!:s dry_run:b expected_preview:s",
        false,
    ),
    (
        "save_checkpoint",
        "Remember goal and next step with fingerprints of 1..12 selected inputs.",
        "item!:s goal!:s next_step!:s files!:as project:s expected_revision:i",
        false,
    ),
    (
        "record_check",
        "Record visual evidence or reported test outcome for an unchanged checkpoint.",
        "item!:s revision!:i kind!:s project:s before:s after:s view:s reviewed:b command_label:s exit_code:i log:s diff:s",
        false,
    ),
    (
        "resume_work",
        "Resume in a new conversation. Recheck source and evidence fingerprints; do not replay commands.",
        "project:s item:s limit:i offset:i",
        true,
    ),
    (
        "get_file_url",
        "Issue an expiring, content-bound download for a single permitted file.",
        "path!:s",
        true,
    ),
    (
        "run_command",
        "Run one named operator-configured project recipe; not a remote shell.",
        "command!:s cwd:s timeout_sec:i max_output_chars:i",
        false,
    ),
    (
        "start_process",
        "Start one named, bounded project recipe in a managed process group.",
        "command!:s cwd:s name:s wait_seconds:n timeout_sec:i",
        false,
    ),
    (
        "list_processes",
        "List only processes created by this native bridge.",
        "",
        true,
    ),
    (
        "read_process_output",
        "Read incremental, bounded output from a managed task.",
        "process_id!:s wait_seconds:i max_chars:i from_start:b",
        true,
    ),
    (
        "send_process_input",
        "Send one of the locally configured reply choices to a managed process.",
        "process_id!:s text!:s press_enter:b",
        false,
    ),
    (
        "stop_process",
        "Stop a bridge-owned process and its Windows job.",
        "process_id!:s",
        false,
    ),
    (
        "latex_build",
        "Build a fresh PDF from an isolated project copy. Shell-escape is disabled.",
        "main_file!:s engine:s timeout_sec:i",
        false,
    ),
    (
        "take_screenshot",
        "Snapshot after local Windows consent; disabled by default.",
        "monitor:i max_width:i",
        false,
    ),
    (
        "kompas_status",
        "Native COM backend and installed type-library availability; does not start CAD.",
        "",
        true,
    ),
    (
        "kompas_api_search",
        "Query real local KOMPAS API5/API7 type libraries.",
        "query!:s api:s k:i",
        true,
    ),
    (
        "kompas_enum_values",
        "Read numeric values from installed KOMPAS constants type libraries.",
        "name!:s",
        true,
    ),
    (
        "kompas_document_info",
        "Inspect views, roughness or SPW BaseObjects on a private copy.",
        "path!:s offset:i limit:i description:i",
        true,
    ),
    (
        "kompas_export",
        "Export a valid native PDF/PNG to a NEW path, with content hashes and undo.",
        "path!:s output_path!:s format:s dpi:i expected_sha256:s",
        false,
    ),
];
fn fields(spec: &Spec) -> impl Iterator<Item = (&'static str, &'static str, bool)> {
    spec.2.split_whitespace().map(|part| {
        let (k, t) = part.split_once(':').unwrap();
        (k.trim_end_matches('!'), t, k.ends_with('!'))
    })
}
fn schema(spec: &Spec) -> V {
    let mut props = serde_json::Map::new();
    let mut required = vec![];
    for (k, t, r) in fields(spec) {
        let mut p = match t {
            "as" => json!({"type":"array","items":{"type":"string"}}),
            "ao" => json!({"type":"array","items":{"type":"object"}}),
            _ => json!({"type":match t{"b"=>"boolean","i"=>"integer","n"=>"number",_=>"string"}}),
        };
        if spec.0 == "write_file" && k == "mode" {
            p["enum"] = json!(["create", "append", "rewrite"]);
        }
        props.insert(k.into(), p);
        if r {
            required.push(k);
        }
    }
    json!({"name":spec.0,"description":spec.1,"inputSchema":{"type":"object","properties":props,"required":required,"additionalProperties":false},"annotations":{"readOnlyHint":spec.3,"destructiveHint":matches!(spec.0,"delete_path"|"git_restore"|"write_file"),"openWorldHint":matches!(spec.0,"latex_build"|"run_command"|"start_process")}})
}
fn validate(spec: &Spec, a: &V) -> Result<()> {
    let o = a.as_object().context("arguments must be an object")?;
    for k in o.keys() {
        ensure!(
            fields(spec).any(|(n, _, _)| n == k),
            "unexpected argument: {k}"
        )
    }
    for (k, t, r) in fields(spec) {
        match o.get(k) {
            None => ensure!(!r, "missing {k}"),
            Some(v) => {
                let ok = match t {
                    "s" => v.is_string(),
                    "b" => v.is_boolean(),
                    "i" => v.is_i64() || v.is_u64(),
                    "n" => v.is_number(),
                    "as" => v.as_array().is_some_and(|x| x.iter().all(V::is_string)),
                    "ao" => v.as_array().is_some_and(|x| x.iter().all(V::is_object)),
                    _ => false,
                };
                ensure!(ok, "invalid type: {k}");
            }
        }
    }
    Ok(())
}
struct Share {
    source: String,
    digest: String,
    expires: Instant,
    bytes: Option<Vec<u8>>,
    leaf: String,
}
struct Core {
    app: App,
    tasks: os::Tasks,
    shares: HashMap<String, Share>,
    events: VecDeque<(String, bool)>,
    public: String,
    port: u16,
    tunnel: Arc<Mutex<String>>,
}
fn percent(b: &[u8]) -> String {
    b.iter()
        .map(|&x| {
            if x.is_ascii_alphanumeric() || b"-_.~".contains(&x) {
                (x as char).to_string()
            } else {
                format!("%{x:02X}")
            }
        })
        .collect()
}
impl Core {
    fn new(app: App) -> Result<Self> {
        let port = port(&app.cfg, "mcp_port", 8877)?;
        let public = s(&app.cfg, "public_url", "")
            .trim_end_matches('/')
            .to_owned();
        ensure!(
            public.is_empty() || valid_https(&public),
            "public_url must be an HTTPS origin without credentials, paths or query"
        );
        Ok(Self {
            app,
            tasks: os::Tasks::default(),
            shares: HashMap::new(),
            events: VecDeque::new(),
            public,
            port,
            tunnel: Arc::new(Mutex::new("not started".into())),
        })
    }
    fn enabled(&self, n: &str) -> bool {
        (!n.starts_with("kompas_") || cfg!(feature = "kompas"))
            && !self.app.cfg["disabled_tools"]
                .as_array()
                .is_some_and(|x| x.iter().any(|v| v == n))
    }
    fn list(&self) -> Vec<V> {
        TOOLS
            .iter()
            .filter(|sp| self.enabled(sp.0))
            .map(schema)
            .collect()
    }
    fn status(&self) -> V {
        json!({"name":"Open Notion Bridge Rust","version":VER,"implementation":"rust","python_runtime":false,"kompas_compiled":cfg!(feature="kompas"),"tools":self.list().len(),"mode":self.app.mode,"workspaces":self.app.roots.keys().collect::<Vec<_>>(),"read_only":self.app.ro,"default_workspace":self.app.default,"transport":["streamable-http","legacy-sse","stdio"],"tunnel":self.tunnel.lock().unwrap_or_else(|e|e.into_inner()).clone(),"recipe_execution":"configured project tasks only","state_format":"native-v1"})
    }
    fn share(&mut self, a: &V, screenshot: bool) -> Result<V> {
        self.shares.retain(|_, sh| sh.expires > Instant::now());
        ensure!(self.shares.len() < 128, "too many active file shares");
        let (source, bytes, leaf) = if screenshot {
            ensure!(
                self.app.mode == "agent" && self.app.cfg["allow_screen_capture"] == true,
                "screen capture disabled; requires agent mode and local opt-in"
            );
            let bytes =
                os::screenshot(num(a, "monitor", 1, 32)?, num(a, "max_width", 1600, 4096)?)?;
            (String::new(), bytes, "screen.png".to_owned())
        } else {
            let t = self.app.resolve(req(a, "path")?, false)?;
            let f = t
                .path
                .file_name()
                .context("file required")?
                .to_string_lossy()
                .into_owned();
            let b = project::read(&t.path, project::MAX)?;
            (t.label, b, f)
        };
        let key = project::random()?;
        let digest = project::hash(&bytes);
        let size = bytes.len();
        let origin = if self.public.is_empty() {
            format!("http://127.0.0.1:{}", self.port)
        } else {
            self.public.clone()
        };
        let encoded = percent(leaf.as_bytes());
        let url = format!("{origin}/files/{key}/{encoded}");
        self.shares.insert(
            key,
            Share {
                source,
                digest: digest.clone(),
                expires: Instant::now() + Duration::from_secs(86400),
                bytes: if screenshot { Some(bytes) } else { None },
                leaf: encoded,
            },
        );
        Ok(json!({"url":url,"expires_in_seconds":86400,"size":size,"sha256":digest}))
    }
    fn shared(&self, path: &str) -> Result<(Vec<u8>, String)> {
        let (k, leaf) = path
            .strip_prefix("/files/")
            .and_then(|x| x.split_once('/'))
            .context("invalid capability")?;
        let share = self.shares.get(k).context("unknown capability")?;
        ensure!(
            share.expires > Instant::now() && share.leaf == leaf,
            "invalid or expired capability"
        );
        let data = if let Some(b) = &share.bytes {
            b.clone()
        } else {
            let f = self.app.resolve(&share.source, false)?;
            project::read(&f.path, project::MAX)?
        };
        ensure!(project::hash(&data) == share.digest, "file content changed");
        let mime = match leaf
            .rsplit('.')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "pdf" => "application/pdf",
            _ => "application/octet-stream",
        };
        Ok((data, mime.into()))
    }
    fn call(&mut self, n: &str, a: &V) -> Result<V> {
        let sp = TOOLS
            .iter()
            .find(|sp| sp.0 == n && self.enabled(n))
            .context("unknown or disabled tool")?;
        validate(sp, a)?;
        if !sp.3 && !(n == "git_branch" && s(a, "action", "list") == "list") {
            self.app.allows_write()?;
        }
        let res = match n {
            "get_status" => Ok(self.status()),
            "save_checkpoint" | "record_check" | "resume_work" => self.app.handoff(n, a),
            "read_document" => self.app.document(a),
            "get_outline" | "find_references" | "find_symbol" | "replace_symbol" => {
                self.app.navigation(n, a)
            }
            "get_file_url" | "take_screenshot" => self.share(a, n == "take_screenshot"),
            "run_command"
            | "start_process"
            | "list_processes"
            | "read_process_output"
            | "send_process_input"
            | "stop_process" => self.tasks.tool(&self.app, n, a),
            "latex_build" => self.app.latex(a),
            #[cfg(feature = "kompas")]
            _ if n.starts_with("kompas_") => cad::handle(&self.app, n, a),
            _ if n.starts_with("git_") => os::git(&self.app, n, a),
            _ => self.app.files(n, a),
        };
        self.events.push_back((n.to_string(), res.is_ok()));
        if self.events.len() > 80 {
            self.events.pop_front();
        }
        res
    }
}
fn port(cfg: &V, k: &str, d: u16) -> Result<u16> {
    let n = cfg
        .get(k)
        .map(|v| v.as_u64().ok_or_else(|| anyhow!("invalid {k}")))
        .transpose()?
        .unwrap_or(d as u64);
    ensure!((1..=65535).contains(&n), "invalid {k}");
    Ok(n as u16)
}
fn valid_https(s: &str) -> bool {
    s.strip_prefix("https://").is_some_and(|h| {
        !h.is_empty()
            && h.len() < 250
            && h.chars()
                .all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c))
    })
}
fn rpc_err(id: V, code: i32, msg: &str) -> V {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":msg}})
}
fn rpc(core: &mut Core, msg: &V) -> Option<V> {
    if !msg.is_object() || msg["jsonrpc"] != "2.0" || !msg["method"].is_string() {
        return Some(rpc_err(V::Null, -32600, "Invalid Request"));
    }
    let id = msg.get("id")?;
    if !(id.is_string() || id.is_i64() || id.is_u64()) {
        return Some(rpc_err(V::Null, -32600, "Invalid request id"));
    }
    let p = &msg["params"];
    let method = msg["method"].as_str().unwrap();
    let result = match method {
        "initialize" => {
            let want = s(p, "protocolVersion", PROTO[0]);
            json!({"protocolVersion":if PROTO.contains(&want){want}else{PROTO[0]},"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"open-notion-bridge-rust","version":VER},"instructions":"Use resume_work to continue. Read workspace files, not the entire PC. A prior check is not current if inputs changed. Use dry_run before applying patches. Do not replay stored commands."})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools":core.list()}),
        "tools/call" => {
            let Some(name) = p["name"].as_str() else {
                return Some(rpc_err(id.clone(), -32602, "tool name required"));
            };
            let empty = json!({});
            let a = p.get("arguments").unwrap_or(&empty);
            let (text, err) = match core.call(name, a) {
                Ok(V::String(s)) => (s, false),
                Ok(x) => (x.to_string(), false),
                Err(e) => (format!("{e:#}"), true),
            };
            json!({"content":[{"type":"text","text":text}],"isError":err})
        }
        "resources/list" | "prompts/list" => {
            if method == "resources/list" {
                json!({"resources":[]})
            } else {
                json!({"prompts":[]})
            }
        }
        _ => return Some(rpc_err(id.clone(), -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
fn stdio(mut c: Core) -> Result<()> {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let stdout = io::stdout();
    let mut output = stdout.lock();
    loop {
        let mut line = vec![];
        let n = (&mut input)
            .take((BODY + 1) as u64)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        ensure!(line.len() <= BODY, "oversized stdio frame");
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let r = match serde_json::from_slice::<V>(&line) {
            Ok(m) => rpc(&mut c, &m),
            Err(_) => Some(rpc_err(V::Null, -32700, "Parse error")),
        };
        if let Some(v) = r {
            serde_json::to_writer(&mut output, &v)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
    Ok(())
}

fn hdr(k: &str, v: &str) -> Header {
    Header::from_bytes(k.as_bytes(), v.as_bytes()).expect("static/validated header")
}
fn response(req: Request, code: u16, mime: &str, bytes: Vec<u8>, extra: Vec<Header>) {
    let mut r = Response::from_data(bytes)
        .with_status_code(StatusCode(code))
        .with_header(hdr("Content-Type", mime))
        .with_header(hdr("Cache-Control", "no-store"))
        .with_header(hdr("X-Content-Type-Options", "nosniff"));
    for h in extra {
        r.add_header(h);
    }
    let _ = req.respond(r);
}
fn resp(req: Request, code: u16, v: V) {
    response(
        req,
        code,
        "application/json",
        v.to_string().into_bytes(),
        vec![],
    )
}
fn hd(req: &Request, k: &str) -> Option<String> {
    let mut vs = req
        .headers()
        .iter()
        .filter(|h| h.field.as_str().as_str().eq_ignore_ascii_case(k));
    let v = vs.next()?.value.as_str();
    if vs.next().is_some() {
        None
    } else {
        Some(v.to_owned())
    }
}
fn same(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for (i, x) in a.iter().enumerate() {
        diff |= usize::from(*x ^ b.get(i).copied().unwrap_or(0))
    }
    diff == 0
}
struct Policy {
    host: Vec<String>,
    origin: Vec<String>,
    token: String,
    admin_key: String,
    mp: u16,
    dp: u16,
}
fn local_hosts(port: u16) -> Vec<String> {
    ["localhost", "127.0.0.1", "[::1]"]
        .iter()
        .flat_map(|v| [(*v).to_owned(), format!("{v}:{port}")])
        .collect()
}
impl Policy {
    fn new(c: &Core, dp: u16) -> Result<Self> {
        let token = req(&c.app.cfg, "token")?.to_owned();
        ensure!(
            token.len() >= 24
                && token.len() <= 256
                && !token.chars().any(|x| x.is_whitespace() || x.is_control()),
            "HTTP requires a private bearer token, 24..256 characters"
        );
        let mut hosts = local_hosts(c.port);
        let mut origins = hosts
            .iter()
            .map(|h| format!("http://{h}"))
            .collect::<Vec<_>>();
        if !c.public.is_empty() {
            hosts.push(c.public[8..].to_ascii_lowercase());
            origins.push(c.public.to_ascii_lowercase());
        }
        for x in c.app.cfg["allowed_hosts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(V::as_str)
        {
            ensure!(!x.contains(['*', '/', '@']), "explicit host required");
            hosts.push(x.to_ascii_lowercase());
        }
        for x in c.app.cfg["allowed_origins"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(V::as_str)
        {
            ensure!(!x.contains('*'), "explicit origin required");
            origins.push(x.trim_end_matches('/').to_ascii_lowercase());
        }
        Ok(Self {
            host: hosts,
            origin: origins,
            token,
            admin_key: project::random()?,
            mp: c.port,
            dp,
        })
    }
}
type Shared = Arc<Mutex<Core>>;
type Senders = Arc<Mutex<HashMap<String, mpsc::SyncSender<Vec<u8>>>>>;
struct SseRegistration {
    key: String,
    senders: Senders,
}
impl Drop for SseRegistration {
    fn drop(&mut self) {
        if let Ok(mut txs) = self.senders.lock() {
            txs.remove(&self.key);
        }
    }
}
const DASH: &str = r#"<!doctype html><html lang="ru"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Open Notion Bridge · Rust</title><style>html{font:16px/1.5 system-ui;color:#172529;background:#edf2ee}body{max-width:52rem;margin:6vh auto;padding:1.4rem}header{border-bottom:3px solid #317052;padding-bottom:1rem}h1{letter-spacing:-.05em;margin:.1em 0}small{font:600 .8em ui-monospace,monospace;color:#285f48}pre{white-space:pre-wrap;overflow-wrap:anywhere;padding:1rem;background:white;border:1px solid #baCDC2}button{font:inherit;color:white;background:#215b42;border:0;border-radius:.4rem;padding:.5rem .8rem}</style><header><small>ЛОКАЛЬНАЯ ПАНЕЛЬ / RUST</small><h1>Open Notion Bridge</h1><span>Состояние этого экземпляра, без вывода ключей доступа.</span></header><p><button id="refresh" type="button">Обновить состояние</button></p><pre id="status">Подключение…</pre><small>Последние обращения</small><pre id="events"></pre><script nonce="{{KEY}}">async function update(){try{const r=await fetch('/api/status',{headers:{'X-Bridge-Key':'{{KEY}}'},cache:'no-store'});if(!r.ok)throw Error('HTTP '+r.status);const v=await r.json();document.querySelector('#status').textContent=[v.status.name+' '+v.status.version,'MCP: '+v.local_mcp,'Инструменты: '+v.status.tools,'Режим: '+v.status.mode,'Рабочие папки: '+v.status.workspaces.join(', '),'Туннель: '+v.status.tunnel].join('\n');document.querySelector('#events').textContent=v.events.map(e=>(e[1]?'OK  ':'ERR ')+e[0]).join('\n')||'Пока нет';}catch(e){document.querySelector('#status').textContent=String(e);}}document.querySelector('#refresh').onclick=update;update();</script></html>"#;
fn dashboard(req: Request, core: &Shared, policy: &Policy) {
    let host = hd(&req, "Host").unwrap_or_default().to_ascii_lowercase();
    let proxy = req.headers().iter().any(|h| {
        let n = h.field.as_str().as_str().to_ascii_lowercase();
        n == "forwarded" || n.starts_with("x-forwarded-")
    });
    if proxy
        || !local_hosts(policy.dp).contains(&host)
        || !req.remote_addr().is_some_and(|x| x.ip().is_loopback())
    {
        return resp(req, 403, json!({"error":"local dashboard only"}));
    }
    if req.method() != &Method::Get {
        return resp(req, 405, json!({"error":"GET only"}));
    }
    let url = req.url().to_owned();
    if url == "/" {
        let csp = format!(
            "default-src 'none'; connect-src 'self'; style-src 'unsafe-inline'; script-src 'nonce-{}'; frame-ancestors 'none'",
            policy.admin_key
        );
        return response(
            req,
            200,
            "text/html; charset=utf-8",
            DASH.replace("{{KEY}}", &policy.admin_key).into_bytes(),
            vec![hdr("Content-Security-Policy", &csp)],
        );
    }
    if !same(
        hd(&req, "X-Bridge-Key").unwrap_or_default().as_bytes(),
        policy.admin_key.as_bytes(),
    ) {
        return resp(req, 403, json!({"error":"dashboard key required"}));
    }
    let c = core.lock().unwrap_or_else(|e| e.into_inner());
    if url == "/api/status" {
        resp(
            req,
            200,
            json!({"status":c.status(),"local_mcp":format!("http://127.0.0.1:{}/mcp",policy.mp),"events":c.events.iter().rev().take(20).collect::<Vec<_>>() }),
        );
    } else if url == "/api/tools" {
        resp(req, 200, json!(c.list()));
    } else {
        resp(req, 404, json!({"error":"not found"}));
    }
}
fn serve(mut core: Core) -> Result<()> {
    let dp = port(&core.app.cfg, "dashboard_port", 8876)?;
    ensure!(dp != core.port, "MCP and dashboard ports must differ");
    let policy = Arc::new(Policy::new(&core, dp)?);
    let m = Arc::new(
        Server::http(("127.0.0.1", core.port))
            .map_err(|e| anyhow!("MCP port {} unavailable: {e}", core.port))?,
    );
    let dash = Server::http(("127.0.0.1", dp))
        .map_err(|e| anyhow!("dashboard port {dp} unavailable: {e}"))?;
    os::tunnel(&core.app.cfg, core.port, core.tunnel.clone())?;
    eprintln!(
        "Open Notion Bridge Rust {VER}\nDashboard: http://127.0.0.1:{dp}/\nMCP: http://127.0.0.1:{}/mcp",
        core.port
    );
    if core.app.cfg["open_dashboard_on_start"] == true {
        #[cfg(windows)]
        {
            use windows::{
                Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
                core::HSTRING,
            };
            let url = HSTRING::from(format!("http://127.0.0.1:{dp}/"));
            unsafe {
                let _ = ShellExecuteW(
                    None,
                    windows::core::w!("open"),
                    &url,
                    None,
                    None,
                    SW_SHOWNORMAL,
                );
            }
        }
    }
    core.tasks.tick();
    let core = Arc::new(Mutex::new(core));
    let c = core.clone();
    let p = policy.clone();
    thread::spawn(move || {
        for r in dash.incoming_requests() {
            dashboard(r, &c, &p)
        }
    });
    let c = core.clone();
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(1));
            if let Ok(mut h) = c.try_lock() {
                h.tasks.tick();
            }
        }
    });
    let senders: Senders = Arc::default();
    let attempts = Arc::new(Mutex::new(VecDeque::<Instant>::new()));
    for _ in 0..3 {
        let (m, c, p, senders, attempts) = (
            m.clone(),
            core.clone(),
            policy.clone(),
            senders.clone(),
            attempts.clone(),
        );
        thread::spawn(move || {
            for req in m.incoming_requests() {
                http(req, &c, &p, &senders, &attempts);
            }
        });
    }
    for r in m.incoming_requests() {
        http(r, &core, &policy, &senders, &attempts)
    }
    Ok(())
}
fn http(
    mut req: Request,
    c: &Shared,
    p: &Policy,
    senders: &Senders,
    attempts: &Mutex<VecDeque<Instant>>,
) {
    let path = req.url().to_owned();
    let host = hd(&req, "Host").unwrap_or_default().to_ascii_lowercase();
    if !p.host.contains(&host) {
        return resp(req, 421, json!({"error":"host not allowed"}));
    }
    if req.headers().iter().any(|h| h.field.equiv("Origin"))
        && !hd(&req, "Origin").is_some_and(|o| p.origin.contains(&o.to_ascii_lowercase()))
    {
        return resp(req, 403, json!({"error":"origin not allowed"}));
    }
    if path == "/healthz" && req.method() == &Method::Get {
        return resp(req, 200, json!({"ok":true,"version":VER}));
    }
    if path == "/hello" {
        return resp(req, 404, json!({"error":"not found"}));
    }
    if path.starts_with("/files/") && req.method() == &Method::Get {
        let r = c.lock().unwrap_or_else(|e| e.into_inner()).shared(&path);
        return match r {
            Ok((b, m)) => response(
                req,
                200,
                &m,
                b,
                vec![
                    hdr("Content-Disposition", "attachment"),
                    hdr("Content-Security-Policy", "default-src 'none'"),
                ],
            ),
            Err(_) => resp(req, 404, json!({"error":"file unavailable"})),
        };
    }
    if !same(
        hd(&req, "Authorization")
            .unwrap_or_default()
            .strip_prefix("Bearer ")
            .unwrap_or("")
            .as_bytes(),
        p.token.as_bytes(),
    ) {
        let mut a = attempts.lock().unwrap_or_else(|e| e.into_inner());
        while a
            .front()
            .is_some_and(|t| t.elapsed() > Duration::from_secs(60))
        {
            a.pop_front();
        }
        if a.len() >= 30 {
            return resp(req, 429, json!({"error":"too many failed requests"}));
        }
        a.push_back(Instant::now());
        return response(
            req,
            401,
            "application/json",
            b"{\"error\":\"bearer token required\"}".to_vec(),
            vec![hdr("WWW-Authenticate", "Bearer")],
        );
    }
    if path == "/sse" && req.method() == &Method::Get {
        let mut s = senders.lock().unwrap_or_else(|e| e.into_inner());
        if s.len() >= 8 {
            return resp(req, 429, json!({"error":"SSE connection limit"}));
        }
        let Ok(k) = project::random() else {
            return resp(req, 500, json!({"error":"random source unavailable"}));
        };
        let (tx, rx) = mpsc::sync_channel(16);
        s.insert(k.clone(), tx);
        drop(s);
        let event = format!("event: endpoint\ndata: /messages/?session_id={k}\n\n");
        let registration = SseRegistration {
            key: k,
            senders: senders.clone(),
        };
        thread::spawn(move || {
            let _registration = registration;
            let mut w = req.into_writer();
            if w.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n").and_then(|_|w.write_all(event.as_bytes())).and_then(|_|w.flush()).is_err(){return}
            let expires = Instant::now() + Duration::from_secs(3600);
            while Instant::now() < expires {
                let data = match rx.recv_timeout(Duration::from_secs(15)) {
                    Ok(data) => data,
                    Err(mpsc::RecvTimeoutError::Timeout) => b": keepalive\n\n".to_vec(),
                    Err(_) => break,
                };
                if w.write_all(&data).and_then(|_| w.flush()).is_err() {
                    break;
                }
            }
        });
        return;
    }
    let legacy = path.strip_prefix("/messages/?session_id=");
    if path != "/mcp" && legacy.is_none() {
        return resp(req, 404, json!({"error":"not found"}));
    }
    if req.method() != &Method::Post {
        return resp(req, 405, json!({"error":"POST required"}));
    }
    if let Some(v) = hd(&req, "MCP-Protocol-Version")
        && !PROTO.contains(&v.as_str())
    {
        return resp(req, 400, json!({"error":"unsupported protocol version"}));
    }
    if !hd(&req, "Content-Type").is_some_and(|x| {
        x.split(';')
            .next()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
    }) {
        return resp(req, 415, json!({"error":"application/json required"}));
    }
    if req.body_length().is_some_and(|n| n > BODY) {
        return resp(req, 413, json!({"error":"request too large"}));
    }
    let sender = if let Some(k) = legacy {
        let tx = senders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(k)
            .cloned();
        if tx.is_none() {
            return resp(req, 404, json!({"error":"session unavailable"}));
        }
        tx
    } else {
        None
    };
    let mut b = vec![];
    if req
        .as_reader()
        .take((BODY + 1) as u64)
        .read_to_end(&mut b)
        .is_err()
        || b.len() > BODY
    {
        return resp(req, 413, json!({"error":"invalid request length"}));
    }
    let r = match serde_json::from_slice::<V>(&b) {
        Ok(v) => rpc(&mut c.lock().unwrap_or_else(|e| e.into_inner()), &v),
        Err(_) => Some(rpc_err(V::Null, -32700, "Parse error")),
    };
    if let Some(tx) = sender {
        if let Some(v) = r
            && tx
                .try_send(format!("event: message\ndata: {v}\n\n").into_bytes())
                .is_err()
        {
            return resp(req, 503, json!({"error":"SSE client not reading"}));
        }
        response(req, 202, "text/plain", vec![], vec![])
    } else if let Some(v) = r {
        let accept = hd(&req, "Accept").unwrap_or_default();
        if accept.contains("text/event-stream") && !accept.contains("application/json") {
            response(
                req,
                200,
                "text/event-stream",
                format!("event: message\ndata: {v}\n\n").into_bytes(),
                vec![],
            )
        } else {
            resp(req, 200, v)
        }
    } else {
        response(req, 202, "text/plain", vec![], vec![])
    }
}
fn settings(path: &Path) -> Result<App> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    if !path.exists() {
        let work = parent.join("workspace");
        fs::create_dir_all(&work)?;
        let root = fs::canonicalize(work)?;
        let cfg = json!({"schema":1,"token":project::random()?,"mode":"safe","workspaces":{"main":root},"default_workspace":"main","readonly_workspaces":[],"mcp_port":8877,"dashboard_port":8876,"tunnel_mode":"none","public_url":"","kompas_live":false,"allow_screen_capture":false,"recipes":{},"open_dashboard_on_start":false});
        project::atomic(path, &serde_json::to_vec_pretty(&cfg)?, true)?;
    }
    let raw = project::read(path, 1024 * 1024)?;
    let cfg: V = serde_json::from_slice(raw.strip_prefix(&[239, 187, 191]).unwrap_or(&raw))?;
    ensure!(cfg.is_object(), "config must be an object");
    App::load(cfg, path, &parent.join(".bridge-rust-state"))
}
const HELP: &str = "Open Notion Bridge / Rust native\n  OpenNotionBridge-Rust.exe                    start local dashboard and authenticated MCP\n  --serve | --stdio                            HTTP or line-delimited MCP\n  --config PATH                                private native JSON config\n  --call TOOL [JSON] | --args-file JSON_FILE   one native, local tool call\n  --self-test                                  run isolated native smoke checks\n  --version | --help\nFirst launch: %LOCALAPPDATA%/OpenNotionBridge-Rust/bridge-rust.json. Defaults: 127.0.0.1:8877 (MCP), 8876 (dashboard), safe, tunnel off. No Python dependency. No auto-start registration. Use a separate config and ports when testing beside 2.x.";
fn self_test() -> Result<()> {
    let t = tempfile::tempdir()?;
    let cfg = t.path().join("bridge-rust.json");
    let w = t.path().join("fixture");
    fs::create_dir(&w)?;
    let conf = json!({"workspaces":{"demo":w},"mode":"developer","default_workspace":"demo","token":project::random()?,"kompas_live":false});
    fs::write(&cfg, serde_json::to_vec(&conf)?)?;
    let mut c = Core::new(settings(&cfg)?)?;
    ensure!(
        c.list().len() == if cfg!(feature = "kompas") { 47 } else { 42 },
        "catalog mismatch"
    );
    let a = c.call(
        "write_file",
        &json!({"path":"sample.txt","content":"before\n","mode":"create"}),
    )?;
    ensure!(a["change_id"].is_number(), "write was not journalled");
    c.call(
        "save_checkpoint",
        &json!({"item":"smoke","goal":"test","next_step":"review","files":["sample.txt"]}),
    )?;
    let e = c.call(
        "edit_file",
        &json!({"path":"sample.txt","old_text":"before","new_text":"after"}),
    )?;
    drop(c);
    let mut c = Core::new(settings(&cfg)?)?;
    let h = c.call("resume_work", &json!({"item":"smoke"}))?;
    ensure!(h["items"][0]["status"] == "stale", "stale detection failed");
    c.call("undo_change", &json!({"change_id":e["change_id"]}))?;
    ensure!(
        fs::read(w.join("sample.txt"))? == b"before\n",
        "undo mismatch"
    );
    println!(
        "PASS native self-test: tool catalog, write, checkpoint, restart, stale, byte-exact undo. No Python or CAD started."
    );
    Ok(())
}
fn run() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args.iter().any(|x| x == "--help" || x == "-h") {
        println!("{HELP}");
        return Ok(());
    }
    if args.iter().any(|x| x == "--version" || x == "-V") {
        println!("Open Notion Bridge Rust {VER}");
        return Ok(());
    }
    if args.iter().any(|x| x == "--self-test") {
        return self_test();
    }
    let mut cmd = "serve";
    let mut cfg = None;
    let mut tool = String::new();
    let mut raw = None;
    let mut file = None;
    let mut i = 0;
    while i < args.len() {
        let v = &args[i];
        i += 1;
        match v.as_str() {
            "--serve" => cmd = "serve",
            "--stdio" => cmd = "stdio",
            "--config" => {
                cfg = Some(PathBuf::from(
                    args.get(i).context("--config path required")?,
                ));
                i += 1;
            }
            "--call" => {
                cmd = "call";
                tool = args.get(i).context("tool name required")?.clone();
                i += 1;
                if args.get(i).is_some_and(|x| x.starts_with('{')) {
                    raw = Some(args[i].clone());
                    i += 1;
                }
            }
            "--args-file" => {
                file = Some(PathBuf::from(
                    args.get(i).context("JSON filename required")?,
                ));
                i += 1;
            }
            _ => bail!("unknown option {v}; see --help"),
        }
    }
    let cfg = cfg.unwrap_or_else(|| {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(Path::to_owned))
                    .unwrap_or_else(|| PathBuf::from("."))
            })
            .join("OpenNotionBridge-Rust")
            .join("bridge-rust.json")
    });
    let mut c = Core::new(settings(&cfg)?)?;
    match cmd {
        "serve" => serve(c),
        "stdio" => stdio(c),
        _ => {
            let a = if let Some(p) = file {
                let b = project::read(&p, BODY as u64)?;
                serde_json::from_slice(b.strip_prefix(&[239, 187, 191]).unwrap_or(&b))?
            } else {
                serde_json::from_str(raw.as_deref().unwrap_or("{}"))?
            };
            println!("{}", serde_json::to_string_pretty(&c.call(&tool, &a)?)?);
            Ok(())
        }
    }
}
fn main() {
    if let Err(e) = run() {
        eprintln!("Open Notion Bridge: {e:#}");
        std::process::exit(1);
    }
}
