//! Owner-linked, version-pinned ordinary files for a work session.
//! Only explicit requests read file bytes; no command or edit is run.
use super::{
    App, Conflict, Invalid, Limit, MAX_REVISION, NotFound, Result, Row, Scope, Status, StoreLock,
    Unavailable, V, atomic, check_id, is_real_dir, json, load_row, make_dir, now, parse, random,
    read, row_path, row_with_observations, valid_id,
};
use crate::project::{ScopedFileVersion, component_ok};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, io, path::Path, time::Duration};

const DIR: &str = ".file-evidence-v1";
const SCHEMA: u8 = 1;
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 512;
const MAX_METADATA_BYTES: u64 = 16 * 1024;
const MAX_LINKS: usize = 8;
const LOCK_WAIT: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Link,
    Recheck,
    Unlink,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    project: String,
    id: String,
    expected_evidence_revision: u64,
    action: Action,
    path: Option<String>,
    evidence_id: Option<String>,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum FileStatus {
    Current,
    Changed,
    Unavailable,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Link {
    id: String,
    path: String,
    bytes: u64,
    // Snapshot proof, never serialized into dashboard or MCP responses.
    digest: String,
    linked_ms: u64,
    checked_ms: u64,
    status: FileStatus,
}
impl Link {
    fn wire(&self) -> V {
        json!({
            "id":self.id, "source":"owner_linked", "path":self.path, "bytes":self.bytes,
            "linked_ms":self.linked_ms,"checked_ms":self.checked_ms,"status":self.status,
        })
    }

    fn valid(&self) -> bool {
        valid_id(&self.id)
            && canonical_relative(&self.path)
            && self.bytes <= MAX_FILE_BYTES
            && self.digest.len() == 64
            && self
                .digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && self.checked_ms >= self.linked_ms
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    schema: u8,
    scope_id: String,
    session: String,
    revision: u64,
    links: Vec<Link>,
}
impl Bundle {
    fn empty(scope: &Scope, id: &str) -> Self {
        Self {
            schema: SCHEMA,
            scope_id: scope.id.clone(),
            session: id.to_owned(),
            revision: 0,
            links: vec![],
        }
    }

    fn valid(&self, scope: &Scope, id: &str) -> bool {
        if self.schema != SCHEMA
            || self.scope_id != scope.id
            || self.session != id
            || !(1..=MAX_REVISION).contains(&self.revision)
            || self.links.len() > MAX_LINKS
            || self.links.len() as u64 > self.revision
        {
            return false;
        }
        let mut ids = BTreeSet::new();
        let mut paths = BTreeSet::new();
        self.links
            .iter()
            .all(|link| link.valid() && ids.insert(&link.id) && paths.insert(&link.path))
    }

    fn find(&self, id: &str) -> Result<&Link> {
        self.links.iter().find(|r| r.id == id).ok_or(NotFound)
    }
}

fn canonical_relative(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_PATH_BYTES
        && path.trim() == path
        && !path.starts_with('@')
        && !path.contains('\\')
        && path.split('/').all(component_ok)
}

fn load(dir: &Path, scope: &Scope, id: &str) -> Result<Option<Bundle>> {
    let dir = dir.join(DIR);
    if !is_real_dir(&dir)? {
        return Ok(None);
    }
    let bytes = match read(&row_path(&dir, id), MAX_METADATA_BYTES) {
        Ok(b) => b,
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        Err(_) => return Err(Unavailable),
    };
    let bundle: Bundle = serde_json::from_slice(&bytes).map_err(|_| Unavailable)?;
    if !bundle.valid(scope, id) {
        return Err(Unavailable);
    }
    Ok(Some(bundle))
}

fn save(dir: &Path, scope: &Scope, bundle: &Bundle, fresh: bool) -> Result<()> {
    if !bundle.valid(scope, &bundle.session) {
        return Err(Unavailable);
    }
    let dir = dir.join(DIR);
    if !is_real_dir(&dir)? {
        make_dir(&dir)?;
    }
    let bytes = serde_json::to_vec(bundle).map_err(|_| Unavailable)?;
    if bytes.len() as u64 > MAX_METADATA_BYTES {
        return Err(Limit);
    }
    atomic(&row_path(&dir, &bundle.session), &bytes, fresh).map_err(|_| Unavailable)
}

pub(super) fn decorate(wire: &mut V, dir: &Path, scope: &Scope, id: &str, full: bool) {
    // Listing/detail only read bounded private metadata: no target is opened
    // or hashed, and the published statuses are observations at checked_ms.
    match load(dir, scope, id) {
        Ok(Some(bundle)) => {
            wire["evidence_revision"] = json!(bundle.revision);
            wire["linked_evidence_count"] = json!(bundle.links.len());
            if full {
                wire["linked_evidence"] =
                    json!(bundle.links.iter().map(Link::wire).collect::<Vec<_>>());
            }
        }
        Ok(None) => (),
        Err(_) => wire["evidence_unavailable"] = json!(true),
    }
}

enum Plan {
    Link {
        version: ScopedFileVersion,
        checked_ms: u64,
    },
    Recheck {
        id: String,
        status: FileStatus,
        checked_ms: u64,
    },
    Unlink {
        id: String,
    },
}

fn eligible(row: &Row, action: Action) -> Result<()> {
    match (row.status, action) {
        (Status::Active, _) | (Status::Complete, Action::Recheck) => Ok(()),
        _ => Err(Conflict),
    }
}

fn check_revision(current: Option<&Bundle>, expected: u64) -> Result<()> {
    if current.map_or(0, |b| b.revision) != expected {
        return Err(Conflict);
    }
    if expected == MAX_REVISION {
        return Err(Limit);
    }
    Ok(())
}

pub(crate) fn file_evidence(app: &App, args: &V) -> Result<V> {
    if !app.owner_evidence_context() {
        return Err(Invalid);
    }
    let req: Request = parse(args)?;
    check_id(&req.id)?;
    if req.expected_evidence_revision > MAX_REVISION {
        return Err(Invalid);
    }
    let selection = match (req.action, req.path.as_deref(), req.evidence_id.as_deref()) {
        (Action::Link, Some(path), None) => {
            let path = path.replace('\\', "/");
            if !canonical_relative(&path) {
                return Err(Invalid);
            }
            path
        }
        (Action::Recheck | Action::Unlink, None, Some(id)) => {
            check_id(id)?;
            id.to_owned()
        }
        _ => return Err(Invalid),
    };
    let scope = Scope::resolve(app, &req.project)?;
    let home = scope.home(app);
    let dir = scope.dir(&home);
    if !scope.home_exists(app)? || !is_real_dir(&dir)? {
        return Err(NotFound);
    }
    let current = load_row(&dir, &scope, &req.id)?;
    eligible(&current, req.action)?;
    let prior = load(&dir, &scope, &req.id)?;
    check_revision(prior.as_ref(), req.expected_evidence_revision)?;

    let version = |path| {
        app.scoped_file_version(
            &scope.alias,
            &scope.label,
            &scope.canonical,
            path,
            MAX_FILE_BYTES,
        )
    };
    let plan = match req.action {
        Action::Link => {
            if prior.as_ref().is_some_and(|b| b.links.len() == MAX_LINKS) {
                return Err(Limit);
            }
            if prior
                .as_ref()
                .is_some_and(|b| b.links.iter().any(|r| r.path == selection))
            {
                return Err(Conflict);
            }
            let version = version(&selection).map_err(|_| Unavailable)?;
            if !canonical_relative(&version.path) {
                return Err(Invalid);
            }
            Plan::Link {
                version,
                checked_ms: now(),
            }
        }
        Action::Recheck => {
            let link = prior.as_ref().ok_or(NotFound)?.find(&selection)?;
            let status = match version(&link.path) {
                Ok(v)
                    if v.path == link.path && v.bytes == link.bytes && v.sha256 == link.digest =>
                {
                    FileStatus::Current
                }
                Ok(v) if v.path == link.path => FileStatus::Changed,
                _ => FileStatus::Unavailable,
            };
            Plan::Recheck {
                id: selection,
                status,
                checked_ms: now(),
            }
        }
        Action::Unlink => {
            prior.as_ref().ok_or(NotFound)?.find(&selection)?;
            Plan::Unlink { id: selection }
        }
    };

    // No target file is hashed while this lock is held. Re-read both records
    // so a simultaneous unlink, relink, or archive cannot overwrite progress.
    let _gate = StoreLock::take_for(&home, LOCK_WAIT)?;
    let row = load_row(&dir, &scope, &req.id)?;
    eligible(&row, req.action)?;
    let loaded = load(&dir, &scope, &req.id)?;
    check_revision(loaded.as_ref(), req.expected_evidence_revision)?;
    let fresh = loaded.is_none();
    let mut bundle = loaded.unwrap_or_else(|| Bundle::empty(&scope, &req.id));
    match plan {
        Plan::Link {
            version,
            checked_ms,
        } => {
            if bundle.links.iter().any(|r| r.path == version.path) {
                return Err(Conflict);
            }
            let id = random().map_err(|_| Unavailable)?[..32].to_owned();
            bundle.links.push(Link {
                id,
                path: version.path,
                bytes: version.bytes,
                digest: version.sha256,
                linked_ms: checked_ms,
                checked_ms,
                status: FileStatus::Current,
            });
        }
        Plan::Recheck {
            id,
            status,
            checked_ms,
        } => {
            let link = bundle
                .links
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or(NotFound)?;
            link.checked_ms = link.checked_ms.max(checked_ms);
            link.status = status;
        }
        Plan::Unlink { id } => {
            let index = bundle
                .links
                .iter()
                .position(|r| r.id == id)
                .ok_or(NotFound)?;
            bundle.links.remove(index);
        }
    }
    bundle.revision += 1;
    save(&dir, &scope, &bundle, fresh)?;
    Ok(row_with_observations(&dir, &scope, &row, true))
}
