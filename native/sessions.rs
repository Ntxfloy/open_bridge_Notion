//! Manual owner-side work sessions. This store does not observe, grant,
//! execute, or resume tool calls. The dashboard authenticates the owner.
use crate::project::{App, atomic, hash, linked, now, random, read};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value as V, json};
use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[path = "session_evidence.rs"]
mod evidence;
pub(super) use evidence::file_evidence;

const STORE: &str = "work-sessions-profiles-v1";
const MAX_PROFILES: usize = 16;
const SCHEMA: u8 = 1;
const MAX_PROJECTS: usize = 128;
const MAX_SESSIONS: usize = 128;
const MAX_EVENTS: usize = 24;
const MAX_ROW_BYTES: u64 = 64 * 1024;
const MAX_REVISION: u64 = 1_000_000;
const MAX_MANUAL_COUNT: u32 = 1_000_000;
const MAX_TITLE: usize = 160;
const MAX_AGENT: usize = 80;
const MAX_TEXT: usize = 1000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SessionError {
    Invalid,
    NotFound,
    Conflict,
    Unavailable,
    Limit,
}
impl fmt::Display for SessionError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Invalid => "invalid work session request",
            Self::NotFound => "work session or project not found",
            Self::Conflict => "work session changed, is busy, or cannot transition",
            Self::Unavailable => "work session store unavailable",
            Self::Limit => "work session limit reached",
        })
    }
}
impl std::error::Error for SessionError {}
type Result<T> = std::result::Result<T, SessionError>;
use SessionError::{Conflict, Invalid, Limit, NotFound, Unavailable};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Active,
    Complete,
    Archived,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum EventKind {
    Created,
    Milestone,
    Complete,
    Archive,
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum UpdateKind {
    Milestone,
    Complete,
    Archive,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct ManualCounts {
    files_reviewed: Option<u32>,
    checks_run: Option<u32>,
    changes_reported: Option<u32>,
}
impl ManualCounts {
    fn valid(&self) -> bool {
        [self.files_reviewed, self.checks_run, self.changes_reported]
            .into_iter()
            .flatten()
            .all(|n| n <= MAX_MANUAL_COUNT)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Event {
    revision: u64,
    at_ms: u64,
    kind: EventKind,
    note: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Row {
    schema: u8,
    scope_id: String,
    id: String,
    project: String,
    title: String,
    agent: String,
    role: Option<String>,
    goal: String,
    status: Status,
    revision: u64,
    created_ms: u64,
    updated_ms: u64,
    completed_ms: Option<u64>,
    archived_ms: Option<u64>,
    reported_counts: Option<ManualCounts>,
    events: Vec<Event>,
}
impl Row {
    fn response(&self, details: bool) -> V {
        let mut v = json!({
            "source": "manual",
            "observed_reads":null, "observed_unavailable":false,
            "evidence_revision":0, "linked_evidence_count":0, "evidence_unavailable":false,
            "id": self.id, "project": self.project, "title": self.title,
            "agent": self.agent, "role": self.role, "goal": self.goal,
            "status": self.status, "revision": self.revision, "created_ms": self.created_ms,
            "updated_ms": self.updated_ms, "completed_ms": self.completed_ms,
            "archived_ms": self.archived_ms, "event_count": self.revision,
            "retained_event_count": self.events.len(), "reported_counts": self.reported_counts,
        });
        if details {
            v["events"] = json!(self.events);
            v["linked_evidence"] = json!([]);
        }
        v
    }

    fn valid(&self, scope: &Scope, id: &str) -> bool {
        if self.schema != SCHEMA
            || self.scope_id != scope.id
            || self.project != scope.label
            || self.id != id
            || !(1..=MAX_REVISION).contains(&self.revision)
            || self.events.len() != (self.revision as usize).min(MAX_EVENTS)
            || self.created_ms > self.updated_ms
            || !is_clean(&self.title, MAX_TITLE, false)
            || !is_clean(&self.agent, MAX_AGENT, false)
            || !self
                .role
                .as_deref()
                .is_none_or(|x| is_clean(x, MAX_AGENT, false))
            || !is_clean(&self.goal, MAX_TEXT, true)
            || !self
                .reported_counts
                .as_ref()
                .is_none_or(ManualCounts::valid)
        {
            return false;
        }
        let current = self.created_ms..=self.updated_ms;
        if !self.completed_ms.is_none_or(|t| current.contains(&t))
            || !self.archived_ms.is_none_or(|t| t == self.updated_ms)
        {
            return false;
        }
        let first = self.revision + 1 - self.events.len() as u64;
        let mut time = self.created_ms;
        let mut last_kind = EventKind::Created;
        for (i, event) in self.events.iter().enumerate() {
            if event.revision != first + i as u64
                || event.at_ms < time
                || event.at_ms > self.updated_ms
                || !event
                    .note
                    .as_deref()
                    .is_none_or(|x| is_clean(x, MAX_TEXT, true))
            {
                return false;
            }
            let valid = match event.kind {
                EventKind::Created => {
                    event.revision == 1 && event.at_ms == self.created_ms && event.note.is_none()
                }
                EventKind::Milestone => {
                    event.revision > 1
                        && event.note.is_some()
                        && matches!(last_kind, EventKind::Created | EventKind::Milestone)
                }
                EventKind::Complete => {
                    event.revision > 1
                        && self.completed_ms == Some(event.at_ms)
                        && matches!(last_kind, EventKind::Created | EventKind::Milestone)
                }
                EventKind::Archive => {
                    event.revision > 1
                        && event.revision == self.revision
                        && self.archived_ms == Some(event.at_ms)
                        && self
                            .completed_ms
                            .is_none_or(|_| last_kind == EventKind::Complete)
                }
            };
            if !valid || (event.revision == 1 && event.kind != EventKind::Created) {
                return false;
            }
            time = event.at_ms;
            last_kind = event.kind;
        }
        time == self.updated_ms
            && match self.status {
                Status::Active => {
                    self.completed_ms.is_none()
                        && self.archived_ms.is_none()
                        && matches!(last_kind, EventKind::Created | EventKind::Milestone)
                }
                Status::Complete => {
                    self.completed_ms == Some(self.updated_ms)
                        && self.archived_ms.is_none()
                        && last_kind == EventKind::Complete
                }
                Status::Archived => {
                    self.archived_ms == Some(self.updated_ms) && last_kind == EventKind::Archive
                }
            }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    project: String,
    status: Option<Status>,
    #[serde(default, deserialize_with = "present_query")]
    query: Option<String>,
    #[serde(default = "page_size")]
    limit: usize,
    #[serde(default)]
    offset: usize,
}
fn page_size() -> usize {
    20
}

fn present_query<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    // Omitted means an ordinary list; an explicit value must be text.
    String::deserialize(d).map(Some)
}

struct SessionQuery {
    literal: regex::Regex,
    pair: Option<(regex::Regex, regex::Regex)>,
    display: bool,
}
impl SessionQuery {
    fn new(raw: &str) -> Result<Self> {
        if raw.len() > 128
            || raw
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        {
            return Err(Invalid);
        }
        let text = raw.trim();
        if text.is_empty() {
            return Err(Invalid);
        }
        // Escape every term. The regex engine supplies Unicode simple case
        // folding only; caller text never takes on pattern semantics.
        let literal = |term: &str| {
            regex::RegexBuilder::new(&regex::escape(term))
                .case_insensitive(true)
                .size_limit(1024 * 1024)
                .build()
                .map_err(|_| Invalid)
        };
        let pair = text.split_once('|').and_then(|(agent, role)| {
            let (agent, role) = (agent.trim(), role.trim());
            (!agent.is_empty() && !role.is_empty() && !role.contains('|')).then_some((agent, role))
        });
        Ok(Self {
            literal: literal(text)?,
            pair: pair
                .map(|(agent, role)| Ok((literal(agent)?, literal(role)?)))
                .transpose()?,
            display: text.contains('|'),
        })
    }

    fn matches(&self, row: &Row) -> bool {
        self.literal.is_match(&row.title)
            || self.literal.is_match(&row.agent)
            || row.role.as_deref().is_some_and(|role| {
                self.literal.is_match(role)
                    || (self.display && self.literal.is_match(&format!("{} | {role}", row.agent)))
                    || self.pair.as_ref().is_some_and(|(agent, kind)| {
                        agent.is_match(&row.agent) && kind.is_match(role)
                    })
            })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetArgs {
    project: String,
    id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateArgs {
    project: String,
    title: String,
    agent: String,
    role: Option<String>,
    goal: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateArgs {
    project: String,
    id: String,
    expected_revision: u64,
    kind: UpdateKind,
    note: Option<String>,
    reported_counts: Option<ManualCounts>,
}

fn parse<T: DeserializeOwned>(args: &V) -> Result<T> {
    serde_json::from_value(args.clone()).map_err(|_| Invalid)
}
fn is_clean(text: &str, max: usize, multiple_lines: bool) -> bool {
    !text.is_empty()
        && text.len() <= max
        && text.trim() == text
        && text.chars().all(|c| {
            (!c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}'))
                || (multiple_lines && c == '\n')
        })
}
fn clean(text: &str, max: usize, multiple_lines: bool) -> Result<String> {
    if text.len() > max
        || text
            .chars()
            .any(|c| c.is_control() && !(multiple_lines && matches!(c, '\r' | '\n')))
    {
        return Err(Invalid);
    }
    let text = if multiple_lines {
        text.replace("\r\n", "\n")
    } else {
        text.to_owned()
    };
    if text.contains('\r') {
        return Err(Invalid);
    }
    let trimmed = text.trim();
    if !is_clean(trimmed, max, multiple_lines) {
        return Err(Invalid);
    }
    Ok(trimmed.to_owned())
}
fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn check_id(id: &str) -> Result<()> {
    if valid_id(id) { Ok(()) } else { Err(Invalid) }
}
fn file_error(err: io::Error) -> SessionError {
    if err.kind() == io::ErrorKind::NotFound {
        NotFound
    } else {
        Unavailable
    }
}

fn profile_key(app: &App) -> Result<String> {
    let path = app.cfg_path();
    let m = fs::symlink_metadata(path).map_err(|_| Unavailable)?;
    if !m.is_file() || linked(&m) {
        return Err(Unavailable);
    }
    let canonical = fs::canonicalize(path).map_err(|_| Unavailable)?;
    if canonical != path {
        return Err(Unavailable);
    }
    let mut key = b"work-session-profile-v1\0".to_vec();
    key.extend_from_slice(canonical.as_os_str().as_encoded_bytes());
    Ok(hash(&key))
}

struct Scope {
    id: String,
    profile: String,
    label: String,
    alias: String,
    canonical: PathBuf,
}
impl Scope {
    fn resolve(app: &App, project: &str) -> Result<Self> {
        // Never consult the default workspace, and never search for an ID
        // in another project after the explicitly named one fails.
        let alias = project
            .strip_prefix('@')
            .and_then(|v| v.split(['/', '\\']).next())
            .filter(|v| !v.is_empty())
            .ok_or(Invalid)?;
        if !app.roots.contains_key(alias) {
            return Err(NotFound);
        }
        let target = app.resolve(project, false).map_err(|_| Invalid)?;
        let metadata = fs::symlink_metadata(&target.path).map_err(file_error)?;
        if linked(&metadata) || !metadata.is_dir() {
            return Err(NotFound);
        }
        let canonical = fs::canonicalize(&target.path).map_err(file_error)?;
        let relative = canonical.strip_prefix(&target.root).map_err(|_| Invalid)?;
        let mut label = format!("@{}", target.alias);
        for component in relative.components() {
            label.push('/');
            label.push_str(component.as_os_str().to_str().ok_or(Invalid)?);
        }
        if label.len() > 1024 || label.chars().any(char::is_control) {
            return Err(Invalid);
        }
        // Check the canonical spelling against the current workspace rules
        // too (for example if Windows expanded a short directory name).
        if target.path != canonical
            && app.resolve(&label, false).map_err(|_| Invalid)?.path != canonical
        {
            return Err(Invalid);
        }
        // Scope uses exact canonical OS path identity, not display text,
        // a caller-supplied path hash, or the ID as an access capability.
        let profile = profile_key(app)?;
        let mut identity = Vec::new();
        for part in [
            b"work-sessions-profiles-v1".as_slice(),
            profile.as_bytes(),
            target.alias.as_bytes(),
            target.root.as_os_str().as_encoded_bytes(),
            canonical.as_os_str().as_encoded_bytes(),
        ] {
            identity.extend_from_slice(&(part.len() as u64).to_le_bytes());
            identity.extend_from_slice(part);
        }
        Ok(Self {
            id: hash(&identity),
            profile,
            label,
            alias: target.alias,
            canonical,
        })
    }

    fn home(&self, app: &App) -> PathBuf {
        app.state.join(STORE).join(&self.profile)
    }

    fn home_exists(&self, app: &App) -> Result<bool> {
        Ok(is_real_dir(&app.state.join(STORE))? && is_real_dir(&self.home(app))?)
    }

    fn create_home(&self, app: &App) -> Result<PathBuf> {
        let home = self.home(app);
        if self.home_exists(app)? {
            return Ok(home);
        }
        let namespace = app.state.join(STORE);
        if !is_real_dir(&namespace)? {
            make_dir(&namespace)?;
        }
        let _gate = StoreLock::take(&namespace)?;
        if !is_real_dir(&home)? {
            if bounded_entries(&namespace, MAX_PROFILES + 1)?.len() > MAX_PROFILES {
                return Err(Limit);
            }
            make_dir(&home)?;
        }
        Ok(home)
    }

    fn dir(&self, home: &Path) -> PathBuf {
        home.join(&self.id)
    }
}

fn is_real_dir(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() && !linked(&m) => Ok(true),
        Ok(_) => Err(Unavailable),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(Unavailable),
    }
}
fn make_dir(path: &Path) -> Result<()> {
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    match builder.create(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && is_real_dir(path)? => Ok(()),
        Err(_) => Err(Unavailable),
    }
}

struct StoreLock(File);
impl StoreLock {
    fn take(home: &Path) -> Result<Self> {
        Self::take_for(home, Duration::ZERO)
    }

    fn take_for(home: &Path, wait: Duration) -> Result<Self> {
        let path = home.join("store.lock");
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() && !linked(&m) => (),
            Ok(_) => return Err(Unavailable),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(_) => return Err(Unavailable),
        }
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let f = opts.open(&path).map_err(|_| Unavailable)?;
        let metadata = f.metadata().map_err(|_| Unavailable)?;
        if !metadata.is_file() || linked(&metadata) {
            return Err(Unavailable);
        }
        let until = Instant::now() + wait;
        loop {
            match f.try_lock() {
                Ok(()) => break,
                Err(err) => {
                    if io::Error::from(err).kind() != io::ErrorKind::WouldBlock {
                        return Err(Unavailable);
                    }
                    let remaining = until.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(Conflict);
                    }
                    std::thread::sleep(remaining.min(Duration::from_millis(4)));
                }
            }
        }
        Ok(Self(f))
    }
}
impl Drop for StoreLock {
    fn drop(&mut self) {
        // End the lock at the transaction boundary even if a concurrent
        // process launch briefly cloned the same open-file description.
        let _ = self.0.unlock();
    }
}

fn bounded_entries(dir: &Path, max: usize) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir).map_err(|_| Unavailable)? {
        if paths.len() == max {
            return Err(Limit);
        }
        paths.push(entry.map_err(|_| Unavailable)?.path());
    }
    Ok(paths)
}
fn row_files(dir: &Path) -> Result<Vec<PathBuf>> {
    // Count unrelated/malformed entries against a small absolute scan cap.
    // Atomic writes can expose a transient temporary entry in this directory.
    let mut files = bounded_entries(dir, MAX_SESSIONS + 8)?;
    files.retain(|p| p.extension().is_some_and(|x| x == "json"));
    if files.len() > MAX_SESSIONS {
        return Err(Limit);
    }
    Ok(files)
}
fn row_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.json"))
}
fn load_row(dir: &Path, scope: &Scope, id: &str) -> Result<Row> {
    let data = read(&row_path(dir, id), MAX_ROW_BYTES).map_err(|e| {
        if let Some(io) = e.downcast_ref::<io::Error>()
            && io.kind() == io::ErrorKind::NotFound
        {
            return NotFound;
        }
        Unavailable
    })?;
    let row: Row = serde_json::from_slice(&data).map_err(|_| Unavailable)?;
    if !row.valid(scope, id) {
        return Err(Unavailable);
    }
    Ok(row)
}
fn save_row(dir: &Path, row: &Row, fresh: bool) -> Result<()> {
    let bytes = serde_json::to_vec(row).map_err(|_| Unavailable)?;
    if bytes.len() as u64 > MAX_ROW_BYTES {
        return Err(Limit);
    }
    atomic(&row_path(dir, &row.id), &bytes, fresh).map_err(|_| Unavailable)
}

pub(super) fn list(app: &App, args: &V) -> Result<V> {
    let req: ListArgs = parse(args)?;
    if !(1..=40).contains(&req.limit) || req.offset > MAX_SESSIONS {
        return Err(Invalid);
    }
    let query = req.query.as_deref().map(SessionQuery::new).transpose()?;
    let scope = Scope::resolve(app, &req.project)?;
    let dir = scope.dir(&scope.home(app));
    let mut rows = Vec::new();
    let mut skipped = 0;
    if scope.home_exists(app)? && is_real_dir(&dir)? {
        for path in row_files(&dir)? {
            let Some(id) = path
                .file_stem()
                .and_then(|v| v.to_str())
                .filter(|v| valid_id(v))
            else {
                skipped += 1;
                continue;
            };
            match load_row(&dir, &scope, id) {
                Ok(row)
                    if req.status.is_none_or(|s| row.status == s)
                        && query.as_ref().is_none_or(|q| q.matches(&row)) =>
                {
                    rows.push(row)
                }
                Ok(_) => (),
                Err(_) => skipped += 1,
            }
        }
        rows.sort_unstable_by(|a, b| {
            b.updated_ms
                .cmp(&a.updated_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
    }
    let total = rows.len();
    let items: Vec<_> = rows
        .into_iter()
        .skip(req.offset)
        .take(req.limit)
        .map(|r| row_with_observations(&dir, &scope, &r, false))
        .collect();
    let end = req.offset + items.len();
    Ok(json!({
        "source":"manual",
        "project":scope.label, "items":items, "total":total,
        "next_offset":(end < total).then_some(end), "skipped_records":skipped,
    }))
}

pub(super) fn get(app: &App, args: &V) -> Result<V> {
    let req: GetArgs = parse(args)?;
    check_id(&req.id)?;
    let scope = Scope::resolve(app, &req.project)?;
    let dir = scope.dir(&scope.home(app));
    if !scope.home_exists(app)? || !is_real_dir(&dir)? {
        return Err(NotFound);
    }
    let row = load_row(&dir, &scope, &req.id)?;
    Ok(row_with_observations(&dir, &scope, &row, true))
}

pub(super) fn create(app: &App, args: &V) -> Result<V> {
    let req: CreateArgs = parse(args)?;
    let title = clean(&req.title, MAX_TITLE, false)?;
    let agent = clean(&req.agent, MAX_AGENT, false)?;
    let role = req
        .role
        .as_deref()
        .map(|r| clean(r, MAX_AGENT, false))
        .transpose()?;
    let goal = clean(&req.goal, MAX_TEXT, true)?;
    let scope = Scope::resolve(app, &req.project)?;
    let home = scope.create_home(app)?;
    let _gate = StoreLock::take(&home)?;
    let dir = scope.dir(&home);
    if !is_real_dir(&dir)? {
        // Existing boards remain usable even when the scope quota is full.
        // On a fresh store, the sole extra entry is the lock file.
        if bounded_entries(&home, MAX_PROJECTS + 1)?.len() > MAX_PROJECTS {
            return Err(Limit);
        }
        make_dir(&dir)?;
    }
    if row_files(&dir)?.len() >= MAX_SESSIONS {
        return Err(Limit);
    }
    let id = random().map_err(|_| Unavailable)?[..32].to_owned();
    let at = now();
    let row = Row {
        schema: SCHEMA,
        scope_id: scope.id,
        id,
        project: scope.label,
        title,
        agent,
        role,
        goal,
        status: Status::Active,
        revision: 1,
        created_ms: at,
        updated_ms: at,
        completed_ms: None,
        archived_ms: None,
        reported_counts: None,
        events: vec![Event {
            revision: 1,
            at_ms: at,
            kind: EventKind::Created,
            note: None,
        }],
    };
    save_row(&dir, &row, true)?;
    Ok(row.response(true))
}

pub(super) fn update(app: &App, args: &V) -> Result<V> {
    let req: UpdateArgs = parse(args)?;
    check_id(&req.id)?;
    if !(1..=MAX_REVISION).contains(&req.expected_revision)
        || !req.reported_counts.as_ref().is_none_or(ManualCounts::valid)
    {
        return Err(Invalid);
    }
    let note = req
        .note
        .as_deref()
        .map(|s| clean(s, MAX_TEXT, true))
        .transpose()?;
    if matches!(req.kind, UpdateKind::Milestone) && note.is_none() {
        return Err(Invalid);
    }
    let scope = Scope::resolve(app, &req.project)?;
    let home = scope.home(app);
    let dir = scope.dir(&home);
    if !scope.home_exists(app)? || !is_real_dir(&dir)? {
        return Err(NotFound);
    }
    let _gate = StoreLock::take(&home)?;
    let mut row = load_row(&dir, &scope, &req.id)?;
    if row.revision != req.expected_revision {
        return Err(Conflict);
    }
    if row.revision == MAX_REVISION {
        return Err(Limit);
    }
    let at = now().max(row.updated_ms);
    let kind = match (row.status, req.kind) {
        (Status::Active, UpdateKind::Milestone) => EventKind::Milestone,
        (Status::Active, UpdateKind::Complete) => {
            row.status = Status::Complete;
            row.completed_ms = Some(at);
            EventKind::Complete
        }
        (Status::Active | Status::Complete, UpdateKind::Archive) => {
            row.status = Status::Archived;
            row.archived_ms = Some(at);
            EventKind::Archive
        }
        _ => return Err(Conflict),
    };
    row.revision += 1;
    row.updated_ms = at;
    if let Some(counts) = req.reported_counts {
        row.reported_counts = Some(counts);
    }
    if row.events.len() == MAX_EVENTS {
        row.events.remove(0);
    }
    row.events.push(Event {
        revision: row.revision,
        at_ms: at,
        kind,
        note,
    });
    if !row.valid(&scope, &req.id) {
        return Err(Unavailable);
    }
    save_row(&dir, &row, false)?;
    Ok(row_with_observations(&dir, &scope, &row, true))
}

// Read-only local stdio attachment. Only these existing tools can contribute
// observations. A malformed or out-of-scope request never becomes an event.
pub(super) const READ_TOOLS: &[&str] = &[
    "get_file_info",
    "read_file",
    "read_multiple_files",
    "read_document",
    "list_directory",
    "find_files",
    "search_code",
];
const OBSERVED: &str = ".observed-v1";
const OBSERVED_SCHEMA: u8 = 1;
const MAX_OBSERVED_BYTES: u64 = 8 * 1024;
const MAX_STARTED_PER_TOOL: u64 = 1_000_000;
const MAX_CALL_MS: u64 = 24 * 60 * 60 * 1000;
// Ordinary concurrent agents may collide at fsync; tolerate a short, bounded
// busy period without relaxing the lock or treating unpersisted reads as logged.
const OBSERVATION_LOCK_WAIT: Duration = Duration::from_millis(250);

pub(super) struct Binding {
    scope: Scope,
    session: String,
}

// The caller must consume a receipt to finish. A duplicate finish must not
// settle an older observation left unconfirmed by a dead process.
pub(super) struct ReadReceipt {
    scope_id: String,
    session: String,
    tool: &'static str,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReadCounts {
    started: u64,
    succeeded: u64,
    failed: u64,
    tool_elapsed_ms: u64,
}
impl ReadCounts {
    fn valid(&self) -> bool {
        self.started > 0
            && self.started <= MAX_STARTED_PER_TOOL
            && self.succeeded <= self.started
            && self.failed <= self.started - self.succeeded
            && self.tool_elapsed_ms <= (self.succeeded + self.failed) * MAX_CALL_MS
    }

    fn wire(&self) -> V {
        json!({
            "started": self.started,
            "succeeded": self.succeeded, "failed": self.failed,
            "unsettled": self.started - self.succeeded - self.failed,
            "tool_elapsed_ms": self.tool_elapsed_ms,
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Observations {
    schema: u8,
    scope_id: String,
    session: String,
    updated_ms: u64,
    tools: BTreeMap<String, ReadCounts>,
}
impl Observations {
    fn new(scope: &Scope, id: &str) -> Self {
        Self {
            schema: OBSERVED_SCHEMA,
            scope_id: scope.id.clone(),
            session: id.to_owned(),
            updated_ms: now(),
            tools: BTreeMap::new(),
        }
    }

    fn valid(&self, scope: &Scope, id: &str) -> bool {
        self.schema == OBSERVED_SCHEMA
            && self.scope_id == scope.id
            && self.session == id
            && !self.tools.is_empty()
            && self
                .tools
                .iter()
                .all(|(tool, counts)| READ_TOOLS.contains(&tool.as_str()) && counts.valid())
    }

    fn wire(&self) -> V {
        let mut totals = ReadCounts::default();
        let tools: Vec<_> = self
            .tools
            .iter()
            .map(|(name, count)| {
                totals.started += count.started;
                totals.succeeded += count.succeeded;
                totals.failed += count.failed;
                totals.tool_elapsed_ms += count.tool_elapsed_ms;
                let mut wire = count.wire();
                wire["tool"] = json!(name);
                wire
            })
            .collect();
        let mut wire = totals.wire();
        wire["source"] = json!("bound_stdio");
        wire["updated_ms"] = json!(self.updated_ms);
        wire["tools"] = json!(tools);
        wire
    }
}

fn read_observations(dir: &Path, scope: &Scope, id: &str) -> Result<Option<Observations>> {
    let dir = dir.join(OBSERVED);
    if !is_real_dir(&dir)? {
        return Ok(None);
    }
    let bytes = match read(&row_path(&dir, id), MAX_OBSERVED_BYTES) {
        Ok(data) => data,
        Err(err)
            if err
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        Err(_) => return Err(Unavailable),
    };
    let observed: Observations = serde_json::from_slice(&bytes).map_err(|_| Unavailable)?;
    if !observed.valid(scope, id) {
        return Err(Unavailable);
    }
    Ok(Some(observed))
}

fn save_observations(dir: &Path, counts: &Observations, fresh: bool) -> Result<()> {
    let dir = dir.join(OBSERVED);
    if !is_real_dir(&dir)? {
        make_dir(&dir)?;
    }
    let bytes = serde_json::to_vec(counts).map_err(|_| Unavailable)?;
    if bytes.len() as u64 > MAX_OBSERVED_BYTES {
        return Err(Limit);
    }
    atomic(&row_path(&dir, &counts.session), &bytes, fresh).map_err(|_| Unavailable)
}

fn row_with_observations(dir: &Path, scope: &Scope, row: &Row, full: bool) -> V {
    let mut wire = row.response(full);
    match read_observations(dir, scope, &row.id) {
        Ok(Some(counts)) => wire["observed_reads"] = counts.wire(),
        Ok(None) => (),
        Err(_) => wire["observed_unavailable"] = json!(true),
    }
    evidence::decorate(&mut wire, dir, scope, &row.id, full);
    wire
}

pub(super) fn attach(app: &App, project: &str, id: &str) -> Result<Binding> {
    check_id(id)?;
    let binding = Binding {
        scope: Scope::resolve(app, project)?,
        session: id.to_owned(),
    };
    binding.verify(app)?;
    Ok(binding)
}

impl Binding {
    fn current_board(&self, app: &App) -> Result<(PathBuf, PathBuf)> {
        let current = Scope::resolve(app, &self.scope.label)?;
        if current.id != self.scope.id {
            return Err(Conflict);
        }
        let home = self.scope.home(app);
        let dir = self.scope.dir(&home);
        if !self.scope.home_exists(app)? || !is_real_dir(&dir)? {
            return Err(NotFound);
        }
        Ok((home, dir))
    }

    pub(super) fn verify(&self, app: &App) -> Result<()> {
        let (_, dir) = self.current_board(app)?;
        let row = load_row(&dir, &self.scope, &self.session)?;
        if row.status != Status::Active {
            return Err(Conflict);
        }
        Ok(())
    }

    pub(super) fn restrict(&self, app: &mut App) -> Result<()> {
        self.verify(app)?;
        app.restrict_reads(&self.scope.alias, &self.scope.canonical)
            .map_err(|_| Invalid)
    }

    pub(super) fn read_path(&self, app: &App, path: &str) -> Result<String> {
        let target = app.resolve(path, false).map_err(|_| Invalid)?;
        if target.alias != self.scope.alias || !target.path.starts_with(&self.scope.canonical) {
            return Err(Invalid);
        }
        Ok(target.label)
    }

    pub(super) fn begin_read(&self, app: &App, tool: &str) -> Result<ReadReceipt> {
        let tool = READ_TOOLS
            .iter()
            .copied()
            .find(|&n| n == tool)
            .ok_or(Invalid)?;
        if !app.reads_restricted_to(&self.scope.alias, &self.scope.canonical) {
            return Err(Invalid);
        }
        let (home, dir) = self.current_board(app)?;
        let _gate = StoreLock::take_for(&home, OBSERVATION_LOCK_WAIT)?;
        let row = load_row(&dir, &self.scope, &self.session)?;
        if row.status != Status::Active {
            return Err(Conflict);
        }
        let prior = read_observations(&dir, &self.scope, &self.session)?;
        let fresh = prior.is_none();
        let mut stats = prior.unwrap_or_else(|| Observations::new(&self.scope, &self.session));
        let counts = stats.tools.entry(tool.to_owned()).or_default();
        if counts.started == MAX_STARTED_PER_TOOL {
            return Err(Limit);
        }
        counts.started += 1;
        stats.updated_ms = stats.updated_ms.max(now());
        // Persist admission before the actual read. If this fails, the caller
        // does not execute the tool under a silently incomplete observation.
        save_observations(&dir, &stats, fresh)?;
        Ok(ReadReceipt {
            scope_id: self.scope.id.clone(),
            session: self.session.clone(),
            tool,
        })
    }

    pub(super) fn finish_read(
        &self,
        app: &App,
        receipt: ReadReceipt,
        success: bool,
        elapsed_ms: u64,
    ) -> Result<()> {
        if receipt.scope_id != self.scope.id
            || receipt.session != self.session
            || !app.reads_restricted_to(&self.scope.alias, &self.scope.canonical)
            || elapsed_ms > MAX_CALL_MS
        {
            return Err(Invalid);
        }
        let (home, dir) = self.current_board(app)?;
        let _gate = StoreLock::take_for(&home, OBSERVATION_LOCK_WAIT)?;
        // An owner may mark this session complete or archive it while an
        // admitted read is in flight. Its outcome is still reportable.
        load_row(&dir, &self.scope, &self.session)?;
        let mut stats = read_observations(&dir, &self.scope, &self.session)?.ok_or(Unavailable)?;
        let count = stats.tools.get_mut(receipt.tool).ok_or(Unavailable)?;
        if count.succeeded + count.failed >= count.started {
            return Err(Unavailable);
        }
        if success {
            count.succeeded += 1;
        } else {
            count.failed += 1;
        }
        count.tool_elapsed_ms += elapsed_ms;
        stats.updated_ms = stats.updated_ms.max(now());
        save_observations(&dir, &stats, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    struct Fixture {
        temp: tempfile::TempDir,
        cfg: V,
        app: App,
    }
    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let work = temp.path().join("work");
            let second = temp.path().join("other");
            fs::create_dir_all(work.join("phase-1")).unwrap();
            fs::create_dir_all(work.join("phase-2")).unwrap();
            fs::create_dir(&second).unwrap();
            let cfg = json!({
                "workspaces":{"work":work,"second":second,"renamed":work},
                "default_workspace":"work", "readonly_workspaces":["second"],
                "mode":"safe"
            });
            let app = Self::load(&temp, cfg.clone());
            Self { temp, cfg, app }
        }
        fn load(temp: &tempfile::TempDir, cfg: V) -> App {
            let profile = temp.path().join("bridge.json");
            if !profile.exists() {
                fs::write(&profile, serde_json::to_vec(&cfg).unwrap()).unwrap();
            }
            App::load(cfg, &profile, &temp.path().join("state")).unwrap()
        }
        fn create(&self, project: &str) -> V {
            create(
                &self.app,
                &json!({
                    "project":project,"title":"Разбор","agent":"Астра","role":"КОМПАС",
                    "goal":"Проверить лист.\r\nСверить обозначения."
                }),
            )
            .unwrap()
        }
    }

    #[test]
    fn local_manual_records_survive_restart_and_same_labels_never_select_a_session() {
        let w = Fixture::new();
        let a = w.create("@work");
        let b = w.create("@second");
        assert_ne!(a["id"], b["id"]);
        for key in ["agent", "role", "title"] {
            assert_eq!(a[key], b[key]);
        }
        assert_eq!(a["source"], "manual");
        assert_eq!(a["goal"], "Проверить лист.\nСверить обозначения.");
        assert_eq!(a["events"][0]["kind"], "created");
        assert_eq!(a["revision"], 1);
        assert!(a.get("scope_id").is_none());
        assert!(a.get("schema").is_none());
        assert!(a["reported_counts"].is_null());
        let next = Fixture::load(&w.temp, w.cfg.clone());
        assert_eq!(
            get(&next, &json!({"project":"@work","id":a["id"]})).unwrap(),
            a
        );
        assert_eq!(
            get(&next, &json!({"project":"@second","id":b["id"]})).unwrap(),
            b
        );
        assert_eq!(
            get(&next, &json!({"project":"@second","id":a["id"]})),
            Err(NotFound)
        );
        assert_eq!(
            get(&next, &json!({"project":"@work","id":"Астра"})),
            Err(Invalid)
        );
        assert!(!w.temp.path().join("work").join(STORE).exists());
        assert!(!w.temp.path().join("other").join(STORE).exists());
    }

    #[test]
    fn duplicate_profile_files_with_one_state_directory_never_share_sessions() {
        let w = Fixture::new();
        let a = w.create("@work");
        let path = w.temp.path().join("second-profile.json");
        fs::copy(w.app.cfg_path(), &path).unwrap();
        let second = App::load(w.cfg.clone(), &path, &w.app.state).unwrap();
        let id = a["id"].as_str().unwrap();
        assert_eq!(
            list(&second, &json!({"project":"@work"})).unwrap()["total"],
            0
        );
        assert_eq!(
            get(&second, &json!({"project":"@work","id":id})),
            Err(NotFound)
        );
        let b = create(&second,&json!({
            "project":"@work","title":"Разбор","agent":"Астра","role":"КОМПАС","goal":"Проверить лист"
        })).unwrap();
        assert_eq!(
            list(&second, &json!({"project":"@work"})).unwrap()["total"],
            1
        );
        assert_eq!(
            list(&w.app, &json!({"project":"@work"})).unwrap()["total"],
            1
        );
        let from = Scope::resolve(&w.app, "@work").unwrap();
        let to = Scope::resolve(&second, "@work").unwrap();
        assert_ne!(from.profile, to.profile);
        assert_ne!(from.id, to.id);
        // Even a manually misplaced copy must not look like the other profile's record.
        fs::copy(
            row_path(&from.dir(&from.home(&w.app)), id),
            row_path(&to.dir(&to.home(&second)), id),
        )
        .unwrap();
        assert_eq!(
            get(&second, &json!({"project":"@work","id":id})),
            Err(Unavailable)
        );
        assert_eq!(
            get(&second, &json!({"project":"@work","id":b["id"]})).unwrap(),
            b
        );
        assert_eq!(get(&w.app, &json!({"project":"@work","id":id})).unwrap(), a);
    }

    #[test]
    fn alias_rename_rebind_and_sibling_project_do_not_share_session_ids() {
        let w = Fixture::new();
        let a = w.create("@work/phase-1");
        assert_eq!(a["project"], "@work/phase-1");
        w.create("@work/phase-1");
        for project in ["@work", "@work/phase-2", "@renamed/phase-1"] {
            assert_eq!(
                list(&w.app, &json!({"project":project})).unwrap()["total"],
                0
            );
            assert_eq!(
                get(&w.app, &json!({"project":project,"id":a["id"]})),
                Err(NotFound)
            );
        }
        assert_eq!(list(&w.app, &json!({"project":"."})), Err(Invalid));
        assert_eq!(list(&w.app, &json!({"project":"@missing"})), Err(NotFound));
        let root = w.create("@work");
        let mut cfg = w.cfg.clone();
        cfg["workspaces"]["work"] = cfg["workspaces"]["second"].clone();
        let rebound = Fixture::load(&w.temp, cfg);
        assert_eq!(
            list(&rebound, &json!({"project":"@work"})).unwrap()["total"],
            0
        );
        assert_eq!(
            get(&rebound, &json!({"project":"@work","id":root["id"]})),
            Err(NotFound)
        );
        assert_eq!(
            get(&w.app, &json!({"project":"@work","id":root["id"]})).unwrap(),
            root
        );
    }

    #[test]
    fn competing_same_revision_checkins_have_only_one_winner() {
        let w = Fixture::new();
        let row = w.create("@work");
        let mut req = json!({
            "project":"@work","id":row["id"],"expected_revision":1,
            "kind":"milestone","note":"Первая проверка","reported_counts":{"checks_run":2}
        });
        let two = Barrier::new(2);
        let workers = std::thread::scope(|s| {
            let a = s.spawn(|| {
                two.wait();
                update(&w.app, &req)
            });
            let b = s.spawn(|| {
                two.wait();
                update(&w.app, &req)
            });
            [a.join().unwrap(), b.join().unwrap()]
        });
        assert_eq!(workers.iter().filter(|x| x.is_ok()).count(), 1);
        assert!(workers.contains(&Err(Conflict)));
        let good = get(&w.app, &json!({"project":"@work","id":row["id"]})).unwrap();
        assert_eq!(good["revision"], 2);
        assert_eq!(good["events"].as_array().unwrap().len(), 2);
        assert_eq!(good["reported_counts"]["checks_run"], 2);
        assert!(good["reported_counts"]["files_reviewed"].is_null());
        req["expected_revision"] = json!(2);
        req["kind"] = json!("complete");
        req["reported_counts"] = json!(null);
        let done = update(&w.app, &req).unwrap();
        assert_eq!(done["status"], "complete");
        assert_eq!(done["completed_ms"], done["updated_ms"]);
        assert_eq!(done["reported_counts"], good["reported_counts"]);
        req["expected_revision"] = json!(3);
        assert_eq!(update(&w.app, &req), Err(Conflict));
        req["kind"] = json!("milestone");
        assert_eq!(update(&w.app, &req), Err(Conflict));
        req["kind"] = json!("archive");
        let archived = update(&w.app, &req).unwrap();
        assert_eq!(archived["status"], "archived");
        assert_eq!(archived["completed_ms"], done["completed_ms"]);
        assert_eq!(archived["archived_ms"], archived["updated_ms"]);
        req["expected_revision"] = json!(4);
        assert_eq!(update(&w.app, &req), Err(Conflict));
    }

    #[test]
    fn list_is_sorted_and_filtered_before_paging_and_archive_does_not_imply_complete() {
        let w = Fixture::new();
        let scope = Scope::resolve(&w.app, "@work").unwrap();
        let dir = scope.dir(&scope.home(&w.app));
        let mut ids = Vec::new();
        for _ in 0..5 {
            let a = w.create("@work");
            let id = a["id"].as_str().unwrap();
            ids.push(id.to_owned());
            let mut r = load_row(&dir, &scope, id).unwrap();
            r.created_ms = 24;
            r.updated_ms = 24;
            r.events[0].at_ms = 24;
            save_row(&dir, &r, false).unwrap();
        }
        ids.sort();
        let archived = update(
            &w.app,
            &json!({
                "project":"@work","id":ids[2],"expected_revision":1,"kind":"archive"
            }),
        )
        .unwrap();
        assert_eq!(archived["status"], "archived");
        assert!(archived["completed_ms"].is_null());
        let page1 = list(
            &w.app,
            &json!({"project":"@work","status":"active","limit":2}),
        )
        .unwrap();
        let page2 = list(
            &w.app,
            &json!({
                "project":"@work","status":"active","limit":2,"offset":page1["next_offset"]
            }),
        )
        .unwrap();
        assert_eq!(page1["total"], 4);
        assert_eq!(page1["next_offset"], 2);
        assert!(page2["next_offset"].is_null());
        assert_eq!(page1["items"][0]["id"], ids[0]);
        assert_eq!(page1["items"][1]["id"], ids[1]);
        assert_eq!(page2["items"][0]["id"], ids[3]);
        assert_eq!(page2["items"][1]["id"], ids[4]);
        assert!(page1["items"][0].get("events").is_none());
    }

    #[test]
    fn retained_history_and_escaped_notes_have_hard_size_bounds() {
        let w = Fixture::new();
        let a = w.create("@work");
        let note = "\"".repeat(MAX_TEXT);
        let mut last = a.clone();
        for rev in 1..=(MAX_EVENTS as u64 + 2) {
            last = update(
                &w.app,
                &json!({
                    "project":"@work","id":a["id"],"expected_revision":rev,
                    "kind":"milestone","note":note
                }),
            )
            .unwrap();
        }
        assert_eq!(last["event_count"], MAX_EVENTS + 3);
        assert_eq!(last["retained_event_count"], MAX_EVENTS);
        assert_eq!(last["events"][0]["revision"], 4);
        assert_eq!(last["events"][MAX_EVENTS - 1]["note"], note);
        assert_eq!(
            get(&w.app, &json!({"project":"@work","id":a["id"]})).unwrap(),
            last
        );
        let scope = Scope::resolve(&w.app, "@work").unwrap();
        let file = row_path(&scope.dir(&scope.home(&w.app)), a["id"].as_str().unwrap());
        assert!(fs::metadata(file).unwrap().len() <= MAX_ROW_BYTES);
    }

    #[test]
    fn malformed_records_do_not_turn_into_valid_sessions_or_unlimited_storage() {
        let w = Fixture::new();
        let a = w.create("@work");
        let b = w.create("@work");
        let other = w.create("@second");
        let work_scope = Scope::resolve(&w.app, "@work").unwrap();
        let other_scope = Scope::resolve(&w.app, "@second").unwrap();
        let dir = work_scope.dir(&work_scope.home(&w.app));
        let foreign = other_scope.dir(&other_scope.home(&w.app));
        let broken = row_path(&dir, b["id"].as_str().unwrap());
        fs::write(&broken, b"{").unwrap();
        let foreign_id = other["id"].as_str().unwrap();
        fs::copy(row_path(&foreign, foreign_id), row_path(&dir, foreign_id)).unwrap();
        let res = list(&w.app, &json!({"project":"@work"})).unwrap();
        assert_eq!(res["total"], 1);
        assert_eq!(res["items"][0]["id"], a["id"]);
        assert_eq!(res["skipped_records"], 2);
        assert_eq!(
            get(&w.app, &json!({"project":"@work","id":b["id"]})),
            Err(Unavailable)
        );
        assert_eq!(
            update(
                &w.app,
                &json!({
                    "project":"@work","id":b["id"],"expected_revision":1,"kind":"archive"
                })
            ),
            Err(Unavailable)
        );
        assert_eq!(fs::read(&broken).unwrap(), b"{");
        for i in 0..MAX_SESSIONS - 3 {
            fs::write(row_path(&dir, &format!("{i:032x}")), b"{}").unwrap();
        }
        assert_eq!(
            create(
                &w.app,
                &json!({
                    "project":"@work","title":"new","agent":"manual","goal":"check"
                })
            ),
            Err(Limit)
        );
        assert_eq!(
            list(&w.app, &json!({"project":"@work"})).unwrap()["skipped_records"],
            MAX_SESSIONS - 1
        );
        fs::write(dir.join("too-many.json"), b"{}").unwrap();
        assert_eq!(list(&w.app, &json!({"project":"@work"})), Err(Limit));
    }

    #[test]
    fn invalid_inputs_never_publish_notes_or_change_counters() {
        let w = Fixture::new();
        let mut make = json!({
            "project":"@work", "title":"x", "agent":"A", "goal":"inspect"
        });
        for (field, bad) in [
            ("title", json!("")),
            ("agent", json!("y\nz")),
            ("role", json!("я".repeat(41))),
            ("goal", json!("a\rb")),
            ("project", json!("@work/../other")),
        ] {
            let mut args = make.clone();
            args[field] = bad;
            assert_eq!(create(&w.app, &args), Err(Invalid), "{field}");
        }
        assert!(!w.app.state.join(STORE).exists());
        make["role"] = json!("я".repeat(40));
        let a = create(&w.app, &make).unwrap();
        let seen = json!({"project":"@work","id":a["id"]});
        let mut edit = json!({
            "project":"@work","id":a["id"],"expected_revision":1,"kind":"milestone"
        });
        assert_eq!(update(&w.app, &edit), Err(Invalid));
        edit["note"] = json!("Проверил лист");
        edit["reported_counts"] = json!({"checks_run":1_000_001});
        assert_eq!(update(&w.app, &edit), Err(Invalid));
        edit["reported_counts"] = json!({"observed_tokens":1});
        assert_eq!(update(&w.app, &edit), Err(Invalid));
        assert_eq!(get(&w.app, &seen).unwrap(), a);
    }

    #[test]
    fn attached_resolver_fences_actual_reads_and_writes_even_in_developer_mode() {
        let w = Fixture::new();
        let a = w.create("@work/phase-1");
        let work = &w.app.roots["work"];
        fs::write(work.join("phase-1/ok.txt"), "phase-one fixture").unwrap();
        fs::write(work.join("phase-2/no.txt"), "different fixture").unwrap();
        let mut cfg = w.cfg.clone();
        cfg["mode"] = json!("developer");
        let mut local = Fixture::load(&w.temp, cfg);
        assert!(local.allows_write().is_ok());
        let attached = attach(&local, "@work/phase-1", a["id"].as_str().unwrap()).unwrap();
        attached.restrict(&mut local).unwrap();
        attached.verify(&local).unwrap();
        assert_eq!(
            attached.read_path(&local, "phase-1/ok.txt").unwrap(),
            "@work/phase-1/ok.txt"
        );
        let read = local
            .files("read_file", &json!({"path":"@work/phase-1/ok.txt"}))
            .unwrap();
        assert!(read["text"].as_str().unwrap().contains("phase-one fixture"));
        for path in [
            "@work",
            "@work/phase-2/no.txt",
            "@renamed/phase-1/ok.txt",
            "@second/other.txt",
            "@work/phase-1/../phase-2/no.txt",
            "@work/phase-10/no.txt",
            "ok.txt",
        ] {
            assert!(attached.read_path(&local, path).is_err(), "{path}");
            assert!(local.resolve(path, false).is_err(), "{path}");
            assert!(
                local.files("read_file", &json!({"path":path})).is_err(),
                "{path}"
            );
        }
        let ls = local
            .files("list_directory", &json!({"path":"@work/phase-1","depth":3}))
            .unwrap();
        assert_eq!(ls["items"].as_array().unwrap().len(), 1);
        assert!(
            local
                .files(
                    "write_file",
                    &json!({"path":"@work/phase-1/new.txt","content":"x"})
                )
                .is_err()
        );
        assert!(local.update_cfg(w.cfg.clone()).is_err());
        assert!(local.allows_write().is_err());
        assert!(!work.join("phase-1/new.txt").exists());
    }

    #[test]
    fn accrued_read_metrics_survive_restart_without_changing_manual_status_or_revision() {
        let w = Fixture::new();
        let a = w.create("@work/phase-1");
        let b = w.create("@work/phase-2");
        let id = a["id"].as_str().unwrap();
        let mut client = Fixture::load(&w.temp, w.cfg.clone());
        let binding = attach(&client, "@work/phase-1", id).unwrap();
        assert!(matches!(
            binding.begin_read(&client, "read_file"),
            Err(Invalid)
        ));
        binding.restrict(&mut client).unwrap();
        assert!(matches!(
            binding.begin_read(&client, "write_file"),
            Err(Invalid)
        ));
        let good = binding.begin_read(&client, "read_file").unwrap();
        binding.finish_read(&client, good, true, 35).unwrap();
        // Keep a started call with no stored outcome, as after process exit.
        let _lost = binding.begin_read(&client, "read_file").unwrap();
        let failure = binding.begin_read(&client, "search_code").unwrap();
        binding.finish_read(&client, failure, false, 17).unwrap();
        drop(client);
        let fresh = Fixture::load(&w.temp, w.cfg.clone());
        let detail = get(&fresh, &json!({"project":"@work/phase-1","id":id})).unwrap();
        assert_eq!(detail["status"], "active");
        assert_eq!(detail["revision"], a["revision"]);
        assert_eq!(detail["events"], a["events"]);
        assert_eq!(detail["updated_ms"], a["updated_ms"]);
        assert!(detail["reported_counts"].is_null());
        assert_eq!(detail["observed_unavailable"], false);
        let expected = json!({
            "source":"bound_stdio","started":3,"succeeded":1,"failed":1,"unsettled":1,
            "tool_elapsed_ms":52,"updated_ms":detail["observed_reads"]["updated_ms"],
            "tools":[
                {"tool":"read_file","started":2,"succeeded":1,"failed":0,"unsettled":1,"tool_elapsed_ms":35},
                {"tool":"search_code","started":1,"succeeded":0,"failed":1,"unsettled":0,"tool_elapsed_ms":17}
            ]
        });
        assert_eq!(detail["observed_reads"], expected);
        let listing = list(&fresh, &json!({"project":"@work/phase-1"})).unwrap();
        assert_eq!(listing["items"][0]["observed_reads"], expected);
        assert_eq!(
            get(&fresh, &json!({"project":"@work/phase-2","id":b["id"]})).unwrap(),
            b
        );
    }

    #[test]
    fn closing_a_session_does_not_discard_an_already_admitted_read() {
        let w = Fixture::new();
        let a = w.create("@work");
        let id = a["id"].as_str().unwrap();
        let mut client = Fixture::load(&w.temp, w.cfg.clone());
        let binding = attach(&client, "@work", id).unwrap();
        binding.restrict(&mut client).unwrap();
        let inflight = binding.begin_read(&client, "read_document").unwrap();
        let closed = update(
            &w.app,
            &json!({
                "project":"@work","id":id,"expected_revision":1,"kind":"complete"
            }),
        )
        .unwrap();
        assert_eq!(closed["observed_reads"]["unsettled"], 1);
        assert_eq!(binding.verify(&client), Err(Conflict));
        assert!(matches!(
            binding.begin_read(&client, "read_file"),
            Err(Conflict)
        ));
        assert!(matches!(attach(&w.app, "@work", id), Err(Conflict)));
        binding.finish_read(&client, inflight, true, 19).unwrap();
        let done = get(&w.app, &json!({"project":"@work","id":id})).unwrap();
        assert_eq!(done["revision"], 2);
        assert_eq!(done["status"], "complete");
        assert_eq!(done["observed_reads"]["succeeded"], 1);
        assert_eq!(done["observed_reads"]["unsettled"], 0);
    }

    #[test]
    fn receipt_and_project_scope_cannot_settle_another_session() {
        let w = Fixture::new();
        let a = w.create("@work");
        let b = w.create("@work");
        let a_id = a["id"].as_str().unwrap();
        let b_id = b["id"].as_str().unwrap();
        let mut local = Fixture::load(&w.temp, w.cfg.clone());
        let aa = attach(&local, "@work", a_id).unwrap();
        let bb = attach(&local, "@work", b_id).unwrap();
        aa.restrict(&mut local).unwrap();
        let pa = aa.begin_read(&local, "get_file_info").unwrap();
        let pb = bb.begin_read(&local, "get_file_info").unwrap();
        assert_eq!(bb.finish_read(&local, pa, true, 100), Err(Invalid));
        bb.finish_read(&local, pb, true, 8).unwrap();
        assert_eq!(
            get(&w.app, &json!({"project":"@work","id":a_id})).unwrap()["observed_reads"]["unsettled"],
            1
        );
        assert_eq!(
            get(&w.app, &json!({"project":"@work","id":b_id})).unwrap()["observed_reads"]["tool_elapsed_ms"],
            8
        );
        let mut cfg = w.cfg.clone();
        cfg["workspaces"]["work"] = cfg["workspaces"]["second"].clone();
        let mut remapped = Fixture::load(&w.temp, cfg);
        assert_eq!(aa.restrict(&mut remapped), Err(Conflict));
    }

    #[test]
    fn unreadable_telemetry_never_shows_a_complete_or_zero_audit() {
        let w = Fixture::new();
        let a = w.create("@work");
        let id = a["id"].as_str().unwrap();
        let mut local = Fixture::load(&w.temp, w.cfg.clone());
        let binding = attach(&local, "@work", id).unwrap();
        binding.restrict(&mut local).unwrap();
        let pending = binding.begin_read(&local, "list_directory").unwrap();
        let (_, board) = binding.current_board(&local).unwrap();
        let stats_file = row_path(&board.join(OBSERVED), id);
        fs::write(&stats_file, b"{").unwrap();
        assert_eq!(
            binding.finish_read(&local, pending, true, 1),
            Err(Unavailable)
        );
        assert!(matches!(
            binding.begin_read(&local, "list_directory"),
            Err(Unavailable)
        ));
        let v = get(&w.app, &json!({"project":"@work","id":id})).unwrap();
        assert_eq!(v["revision"], a["revision"]);
        assert_eq!(v["observed_unavailable"], true);
        assert!(v["observed_reads"].is_null());
        assert_eq!(fs::read(stats_file).unwrap(), b"{");
    }

    #[test]
    fn nested_configured_workspaces_are_excluded_from_parent_alias_walks_and_reads() {
        let w = Fixture::new();
        let work = &w.app.roots["work"];
        fs::write(work.join("phase-1/visible.txt"), "common marker").unwrap();
        fs::write(work.join("phase-2/separate.txt"), "common marker").unwrap();
        let mut cfg = w.cfg.clone();
        cfg["workspaces"]["inner"] = json!(work.join("phase-2"));
        let owner = Fixture::load(&w.temp, cfg.clone());
        assert!(owner.resolve("@work/phase-2/separate.txt", false).is_ok());
        let make = |p: &str| {
            create(
                &owner,
                &json!({
                    "project":p, "title":"fixture", "agent":"A", "goal":"inspect project"
                }),
            )
            .unwrap()
        };
        let outer = make("@work");
        let bypass_spelling = make("@work/phase-2");
        let inner = make("@inner");
        let mut parent_profile = Fixture::load(&w.temp, cfg.clone());
        let parent = attach(&parent_profile, "@work", outer["id"].as_str().unwrap()).unwrap();
        parent.restrict(&mut parent_profile).unwrap();
        for p in [
            "@work/phase-2",
            "@work/phase-2/separate.txt",
            "@inner/separate.txt",
        ] {
            assert!(parent.read_path(&parent_profile, p).is_err());
            assert!(parent_profile.resolve(p, false).is_err());
        }
        let ls = parent_profile
            .files("list_directory", &json!({"path":"@work","depth":3}))
            .unwrap();
        let paths: Vec<_> = ls["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, vec!["@work/phase-1", "@work/phase-1/visible.txt"]);
        let found = parent_profile
            .files(
                "search_code",
                &json!({
                    "path":"@work","query":"common marker","regex":false
                }),
            )
            .unwrap();
        assert_eq!(found["items"].as_array().unwrap().len(), 1);
        assert_eq!(found["items"][0]["path"], "@work/phase-1/visible.txt");
        let mut attempted = Fixture::load(&w.temp, cfg.clone());
        let indirect = attach(
            &attempted,
            "@work/phase-2",
            bypass_spelling["id"].as_str().unwrap(),
        )
        .unwrap();
        assert_eq!(indirect.restrict(&mut attempted), Err(Invalid));
        let mut correct = Fixture::load(&w.temp, cfg);
        let selected = attach(&correct, "@inner", inner["id"].as_str().unwrap()).unwrap();
        selected.restrict(&mut correct).unwrap();
        assert!(correct.resolve("@inner/separate.txt", false).is_ok());
        assert!(
            correct
                .resolve("@work/phase-2/separate.txt", false)
                .is_err()
        );
    }

    #[test]
    fn short_store_contention_does_not_stop_parallel_local_readers() {
        let w = Fixture::new();
        fs::write(w.app.roots["work"].join("piece.txt"), "fixture").unwrap();
        let (n, calls) = (6, 8);
        let peers: Vec<_> = (0..n)
            .map(|_| {
                let item = w.create("@work");
                let id = item["id"].as_str().unwrap().to_owned();
                let mut reader = Fixture::load(&w.temp, w.cfg.clone());
                let binding = attach(&reader, "@work", &id).unwrap();
                binding.restrict(&mut reader).unwrap();
                (reader, binding, id)
            })
            .collect();
        let start = Barrier::new(n);
        std::thread::scope(|s| {
            let joins: Vec<_> = peers
                .iter()
                .map(|(reader, binding, _)| {
                    let start = &start;
                    s.spawn(move || {
                        start.wait();
                        for _ in 0..calls {
                            let receipt = binding.begin_read(reader, "get_file_info").unwrap();
                            let result =
                                reader.files("get_file_info", &json!({"path":"@work/piece.txt"}));
                            binding
                                .finish_read(reader, receipt, result.is_ok(), 1)
                                .unwrap();
                            assert!(result.is_ok());
                        }
                    })
                })
                .collect();
            for worker in joins {
                worker.join().unwrap();
            }
        });
        for (_, _, id) in peers {
            let state = get(&w.app, &json!({"project":"@work","id":id})).unwrap();
            assert_eq!(state["revision"], 1);
            let observed = &state["observed_reads"];
            assert_eq!(observed["started"], calls);
            assert_eq!(observed["succeeded"], calls);
            assert_eq!(observed["failed"], 0);
            assert_eq!(observed["unsettled"], 0);
        }
    }

    #[test]
    fn long_store_contention_still_fails_without_admitting_a_read() {
        let w = Fixture::new();
        let row = w.create("@work");
        let id = row["id"].as_str().unwrap();
        let mut reader = Fixture::load(&w.temp, w.cfg.clone());
        let binding = attach(&reader, "@work", id).unwrap();
        binding.restrict(&mut reader).unwrap();
        let (home, _) = binding.current_board(&reader).unwrap();
        let held = StoreLock::take(&home).unwrap();
        let start = Instant::now();
        assert!(matches!(
            binding.begin_read(&reader, "list_directory"),
            Err(Conflict)
        ));
        assert!(start.elapsed() >= OBSERVATION_LOCK_WAIT);
        drop(held);
        let snapshot = get(&w.app, &json!({"project":"@work","id":id})).unwrap();
        assert_eq!(snapshot, row);
    }

    fn file_action(project: &str, session: &V, rev: u64, action: &str, key: &str, val: &V) -> V {
        let mut args = json!({
            "project":project,"id":session["id"],"expected_evidence_revision":rev,"action":action
        });
        args[key] = val.clone();
        args
    }

    #[test]
    fn file_evidence_is_pinned_owner_metadata_and_only_explicitly_rechecked() {
        let w = Fixture::new();
        let a = w.create("@work/phase-1");
        let project = "@work/phase-1";
        let folder = w.app.roots["work"].join("phase-1");
        fs::create_dir(folder.join("чертежи")).unwrap();
        let file = folder.join("чертежи/лист.txt");
        fs::write(&file, b"fixture old").unwrap();
        let original_modified = fs::metadata(&file).unwrap().modified().unwrap();
        let args = file_action(project, &a, 0, "link", "path", &json!("чертежи\\лист.txt"));
        let linked = file_evidence(&w.app, &args).unwrap();
        let link = &linked["linked_evidence"][0];
        let id = link["id"].clone();
        assert_eq!(link["path"], "чертежи/лист.txt");
        assert_eq!(link["source"], "owner_linked");
        assert_eq!(link["bytes"], 11);
        assert_eq!(link["status"], "current");
        assert_eq!(linked["revision"], a["revision"]);
        assert_eq!(linked["events"], a["events"]);
        assert_eq!(linked["observed_reads"], a["observed_reads"]);
        assert_eq!(linked["evidence_revision"], 1);
        assert!(!linked.to_string().contains("fixture old"));
        assert!(!linked.to_string().contains("digest"));
        assert!(!linked.to_string().contains("sha256"));
        assert_eq!(file_evidence(&w.app, &args), Err(Conflict));

        // Same length and even restored mtime cannot pass a fresh SHA check.
        fs::write(&file, b"fixture new").unwrap();
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(original_modified))
            .unwrap();
        let cached = get(&w.app, &json!({"project":project,"id":a["id"]})).unwrap();
        assert_eq!(cached, linked);
        let list = list(&w.app, &json!({"project":project})).unwrap();
        assert_eq!(list["items"][0]["linked_evidence_count"], 1);
        assert!(list["items"][0].get("linked_evidence").is_none());
        let check = file_action(project, &a, 1, "recheck", "evidence_id", &id);
        let changed = file_evidence(&w.app, &check).unwrap();
        assert_eq!(changed["linked_evidence"][0]["status"], "changed");
        assert_eq!(changed["linked_evidence"][0]["bytes"], 11);
        assert_eq!(
            changed["linked_evidence"][0]["linked_ms"],
            link["linked_ms"]
        );
        assert_eq!(changed["evidence_revision"], 2);
        assert_eq!(changed["revision"], a["revision"]);
        fs::write(&file, b"fixture old").unwrap();
        let restored = file_evidence(
            &w.app,
            &file_action(project, &a, 2, "recheck", "evidence_id", &id),
        )
        .unwrap();
        assert_eq!(restored["linked_evidence"][0]["status"], "current");
        fs::remove_file(&file).unwrap();
        let gone = file_evidence(
            &w.app,
            &file_action(project, &a, 3, "recheck", "evidence_id", &id),
        )
        .unwrap();
        assert_eq!(gone["linked_evidence"][0]["status"], "unavailable");
        assert_eq!(gone["evidence_revision"], 4);
        let remove = file_evidence(
            &w.app,
            &file_action(project, &a, 4, "unlink", "evidence_id", &id),
        )
        .unwrap();
        assert_eq!(remove["linked_evidence_count"], 0);
        assert_eq!(remove["evidence_revision"], 5);
        assert_eq!(remove["linked_evidence"], json!([]));
        assert_eq!(remove["revision"], 1);
    }

    #[test]
    fn evidence_checks_closed_status_and_never_resets_a_baseline() {
        let w = Fixture::new();
        let project = "@work";
        let a = w.create(project);
        fs::write(w.app.roots["work"].join("sample.bin"), b"before").unwrap();
        let args = file_action(project, &a, 0, "link", "path", &json!("sample.bin"));
        let pinned = file_evidence(&w.app, &args).unwrap();
        let found = &pinned["linked_evidence"][0];
        assert_eq!(
            file_evidence(
                &w.app,
                &file_action(project, &a, 1, "link", "path", &json!("sample.bin"))
            ),
            Err(Conflict)
        );
        let complete = update(
            &w.app,
            &json!({
                "project":project,"id":a["id"],"expected_revision":1,"kind":"complete"
            }),
        )
        .unwrap();
        assert_eq!(complete["status"], "complete");
        assert_eq!(complete["linked_evidence"][0], *found);
        assert_eq!(
            file_evidence(
                &w.app,
                &file_action(project, &a, 1, "unlink", "evidence_id", &found["id"])
            ),
            Err(Conflict)
        );
        fs::write(w.app.roots["work"].join("sample.bin"), b"second").unwrap();
        let checked = file_evidence(
            &w.app,
            &file_action(project, &a, 1, "recheck", "evidence_id", &found["id"]),
        )
        .unwrap();
        assert_eq!(checked["revision"], 2);
        assert_eq!(checked["status"], "complete");
        assert_eq!(checked["evidence_revision"], 2);
        assert_eq!(checked["linked_evidence"][0]["status"], "changed");
        assert_eq!(
            checked["linked_evidence"][0]["linked_ms"],
            found["linked_ms"]
        );
        let archived = update(
            &w.app,
            &json!({
                "project":project,"id":a["id"],"expected_revision":2,"kind":"archive"
            }),
        )
        .unwrap();
        assert_eq!(
            file_evidence(
                &w.app,
                &file_action(project, &a, 2, "recheck", "evidence_id", &found["id"])
            ),
            Err(Conflict)
        );
        assert_eq!(archived["linked_evidence"], checked["linked_evidence"]);
    }

    #[test]
    fn file_links_reuse_bound_scope_and_reject_private_denied_and_nested_paths() {
        let w = Fixture::new();
        let root = &w.app.roots["work"];
        fs::write(root.join("phase-1/visible.txt"), "temporary").unwrap();
        fs::write(root.join("phase-1/private.txt"), "temporary").unwrap();
        fs::write(root.join("phase-2/separate.txt"), "temporary").unwrap();
        let large = fs::File::create(root.join("oversize.txt")).unwrap();
        large.set_len(16 * 1024 * 1024 + 1).unwrap();
        let mut cfg = w.cfg.clone();
        cfg["workspaces"]["nested"] = json!(root.join("phase-2"));
        cfg["extra_deny_globs"] = json!(["phase-1/private*"]);
        let app = Fixture::load(&w.temp, cfg);
        let a = w.create("@work");
        for raw in [
            "@second/x",
            "/outside.txt",
            "../outside.txt",
            "a/../outside.txt",
            "C:\\temp\\file",
            "./x",
            "a//x",
            ".env",
            "bridge-rust.json",
        ] {
            let args = file_action("@work", &a, 0, "link", "path", &json!(raw));
            assert_eq!(file_evidence(&app, &args), Err(Invalid), "{raw}");
        }
        for raw in [
            "phase-1/private.txt",
            "phase-2/separate.txt",
            "phase-1",
            "oversize.txt",
            "not-there.txt",
        ] {
            let args = file_action("@work", &a, 0, "link", "path", &json!(raw));
            assert_eq!(file_evidence(&app, &args), Err(Unavailable), "{raw}");
        }
        let visible = file_evidence(
            &app,
            &file_action(
                "@work",
                &a,
                0,
                "link",
                "path",
                &json!("phase-1/visible.txt"),
            ),
        )
        .unwrap();
        assert_eq!(visible["linked_evidence_count"], 1);
        assert_eq!(visible["linked_evidence"][0]["path"], "phase-1/visible.txt");
        let b = w.create("@work/phase-1");
        assert_eq!(
            file_evidence(
                &app,
                &file_action(
                    "@work/phase-1",
                    &b,
                    0,
                    "link",
                    "path",
                    &json!("private.txt")
                )
            ),
            Err(Unavailable)
        );
    }

    #[test]
    fn evidence_capacity_cas_and_matched_ids_bound_metadata_changes() {
        let w = Fixture::new();
        let root = &w.app.roots["work"];
        for i in 0..10 {
            fs::write(root.join(format!("f{i}.txt")), format!("fixture {i}")).unwrap();
        }
        let a = w.create("@work");
        let barrier = Barrier::new(2);
        let finished = std::thread::scope(|s| {
            let u = s.spawn(|| {
                barrier.wait();
                file_evidence(
                    &w.app,
                    &file_action("@work", &a, 0, "link", "path", &json!("f0.txt")),
                )
            });
            let v = s.spawn(|| {
                barrier.wait();
                file_evidence(
                    &w.app,
                    &file_action("@work", &a, 0, "link", "path", &json!("f1.txt")),
                )
            });
            [u.join().unwrap(), v.join().unwrap()]
        });
        assert_eq!(finished.iter().filter(|x| x.is_ok()).count(), 1);
        assert!(finished.contains(&Err(Conflict)));
        let one = get(&w.app, &json!({"project":"@work","id":a["id"]})).unwrap();
        assert_eq!(one["evidence_revision"], 1);
        for i in 1..8 {
            let out = file_evidence(
                &w.app,
                &file_action(
                    "@work",
                    &a,
                    i,
                    "link",
                    "path",
                    &json!(format!("f{}.txt", i + 1)),
                ),
            )
            .unwrap();
            assert_eq!(out["evidence_revision"], i + 1);
            assert_eq!(out["revision"], 1);
        }
        assert_eq!(
            file_evidence(
                &w.app,
                &file_action("@work", &a, 8, "link", "path", &json!("f9.txt"))
            ),
            Err(Limit)
        );
        assert_eq!(
            file_evidence(
                &w.app,
                &file_action(
                    "@work",
                    &a,
                    8,
                    "recheck",
                    "evidence_id",
                    &json!("0".repeat(32))
                )
            ),
            Err(NotFound)
        );
        let details = get(&w.app, &json!({"project":"@work","id":a["id"]})).unwrap();
        assert_eq!(details["linked_evidence_count"], 8);
        assert_eq!(details["evidence_revision"], 8);
    }

    #[test]
    fn profile_scoped_evidence_is_separate_from_observed_calls_and_never_reused() {
        let w = Fixture::new();
        let a = w.create("@work");
        let id = a["id"].as_str().unwrap();
        fs::write(w.app.roots["work"].join("source.txt"), "scoped fixture").unwrap();
        let mut attached = Fixture::load(&w.temp, w.cfg.clone());
        let binding = attach(&attached, "@work", id).unwrap();
        binding.restrict(&mut attached).unwrap();
        let receipt = binding.begin_read(&attached, "read_file").unwrap();
        binding.finish_read(&attached, receipt, true, 7).unwrap();
        let before = get(&w.app, &json!({"project":"@work","id":id})).unwrap();
        let linked = file_evidence(
            &w.app,
            &file_action("@work", &a, 0, "link", "path", &json!("source.txt")),
        )
        .unwrap();
        assert_eq!(before["observed_reads"], linked["observed_reads"]);
        assert_eq!(before["revision"], linked["revision"]);
        assert_eq!(
            file_evidence(
                &attached,
                &file_action(
                    "@work",
                    &a,
                    1,
                    "unlink",
                    "evidence_id",
                    &linked["linked_evidence"][0]["id"]
                )
            ),
            Err(Invalid)
        );
        let second_path = w.temp.path().join("separate-profile.json");
        fs::copy(w.app.cfg_path(), &second_path).unwrap();
        let other = App::load(w.cfg.clone(), &second_path, &w.app.state).unwrap();
        assert_eq!(
            file_evidence(
                &other,
                &file_action("@work", &a, 0, "link", "path", &json!("source.txt"))
            ),
            Err(NotFound)
        );
        let joined = Fixture::load(&w.temp, w.cfg.clone());
        assert_eq!(
            get(&joined, &json!({"project":"@work","id":id})).unwrap(),
            linked
        );
    }

    #[test]
    fn copied_evidence_metadata_cannot_claim_a_different_profile_or_session() {
        let w = Fixture::new();
        let a = w.create("@work");
        fs::write(w.app.roots["work"].join("proof.txt"), "temporary evidence").unwrap();
        let pin = file_evidence(
            &w.app,
            &file_action("@work", &a, 0, "link", "path", &json!("proof.txt")),
        )
        .unwrap();
        let path = w.temp.path().join("another-profile.json");
        fs::copy(w.app.cfg_path(), &path).unwrap();
        let second = App::load(w.cfg.clone(), &path, &w.app.state).unwrap();
        let b = create(
            &second,
            &json!({
                "project":"@work","title":"same project","agent":"A","goal":"check fixture"
            }),
        )
        .unwrap();
        let source = Scope::resolve(&w.app, "@work").unwrap();
        let source_dir = source.dir(&source.home(&w.app)).join(".file-evidence-v1");
        let target = Scope::resolve(&second, "@work").unwrap();
        let target_dir = target.dir(&target.home(&second)).join(".file-evidence-v1");
        fs::create_dir(&target_dir).unwrap();
        fs::copy(
            row_path(&source_dir, a["id"].as_str().unwrap()),
            row_path(&target_dir, b["id"].as_str().unwrap()),
        )
        .unwrap();
        let row = get(&second, &json!({"project":"@work","id":b["id"]})).unwrap();
        assert_eq!(row["revision"], 1);
        assert!(row["reported_counts"].is_null());
        assert_eq!(row["evidence_unavailable"], true);
        assert_eq!(row["linked_evidence"], json!([]));
        assert_eq!(
            file_evidence(
                &second,
                &file_action(
                    "@work",
                    &b,
                    0,
                    "recheck",
                    "evidence_id",
                    &pin["linked_evidence"][0]["id"]
                )
            ),
            Err(Unavailable)
        );
        let unchanged = get(&w.app, &json!({"project":"@work","id":a["id"]})).unwrap();
        assert_eq!(unchanged, pin);
    }

    fn searchable(
        app: &App,
        project: &str,
        title: &str,
        agent: &str,
        role: Option<&str>,
        goal: &str,
    ) -> V {
        create(
            app,
            &json!({
                "project":project,"title":title,"agent":agent,"role":role,"goal":goal
            }),
        )
        .unwrap()
    }

    fn set_search_sort_time(app: &App, project: &str, session: &V, time: u64) {
        let scope = Scope::resolve(app, project).unwrap();
        let dir = scope.dir(&scope.home(app));
        let id = session["id"].as_str().unwrap();
        let mut row = load_row(&dir, &scope, id).unwrap();
        row.created_ms = time;
        row.updated_ms = time;
        for event in &mut row.events {
            event.at_ms = time;
        }
        row.completed_ms = row.completed_ms.map(|_| time);
        row.archived_ms = row.archived_ms.map(|_| time);
        save_row(&dir, &row, false).unwrap();
    }

    #[test]
    fn search_filters_the_full_project_before_page_and_keeps_same_label_ids() {
        let w = Fixture::new();
        let a = searchable(
            &w.app,
            "@work",
            "Лист 1",
            "Астра 6.3",
            Some("КОМПАС"),
            "проверка",
        );
        let b = searchable(
            &w.app,
            "@work",
            "Лист 2",
            "Астра 6.3",
            Some("КОМПАС"),
            "проверка",
        );
        let finished = searchable(
            &w.app,
            "@work",
            "Лист 3",
            "Астра 6.3",
            Some("КОМПАС"),
            "проверка",
        );
        update(
            &w.app,
            &json!({
                "project":"@work","id":finished["id"],"expected_revision":1,"kind":"complete"
            }),
        )
        .unwrap();
        for row in [&a, &b, &finished] {
            set_search_sort_time(&w.app, "@work", row, 7);
        }

        // All matching rows are older than even the maximum unfiltered page.
        for n in 0..42 {
            searchable(
                &w.app,
                "@work",
                &format!("newer {n}"),
                "other",
                Some("текст"),
                "fixture",
            );
        }
        let no_query = list(&w.app, &json!({"project":"@work","limit":40})).unwrap();
        assert_eq!(no_query["total"], 45);
        assert!(
            no_query["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["agent"] == "other")
        );

        let query = "  АстРа|кОМп  ";
        let first = list(
            &w.app,
            &json!({
                "project":"@work","query":query,"status":"active","limit":1
            }),
        )
        .unwrap();
        let page2 = list(&w.app,&json!({
            "project":"@work","query":query,"status":"active","limit":1,"offset":first["next_offset"]
        })).unwrap();
        let mut ids = [a["id"].as_str().unwrap(), b["id"].as_str().unwrap()];
        ids.sort();
        assert_eq!(first["total"], 2);
        assert_eq!(page2["total"], 2);
        assert_eq!(first["items"][0]["id"], ids[0]);
        assert_eq!(page2["items"][0]["id"], ids[1]);
        assert_eq!(first["next_offset"], 1);
        assert!(page2["next_offset"].is_null());
        assert!(first.get("query").is_none());
        let done = list(
            &w.app,
            &json!({
                "project":"@work","query":"АСТРА 6.3 | компас","status":"complete"
            }),
        )
        .unwrap();
        assert_eq!(done["total"], 1);
        assert_eq!(done["items"][0]["id"], finished["id"]);
        let beyond = list(
            &w.app,
            &json!({"project":"@work","query":"компас","offset":4}),
        )
        .unwrap();
        assert_eq!(beyond["total"], 3);
        assert_eq!(beyond["items"], json!([]));
        assert!(beyond["next_offset"].is_null());

        let sibling = searchable(
            &w.app,
            "@second",
            "Лист 1",
            "Астра 6.3",
            Some("КОМПАС"),
            "проверка",
        );
        let other_board = list(&w.app, &json!({"project":"@second","query":query})).unwrap();
        assert_eq!(other_board["total"], 1);
        assert_eq!(other_board["items"][0]["id"], sibling["id"]);

        let p = w.temp.path().join("similar-profile.json");
        fs::copy(w.app.cfg_path(), &p).unwrap();
        let second_profile = App::load(w.cfg.clone(), &p, &w.app.state).unwrap();
        assert_eq!(
            list(&second_profile, &json!({"project":"@work","query":query})).unwrap()["total"],
            0
        );
    }

    #[test]
    fn search_is_unicode_case_insensitive_literal_and_ignores_non_display_data() {
        let w = Fixture::new();
        let a = searchable(
            &w.app,
            "@work",
            "Ёж [1] | обзор Σ",
            "ΑΣΤΡΑ",
            Some("КОМПАС | лист"),
            "goal-mark-xyz",
        );
        let milestone = update(
            &w.app,
            &json!({
                "project":"@work","id":a["id"],"expected_revision":1,"kind":"milestone",
                "note":"note-mark-xyz"
            }),
        )
        .unwrap();
        fs::write(
            w.app.roots["work"].join("artifact-mark-xyz.txt"),
            "content-mark-xyz",
        )
        .unwrap();
        let with_pin = file_evidence(
            &w.app,
            &json!({
                "project":"@work","id":a["id"],"expected_evidence_revision":0,
                "action":"link","path":"artifact-mark-xyz.txt"
            }),
        )
        .unwrap();
        assert_eq!(with_pin["revision"], milestone["revision"]);
        assert_eq!(with_pin["linked_evidence_count"], 1);

        for query in [
            "ЁЖ [1] | ОБЗ",
            "[1]",
            "ς",
            "αστρα | комп",
            "ΑΣΤΡΑ | КОМПАС | ли",
            "компас",
        ] {
            let result = list(&w.app, &json!({"project":"@work","query":query})).unwrap();
            assert_eq!(result["total"], 1, "{query}");
            assert_eq!(result["items"][0]["id"], a["id"], "{query}");
            assert!(result["items"][0].get("linked_evidence").is_none());
        }
        for query in [
            "еж",
            "[2]",
            ".*",
            "лист.*",
            "goal-mark-xyz",
            "note-mark-xyz",
            "artifact-mark-xyz",
            "content-mark-xyz",
            a["id"].as_str().unwrap(),
        ] {
            let result = list(&w.app, &json!({"project":"@work","query":query})).unwrap();
            assert_eq!(result["total"], 0, "{query}");
        }

        fs::write(w.app.roots["work"].join("artifact-mark-xyz.txt"), "changed").unwrap();
        let found = list(&w.app, &json!({"project":"@work","query":"обзор"})).unwrap();
        assert_eq!(found["items"][0]["evidence_revision"], 1);
        let exact = get(&w.app, &json!({"project":"@work","id":a["id"]})).unwrap();
        assert_eq!(exact, with_pin);
        assert_eq!(
            get(
                &w.app,
                &json!({"project":"@work","id":a["id"],"query":"обзор"})
            ),
            Err(Invalid)
        );
    }

    #[test]
    fn search_rejects_empty_controls_non_string_and_more_than_128_utf8_bytes() {
        let w = Fixture::new();
        let label = "я".repeat(64);
        searchable(&w.app, "@work", &label, "A", None, "fixture");
        assert_eq!(
            list(&w.app, &json!({"project":"@work","query":"Я".repeat(64)})).unwrap()["total"],
            1
        );
        for query in [
            json!(""),
            json!(" \u{2003} "),
            json!("\tя"),
            json!("я\n"),
            json!("я\u{2028}"),
            json!("\u{2029}я"),
            json!("я".repeat(65)),
            json!(format!(" {label}")),
            json!(null),
            json!([]),
            json!(6),
        ] {
            assert_eq!(
                list(&w.app, &json!({"project":"@work","query":query})),
                Err(Invalid),
                "{query}"
            );
        }
    }
}
