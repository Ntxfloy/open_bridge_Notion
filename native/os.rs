//! External programs are explicit native dependencies, not an embedded scripting runtime.
use crate::project::{self, App, Change, Node, Target, flag, num, req, s, strings};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value as V, json};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::{Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
#[cfg(windows)]
struct Group(isize);
#[cfg(windows)]
impl Group {
    fn assign(c: &Child) -> Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{
            Foundation::{CloseHandle, HANDLE},
            System::JobObjects::*,
        };
        unsafe {
            let h = CreateJobObjectW(None, None)?;
            let mut lim = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            lim.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if let Err(e) = SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                (&lim as *const _) as _,
                size_of_val(&lim) as u32,
            )
            .and_then(|_| AssignProcessToJobObject(h, HANDLE(c.as_raw_handle())))
            {
                let _ = CloseHandle(h);
                return Err(e.into());
            }
            Ok(Self(h.0 as isize))
        }
    }
    fn stop(&self) {
        use windows::Win32::{Foundation::HANDLE, System::JobObjects::TerminateJobObject};
        unsafe {
            let _ = TerminateJobObject(HANDLE(self.0 as _), 1);
        }
    }
}
#[cfg(windows)]
impl Drop for Group {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(windows::Win32::Foundation::HANDLE(
                self.0 as _,
            ));
        }
    }
}
#[cfg(not(windows))]
struct Group;
#[cfg(not(windows))]
impl Group {
    fn assign(_: &Child) -> Result<Self> {
        Ok(Self)
    }
    fn stop(&self) {}
}
fn spawn(cmd: &mut Command) -> Result<(Child, Group)> {
    let mut child = cmd.spawn().context("program could not start")?;
    match Group::assign(&child) {
        Ok(g) => Ok((child, g)),
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(e)
        }
    }
}
fn drain(
    mut s: impl Read + Send + 'static,
    cap: usize,
) -> thread::JoinHandle<std::io::Result<(Vec<u8>, bool)>> {
    thread::spawn(move || {
        let mut out = vec![];
        let mut buf = [0; 8192];
        let mut truncated = false;
        loop {
            let n = s.read(&mut buf)?;
            if n == 0 {
                break;
            }
            let keep = (cap - out.len()).min(n);
            out.extend_from_slice(&buf[..keep]);
            truncated |= keep < n;
        }
        Ok((out, truncated))
    })
}
pub fn capture(mut cmd: Command, secs: u64, cap: usize) -> Result<(i32, String, String, bool)> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut c, g) = spawn(&mut cmd)?;
    let out = drain(c.stdout.take().unwrap(), cap);
    let err = drain(c.stderr.take().unwrap(), cap);
    let until = Instant::now() + Duration::from_secs(secs);
    let mut timed = false;
    let status = loop {
        if let Some(s) = c.try_wait()? {
            break s;
        }
        if Instant::now() >= until {
            timed = true;
            g.stop();
            let _ = c.kill();
            break c.wait()?;
        }
        thread::sleep(Duration::from_millis(15))
    };
    #[cfg(windows)]
    drop(g);
    let (o, t1) = out.join().map_err(|_| anyhow!("stdout reader failed"))??;
    let (e, t2) = err.join().map_err(|_| anyhow!("stderr reader failed"))??;
    ensure!(!timed, "process timed out");
    Ok((
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o).into_owned(),
        String::from_utf8_lossy(&e).into_owned(),
        t1 || t2,
    ))
}
fn gitcmd(app: &App, dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .args(["--no-pager", "-c", "core.fsmonitor=false", "-c"])
        .arg(format!(
            "core.hooksPath={}",
            app.state.join("no-hooks").display()
        ))
        .args(["-c", "credential.interactive=false"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0");
    cmd
}
fn refok(s: &str) -> bool {
    !s.starts_with('-')
        && s.len() <= 180
        && s.chars()
            .all(|x| x.is_ascii_alphanumeric() || "/_.-~^".contains(x))
}
fn dir(t: &Target) -> &Path {
    if t.path.is_dir() {
        &t.path
    } else {
        t.path.parent().unwrap_or(&t.root)
    }
}
pub fn git(app: &App, name: &str, a: &V) -> Result<V> {
    let paths =
        if matches!(name, "git_add" | "git_restore" | "git_commit") && a.get("paths").is_some() {
            strings(a, "paths")?
        } else {
            vec![]
        };
    let where_ = if matches!(
        name,
        "git_show" | "git_add" | "git_commit" | "git_restore" | "git_branch"
    ) {
        s(a, "repo_path", paths.first().map_or(".", String::as_str))
    } else {
        s(a, "path", ".")
    };
    let t = app.resolve(where_, false)?;
    let mut probe = gitcmd(app, dir(&t));
    probe.args(["rev-parse", "--show-toplevel"]);
    let (rc, out, err, _) = capture(probe, 10, 4096)?;
    ensure!(rc == 0, "not a Git repository: {}", err.trim());
    let top = fs::canonicalize(out.trim())?;
    ensure!(
        top.starts_with(&t.root),
        "repository root must be inside the workspace"
    );
    let write = matches!(name, "git_add" | "git_commit" | "git_restore")
        || (name == "git_branch" && s(a, "action", "list") != "list");
    if write {
        app.allows_write()?;
        ensure!(
            !app.ro
                .iter()
                .any(|alias| top.starts_with(&app.roots[alias])
                    || app.roots[alias].starts_with(&top)),
            "repository overlaps a reference workspace"
        );
    }
    let exclusions = app.git_exclusions(&top);
    let scoped = |cmd: &mut Command| {
        cmd.arg("--");
        if let Ok(rel) = t.path.strip_prefix(&top)
            && !rel.as_os_str().is_empty()
        {
            cmd.arg(format!(
                ":(literal){}",
                rel.to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/")
            ));
        }
        cmd.args(&exclusions);
    };
    let mut cmd = gitcmd(app, &top);
    let rf = s(a, "ref", "");
    ensure!(refok(rf), "invalid git ref");
    let rels = paths
        .iter()
        .map(|p| {
            let r = app.resolve(p, write)?;
            let rp = r.path.strip_prefix(&top).context("different repository")?;
            ensure!(!rp.as_os_str().is_empty(), "name explicit git paths");
            Ok(format!(
                ":(literal){}",
                rp.to_string_lossy().replace('\\', "/")
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    match name {
        "git_status" => {
            cmd.args([
                "status",
                "--branch",
                "--porcelain=v1",
                "--untracked-files=normal",
            ]);
            scoped(&mut cmd);
        }
        "git_diff" => {
            cmd.args(["diff", "--no-ext-diff", "--no-textconv"]);
            let context = num(a, "context", 3, 20)?;
            // -U requests a patch. Git adds --stat to that output rather than replacing it.
            if flag(a, "stat_only") {
                cmd.arg("--stat");
            } else {
                cmd.arg(format!("--unified={context}"));
            }
            if flag(a, "staged") {
                cmd.arg("--cached");
            }
            if !rf.is_empty() {
                cmd.arg(rf);
            }
            scoped(&mut cmd);
        }
        "git_log" => {
            cmd.arg("log")
                .arg(format!("-{}", num(a, "max_count", 20, 100)?))
                .arg("--format=%h %ad %an %s")
                .arg("--date=short");
            if !rf.is_empty() {
                cmd.arg(rf);
            }
            scoped(&mut cmd);
        }
        "git_show" => {
            let rf = if rf.is_empty() { "HEAD" } else { rf };
            cmd.args(["show", "--no-ext-diff", "--no-textconv"]);
            if flag(a, "stat_only") {
                cmd.arg("--stat");
            }
            if !s(a, "path", "").is_empty() {
                let r = app.resolve(req(a, "path")?, false)?;
                cmd.arg(format!(
                    "{rf}:{}",
                    r.path
                        .strip_prefix(&top)?
                        .to_string_lossy()
                        .replace('\\', "/")
                ));
            } else {
                cmd.arg(rf).arg("--").args(&exclusions);
            }
        }
        "git_add" | "git_restore" => {
            ensure!(!rels.is_empty(), "name explicit paths");
            cmd.arg(if name == "git_add" { "add" } else { "restore" });
            if name == "git_restore" && flag(a, "staged") {
                cmd.arg("--staged");
            }
            cmd.arg("--").args(rels).args(&exclusions);
        }
        "git_branch" => {
            let act = s(a, "action", "list");
            if act == "list" {
                cmd.args(["branch", "--list", "--no-color"]);
            } else {
                let n = req(a, "name")?;
                ensure!(
                    !n.is_empty() && refok(n) && !n.starts_with('.') && !n.contains(".."),
                    "invalid branch name"
                );
                match act {
                    "create" => {
                        cmd.args(["switch", "-c", n]);
                    }
                    "switch" => {
                        cmd.args(["switch", n]);
                    }
                    _ => bail!("unknown branch action"),
                }
            }
        }
        "git_commit" => {
            let msg = req(a, "message")?;
            ensure!(
                !msg.trim().is_empty() && msg.len() <= 4000,
                "bad commit message"
            );
            if !rels.is_empty() {
                let mut add = gitcmd(app, &top);
                add.args(["add", "--"]).args(&rels).args(&exclusions);
                let (c, _, e, _) = capture(add, 30, 10000)?;
                ensure!(c == 0, "git add: {e}");
            }
            if rels.is_empty() {
                let mut pre = gitcmd(app, &top);
                pre.args([
                    "diff",
                    "--cached",
                    "--name-only",
                    "-z",
                    "--no-ext-diff",
                    "--no-textconv",
                ]);
                let (rc, staged, _, tr) = capture(pre, 15, 1024 * 1024)?;
                ensure!(rc == 0 && !tr, "could not verify staged paths");
                for f in staged.split('\0').filter(|s| !s.is_empty()) {
                    let sub = top.join(f);
                    let rel = sub.strip_prefix(&t.root)?;
                    app.resolve(
                        &format!("@{}/{}", t.alias, rel.to_string_lossy().replace('\\', "/")),
                        true,
                    )
                    .context("staged paths include a protected file; commit aborted")?;
                }
            }
            cmd.args(["-c", "commit.gpgsign=false", "commit", "-m", msg]);
            if !rels.is_empty() {
                cmd.arg("--only").arg("--").args(rels).args(&exclusions);
            }
        }
        _ => bail!("unknown Git operation"),
    };
    let (c, o, e, tr) = capture(cmd, 60, 512 * 1024)?;
    ensure!(c == 0, "Git exited {c}: {}", e.trim());
    Ok(json!({"stdout":o,"stderr":e,"truncated":tr,"exit_code":c}))
}
impl App {
    pub fn latex(&self, a: &V) -> Result<V> {
        self.allows_write()?;
        let r = self.resolve(req(a, "main_file")?, false)?;
        ensure!(
            r.path.extension().is_some_and(|x| x == "tex"),
            "select a .tex source"
        );
        let p = r.path.parent().context("invalid source")?;
        ensure!(
            !self.ro.iter().any(|k| p.starts_with(&self.roots[k])),
            "reference sources are read-only"
        );
        let engine = s(a, "engine", "auto");
        ensure!(
            matches!(
                engine,
                "auto" | "pdflatex" | "xelatex" | "lualatex" | "tectonic"
            ),
            "unknown engine"
        );
        let limit = num(a, "timeout_sec", 120, 600)?.max(1) as u64;
        let work = tempfile::tempdir()?;
        let parent = self.resolve(
            &format!(
                "@{}/{}",
                r.alias,
                p.strip_prefix(&r.root)?
                    .to_string_lossy()
                    .replace('\\', "/")
            ),
            false,
        )?;
        let (nodes, partial) = self.walk(&parent, 20, false)?;
        ensure!(
            !partial && nodes.len() <= 3000,
            "choose a smaller TeX project"
        );
        let mut size = 0u64;
        for (t, d) in nodes {
            let dest = work.path().join(t.path.strip_prefix(p)?);
            if d {
                fs::create_dir_all(&dest)?;
                continue;
            }
            let ext = t
                .path
                .extension()
                .and_then(|x| x.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !matches!(
                ext.as_str(),
                "tex"
                    | "sty"
                    | "cls"
                    | "bib"
                    | "bst"
                    | "def"
                    | "cfg"
                    | "png"
                    | "jpg"
                    | "jpeg"
                    | "pdf"
                    | "eps"
                    | "svg"
                    | "csv"
                    | "dat"
                    | "ttf"
                    | "otf"
            ) {
                continue;
            }
            if t.path == r.path.with_extension("pdf") {
                continue;
            }
            let bytes = project::read(&t.path, 32 * 1024 * 1024)?;
            size += bytes.len() as u64;
            ensure!(size < 128 * 1024 * 1024, "TeX project too large");
            fs::create_dir_all(dest.parent().unwrap())?;
            fs::write(dest, bytes)?;
        }
        let main = r.path.file_name().unwrap().to_string_lossy();
        ensure!(!main.starts_with('-'), "invalid main filename");
        let providers = if engine == "auto" {
            vec!["latexmk", "tectonic", "pdflatex"]
        } else {
            vec![engine]
        };
        let mut result = None;
        for exe in providers {
            let mut c = Command::new(exe);
            c.current_dir(work.path())
                .env("openin_any", "p")
                .env("openout_any", "p");
            match exe {
                "latexmk" => {
                    c.args([
                        "-norc",
                        "-pdf",
                        "-no-shell-escape",
                        "-interaction=nonstopmode",
                        "-halt-on-error",
                        "-file-line-error",
                    ]);
                }
                "tectonic" => {
                    c.args(["--only-cached", "--untrusted", "--keep-logs"]);
                }
                _ => {
                    c.args([
                        "-no-shell-escape",
                        "-interaction=nonstopmode",
                        "-halt-on-error",
                        "-file-line-error",
                    ]);
                }
            }
            c.arg(main.as_ref());
            match capture(c, limit, 64000) {
                Ok(z) => {
                    result = Some((exe, z));
                    break;
                }
                Err(e)
                    if e.downcast_ref::<std::io::Error>()
                        .is_some_and(|v| v.kind() == std::io::ErrorKind::NotFound) =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        let (exe, (rc, o, e, tr)) = result.context("no installed TeX engine available")?;
        let pdf = work
            .path()
            .join(Path::new(main.as_ref()).with_extension("pdf"));
        if rc != 0 || !pdf.is_file() {
            return Ok(
                json!({"ok":false,"exit_code":rc,"pdf":null,"engine":exe,"stdout":o,"stderr":e,"truncated":tr}),
            );
        }
        let data = project::read(&pdf, project::MAX)?;
        let pages = lopdf::Document::load_mem(&data)?.get_pages().len();
        ensure!(pages > 0, "invalid generated PDF");
        let dst = self.resolve(
            &format!(
                "@{}/{}",
                r.alias,
                r.path
                    .with_extension("pdf")
                    .strip_prefix(&r.root)?
                    .to_string_lossy()
                    .replace('\\', "/")
            ),
            true,
        )?;
        let prev = self.version(&dst)?;
        let id = self.transact(
            "latex_build",
            vec![Change {
                name: dst.label.clone(),
                before: prev,
                after: Node::File(data),
            }],
            false,
            "",
            exe,
        )?;
        Ok(
            json!({"ok":true,"pdf":dst.label,"pages":pages,"engine":exe,"exit_code":rc,"journal":id,"stdout":o,"stderr":e,"truncated":tr}),
        )
    }
}
struct Log {
    bytes: VecDeque<u8>,
    start: u64,
}
impl Log {
    fn add(&mut self, b: &[u8]) {
        self.bytes.extend(b);
        let n = self.bytes.len().saturating_sub(256 * 1024);
        self.bytes.drain(..n);
        self.start += n as u64;
    }
}
struct Task {
    child: Child,
    group: Group,
    log: Arc<Mutex<Log>>,
    start: Instant,
    timeout: u64,
    choices: Vec<String>,
    name: String,
    read_at: u64,
    status: Option<i32>,
}
impl Task {
    fn update(&mut self) {
        if self.status.is_some() {
            return;
        }
        if self.start.elapsed() > Duration::from_secs(self.timeout) {
            self.group.stop();
            let _ = self.child.kill();
        }
        if let Ok(Some(s)) = self.child.try_wait() {
            self.status = Some(s.code().unwrap_or(-1));
            self.group.stop();
        }
    }
    fn take(&mut self, cap: usize, rewind: bool) -> V {
        self.update();
        let l = self.log.lock().unwrap_or_else(|e| e.into_inner());
        let off = if rewind {
            l.start
        } else {
            self.read_at.max(l.start)
        };
        let data = l
            .bytes
            .iter()
            .skip((off - l.start) as usize)
            .take(cap)
            .copied()
            .collect::<Vec<_>>();
        let missed = self.read_at < l.start;
        self.read_at = off + data.len() as u64;
        json!({"output":String::from_utf8_lossy(&data),"exit_code":self.status,"running":self.status.is_none(),"truncated":missed,"next_offset":self.read_at})
    }
}
impl Drop for Task {
    fn drop(&mut self) {
        if self.status.is_none() {
            self.group.stop();
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
#[derive(Default)]
pub struct Tasks {
    table: BTreeMap<String, Task>,
}
impl Tasks {
    pub fn tool(&mut self, app: &App, name: &str, a: &V) -> Result<V> {
        for t in self.table.values_mut() {
            t.update();
        }
        if name == "list_processes" {
            return Ok(json!(self.table.iter().map(|(id,t)|json!({"process_id":id,"name":t.name,"running":t.status.is_none(),"exit_code":t.status})).collect::<Vec<_>>()));
        }
        if matches!(
            name,
            "read_process_output" | "stop_process" | "send_process_input"
        ) {
            let id = req(a, "process_id")?;
            let task = self.table.get_mut(id).context("unknown bridge task")?;
            if name == "stop_process" {
                app.allows_write()?;
                if task.status.is_none() {
                    task.group.stop();
                    let _ = task.child.kill();
                    task.status = Some(task.child.wait()?.code().unwrap_or(-1));
                }
            }
            if name == "send_process_input" {
                app.allows_write()?;
                let text = req(a, "text")?;
                let shell_ok = app.cfg["allow_shell"] == true;
                ensure!(
                    task.status.is_none() && (shell_ok || task.choices.iter().any(|s| s == text)),
                    "input not one of the operator-approved replies"
                );
                let pipe = task.child.stdin.as_mut().context("stdin is closed")?;
                pipe.write_all(text.as_bytes())?;
                if a["press_enter"].as_bool().unwrap_or(true) {
                    pipe.write_all(b"\n")?;
                }
                pipe.flush()?;
            }
            let wait = num(a, "wait_seconds", 0, 30)?;
            let end = Instant::now() + Duration::from_secs(wait as u64);
            while Instant::now() < end && task.status.is_none() {
                let has_output = {
                    let l = task.log.lock().unwrap_or_else(|e| e.into_inner());
                    l.start + l.bytes.len() as u64 > task.read_at
                };
                if has_output {
                    break;
                }
                thread::sleep(Duration::from_millis(30));
                task.update();
            }
            return Ok(task.take(num(a, "max_chars", 20000, 100000)?, flag(a, "from_start")));
        }
        app.allows_write()?;
        ensure!(
            app.ro.is_empty() || app.cfg["allow_programs_with_readonly_workspaces"] == true,
            "external programs disabled with reference workspaces"
        );
        let label = req(a, "command")?;
        let shell_ok = app.cfg["allow_shell"] == true;
        let recipe = &app.cfg["recipes"][label];
        let cwd = app.resolve(s(a, "cwd", "."), false)?;
        ensure!(cwd.path.is_dir(), "not a working directory");
        let (mut cmd, secs, choices, disp_name) = if recipe.is_object() {
            ensure!(
                label.len() <= 100,
                "select a configured build recipe, not shell text"
            );
            let exe = req(recipe, "program")?;
            let base = Path::new(exe)
                .file_stem()
                .and_then(|x| x.to_str())
                .unwrap_or("")
                .to_lowercase();
            ensure!(
                matches!(
                    base.as_str(),
                    "cargo" | "rustfmt" | "ctest" | "cmake" | "dotnet" | "tectonic"
                ),
                "unsupported project tool"
            );
            let args = strings(recipe, "args")?;
            let mut c = Command::new(exe);
            c.args(args).current_dir(&cwd.path);
            let sec = num(recipe, "timeout_sec", 120, 1800)?
                .min(num(a, "timeout_sec", 1800, 1800)?)
                .max(1) as u64;
            let ch = recipe["stdin_choices"]
                .as_array()
                .map(|v| {
                    v.iter()
                        .filter_map(V::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            (c, sec, ch, label.to_owned())
        } else if shell_ok {
            ensure!(
                !label.trim().is_empty() && label.len() <= 32768,
                "command must be 1..32768 bytes"
            );
            #[cfg(windows)]
            let mut c = {
                let mut p = Command::new("powershell.exe");
                let wrapped = format!(
                    "[Console]::InputEncoding = [Console]::OutputEncoding = $OutputEncoding = [System.Text.UTF8Encoding]::new($false); {label}"
                );
                p.args(["-NoProfile", "-NonInteractive", "-Command", &wrapped]);
                p.env("PYTHONUTF8", "1").env("PYTHONIOENCODING", "utf-8");
                p
            };
            #[cfg(not(windows))]
            let mut c = {
                let mut p = Command::new("sh");
                p.args(["-lc", label]);
                p
            };
            c.current_dir(&cwd.path);
            let sec = num(a, "timeout_sec", 120, 1800)?.max(1) as u64;
            let short: String = label.chars().take(80).collect();
            (c, sec, vec![], short)
        } else {
            ensure!(
                label.len() <= 100,
                "select a configured build recipe, not shell text"
            );
            bail!(
                "unknown recipe: configure named build/test tasks locally or enable allow_shell=true"
            );
        };
        if name == "run_command" {
            let (rc, o, e, tr) = capture(cmd, secs, num(a, "max_output_chars", 30000, 100000)?)?;
            return Ok(
                json!({"command":disp_name,"exit_code":rc,"stdout":o,"stderr":e,"truncated":tr}),
            );
        }
        ensure!(name == "start_process", "unknown process operation");
        self.table
            .retain(|_, t| t.status.is_none() || t.start.elapsed() < Duration::from_secs(3600));
        ensure!(
            self.table.len() < 64 && self.table.values().filter(|t| t.status.is_none()).count() < 8,
            "managed task limit"
        );
        cmd.stdin(if choices.is_empty() && !shell_ok {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let (mut c, g) = spawn(&mut cmd)?;
        let log = Arc::new(Mutex::new(Log {
            bytes: VecDeque::new(),
            start: 0,
        }));
        let readers: Vec<Box<dyn Read + Send>> = vec![
            Box::new(c.stdout.take().unwrap()),
            Box::new(c.stderr.take().unwrap()),
        ];
        for mut rd in readers {
            let lg = log.clone();
            thread::spawn(move || {
                let mut b = [0u8; 4096];
                while let Ok(n) = rd.read(&mut b) {
                    if n == 0 {
                        break;
                    }
                    lg.lock().unwrap_or_else(|e| e.into_inner()).add(&b[..n]);
                }
            });
        }
        let id = project::random()?[..16].to_owned();
        self.table.insert(
            id.clone(),
            Task {
                child: c,
                group: g,
                log,
                start: Instant::now(),
                timeout: secs,
                choices,
                name: disp_name,
                read_at: 0,
                status: None,
            },
        );
        let wait = a["wait_seconds"].as_f64().unwrap_or(0.0).clamp(0.0, 30.0);
        let end = Instant::now() + Duration::from_secs_f64(wait);
        let task = self.table.get_mut(&id).expect("just inserted");
        while Instant::now() < end && task.status.is_none() {
            let has_output = !task
                .log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .bytes
                .is_empty();
            if has_output {
                break;
            }
            thread::sleep(Duration::from_millis(15));
            task.update();
        }
        let mut response = task.take(4096, false);
        response["process_id"] = json!(id);
        response["recipe"] = json!(label);
        Ok(response)
    }
    pub fn tick(&mut self) {
        for t in self.table.values_mut() {
            t.update();
        }
    }
}

#[cfg(not(windows))]
pub fn screenshot(_: usize, _: usize) -> Result<Vec<u8>> {
    bail!("screen capture requires an interactive Windows desktop")
}
#[cfg(windows)]
pub fn screenshot(monitor: usize, max_width: usize) -> Result<Vec<u8>> {
    use windows::{
        Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*},
        core::w,
    };
    ensure!(
        monitor <= 1 && max_width >= 64,
        "primary display only; max_width >= 64"
    );
    unsafe {
        ensure!(
            MessageBoxW(
                None,
                w!(
                    "A connected client requests one screenshot of your primary display. Share this image?"
                ),
                w!("Open Notion Bridge: one-time local consent"),
                MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2
            ) == IDYES,
            "screenshot declined locally"
        );
        let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        ensure!(
            w > 0 && h > 0 && (w as i64) * (h as i64) <= 64_000_000,
            "screen size limit"
        );
        let dc = GetDC(None);
        ensure!(!dc.is_invalid(), "screen DC unavailable");
        let mem = CreateCompatibleDC(Some(dc));
        if mem.is_invalid() {
            ReleaseDC(None, dc);
            bail!("memory DC unavailable")
        }
        let bm = CreateCompatibleBitmap(dc, w, h);
        if bm.is_invalid() {
            let _ = DeleteDC(mem);
            ReleaseDC(None, dc);
            bail!("bitmap allocation failed")
        }
        let old = SelectObject(mem, HGDIOBJ(bm.0));
        let blit = BitBlt(mem, 0, 0, w, h, Some(dc), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = w;
        info.bmiHeader.biHeight = -h;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB.0;
        let mut pixels = vec![0u8; w as usize * h as usize * 4];
        let height = if blit.is_ok() {
            GetDIBits(
                dc,
                bm,
                0,
                h as u32,
                Some(pixels.as_mut_ptr() as _),
                &mut info,
                DIB_RGB_COLORS,
            )
        } else {
            0
        };
        let _ = DeleteObject(HGDIOBJ(bm.0));
        let _ = DeleteDC(mem);
        ReleaseDC(None, dc);
        blit?;
        ensure!(height == h, "partial screen capture");
        for pix in pixels.as_chunks_mut::<4>().0 {
            pix.swap(0, 2);
            pix[3] = 255;
        }
        let img = image::RgbaImage::from_raw(w as u32, h as u32, pixels)
            .context("unexpected image layout")?;
        let img = image::DynamicImage::ImageRgba8(img);
        let img = if w as usize > max_width {
            img.resize(
                max_width as u32,
                ((h as i64 * max_width as i64) / w as i64).max(1) as u32,
                image::imageops::FilterType::Triangle,
            )
        } else {
            img
        };
        let mut out = std::io::Cursor::new(vec![]);
        img.write_to(&mut out, image::ImageFormat::Png)?;
        Ok(out.into_inner())
    }
}
/// Validate without persisting settings, changing the epoch, or starting a process.
pub enum TunnelPlan {
    Off,
    External,
    Vps {
        host: String,
        remote: usize,
        key: String,
    },
}
pub fn prepare_tunnel(cfg: &V) -> Result<TunnelPlan> {
    match s(cfg, "tunnel_mode", "none") {
        "none" | "" => return Ok(TunnelPlan::Off),
        "external" => {
            ensure!(
                super::valid_https(s(cfg, "public_url", "")),
                "external mode needs a HTTPS public origin"
            );
            return Ok(TunnelPlan::External);
        }
        "vps" => {}
        _ => bail!("native transport supports none, external or vps; no public route created"),
    };
    let host = req(cfg, "vps_host")?.to_owned();
    ensure!(
        !host.is_empty()
            && !host.starts_with('-')
            && host.len() <= 200
            && host
                .chars()
                .all(|x| x.is_ascii_alphanumeric() || "@._-".contains(x)),
        "invalid SSH host alias"
    );
    ensure!(
        super::valid_https(s(cfg, "public_url", "")),
        "VPS requires explicit HTTPS origin"
    );
    let remote = num(cfg, "vps_remote_port", 18767, 65535)?;
    ensure!(remote >= 1024, "unprivileged VPS port required");
    let key = s(cfg, "vps_key", "").to_string();
    if !key.is_empty() {
        ensure!(
            Path::new(&key).is_absolute() && Path::new(&key).is_file(),
            "configured SSH key unavailable"
        );
    }
    Ok(TunnelPlan::Vps { host, remote, key })
}
/// Activate only a fully validated plan. A previous worker cannot overwrite the next plan's status.
pub fn activate_tunnel(
    plan: TunnelPlan,
    port: u16,
    state: Arc<Mutex<String>>,
    epoch: Arc<AtomicU64>,
) {
    let my_epoch = {
        let mut status = state.lock().unwrap_or_else(|e| e.into_inner());
        let next = epoch.fetch_add(1, Ordering::SeqCst) + 1;
        *status = match &plan {
            TunnelPlan::Off => "off",
            TunnelPlan::External => "external (configured; reachability not probed)",
            TunnelPlan::Vps { .. } => "vps: starting",
        }
        .into();
        next
    };
    let TunnelPlan::Vps { host, remote, key } = plan else {
        return;
    };
    thread::spawn(move || {
        let publish = |message: String| {
            let mut status = state.lock().unwrap_or_else(|e| e.into_inner());
            if epoch.load(Ordering::SeqCst) == my_epoch {
                *status = message;
            }
        };
        let mut delay = 2u64;
        while epoch.load(Ordering::SeqCst) == my_epoch {
            let mut ssh = Command::new("ssh");
            ssh.args([
                "-N",
                "-T",
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "ExitOnForwardFailure=yes",
                "-o",
                "ServerAliveInterval=30",
                "-o",
                "ServerAliveCountMax=3",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "ForwardAgent=no",
                "-R",
            ])
            .arg(format!("127.0.0.1:{remote}:127.0.0.1:{port}"));
            if !key.is_empty() {
                ssh.arg("-i").arg(&key);
            }
            ssh.arg(&host)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let began = Instant::now();
            if let Ok((mut child, _group)) = spawn(&mut ssh) {
                publish("vps: SSH process running (HTTPS not probed)".into());
                loop {
                    if epoch.load(Ordering::SeqCst) != my_epoch {
                        let _ = child.kill();
                        let _ = child.wait();
                        #[cfg(windows)]
                        drop(_group);
                        return;
                    }
                    match child.try_wait() {
                        Ok(Some(_)) | Err(_) => break,
                        Ok(None) => thread::sleep(Duration::from_millis(250)),
                    }
                }
                #[cfg(windows)]
                drop(_group);
            }
            if epoch.load(Ordering::SeqCst) != my_epoch {
                return;
            }
            publish(format!("vps: retry in {delay}s"));
            for _ in 0..(delay * 4) {
                if epoch.load(Ordering::SeqCst) != my_epoch {
                    return;
                }
                thread::sleep(Duration::from_millis(250));
            }
            delay = if began.elapsed() > Duration::from_secs(60) {
                2
            } else {
                (delay * 2).min(60)
            };
        }
    });
}
/// Only an explicitly configured route for the authenticated MCP port. Never forwards the admin port.
pub fn tunnel_start(
    cfg: &V,
    port: u16,
    state: Arc<Mutex<String>>,
    epoch: Arc<AtomicU64>,
) -> Result<()> {
    let plan = prepare_tunnel(cfg)?;
    activate_tunnel(plan, port, state, epoch);
    Ok(())
}

#[cfg(test)]
mod dashboard_review_tests {
    use super::*;

    #[test]
    fn stat_and_patch_formats_do_not_mix() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let workspace = dir.path().join("work");
        fs::create_dir(&workspace)?;
        let local_git = |args: &[&str]| -> Result<()> {
            let status = Command::new("git")
                .current_dir(&workspace)
                .args(args)
                .status()?;
            ensure!(status.success(), "fixture Git failed");
            Ok(())
        };
        local_git(&["init", "-q"])?;
        local_git(&["config", "core.autocrlf", "false"])?;
        fs::write(workspace.join("note.txt"), "original\n")?;
        local_git(&["add", "--", "note.txt"])?;
        local_git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "fixture",
        ])?;
        fs::write(workspace.join("note.txt"), "staged sample\n")?;
        local_git(&["add", "--", "note.txt"])?;
        fs::write(workspace.join("note.txt"), "working sample\n")?;
        let app = App::load(
            json!({"workspaces":{"main":workspace},"mode":"safe"}),
            &dir.path().join("cfg.json"),
            &dir.path().join("state"),
        )?;
        for (staged, expected) in [(true, "+staged sample"), (false, "+working sample")] {
            for stat_only in [true, false] {
                let value = git(
                    &app,
                    "git_diff",
                    &json!({
                        "path":"note.txt", "staged":staged, "stat_only":stat_only, "context":1
                    }),
                )?;
                let text = value["stdout"].as_str().context("missing diff output")?;
                assert_eq!(text.contains("diff --git"), !stat_only);
                assert_eq!(text.contains("@@"), !stat_only);
                assert_eq!(text.contains(expected), !stat_only);
                if stat_only {
                    assert!(text.contains("note.txt") && text.contains('|'));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn rejected_restart_does_not_carry_out_any_tunnel_action() {
        let state = Arc::new(Mutex::new("prior state".to_string()));
        let generation = Arc::new(AtomicU64::new(12));
        assert!(
            tunnel_start(
                &json!({"tunnel_mode":"external","public_url":""}),
                8877,
                state.clone(),
                generation.clone()
            )
            .is_err()
        );
        assert_eq!(generation.load(Ordering::SeqCst), 12);
        assert_eq!(*state.lock().unwrap(), "prior state");
    }
}
