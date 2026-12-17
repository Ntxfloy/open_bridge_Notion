//! Local dashboard activity: bounded operational metadata, not request payloads.
//! This journal is separate from edit history; rolling it never affects undo.
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

const LIMIT: u64 = 4 * 1024 * 1024;
const FORMAT: &str = "onb.activity.v2";
const ACTIVE: &str = "activity.jsonl";
const PREVIOUS: &str = "activity.previous.jsonl";
const LEGACY: &str = "activity.legacy.jsonl";

// Call sites supply a known operation, never a free-form display string or an error.
// The two borrowed payloads are summarized here and cannot be retained in an event.
pub(super) enum Activity<'a> {
    Tool(&'static str, &'a Value),
    ConfigUpdate(&'a Value),
    Workspace(&'static str),
    TokenRevoke,
    TunnelRestart,
    Undo(u64),
    StopProcess,
}

#[derive(Clone)]
pub(super) struct ActivityEvent {
    pub id: u64,
    ts: String,
    kind: &'static str,
    name: &'static str,
    detail: String,
    ok: bool,
    ms: u64,
    error: Option<&'static str>,
}

fn arg_summary(a: &Value) -> String {
    let Some(obj) = a.as_object().filter(|o| !o.is_empty()) else {
        return String::new();
    };
    let mut parts = vec![format!("args={}", obj.len())];
    for key in ["dry_run", "stat_only", "staged", "recursive", "compact"] {
        if let Some(value) = obj.get(key).and_then(Value::as_bool) {
            parts.push(format!("{key}={value}"));
        }
    }
    parts.join(", ")
}

fn config_summary(body: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(mode @ ("safe" | "developer" | "agent")) = body["mode"].as_str() {
        parts.push(format!("mode={mode}"));
    }
    for (field, label) in [
        ("allow_screen_capture", "screen"),
        ("open_dashboard_on_start", "open_dash"),
        ("kompas_live", "kompas_live"),
        ("kompas_allow_activation", "kompas_activation"),
        ("allow_shell", "allow_shell"),
    ] {
        if let Some(value) = body[field].as_bool() {
            parts.push(format!("{label}={value}"));
        }
    }
    if let Some(mode @ ("none" | "external" | "vps")) = body["tunnel_mode"].as_str() {
        parts.push(format!("tunnel={mode}"));
    }
    for field in ["public_url", "vps_host", "vps_remote_port", "vps_key"] {
        if body.get(field).is_some() {
            parts.push(format!("{field} updated"));
        }
    }
    parts.join(", ")
}

impl ActivityEvent {
    pub fn new(id: u64, ts: String, activity: Activity<'_>, ok: bool, ms: u64) -> Self {
        use Activity::*;
        let (kind, name, detail) = match activity {
            Tool(tool, args) => ("tool", tool, arg_summary(args)),
            ConfigUpdate(body) => (
                "config",
                "config_update",
                if ok {
                    config_summary(body)
                } else {
                    "Изменения не сохранены".into()
                },
            ),
            Workspace(action) => ("config", "workspaces", action.into()),
            TokenRevoke => (
                "config",
                "token_revoke",
                "Новый Bearer-токен создан и активирован".into(),
            ),
            TunnelRestart => (
                "config",
                "tunnel_restart",
                if ok {
                    "Туннель перезапущен".into()
                } else {
                    String::new()
                },
            ),
            Undo(id) => ("config", "undo_change", format!("id={id}")),
            StopProcess => ("config", "stop_process", "Процесс остановлен".into()),
        };
        let error =
            (!ok && kind == "tool").then_some("Подробности ошибки переданы вызывающему клиенту.");
        Self {
            id,
            ts,
            kind,
            name,
            detail,
            ok,
            ms,
            error,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id":self.id, "ts":self.ts, "kind":self.kind, "name":self.name,
            "detail":self.detail, "ok":self.ok, "ms":self.ms, "error":self.error,
        })
    }

    fn line(&self) -> io::Result<Vec<u8>> {
        let mut record = self.to_json();
        record["_format"] = json!(FORMAT);
        let mut bytes = serde_json::to_vec(&record)?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    pub fn append_to(&self, state: &Path) -> io::Result<()> {
        append(state, &self.line()?, LIMIT)
    }
}

fn exists_as_file(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.permissions().readonly() => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "activity file is read-only",
        )),
        Ok(m) if m.is_file() => Ok(true),
        Ok(_) => Err(io::Error::other("expected regular activity file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn open(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).append(true);
    if !exists_as_file(path)? {
        options.create_new(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

struct ActivityGate(File);

impl ActivityGate {
    fn acquire(state: &Path) -> io::Result<Self> {
        let gate = open(&state.join("activity.lock"))?;
        gate.try_lock().map_err(io::Error::from)?;
        Ok(Self(gate))
    }
}

impl Drop for ActivityGate {
    fn drop(&mut self) {
        // On Unix a concurrent fork can briefly hold a copy of the same
        // open file description. Closing our descriptor alone would then keep
        // the lock past the end of the critical section.
        let _ = self.0.unlock();
    }
}

// Only the first record is needed to discriminate a bridge-created generation
// from the pre-rotation log. Never read an arbitrary file into memory.
fn managed(mut file: &File) -> io::Result<bool> {
    file.rewind()?;
    let mut prefix = Vec::new();
    file.take(1024).read_to_end(&mut prefix)?;
    let first = prefix.split(|b| *b == b'\n').next().unwrap_or_default();
    Ok(serde_json::from_slice::<Value>(first).is_ok_and(|v| v["_format"] == FORMAT))
}

fn append(state: &Path, line: &[u8], limit: u64) -> io::Result<()> {
    // Separate from the editor lock. A busy journal must never block a tool.
    let _gate = ActivityGate::acquire(state)?;
    let active = state.join(ACTIVE);
    let mut log = open(&active)?;
    let len = log.metadata()?.len();
    let missing_newline = if len == 0 {
        false
    } else {
        let mut last = [0];
        log.seek(SeekFrom::End(-1))?;
        log.read_exact(&mut last)?;
        last[0] != b'\n'
    };
    let size = line.len() as u64;
    if size > limit {
        return Err(io::Error::other("activity record too large"));
    }
    if len.saturating_add(size + u64::from(missing_newline)) <= limit {
        if missing_newline {
            log.write_all(b"\n")?;
        }
        return log.write_all(line);
    }

    // One rolling generation. Preserve an older, unversioned journal once
    // instead of eventually deleting it. Never overwrite an unknown archive.
    let rotate = managed(&log)?;
    let backup = state.join(if rotate { PREVIOUS } else { LEGACY });
    if exists_as_file(&backup)? && (!rotate || !managed(&File::open(&backup)?)?) {
        return Err(io::Error::other("unmanaged activity archive"));
    }
    let mut next = tempfile::NamedTempFile::new_in(state)?;
    next.write_all(line)?;
    next.as_file().sync_all()?;
    drop(log);
    fs::rename(&active, backup)?;
    // A failure here leaves the previous generation intact. The next event
    // can create a new active file without needing to reconstruct the log.
    next.persist_noclobber(active).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Core, settings};

    fn event(id: u64) -> ActivityEvent {
        ActivityEvent::new(id, "12:00:00".into(), Activity::Undo(1), true, 0)
    }

    #[test]
    fn only_approved_metadata_reaches_memory_and_disk() -> io::Result<()> {
        let marker = "частный тестовый проект";
        let state = tempfile::tempdir()?;
        let body = json!({
            "mode":"safe", "open_dashboard_on_start":true, "vps_host":marker,
            "vps_key":marker, "public_url":marker, "alias":marker
        });
        let args = json!({
            "path":marker, "content":marker, "recursive":true,
            "dry_run":marker, "compact":false, "files":[marker],
        });
        let config =
            ActivityEvent::new(1, "11:00:00".into(), Activity::ConfigUpdate(&body), true, 0);
        let tool = ActivityEvent::new(
            2,
            "11:00:01".into(),
            Activity::Tool("read_file", &args),
            false,
            1,
        );
        assert!(config.detail.contains("mode=safe"));
        assert!(config.detail.contains("vps_host updated"));
        assert_eq!(tool.detail, "args=6, recursive=true, compact=false");
        assert!(tool.error.is_some());
        assert_eq!(
            config_summary(&json!({"mode":marker,"tunnel_mode":marker})),
            ""
        );
        for e in [config, tool] {
            let public = e.to_json();
            assert!(!public.to_string().contains(marker));
            assert!(public.get("_format").is_none());
            e.append_to(state.path())?;
        }
        let persisted = fs::read_to_string(state.path().join(ACTIVE))?;
        assert!(!persisted.contains(marker));
        assert_eq!(persisted.lines().count(), 2);
        for line in persisted.lines() {
            assert_eq!(serde_json::from_str::<Value>(line)?["_format"], FORMAT);
        }
        Ok(())
    }

    #[test]
    fn prompt_previews_leave_live_and_persisted_history_unchanged() -> anyhow::Result<()> {
        let t = tempfile::tempdir()?;
        let mut core = Core::new(settings(&t.path().join("bridge-rust.json"))?)?;
        core.call("get_status", &json!({}))?;
        let path = core.app.state.join(ACTIVE);
        let disk_before = fs::read(&path)?;
        let live_snapshot = |c: &Core| {
            (
                c.next_act_id,
                c.disk_write_failures,
                c.activity
                    .iter()
                    .map(ActivityEvent::to_json)
                    .collect::<Vec<_>>(),
                c.events.clone(),
                c.shares.len(),
            )
        };
        let live_before = live_snapshot(&core);
        let query = "черновик отчёта";
        let preview = |c: &mut Core, arguments: Value| {
            crate::rpc(
                c,
                &json!({
                    "jsonrpc":"2.0", "id":1, "method":"prompts/get",
                    "params":{"name":"resume_checkpoint", "arguments":arguments},
                }),
            )
            .expect("prompt response")
        };
        let ok = preview(&mut core, json!({"query":query}));
        assert!(
            ok["result"]["messages"][0]["content"]["text"]
                .as_str()
                .is_some_and(|s| s.contains(query))
        );
        assert_eq!(live_snapshot(&core), live_before);
        assert_eq!(fs::read(&path)?, disk_before);
        // Selecting a task and searching for one are mutually exclusive.
        let invalid = preview(&mut core, json!({"query":query, "item":"отчёт"}));
        assert_eq!(invalid["error"]["code"], -32602);
        assert!(!invalid.to_string().contains(query));
        assert_eq!(live_snapshot(&core), live_before);
        assert_eq!(fs::read(path)?, disk_before);
        Ok(())
    }

    #[test]
    fn rotations_keep_exactly_one_managed_backup_and_preserve_legacy() -> io::Result<()> {
        let t = tempfile::tempdir()?;
        let path = t.path();
        let line = event(1).line()?;
        let limit = line.len() as u64 * 2;
        let old_log = b"{\"name\":\"legacy\"}\n".repeat(32);
        fs::write(path.join(ACTIVE), &old_log)?;
        for id in 1..=5 {
            append(path, &event(id).line()?, limit)?;
            assert!(fs::metadata(path.join(ACTIVE))?.len() <= limit);
            if id == 2 {
                assert!(!path.join(PREVIOUS).exists());
            }
        }
        assert_eq!(fs::read(path.join(LEGACY))?, old_log);
        assert_eq!(
            fs::read(path.join(PREVIOUS))?,
            [event(3).line()?, event(4).line()?].concat()
        );
        assert_eq!(fs::read(path.join(ACTIVE))?, event(5).line()?);
        Ok(())
    }

    #[test]
    fn append_terminates_missing_newline_without_rewriting_history() -> io::Result<()> {
        let t = tempfile::tempdir()?;
        let previous = b"{\"id\":1}";
        fs::write(t.path().join(ACTIVE), previous)?;
        event(2).append_to(t.path())?;
        assert_eq!(
            fs::read(t.path().join(ACTIVE))?,
            [previous.as_slice(), b"\n", event(2).line()?.as_slice()].concat()
        );
        Ok(())
    }

    #[test]
    fn archive_collision_does_not_replace_unmanaged_data() -> io::Result<()> {
        let t = tempfile::tempdir()?;
        let line = event(1).line()?;
        let existing = b"previous generation from another version";
        for (backup, active) in [(PREVIOUS, line.as_slice()), (LEGACY, existing.as_slice())] {
            fs::write(t.path().join(ACTIVE), active)?;
            fs::write(t.path().join(backup), existing)?;
            assert!(append(t.path(), &line, line.len() as u64).is_err());
            assert_eq!(fs::read(t.path().join(ACTIVE))?, active);
            assert_eq!(fs::read(t.path().join(backup))?, existing);
        }
        Ok(())
    }

    #[test]
    fn busy_journal_is_visible_but_does_not_fail_the_tool() -> anyhow::Result<()> {
        let t = tempfile::tempdir()?;
        let mut core = Core::new(settings(&t.path().join("bridge-rust.json"))?)?;
        let gate = ActivityGate::acquire(&core.app.state)?;
        core.call("get_status", &json!({}))?;
        assert_eq!(core.disk_write_failures, 1);
        assert_eq!(core.activity.back().unwrap().id, 1);
        drop(gate);
        core.call("get_status", &json!({}))?;
        assert_eq!(core.disk_write_failures, 1);
        let saved: Value = serde_json::from_slice(&fs::read(core.app.state.join(ACTIVE))?)?;
        assert_eq!(saved["id"], 2);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn gate_releases_lock_even_with_a_shared_file_description() -> io::Result<()> {
        let t = tempfile::tempdir()?;
        let gate = ActivityGate::acquire(t.path())?;
        // Cloning a descriptor models the shared lifetime without running a process.
        let copied_descriptor = gate.0.try_clone()?;
        assert_eq!(
            ActivityGate::acquire(t.path()).err().map(|e| e.kind()),
            Some(io::ErrorKind::WouldBlock)
        );
        drop(gate);
        let fresh_gate = ActivityGate::acquire(t.path())?;
        drop(copied_descriptor);
        drop(fresh_gate);
        Ok(())
    }

    #[test]
    fn read_only_journal_keeps_history_and_reports_memory_only_events() -> anyhow::Result<()> {
        let t = tempfile::tempdir()?;
        let mut core = Core::new(settings(&t.path().join("bridge-rust.json"))?)?;
        let path = core.app.state.join(ACTIVE);
        let fixture = event(1).line()?;
        fs::write(&path, &fixture)?;
        let original = fs::metadata(&path)?.permissions();
        let mut readonly = original.clone();
        readonly.set_readonly(true);
        fs::set_permissions(&path, readonly)?;
        let result = core.call("get_status", &json!({}));
        fs::set_permissions(&path, original)?;
        result?;
        assert_eq!(core.disk_write_failures, 1);
        assert!(core.activity.back().unwrap().ok);
        assert_eq!(fs::read(path)?, fixture);
        Ok(())
    }

    #[test]
    fn restart_preserves_history_but_resets_the_bounded_live_view() -> anyhow::Result<()> {
        let t = tempfile::tempdir()?;
        let cfg = t.path().join("bridge-rust.json");
        let mut first = Core::new(settings(&cfg)?)?;
        for _ in 0..402 {
            first.log_activity(Activity::Workspace("fixture"), true, 0);
        }
        assert_eq!(first.disk_write_failures, 0);
        assert_eq!(first.activity.len(), 400);
        assert_eq!(first.activity.front().unwrap().id, 3);
        assert_eq!(first.activity.back().unwrap().id, 402);
        let path = first.app.state.join(ACTIVE);
        let old_log = fs::read(&path)?;
        drop(first);

        let mut second = Core::new(settings(&cfg)?)?;
        assert!(second.activity.is_empty());
        second.call("get_status", &json!({}))?;
        let log = fs::read(&path)?;
        assert!(log.starts_with(&old_log));
        let extra: Value = serde_json::from_slice(&log[old_log.len()..])?;
        assert_eq!(extra["name"], "get_status");
        assert_eq!(second.disk_write_failures, 0);
        Ok(())
    }
}
