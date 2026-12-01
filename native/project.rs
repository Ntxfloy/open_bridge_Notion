//! Workspace boundary, bounded files, journal and persistent project evidence. No Python runtime.
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value as V, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;
pub const MAX: u64 = 64 * 1024 * 1024;
pub fn hash(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect()
}
pub fn random() -> Result<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| anyhow!("OS random source: {e}"))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
pub fn s<'a>(a: &'a V, k: &str, d: &'a str) -> &'a str {
    a.get(k).and_then(V::as_str).unwrap_or(d)
}
pub fn req<'a>(a: &'a V, k: &str) -> Result<&'a str> {
    a.get(k)
        .and_then(V::as_str)
        .ok_or_else(|| anyhow!("missing string: {k}"))
}
pub fn num(a: &V, k: &str, d: u64, hi: u64) -> Result<usize> {
    let n = match a.get(k) {
        None => d,
        Some(v) => v
            .as_u64()
            .ok_or_else(|| anyhow!("{k} must be nonnegative"))?,
    };
    ensure!(n <= hi, "{k} exceeds {hi}");
    Ok(n as usize)
}
pub fn flag(a: &V, k: &str) -> bool {
    a[k].as_bool().unwrap_or(false)
}
pub fn strings(a: &V, k: &str) -> Result<Vec<String>> {
    let vs = a[k]
        .as_array()
        .ok_or_else(|| anyhow!("{k} must be an array"))?;
    ensure!(vs.len() <= 512, "too many items");
    vs.iter()
        .map(|x| {
            x.as_str()
                .map(str::to_owned)
                .ok_or_else(|| anyhow!("{k} must contain strings"))
        })
        .collect()
}
pub fn read(p: &Path, limit: u64) -> Result<Vec<u8>> {
    let m = fs::symlink_metadata(p)?;
    ensure!(
        m.is_file() && !linked(&m) && m.len() <= limit,
        "not a regular file within size limit"
    );
    let mut b = Vec::new();
    File::open(p)?.take(limit + 1).read_to_end(&mut b)?;
    ensure!(b.len() as u64 <= limit, "file grew beyond limit");
    Ok(b)
}
pub fn atomic(p: &Path, b: &[u8], new: bool) -> Result<()> {
    let parent = p.parent().context("missing parent")?;
    let mut t = NamedTempFile::new_in(parent)?;
    t.write_all(b)?;
    t.as_file().sync_all()?;
    if new {
        t.persist_noclobber(p)?;
    } else {
        if let Ok(m) = fs::metadata(p) {
            ensure!(!m.permissions().readonly(), "read-only file");
            t.as_file().set_permissions(m.permissions())?;
        }
        t.persist(p)?;
    }
    Ok(())
}
fn linked(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_type().is_symlink() || m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        m.file_type().is_symlink()
    }
}
fn component_ok(c: &str) -> bool {
    let l = c.to_ascii_lowercase();
    let stem = l.split('.').next().unwrap_or("");
    !c.is_empty()
        && c != ".."
        && !c.ends_with([' ', '.'])
        && !c.chars().any(|x| x.is_control() || "<>:\"|?*".contains(x))
        && !matches!(
            l.as_str(),
            ".git"
                | ".ssh"
                | ".aws"
                | ".gnupg"
                | ".kube"
                | ".env"
                | ".npmrc"
                | ".pypirc"
                | ".netrc"
                | ".git-credentials"
                | "bridge-rust.json"
                | ".bridge-rust-state"
        )
        && !l.starts_with(".env.")
        && !l.ends_with(".pem")
        && !l.ends_with(".key")
        && !l.ends_with(".pfx")
        && !matches!(stem, "con" | "prn" | "aux" | "nul" | "conin$" | "conout$")
        && !(stem.len() == 4
            && (stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.as_bytes()[3].is_ascii_digit())
}
fn pathkey(p: &Path) -> String {
    let v = p.to_string_lossy().replace('\\', "/");
    if cfg!(windows) { v.to_lowercase() } else { v }
}
fn within(p: &Path, root: &Path) -> bool {
    let k = pathkey(p);
    let r = pathkey(root);
    k == r || k.starts_with(&(r.trim_end_matches('/').to_owned() + "/"))
}
pub fn glob(pattern: &str, value: &str) -> bool {
    let mut r = String::from("^");
    for c in pattern.chars() {
        match c {
            '*' => r.push_str(".*"),
            '?' => r.push('.'),
            _ => r.push_str(&regex::escape(&c.to_string())),
        }
    }
    r.push('$');
    regex::RegexBuilder::new(&r)
        .case_insensitive(cfg!(windows))
        .build()
        .is_ok_and(|q| q.is_match(value))
}
#[derive(Clone)]
pub struct Target {
    pub label: String,
    pub path: PathBuf,
    pub root: PathBuf,
    pub alias: String,
}
pub struct App {
    pub cfg: V,
    pub roots: BTreeMap<String, PathBuf>,
    pub default: String,
    pub ro: BTreeSet<String>,
    pub state: PathBuf,
    pub mode: String,
    cfg_path: PathBuf,
}
impl App {
    pub fn load(cfg: V, cfg_path: &Path, state: &Path) -> Result<Self> {
        let mut roots = BTreeMap::new();
        let mut ro = BTreeSet::new();
        let dirs = cfg["workspaces"]
            .as_object()
            .context("configure workspaces")?;
        ensure!(
            !dirs.is_empty() && dirs.len() <= 32,
            "configure 1..32 workspaces"
        );
        for (k, v) in dirs {
            ensure!(
                !k.is_empty()
                    && k.len() <= 80
                    && k.chars()
                        .all(|c| c.is_alphanumeric() || c == '_' || c == '-'),
                "invalid alias"
            );
            let p = fs::canonicalize(v.as_str().context("workspace path")?)
                .with_context(|| format!("workspace @{k} unavailable"))?;
            ensure!(
                p.is_dir() && p.parent().is_some(),
                "choose a project folder, not a whole drive"
            );
            roots.insert(k.clone(), p);
        }
        if let Some(a) = cfg["readonly_workspaces"].as_array() {
            for v in a {
                let k = v.as_str().context("reference alias")?;
                ensure!(roots.contains_key(k), "unknown reference alias");
                ro.insert(k.to_string());
            }
        } else {
            ensure!(
                cfg["readonly_workspaces"].is_null(),
                "invalid reference list"
            );
        }
        let default = s(&cfg, "default_workspace", roots.keys().next().unwrap()).to_owned();
        ensure!(roots.contains_key(&default), "bad default workspace");
        fs::create_dir_all(state)?;
        let state = fs::canonicalize(state)?;
        let cfg_path = fs::canonicalize(cfg_path).unwrap_or_else(|_| cfg_path.to_owned());
        let mode = match s(&cfg, "mode", "safe") {
            "developer" => "developer",
            "agent" => "agent",
            _ => "safe",
        }
        .to_string();
        Ok(Self {
            cfg,
            roots,
            default,
            ro,
            state,
            mode,
            cfg_path,
        })
    }
    pub fn cfg_path(&self) -> &Path {
        &self.cfg_path
    }
    pub fn update_cfg(&mut self, cfg: V) -> Result<()> {
        let next = Self::load(cfg, &self.cfg_path, &self.state)?;
        atomic(&self.cfg_path, &serde_json::to_vec_pretty(&next.cfg)?, false)?;
        *self = next;
        Ok(())
    }
    pub fn allows_write(&self) -> Result<()> {
        ensure!(self.mode != "safe", "safe mode: operation is read-only");
        Ok(())
    }
    pub fn resolve(&self, name: &str, write: bool) -> Result<Target> {
        ensure!(
            name.len() <= 1024 && !name.chars().any(char::is_control),
            "invalid workspace path"
        );
        let name = name.replace('\\', "/");
        let (alias, rest) = if let Some(t) = name.strip_prefix('@') {
            t.split_once('/').unwrap_or((t, ""))
        } else {
            (self.default.as_str(), name.as_str())
        };
        let root = self.roots.get(alias).context("unknown workspace")?;
        ensure!(!rest.starts_with('/'), "use @alias/relative/path");
        let mut p = root.clone();
        let mut parts = Vec::new();
        for c in rest.split('/').filter(|c| !c.is_empty() && *c != ".") {
            ensure!(component_ok(c), "protected or invalid path component");
            if let Some(a) = self.cfg["extra_deny_globs"].as_array() {
                ensure!(!a.iter().filter_map(V::as_str).any(|pat|glob(pat,c)||glob(pat,&format!("{}/{}",parts.join("/"),c))),"protected path");
            }
            p.push(c);
            parts.push(c);
            match fs::symlink_metadata(&p) {
                Ok(m) => ensure!(!linked(&m), "links and reparse points are not followed"),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        ensure!(
            !within(&p, &self.state) && pathkey(&p) != pathkey(&self.cfg_path),
            "private bridge path"
        );
        if write {
            self.allows_write()?;
            ensure!(!parts.is_empty(), "cannot modify workspace root");
            ensure!(
                !self
                    .ro
                    .iter()
                    .any(|a| within(&p, &self.roots[a]) || within(&self.roots[a], &p)),
                "read-only reference workspace"
            );
            ensure!(
                !within(&self.state, &p) && !within(&self.cfg_path, &p),
                "protected bridge state"
            );
        }
        Ok(Target {
            label: if parts.is_empty() {
                format!("@{alias}")
            } else {
                format!("@{alias}/{}", parts.join("/"))
            },
            path: p,
            root: root.clone(),
            alias: alias.to_string(),
        })
    }
    pub fn walk(
        &self,
        base: &Target,
        depth: usize,
        hidden: bool,
    ) -> Result<(Vec<(Target, bool)>, bool)> {
        ensure!(base.path.is_dir(), "not a directory");
        let mut out = Vec::new();
        let mut stack = vec![(base.clone(), 0usize)];
        let mut partial = false;
        while let Some((d, l)) = stack.pop() {
            if l >= depth {
                continue;
            }
            let mut entries = Vec::new();
            for e in fs::read_dir(&d.path)?.take(10001) {
                if entries.len() == 10000 {
                    partial = true;
                    break;
                }
                entries.push(e?);
            }
            entries.sort_by_key(|e| e.file_name());
            let mut sub = Vec::new();
            for e in entries {
                let n = e.file_name().to_string_lossy().into_owned();
                if (!hidden && n.starts_with('.'))
                    || matches!(
                        n.as_str(),
                        "node_modules" | "target" | "venv" | "__pycache__"
                    )
                {
                    continue;
                }
                let Ok(t) = self.resolve(&format!("{}/{}", d.label, n), false) else {
                    continue;
                };
                let dir = t.path.is_dir();
                if dir {
                    sub.push((t.clone(), l + 1));
                }
                out.push((t, dir));
                if out.len() >= 10000 {
                    return Ok((out, true));
                }
            }
            stack.extend(sub.into_iter().rev());
        }
        Ok((out, partial))
    }
    fn lock(&self) -> Result<File> {
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.state.join("state.lock"))?;
        f.try_lock().map_err(|_| anyhow!("state busy; retry"))?;
        Ok(f)
    }
    fn journal(&self) -> Result<PathBuf> {
        let p = self.state.join("history");
        fs::create_dir_all(&p)?;
        Ok(p)
    }
    fn records(&self) -> Result<Vec<(u64, PathBuf)>> {
        let mut v = vec![];
        for e in fs::read_dir(self.journal()?)? {
            let p = e?.path();
            if p.extension().and_then(|x| x.to_str()) == Some("json")
                && let Some(id) = p
                    .file_stem()
                    .and_then(|x| x.to_str())
                    .and_then(|x| x.parse().ok())
            {
                v.push((id, p))
            }
        }
        v.sort_by_key(|x| std::cmp::Reverse(x.0));
        Ok(v)
    }
    pub fn version(&self, t: &Target) -> Result<Option<String>> {
        match fs::symlink_metadata(&t.path) {
            Ok(m) if m.is_dir() => Ok(Some(":dir".into())),
            Ok(_) => Ok(Some(hash(&read(&t.path, MAX)?))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    fn save_blob(&self, b: &[u8]) -> Result<String> {
        let p = self.state.join("blobs");
        fs::create_dir_all(&p)?;
        let id = hash(b);
        let out = p.join(&id);
        if !out.exists() {
            atomic(&out, b, true)?
        } else {
            ensure!(hash(&read(&out, MAX)?) == id, "invalid backup blob")
        }
        Ok(id)
    }
    fn expected(&self, base: &Target, a: &V) -> Result<Option<String>> {
        let v = self.version(base)?;
        let exp = s(a, "expected_version", "");
        ensure!(
            exp.is_empty() || v.as_deref() == Some(exp),
            "version changed; reread first"
        );
        Ok(v)
    }
    fn put_node(&self, t: &Target, from: &Option<String>, to: &Option<String>) -> Result<()> {
        let fresh = self.resolve(&t.label, true)?;
        ensure!(
            fresh.path == t.path && self.version(&fresh)? == *from,
            "changed before writing {}",
            t.label
        );
        match (from.as_deref(), to.as_deref()) {
            (Some(":dir"), None) => fs::remove_dir(&t.path)?,
            (_, None) => fs::remove_file(&t.path)?,
            (None, Some(":dir")) => fs::create_dir(&t.path)?,
            (_, Some(":dir")) | (Some(":dir"), _) => {
                bail!("file/directory replacement not supported")
            }
            (_, Some(id)) => {
                ensure!(
                    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
                    "invalid journal hash"
                );
                let b = read(&self.state.join("blobs").join(id), MAX)?;
                ensure!(hash(&b) == id, "backup digest mismatch");
                atomic(&t.path, &b, from.is_none())?;
            }
        }
        Ok(())
    }
    pub fn transact(
        &self,
        tool: &str,
        items: Vec<Change>,
        dry: bool,
        expect: &str,
        salt: &str,
    ) -> Result<V> {
        self.allows_write()?;
        ensure!(items.len() <= 2000, "oversized change");
        let _lock = self.lock()?;
        let mut labels = BTreeSet::new();
        let mut changes = vec![];
        let mut bytes = 0u64;
        let mut pics = vec![];
        for ch in &items {
            let r = self.resolve(&ch.name, true)?;
            ensure!(
                labels.insert(pathkey(&r.path)),
                "duplicate path in transaction"
            );
            let before = self.version(&r)?;
            ensure!(before == ch.before, "stale input {}", ch.name);
            let after = match &ch.after {
                Node::Missing => None,
                Node::Dir => Some(":dir".to_string()),
                Node::File(b) => {
                    bytes += b.len() as u64;
                    ensure!(b.len() as u64 <= MAX, "output too large");
                    Some(hash(b))
                }
            };
            if before == after {
                continue;
            }
            if before.is_some() && before.as_deref() != Some(":dir") {
                let n = fs::metadata(&r.path)?.len();
                bytes += n;
                let lim = self.cfg["backups"]["max_file_mb"]
                    .as_u64()
                    .unwrap_or(50)
                    .min(64)
                    * 1024
                    * 1024;
                ensure!(
                    self.cfg["backups"]["enabled"] != false && n <= lim,
                    "cannot guarantee undo for {}",
                    r.label
                );
            }
            ensure!(bytes <= 128 * 1024 * 1024, "batch exceeds snapshot budget");
            if dry
                && let Node::File(b) = &ch.after
                && b.len() < 128 * 1024
                && r.path.is_file()
            {
                let old = read(&r.path, MAX)?;
                if let (Ok(o), Ok(n)) = (Text::decode(&old), Text::decode(b)) {
                    pics.push(
                        diffy::create_patch(&o.body, &n.body)
                            .to_string()
                            .chars()
                            .take(3500)
                            .collect::<String>(),
                    );
                }
            }
            changes.push((r, before, after, &ch.after));
        }
        let mut extra = vec![];
        let mut seen = labels;
        for (r, _, after, _) in &changes {
            if after.is_none() {
                continue;
            }
            let mut dirs = vec![];
            let mut p = r.path.parent();
            while let Some(d) = p {
                if d.exists() {
                    ensure!(d.is_dir(), "parent is a file");
                    break;
                }
                dirs.push(d.to_owned());
                p = d.parent();
            }
            for d in dirs.into_iter().rev() {
                if seen.insert(pathkey(&d)) {
                    let rel = d
                        .strip_prefix(&r.root)?
                        .to_string_lossy()
                        .replace('\\', "/");
                    let t = self.resolve(&format!("@{}/{rel}", r.alias), true)?;
                    extra.push(Entry::new(&t, None, Some(":dir".into())));
                }
            }
        }
        let mut rec = extra;
        for (r, b, a, _) in &changes {
            rec.push(Entry::new(r, b.clone(), a.clone()))
        }
        let v = hash(&serde_json::to_vec(&(salt, &rec))?);
        ensure!(
            expect.is_empty() || expect == v,
            "stale preview; nothing written"
        );
        if dry {
            return Ok(json!({"dry_run":true,"preview_version":v,"changes":rec,"diff":pics}));
        }
        if rec.is_empty() {
            return Ok(json!({"changed":false}));
        }
        // Preflight the configured journal budget before storing blobs or touching a project path.
        // Content-addressed snapshots already present in the private store count once.
        let quota = self.cfg["backups"]["max_total_mb"]
            .as_u64()
            .unwrap_or(1024)
            .min(64 * 1024)
            * 1024
            * 1024;
        let mut occupied = 0u64;
        let blobs = self.state.join("blobs");
        for dir in [&blobs, &self.state.join("history")] {
            if dir.is_dir() {
                for entry in fs::read_dir(dir)? {
                    occupied = occupied.saturating_add(entry?.metadata()?.len());
                }
            }
        }
        let mut needed = (serde_json::to_vec(&rec)?.len() as u64).saturating_add(1024);
        let mut counted = BTreeSet::new();
        for (r, prior, next, node) in &changes {
            if let Some(h) = prior
                && h != ":dir"
                && counted.insert(h.clone())
                && !blobs.join(h).exists()
            {
                needed = needed.saturating_add(fs::metadata(&r.path)?.len());
            }
            if let (Some(h), Node::File(data)) = (next, node)
                && counted.insert(h.clone())
                && !blobs.join(h).exists()
            {
                needed = needed.saturating_add(data.len() as u64);
            }
        }
        ensure!(
            occupied.saturating_add(needed) <= quota,
            "journal size limit reached; project unchanged. Archive the state or increase backups.max_total_mb locally"
        );
        for (r, b, _, after) in &changes {
            if let Some(id) = b
                && id != ":dir"
            {
                ensure!(
                    self.save_blob(&read(&r.path, MAX)?)? == *id,
                    "source changed"
                )
            }
            if let Node::File(data) = after {
                self.save_blob(data)?;
            }
        }
        self.commit_entries(tool, rec)
    }
    fn commit_entries(&self, tool: &str, entries: Vec<Entry>) -> Result<V> {
        let id = now().max(self.records()?.first().map_or(0, |x| x.0 + 1));
        let path = self.journal()?.join(format!("{id}.json"));
        let mut j = Journal {
            id,
            tool: tool.into(),
            status: "prepared".into(),
            entries,
        };
        for e in &j.entries {
            let t = self.resolve(&e.path, true)?;
            ensure!(
                hash(pathkey(&t.root).as_bytes()) == e.root && self.version(&t)? == e.before,
                "cannot commit; {} changed",
                e.path
            );
        }
        atomic(&path, &serde_json::to_vec(&j)?, true)?;
        let mut done = 0;
        let apply = (|| -> Result<()> {
            for e in &j.entries {
                let r = self.resolve(&e.path, true)?;
                self.put_node(&r, &e.before, &e.after)?;
                done += 1;
            }
            j.status = "committed".into();
            atomic(&path, &serde_json::to_vec(&j)?, false)
        })();
        if let Err(err) = apply {
            let mut missed = vec![];
            for e in j.entries[..done].iter().rev() {
                if self
                    .resolve(&e.path, true)
                    .and_then(|r| self.put_node(&r, &e.after, &e.before))
                    .is_err()
                {
                    missed.push(&e.path)
                }
            }
            j.status = if missed.is_empty() {
                "rolled_back"
            } else {
                "recovery_required"
            }
            .into();
            let _ = atomic(&path, &serde_json::to_vec(&j)?, false);
            bail!("write failed: {err}; {} (journal {id})", j.status)
        }
        Ok(json!({"change_id":id,"files":j.entries.len(),"status":j.status}))
    }
    fn undo(&self, a: &V) -> Result<V> {
        self.allows_write()?;
        let _lock = self.lock()?;
        let wanted = a["change_id"].as_u64().unwrap_or(0);
        let mut done = BTreeSet::new();
        for (id, p) in self.records()? {
            let j: Journal = serde_json::from_slice(&read(&p, 8 * 1024 * 1024)?)?;
            if j.status != "committed" {
                continue;
            }
            if let Some(x) = j.tool.strip_prefix("undo:") {
                if let Ok(n) = x.parse::<u64>() {
                    done.insert(n);
                }
                if wanted != id {
                    continue;
                }
            }
            if (wanted != 0 && wanted != id) || done.contains(&id) {
                continue;
            }
            let mut rev = j.entries;
            rev.reverse();
            for x in &mut rev {
                std::mem::swap(&mut x.before, &mut x.after)
            }
            return self.commit_entries(&format!("undo:{id}"), rev);
        }
        bail!("no matching undoable change")
    }
}
#[derive(Serialize, Deserialize)]
struct Entry {
    path: String,
    root: String,
    before: Option<String>,
    after: Option<String>,
}
impl Entry {
    fn new(t: &Target, before: Option<String>, after: Option<String>) -> Self {
        Self {
            path: t.label.clone(),
            root: hash(pathkey(&t.root).as_bytes()),
            before,
            after,
        }
    }
}
#[derive(Serialize, Deserialize)]
struct Journal {
    id: u64,
    tool: String,
    status: String,
    entries: Vec<Entry>,
}
pub enum Node {
    Missing,
    Dir,
    File(Vec<u8>),
}
pub struct Change {
    pub name: String,
    pub before: Option<String>,
    pub after: Node,
}
#[derive(Clone)]
pub struct Text {
    pub body: String,
    enc: &'static str,
    bom: bool,
}
impl Text {
    pub fn decode(b: &[u8]) -> Result<Self> {
        let (body, enc, bom) = if b.starts_with(&[255, 254]) || b.starts_with(&[254, 255]) {
            ensure!(b.len().is_multiple_of(2), "incomplete UTF-16");
            let le = b[0] == 255;
            let v = b[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|x| {
                    if le {
                        u16::from_le_bytes([x[0], x[1]])
                    } else {
                        u16::from_be_bytes([x[0], x[1]])
                    }
                })
                .collect::<Vec<_>>();
            (
                String::from_utf16(&v)?,
                if le { "utf-16-le" } else { "utf-16-be" },
                true,
            )
        } else {
            ensure!(!b.contains(&0), "binary file");
            let bom = b.starts_with(&[239, 187, 191]);
            let raw = if bom { &b[3..] } else { b };
            if let Ok(text) = std::str::from_utf8(raw) {
                (text.to_string(), "utf-8", bom)
            } else {
                ensure!(!bom, "invalid UTF-8 BOM file");
                let (s, _, bad) = encoding_rs::WINDOWS_1251.decode(raw);
                ensure!(!bad, "unsupported text encoding");
                (s.into_owned(), "cp1251", false)
            }
        };
        Ok(Self { body, enc, bom })
    }
    pub fn encode(&self, body: &str, force: &str) -> Result<Vec<u8>> {
        let enc = if force.is_empty() { self.enc } else { force };
        let mut out = Vec::new();
        match enc.to_ascii_lowercase().as_str() {
            "utf-8" | "utf8" | "utf-8-sig" => {
                if enc == "utf-8-sig" || (force.is_empty() && self.bom) {
                    out.extend_from_slice(&[239, 187, 191])
                }
                out.extend_from_slice(body.as_bytes())
            }
            "cp1251" | "windows-1251" => {
                let (b, _, bad) = encoding_rs::WINDOWS_1251.encode(body);
                ensure!(!bad, "text is not representable in cp1251");
                out.extend(b.iter());
            }
            "utf-16" | "utf-16-le" | "utf-16-be" => {
                let le = enc != "utf-16-be";
                out.extend(if le { [255, 254] } else { [254, 255] });
                for w in body.encode_utf16() {
                    out.extend(if le { w.to_le_bytes() } else { w.to_be_bytes() })
                }
            }
            _ => bail!("unsupported encoding: {enc}"),
        }
        Ok(out)
    }
    fn eol(&self) -> &str {
        let crlf = self.body.matches("\r\n").count();
        if crlf > 0 && crlf * 2 >= self.body.matches('\n').count() {
            "\r\n"
        } else {
            "\n"
        }
    }
}
fn norm(x: &str) -> String {
    x.replace("\r\n", "\n").replace('\r', "\n")
}
fn norm_map(src: &str) -> (String, Vec<usize>) {
    let mut s = String::new();
    let mut map = vec![0];
    let mut it = src.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if c == '\r' {
            let end = if it.peek().is_some_and(|(_, v)| *v == '\n') {
                it.next().unwrap().0 + 1
            } else {
                i + 1
            };
            s.push('\n');
            map.push(end);
        } else {
            s.push(c);
            for j in 1..=c.len_utf8() {
                map.push(i + j)
            }
        }
    }
    (s, map)
}
fn replace_exact(doc: &Text, src: &str, old: &str, new: &str, count: usize) -> Result<String> {
    ensure!(
        !old.is_empty() && count > 0,
        "old_text and positive count required"
    );
    let (n, m) = norm_map(src);
    let key = norm(old);
    let occ = n.match_indices(&key).map(|x| x.0).collect::<Vec<_>>();
    ensure!(
        occ.len() == count,
        "expected {count} matches, found {}",
        occ.len()
    );
    let mut out = src.to_owned();
    for i in occ.into_iter().rev() {
        let original = &src[m[i]..m[i + key.len()]];
        let eol = if original.contains("\r\n") {
            "\r\n"
        } else if original.contains('\n') {
            "\n"
        } else {
            doc.eol()
        };
        out.replace_range(m[i]..m[i + key.len()], &norm(new).replace('\n', eol));
    }
    Ok(out)
}

fn preserve_eols(original: &str, new: &str) -> String {
    let a = original.split_inclusive('\n').collect::<Vec<_>>();
    let n = norm(original);
    if n == new {
        return original.into();
    }
    let mut eols = vec![];
    for l in &a {
        eols.push(if l.ends_with("\r\n") {
            "\r\n"
        } else if l.ends_with('\n') {
            "\n"
        } else {
            ""
        });
    }
    let default = if original.contains("\r\n")
        && original.matches("\r\n").count() * 2 >= original.matches('\n').count()
    {
        "\r\n"
    } else {
        "\n"
    };
    let diff = similar::TextDiff::from_lines(n.as_str(), new);
    let mut body = String::new();
    for change in diff.iter_all_changes() {
        if change.tag() == similar::ChangeTag::Delete {
            continue;
        }
        let l = change.value();
        if let Some(text) = l.strip_suffix('\n') {
            body.push_str(text);
            let e = change
                .old_index()
                .and_then(|i| eols.get(i))
                .copied()
                .filter(|x| !x.is_empty())
                .unwrap_or(default);
            body.push_str(e);
        } else {
            body.push_str(l);
        }
    }
    body
}
fn codepath(x: &str) -> Result<String> {
    let name = x.split('\t').next().unwrap_or("").trim();
    ensure!(
        !name.is_empty() && !name.starts_with('"'),
        "quoted/empty git path not supported"
    );
    Ok(name.to_owned())
}
impl App {
    fn as_file(&self, path: &str, old: bool) -> Result<(Target, Option<String>, Text)> {
        let r = self.resolve(path, true)?;
        let v = self.version(&r)?;
        if old {
            ensure!(v.is_some(), "existing file required")
        }
        ensure!(v.as_deref() != Some(":dir"), "expected a file");
        let b = if v.is_some() {
            read(&r.path, MAX)?
        } else {
            vec![]
        };
        Ok((r, v, Text::decode(&b)?))
    }
    fn patch(&self, a: &V) -> Result<V> {
        let patch = req(a, "patch")?;
        ensure!(
            !patch.is_empty() && patch.len() <= 2 * 1024 * 1024,
            "invalid patch size"
        );
        let normalized = norm(patch);
        let lines = normalized.split('\n').collect::<Vec<_>>();
        let mut changes = Vec::new();
        if lines.first().is_some_and(|x| x.trim() == "*** Begin Patch") {
            let mut i = 1;
            let mut closed = false;
            while i < lines.len() {
                let hdr = lines[i];
                i += 1;
                if hdr == "*** End Patch" {
                    closed = true;
                    break;
                }
                let (kind, name) = if let Some(p) = hdr.strip_prefix("*** Update File: ") {
                    ("update", p)
                } else if let Some(p) = hdr.strip_prefix("*** Add File: ") {
                    ("add", p)
                } else if let Some(p) = hdr.strip_prefix("*** Delete File: ") {
                    ("del", p)
                } else {
                    bail!("unexpected patch section")
                };
                let r = self.resolve(name.trim(), true)?;
                let v = self.version(&r)?;
                if kind == "del" {
                    ensure!(v.is_some() && v.as_deref() != Some(":dir"), "missing file");
                    changes.push(Change {
                        name: r.label,
                        before: v,
                        after: Node::Missing,
                    });
                    continue;
                }
                let mut dst = None;
                if kind == "update"
                    && i < lines.len()
                    && let Some(p) = lines[i].strip_prefix("*** Move to: ")
                {
                    dst = Some(self.resolve(p.trim(), true)?);
                    i += 1;
                }
                let start = i;
                while i < lines.len() && !lines[i].starts_with("*** ") {
                    i += 1
                }
                let section = &lines[start..i];
                if kind == "add" {
                    ensure!(v.is_none(), "add target exists");
                    let mut b = String::new();
                    for l in section {
                        b.push_str(l.strip_prefix('+').context("addition must start with +")?);
                        b.push('\n');
                    }
                    changes.push(Change {
                        name: r.label,
                        before: None,
                        after: Node::File(b.into_bytes()),
                    });
                    continue;
                }
                let raw = read(&r.path, MAX)?;
                let doc = Text::decode(&raw)?;
                let mut body = doc.body.clone();
                let mut k = 0;
                while k < section.len() {
                    ensure!(section[k].starts_with("@@"), "missing @@ hunk");
                    let anchor = section[k][2..].trim();
                    k += 1;
                    let mut old = vec![];
                    let mut new = vec![];
                    while k < section.len() && !section[k].starts_with("@@") {
                        let l = section[k];
                        k += 1;
                        match l.as_bytes().first() {
                            Some(b' ') => {
                                old.push(&l[1..]);
                                new.push(&l[1..]);
                            }
                            Some(b'-') => old.push(&l[1..]),
                            Some(b'+') => new.push(&l[1..]),
                            _ => bail!("invalid hunk line"),
                        }
                    }
                    ensure!(!old.is_empty(), "context is required for an insertion");
                    let old = old.join("\n");
                    let new = new.join("\n");
                    let (bn, mp) = norm_map(&body);
                    let off = if anchor.is_empty() {
                        0
                    } else {
                        bn.find(anchor).context("missing hunk anchor")?
                    };
                    let positions = bn
                        .match_indices(&old)
                        .map(|(i, _)| i)
                        .filter(|i| {
                            *i >= off
                                && (*i == 0 || bn.as_bytes()[*i - 1] == b'\n')
                                && (*i + old.len() == bn.len()
                                    || bn.as_bytes()[*i + old.len()] == b'\n')
                        })
                        .collect::<Vec<_>>();
                    ensure!(
                        positions.len() == 1,
                        "hunk must match one set of complete lines"
                    );
                    let at = positions[0];
                    let mut end = at + old.len();
                    if new.is_empty() && end < bn.len() {
                        end += 1
                    }
                    body.replace_range(
                        mp[at]..mp[end],
                        &preserve_eols(&body[mp[at]..mp[end]], &new),
                    );
                }
                let b = doc.encode(&body, "")?;
                if let Some(dst) = dst {
                    ensure!(self.version(&dst)?.is_none(), "rename target exists");
                    changes.push(Change {
                        name: dst.label,
                        before: None,
                        after: Node::File(b),
                    });
                    changes.push(Change {
                        name: r.label,
                        before: v,
                        after: Node::Missing,
                    });
                } else {
                    changes.push(Change {
                        name: r.label,
                        before: v,
                        after: Node::File(b),
                    });
                }
            }
            ensure!(
                closed && lines[i..].iter().all(|l| l.trim().is_empty()),
                "missing End Patch or trailing data"
            );
        } else {
            let mut i = 0;
            while i < lines.len() {
                if !lines[i].starts_with("--- ") {
                    ensure!(
                        lines[i].is_empty()
                            || lines[i].starts_with("diff --git ")
                            || lines[i].starts_with("index ")
                            || lines[i].starts_with("new file mode ")
                            || lines[i].starts_with("deleted file mode "),
                        "unexpected unified diff header"
                    );
                    i += 1;
                    continue;
                }
                let start = i;
                let from = codepath(&lines[i][4..])?;
                i += 1;
                let to = codepath(
                    lines
                        .get(i)
                        .and_then(|x| x.strip_prefix("+++ "))
                        .context("expected +++")?,
                )?;
                i += 1;
                let mut rest_old = 0isize;
                let mut rest_new = 0isize;
                while i < lines.len() {
                    let l = lines[i];
                    if rest_old == 0
                        && rest_new == 0
                        && (l.starts_with("diff --git ") || l.starts_with("--- "))
                    {
                        break;
                    }
                    if let Some(head) = l.strip_prefix("@@ ") {
                        let ranges = head
                            .split(" @@")
                            .next()
                            .unwrap_or("")
                            .split_whitespace()
                            .collect::<Vec<_>>();
                        ensure!(ranges.len() == 2, "invalid hunk range");
                        let count = |q: &str| -> Result<isize> {
                            Ok(q.get(1..)
                                .context("bad range")?
                                .split_once(',')
                                .map_or("1", |x| x.1)
                                .parse()?)
                        };
                        rest_old = count(ranges[0])?;
                        rest_new = count(ranges[1])?;
                    } else if rest_old > 0 || rest_new > 0 {
                        match l.as_bytes().first() {
                            Some(b' ') => {
                                rest_old -= 1;
                                rest_new -= 1
                            }
                            Some(b'+') => rest_new -= 1,
                            Some(b'-') => rest_old -= 1,
                            Some(b'\\') => {}
                            _ => bail!("bad hunk length"),
                        };
                        ensure!(rest_old >= 0 && rest_new >= 0, "hunk count mismatch")
                    }
                    i += 1;
                }
                ensure!(rest_old == 0 && rest_new == 0, "truncated hunk");
                let src = from.strip_prefix("a/").unwrap_or(&from);
                let dst = to.strip_prefix("b/").unwrap_or(&to);
                let add = src == "/dev/null";
                let del = dst == "/dev/null";
                ensure!(!(add && del), "missing paths");
                let path = if add { dst } else { src };
                let (r, v, doc) = self.as_file(path, !add)?;
                ensure!(!add || v.is_none(), "add target exists");
                let mut text = lines[start..i].join("\n");
                if !text.ends_with('\n') {
                    text.push('\n')
                }
                let parsed =
                    diffy::Patch::from_str(&text).map_err(|e| anyhow!("invalid diff: {e}"))?;
                let new = diffy::apply(&norm(&doc.body), &parsed)
                    .map_err(|e| anyhow!("patch mismatch: {e}"))?;
                if del {
                    ensure!(new.is_empty(), "delete hunk leaves content");
                    changes.push(Change {
                        name: r.label,
                        before: v,
                        after: Node::Missing,
                    });
                } else {
                    let data = doc.encode(&preserve_eols(&doc.body, &new), "")?;
                    if src != dst && !add {
                        let t = self.resolve(dst, true)?;
                        ensure!(self.version(&t)?.is_none(), "rename target exists");
                        changes.push(Change {
                            name: t.label,
                            before: None,
                            after: Node::File(data),
                        });
                        changes.push(Change {
                            name: r.label,
                            before: v,
                            after: Node::Missing,
                        });
                    } else {
                        changes.push(Change {
                            name: r.label,
                            before: v,
                            after: Node::File(data),
                        });
                    }
                }
            }
        }
        ensure!(!changes.is_empty(), "no files in patch");
        self.transact(
            "apply_patch",
            changes,
            flag(a, "dry_run"),
            s(a, "expected_preview", ""),
            patch,
        )
    }
    fn subtree(&self, t: &Target) -> Result<Vec<(Target, bool)>> {
        let mut stack = vec![t.clone()];
        let mut out = vec![];
        while let Some(item) = stack.pop() {
            let m = fs::symlink_metadata(&item.path)?;
            ensure!(!linked(&m), "link in tree");
            let dir = m.is_dir();
            if dir {
                let mut sub = vec![];
                for e in fs::read_dir(&item.path)? {
                    ensure!(out.len() + sub.len() < 1800, "tree too large");
                    let name = e?
                        .file_name()
                        .into_string()
                        .map_err(|_| anyhow!("non-unicode filename"))?;
                    sub.push(self.resolve(&format!("{}/{}", item.label, name), false)?);
                }
                sub.sort_by(|a, b| b.label.cmp(&a.label));
                stack.extend(sub);
            }
            out.push((item, dir));
            ensure!(out.len() < 1800, "tree too large");
        }
        Ok(out)
    }
    pub fn files(&self, tool: &str, a: &V) -> Result<V> {
        match tool {
            "get_file_info" => {
                let t = self.resolve(req(a, "path")?, false)?;
                let m = fs::metadata(&t.path)?;
                let mut o = json!({"path":t.label,"kind":if m.is_dir(){"directory"}else{"file"},"size":m.len(),"modified_ms":m.modified().ok().and_then(|x|x.duration_since(UNIX_EPOCH).ok()).map(|x|x.as_millis() as u64),"read_only":m.permissions().readonly()||self.resolve(req(a,"path")?,true).is_err()});
                if m.is_file() && m.len() <= MAX {
                    let b = read(&t.path, MAX)?;
                    o["version"] = json!(hash(&b));
                    if let Ok(d) = Text::decode(&b) {
                        o["encoding"] = json!(d.enc);
                        o["line_count"] = json!(d.body.lines().count());
                        o["newline"] = json!(if d.body.matches("\r\n").count() > 0
                            && d.body.matches("\r\n").count() != d.body.matches('\n').count()
                        {
                            "mixed"
                        } else if d.body.contains("\r\n") {
                            "CRLF"
                        } else {
                            "LF"
                        });
                    }
                }
                Ok(o)
            }
            "read_file" => {
                let t = self.resolve(req(a, "path")?, false)?;
                let b = read(&t.path, 8 * 1024 * 1024)?;
                let d = Text::decode(&b)?;
                let offset = num(a, "offset", 1, 10_000_000)?.max(1);
                let limit = num(a, "max_lines", 1000, 5000)?.max(1);
                let mut lines = Vec::new();
                let mut bytes = 0;
                for (i, l) in d.body.lines().enumerate().skip(offset - 1).take(limit) {
                    bytes += l.len();
                    if bytes > 900_000 {
                        ensure!(
                            !lines.is_empty(),
                            "line exceeds the safe response budget; use read_document with offset_chars/max_chars for a bounded excerpt"
                        );
                        break;
                    }
                    lines.push(if flag(a, "line_numbers") {
                        format!("{}: {l}", i + 1)
                    } else {
                        l.to_owned()
                    })
                }
                Ok(
                    json!({"path":t.label,"version":hash(&b),"encoding":d.enc,"offset":offset,"next_offset":if lines.len()+offset-1<d.body.lines().count(){Some(offset+lines.len())}else{None},"text":lines.join("\n")}),
                )
            }
            "read_multiple_files" => {
                let paths = strings(a, "paths")?;
                ensure!(paths.len() <= 16, "max 16 files");
                let mut out = vec![];
                let mut n = 0;
                for p in paths {
                    let r = self.files(
                        "read_file",
                        &json!({"path":p,"max_lines":num(a,"max_lines_each",200,1000)?}),
                    )?;
                    n += r["text"].as_str().map_or(0, str::len);
                    ensure!(n <= 1_500_000, "response too large");
                    out.push(r);
                }
                Ok(json!(out))
            }
            "list_directory" | "find_files" | "search_code" => {
                let r = self.resolve(s(a, "path", "."), false)?;
                let depth = if tool == "list_directory" {
                    num(a, "depth", 1, 8)?
                } else {
                    48
                };
                let (entries, mut partial) = self.walk(
                    &r,
                    depth,
                    flag(a, "include_ignored") || flag(a, "show_hidden"),
                )?;
                let lim = num(
                    a,
                    if tool == "list_directory" {
                        "max_entries"
                    } else {
                        "max_results"
                    },
                    100,
                    1000,
                )?;
                let mut rows = Vec::new();
                let mut budget = 16 * 1024 * 1024u64;
                let q = s(a, "query", "");
                ensure!(q.len() <= 1024, "query too long");
                let pattern = s(a, "pattern", "");
                let gl = s(a, "glob", "");
                ensure!(pattern.len() <= 255 && gl.len() <= 255, "glob too long");
                let needle = if a["regex"].as_bool().unwrap_or(true) {
                    q.to_owned()
                } else {
                    regex::escape(q)
                };
                let re = regex::RegexBuilder::new(&needle)
                    .case_insensitive(
                        s(a, "case", "smart") == "insensitive"
                            || (s(a, "case", "smart") == "smart"
                                && !q.chars().any(char::is_uppercase)),
                    )
                    .size_limit(2 * 1024 * 1024)
                    .build()?;
                let mut candidates = entries;
                if tool == "find_files" && s(a, "sort", "path") == "modified" {
                    candidates.sort_by_key(|(t, _)| {
                        std::cmp::Reverse(fs::metadata(&t.path).and_then(|m| m.modified()).ok())
                    });
                }
                for (t, dir) in candidates {
                    if rows.len() >= lim {
                        partial = true;
                        break;
                    }
                    let leaf = t.path.file_name().unwrap_or_default().to_string_lossy();
                    if tool == "list_directory" {
                        rows.push(json!({"path":t.label,"directory":dir}));
                        continue;
                    }
                    if dir {
                        continue;
                    }
                    if tool == "find_files" {
                        if pattern.is_empty()
                            || glob(pattern, &leaf)
                            || glob(pattern, &t.label)
                            || (!pattern.contains(['*', '?'])
                                && leaf.to_lowercase().contains(&pattern.to_lowercase()))
                        {
                            rows.push(json!(t.label));
                        }
                        continue;
                    }
                    if !gl.is_empty() {
                        let (neg, g) = if let Some(z) = gl.strip_prefix('!') {
                            (true, z)
                        } else {
                            (false, gl)
                        };
                        if glob(
                            g,
                            if g.contains('/') {
                                t.label.split_once('/').map_or(t.label.as_str(), |x| x.1)
                            } else {
                                &leaf
                            },
                        ) == neg
                        {
                            continue;
                        }
                    }
                    let size = fs::metadata(&t.path)?.len();
                    if size > 1024 * 1024 {
                        partial = true;
                        continue;
                    }
                    if size > budget {
                        partial = true;
                        break;
                    }
                    budget -= size;
                    let Ok(b) = read(&t.path, size) else { continue };
                    let Ok(d) = Text::decode(&b) else { continue };
                    let ctx = num(a, "context", 0, 10)?;
                    let ls = d.body.lines().collect::<Vec<_>>();
                    for (i, l) in ls.iter().enumerate() {
                        if re.is_match(l) {
                            rows.push(json!({"path":t.label,"line":i+1,"text":l.chars().take(800).collect::<String>(),"context":ls[i.saturating_sub(ctx)..(i+ctx+1).min(ls.len())].iter().map(|x|x.chars().take(240).collect::<String>()).collect::<Vec<_>>()}));
                            if rows.len() >= lim {
                                partial = true;
                                break;
                            }
                        }
                    }
                }
                Ok(json!({"items":rows,"partial":partial}))
            }
            "write_file" | "edit_lines" | "edit_file" => {
                let (r, v, d) = self.as_file(req(a, "path")?, tool != "write_file")?;
                self.expected(&r, a)?;
                let body = match tool {
                    "write_file" => {
                        let n = req(a, "content")?;
                        match s(a, "mode", "rewrite") {
                            "create" => {
                                ensure!(v.is_none(), "file exists");
                                n.to_owned()
                            }
                            "rewrite" => preserve_eols(&d.body, &norm(n)),
                            "append" => {
                                let mut b = d.body.clone();
                                if !b.is_empty()
                                    && !b.ends_with('\n')
                                    && !n.starts_with('\n')
                                    && !n.is_empty()
                                {
                                    b.push_str(d.eol())
                                }
                                b.push_str(&norm(n).replace('\n', d.eol()));
                                b
                            }
                            _ => bail!("mode must be create, rewrite or append"),
                        }
                    }
                    "edit_lines" => {
                        let start = num(a, "start_line", 0, 10_000_000)?;
                        let end = num(a, "end_line", 0, 10_000_000)?;
                        let ls = d.body.split_inclusive('\n').collect::<Vec<_>>();
                        ensure!(
                            start > 0
                                && start <= ls.len() + 1
                                && end <= ls.len()
                                && end + 1 >= start,
                            "invalid line range"
                        );
                        let mut b = ls[..start - 1].concat();
                        let mut n = norm(req(a, "new_content")?).replace('\n', d.eol());
                        if !b.is_empty() && !b.ends_with('\n') && !n.is_empty() {
                            b.push_str(d.eol());
                        }
                        if !n.is_empty()
                            && !n.ends_with('\n')
                            && (end < ls.len() || d.body.ends_with('\n'))
                        {
                            n.push_str(d.eol());
                        }
                        b.push_str(&n);
                        b.push_str(&ls[end..].concat());
                        b
                    }
                    _ => {
                        let mut b = d.body.clone();
                        let es = if let Some(v) = a["edits"].as_array() {
                            ensure!(!v.is_empty() && v.len() <= 100, "need 1..100 edits");
                            v.clone()
                        } else {
                            vec![a.clone()]
                        };
                        for e in es {
                            b = replace_exact(
                                &d,
                                &b,
                                req(&e, "old_text")?,
                                req(&e, "new_text")?,
                                num(&e, "expected_replacements", 1, 20000)?,
                            )?;
                        }
                        b
                    }
                };
                let data = d.encode(&body, s(a, "encoding", ""))?;
                let new_v = hash(&data);
                let mut res = self.transact(
                    tool,
                    vec![Change {
                        name: r.label,
                        before: v,
                        after: Node::File(data),
                    }],
                    flag(a, "dry_run"),
                    s(a, "expected_preview", ""),
                    tool,
                )?;
                res["version"] = json!(new_v);
                Ok(res)
            }
            "apply_patch" => self.patch(a),
            "create_directory" => {
                let r = self.resolve(req(a, "path")?, true)?;
                let v = self.version(&r)?;
                ensure!(
                    v.is_none() || v.as_deref() == Some(":dir"),
                    "path already a file"
                );
                self.transact(
                    tool,
                    vec![Change {
                        name: r.label,
                        before: v,
                        after: Node::Dir,
                    }],
                    false,
                    "",
                    tool,
                )
            }
            "delete_path" | "copy_path" | "move_path" => {
                let del = tool == "delete_path";
                let r = self.resolve(
                    req(a, if del { "path" } else { "source" })?,
                    tool != "copy_path",
                )?;
                ensure!(r.path != r.root, "whole workspace operations disabled");
                if del && r.path.is_dir() && !flag(a, "recursive") {
                    ensure!(
                        fs::read_dir(&r.path)?.next().is_none(),
                        "nonempty directory: set recursive=true"
                    )
                }
                let nodes = self.subtree(&r)?;
                let mut adds = vec![];
                let mut removes = vec![];
                let dst = if del {
                    None
                } else {
                    let t = self.resolve(req(a, "destination")?, true)?;
                    ensure!(
                        !within(&t.path, &r.path) && !within(&r.path, &t.path),
                        "overlapping paths"
                    );
                    Some(t)
                };
                let mut total = 0;
                for (p, dir) in nodes {
                    let old = self.version(&p)?;
                    if let Some(d) = &dst {
                        let sub = p
                            .path
                            .strip_prefix(&r.path)?
                            .to_string_lossy()
                            .replace('\\', "/");
                        let t = self.resolve(&format!("{}/{}", d.label, sub), true)?;
                        let present = self.version(&t)?;
                        ensure!(
                            present.is_none()
                                || (!dir
                                    && flag(a, "overwrite")
                                    && present.as_deref() != Some(":dir")),
                            "destination exists"
                        );
                        let after = if dir {
                            Node::Dir
                        } else {
                            total += fs::metadata(&p.path)?.len();
                            ensure!(total <= MAX, "large copy; split it");
                            Node::File(read(&p.path, MAX)?)
                        };
                        adds.push(Change {
                            name: t.label,
                            before: present,
                            after,
                        });
                    }
                    if tool != "copy_path" {
                        removes.push(Change {
                            name: p.label,
                            before: old,
                            after: Node::Missing,
                        });
                    }
                }
                removes.reverse();
                adds.extend(removes);
                self.transact(
                    tool,
                    adds,
                    flag(a, "dry_run"),
                    s(a, "expected_preview", ""),
                    tool,
                )
            }
            "list_changes" => {
                let mut out = vec![];
                let lim = num(a, "limit", 15, 100)?;
                let id = a["change_id"].as_u64().unwrap_or(0);
                let q = s(a, "path", "");
                for (k, p) in self.records()? {
                    if id != 0 && id != k {
                        continue;
                    }
                    let j: Journal = serde_json::from_slice(&read(&p, 8 * 1024 * 1024)?)?;
                    if q.is_empty() || j.entries.iter().any(|e| e.path.contains(q)) {
                        out.push(json!(j));
                    }
                    if out.len() >= lim {
                        break;
                    }
                }
                Ok(json!(out))
            }
            "undo_change" => {
                ensure!(
                    !flag(a, "force"),
                    "forced overwrite is not supported; undo must preserve external edits"
                );
                self.undo(a)
            }
            _ => bail!("unknown file tool {tool}"),
        }
    }
}

impl App {
    fn proj(&self, a: &V) -> Result<Target> {
        let p = self.resolve(s(a, "project", "."), false)?;
        ensure!(p.path.is_dir(), "project must be a directory");
        Ok(p)
    }
    fn scoped(&self, proj: &Target, name: &str, reference: bool) -> Result<Target> {
        let r = self.resolve(
            &if name.starts_with('@') {
                name.to_owned()
            } else {
                format!("{}/{}", proj.label, name)
            },
            false,
        )?;
        ensure!(
            within(&r.path, &proj.path)
                || (reference && self.ro.iter().any(|k| within(&r.path, &self.roots[k]))),
            "outside project / reference scope"
        );
        Ok(r)
    }
    fn fingerprint(
        &self,
        p: &Target,
        name: &str,
        reference: bool,
        image: bool,
        budget: &mut u64,
    ) -> Result<V> {
        let r = self.scoped(p, name, reference)?;
        let b = read(&r.path, MAX.min(*budget))?;
        *budget -= b.len() as u64;
        let mut row = json!({"path":r.label,"root":hash(pathkey(&r.root).as_bytes()),"sha256":hash(&b),"bytes":b.len()});
        if image {
            let reader = || image::ImageReader::new(std::io::Cursor::new(&b)).with_guessed_format();
            let (w, h) = reader()?.into_dimensions()?;
            ensure!(
                w > 0 && h > 0 && u64::from(w) * u64::from(h) <= 32_000_000,
                "bad image dimensions"
            );
            let rr = reader()?;
            ensure!(
                matches!(
                    rr.format(),
                    Some(
                        image::ImageFormat::Png
                            | image::ImageFormat::Jpeg
                            | image::ImageFormat::WebP
                    )
                ),
                "expected PNG, JPEG or WebP"
            );
            rr.decode()?;
            row["pixels"] = json!([w, h]);
        }
        Ok(row)
    }
    fn cp_dir(&self, p: &Target) -> PathBuf {
        self.state
            .join("checkpoints")
            .join(hash(pathkey(&p.path).as_bytes()))
    }
    fn cp_read(&self, p: &Target, item: &str) -> Result<Option<V>> {
        let f = self
            .cp_dir(p)
            .join(format!("{}.json", hash(item.as_bytes())));
        if !f.is_file() {
            return Ok(None);
        }
        Ok(Some(serde_json::from_slice(&read(&f, 256 * 1024)?)?))
    }
    fn cp_put(&self, p: &Target, item: &str, v: &V) -> Result<()> {
        fs::create_dir_all(self.cp_dir(p))?;
        let f = self
            .cp_dir(p)
            .join(format!("{}.json", hash(item.as_bytes())));
        atomic(&f, &serde_json::to_vec(v)?, !f.exists())
    }
    fn evidence_issues(&self, p: &Target, v: &V, budget: &mut u64) -> Vec<V> {
        let mut out = vec![];
        let mut check = |role: &str, r: &V| {
            let path = s(r, "path", "");
            let result = self.fingerprint(p, path, role == "before", false, budget);
            let err = match result {
                Ok(now) if now["sha256"] == r["sha256"] && now["root"] == r["root"] => None,
                Ok(_) => Some("changed"),
                Err(e)
                    if e.downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
                {
                    Some("missing")
                }
                Err(_) => Some("unavailable"),
            };
            if let Some(reason) = err {
                out.push(json!({"role":role,"path":path,"reason":reason}))
            }
        };
        if let Some(rows) = v["sources"].as_array() {
            for r in rows {
                check("source", r)
            }
        }
        if let Some(rows) = v["check"]["artifacts"].as_object() {
            for (k, r) in rows {
                check(k, r)
            }
        }
        out
    }
    pub fn handoff(&self, tool: &str, a: &V) -> Result<V> {
        let p = self.proj(a)?;
        let mut budget = 192 * 1024 * 1024u64;
        let item = s(a, "item", "").trim();
        ensure!(
            item.len() <= 128 && !item.chars().any(char::is_control),
            "invalid item"
        );
        if tool == "resume_work" {
            let limit = num(a, "limit", 6, 12)?.max(1);
            let offset = num(a, "offset", 0, 1_000_000)?;
            let mut all = vec![];
            if !item.is_empty() {
                all.push(self.cp_read(&p, item)?.context("unknown checkpoint")?);
            } else if self.cp_dir(&p).is_dir() {
                for e in fs::read_dir(self.cp_dir(&p))?.take(2049) {
                    ensure!(all.len() < 2048, "checkpoint index limit");
                    let f = e?.path();
                    if f.extension().is_some_and(|x| x == "json") {
                        all.push(serde_json::from_slice(&read(&f, 256 * 1024)?)?);
                    }
                }
                all.sort_by_key(|v| std::cmp::Reverse(v["updated_ms"].as_u64().unwrap_or(0)));
            }
            let total = all.len();
            let mut out = vec![];
            for mut v in all
                .into_iter()
                .skip(if item.is_empty() { offset } else { 0 })
                .take(limit)
            {
                let issues = self.evidence_issues(&p, &v, &mut budget);
                let status = if issues
                    .iter()
                    .any(|i| i["reason"] == "changed" || i["reason"] == "missing")
                {
                    "stale"
                } else if !issues.is_empty() {
                    "unverified"
                } else {
                    v["check"]["outcome"].as_str().unwrap_or("unverified")
                };
                let status = status.to_string();
                v["status"] = json!(status);
                v["issues"] = json!(issues);
                if let Some(m) = v.as_object_mut()
                    && let Some(c) = m.remove("check")
                    && !c.is_null()
                {
                    m.insert("last_check".into(), c);
                }
                out.push(v);
            }
            let next = out
                .iter()
                .find(|v| v["status"] != "reviewed" && v["status"] != "recorded_pass")
                .map(|v| v["item"].clone());
            return Ok(
                json!({"project":p.label,"reference_workspaces":self.ro,"total":total,"items":out,"next_item_on_page":next,"next_offset":if offset+out.len()<total{Some(offset+out.len())}else{None}}),
            );
        }
        self.allows_write()?;
        ensure!(!item.is_empty(), "item required");
        let _lock = self.lock()?;
        let prior = self.cp_read(&p, item)?;
        let rev = prior
            .as_ref()
            .and_then(|v| v["revision"].as_u64())
            .unwrap_or(0);
        let key = if tool == "save_checkpoint" {
            "expected_revision"
        } else {
            "revision"
        };
        ensure!(
            a.get(key).and_then(V::as_u64).unwrap_or(0) == rev,
            "checkpoint revision changed; resume first"
        );
        let clean = |k: &str, max: usize| -> Result<String> {
            let t = req(a, k)?.trim();
            ensure!(
                !t.is_empty() && t.len() <= max && !t.contains('\0'),
                "invalid {k}"
            );
            Ok(t.into())
        };
        let mut row = if tool == "save_checkpoint" {
            let files = strings(a, "files")?;
            ensure!((1..=12).contains(&files.len()), "need 1..12 input files");
            let mut seen = BTreeSet::new();
            let mut src = vec![];
            for f in files {
                let entry = self.fingerprint(&p, &f, false, false, &mut budget)?;
                ensure!(
                    seen.insert(entry["path"].clone().to_string()),
                    "duplicate input"
                );
                src.push(entry);
            }
            json!({"project":p.label,"item":item,"goal":clean("goal",1000)?,"next_step":clean("next_step",1000)?,"sources":src,"check":null})
        } else {
            let mut v = prior.context("unknown checkpoint")?;
            v["check"] = V::Null;
            ensure!(
                self.evidence_issues(&p, &v, &mut budget).is_empty(),
                "source changed; save a new checkpoint first"
            );
            let mut arts = serde_json::Map::new();
            let mut check = match req(a, "kind")? {
                "visual" => {
                    let view = clean("view", 240)?;
                    for role in ["before", "after"] {
                        let name = s(a, role, "");
                        if !name.is_empty() {
                            arts.insert(
                                role.into(),
                                self.fingerprint(&p, name, role == "before", true, &mut budget)?,
                            );
                        }
                    }
                    ensure!(!arts.is_empty(), "at least one image required");
                    if arts.len() == 2 {
                        let b = &arts["before"];
                        let c = &arts["after"];
                        ensure!(
                            self.scoped(&p, s(b, "path", ""), true)?.path
                                != self.scoped(&p, s(c, "path", ""), false)?.path,
                            "before/after must be separate"
                        );
                        ensure!(b["pixels"] == c["pixels"], "dimensions differ");
                    }
                    json!({"kind":"visual","view":view,"outcome":if arts.len()==2&&flag(a,"reviewed"){"reviewed"}else{"unverified"}})
                }
                "test" => {
                    let cmd = clean("command_label", 600)?;
                    let exit = a["exit_code"]
                        .as_i64()
                        .context("integer exit_code required")?;
                    for role in ["log", "diff"] {
                        arts.insert(
                            role.into(),
                            self.fingerprint(&p, req(a, role)?, false, false, &mut budget)?,
                        );
                    }
                    ensure!(
                        arts["log"]["bytes"].as_u64().unwrap_or(0) > 0
                            && arts["log"]["path"] != arts["diff"]["path"],
                        "separate log/diff files and nonempty log required"
                    );
                    json!({"kind":"test","command_label":cmd,"reported_exit_code":exit,"outcome":if exit==0{"recorded_pass"}else{"failed"}})
                }
                _ => bail!("kind must be visual or test"),
            };
            check["artifacts"] = V::Object(arts);
            check["recorded_at_ms"] = json!(now());
            v["check"] = check;
            v
        };
        row["revision"] = json!(rev + 1);
        row["updated_ms"] = json!(now());
        self.cp_put(&p, item, &row)?;
        Ok(
            json!({"item":item,"revision":rev+1,"status":row["check"]["outcome"].as_str().unwrap_or("unverified")}),
        )
    }
    pub fn document(&self, a: &V) -> Result<V> {
        use std::io::Cursor;
        let r = self.resolve(req(a, "path")?, false)?;
        let data = read(&r.path, 32 * 1024 * 1024)?;
        let ext = r
            .path
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let mut txt = String::new();
        match ext.as_str() {
            "pdf" => {
                let doc = lopdf::Document::load_mem(&data)?;
                let pages = doc.get_pages();
                let selection = s(a, "pages", "");
                let mut nums = BTreeSet::new();
                if selection.is_empty() {
                    ensure!(pages.len() <= 200, "select pages explicitly for a long PDF");
                    nums.extend(pages.keys().copied());
                } else {
                    for token in selection.split(',') {
                        let tok = token.trim();
                        let (lo, hi) = tok.split_once('-').unwrap_or((tok, tok));
                        let (lo, hi) = (lo.parse::<u32>()?, hi.parse::<u32>()?);
                        ensure!(
                            lo > 0 && hi >= lo && hi - lo < 200 && pages.contains_key(&hi),
                            "invalid page range"
                        );
                        nums.extend(lo..=hi);
                        ensure!(nums.len() <= 200, "page selection too large");
                    }
                }
                for p in nums {
                    txt.push_str(&format!("\n[page {p}]\n"));
                    txt.push_str(&doc.extract_text(&[p])?);
                    ensure!(txt.len() <= 16 * 1024 * 1024, "extracted text too large");
                }
            }
            "docx" | "pptx" | "xlsx" => {
                let mut z = zip::ZipArchive::new(Cursor::new(&data))?;
                ensure!(z.len() <= 4096, "archive entry limit");
                let mut names = z
                    .file_names()
                    .filter(|n| match ext.as_str() {
                        "docx" => *n == "word/document.xml",
                        "pptx" => {
                            n.starts_with("ppt/slides/slide")
                                && n.ends_with(".xml")
                                && !n.contains("/_rels")
                        }
                        _ => {
                            *n == "xl/sharedStrings.xml"
                                || (n.starts_with("xl/worksheets/sheet")
                                    && n.ends_with(".xml")
                                    && !n.contains("/_rels"))
                        }
                    })
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                names.sort_by_key(|n| {
                    (
                        !n.contains("sharedStrings"),
                        n.trim_end_matches(".xml")
                            .rsplit(|c: char| !c.is_ascii_digit())
                            .next()
                            .and_then(|x| x.parse::<usize>().ok())
                            .unwrap_or(0),
                    )
                });
                let mut budget = 16 * 1024 * 1024u64;
                let mut shared = vec![];
                for n in names {
                    let f = z.by_name(&n)?;
                    ensure!(f.size() < budget, "expanded document limit");
                    let mut b = vec![];
                    f.take(budget + 1).read_to_end(&mut b)?;
                    ensure!(b.len() as u64 <= budget, "expanded document budget");
                    budget -= b.len() as u64;
                    let shared_xml = n.ends_with("sharedStrings.xml");
                    if !shared_xml {
                        txt.push_str(&format!("\n[{n}]\n"));
                    }
                    let mut rd = quick_xml::Reader::from_reader(b.as_slice());
                    let mut in_text = false;
                    let mut in_value = false;
                    let mut is_shared = false;
                    let mut cell = String::new();
                    loop {
                        use quick_xml::events::Event;
                        match rd.read_event()? {
                            Event::Start(e) => {
                                let tag = e.local_name();
                                match tag.as_ref() {
                                    b"t" => in_text = true,
                                    b"v" => in_value = true,
                                    b"si" => cell.clear(),
                                    b"c" => {
                                        cell.clear();
                                        is_shared = e.attributes().flatten().any(|v| {
                                            v.key.as_ref() == b"t" && v.value.as_ref() == b"s"
                                        });
                                    }
                                    _ => {}
                                }
                            }
                            Event::Text(e) if in_text || in_value => {
                                let val = e.xml_content()?;
                                if ext == "xlsx" {
                                    cell.push_str(&val)
                                } else {
                                    txt.push_str(&val)
                                }
                            }
                            Event::GeneralRef(e) if in_text || in_value => {
                                let token = e.decode()?;
                                let un = quick_xml::escape::unescape(&format!("&{token};"))?
                                    .into_owned();
                                if ext == "xlsx" {
                                    cell.push_str(&un)
                                } else {
                                    txt.push_str(&un)
                                }
                            }
                            Event::End(e) => match e.local_name().as_ref() {
                                b"t" => in_text = false,
                                b"v" => in_value = false,
                                b"si" => shared.push(cell.clone()),
                                b"c" => {
                                    if is_shared {
                                        let idx = cell.parse::<usize>()?;
                                        txt.push_str(
                                            shared
                                                .get(idx)
                                                .context("invalid shared string index")?,
                                        )
                                    } else {
                                        txt.push_str(&cell)
                                    }
                                    txt.push('\t');
                                }
                                b"p" | b"row" => txt.push('\n'),
                                _ => {}
                            },
                            Event::DocType(_) => bail!("DTD is not supported"),
                            Event::Eof => break,
                            _ => {}
                        }
                    }
                }
            }
            _ => txt = Text::decode(&data)?.body,
        }
        let off = num(a, "offset_chars", 0, 16_000_000)?;
        let lim = num(a, "max_chars", 60000, 300_000)?;
        let page: String = txt.chars().skip(off).take(lim).collect();
        Ok(
            json!({"path":r.label,"text":page,"total_chars":txt.chars().count(),"version":hash(&data)}),
        )
    }
}

#[cfg(test)]
mod project_tests {
    use super::*;
    fn setup() -> (tempfile::TempDir, App) {
        let temp = tempfile::tempdir().unwrap();
        let p = temp.path().join("work");
        let r = temp.path().join("reference");
        fs::create_dir(&p).unwrap();
        fs::create_dir(&r).unwrap();
        let a=App::load(json!({"workspaces":{"work":p,"ref":r},"default_workspace":"work","readonly_workspaces":["ref"],"mode":"developer"}),&temp.path().join("cfg.json"),&temp.path().join("state")).unwrap();
        (temp, a)
    }
    #[test]
    fn entry_paths_and_refs() {
        let (_t, w) = setup();
        for p in [
            "../outside",
            "C:/outside",
            "a:b",
            "@ref/test",
            "a/.git/config",
            "CON",
            "foo.",
            ".env",
        ] {
            assert!(w.resolve(p, true).is_err(), "{p}");
        }
        assert!(w.resolve("@ref/sample", false).is_ok());
    }
    #[test]
    fn readonly_and_stale_writes() {
        let (_t, w) = setup();
        let r = w
            .files("write_file", &json!({"path":"a","content":"one"}))
            .unwrap();
        let a = json!({"path":"a","content":"two","mode":"apend"});
        assert!(w.files("write_file", &a).is_err());
        let p = w.resolve("a", false).unwrap();
        let b = fs::read(&p.path).unwrap();
        assert_eq!(b, b"one");
        assert!(
            w.files(
                "write_file",
                &json!({"path":"a","content":"two","expected_version":"old"})
            )
            .is_err()
        );
        let x = w
            .files(
                "edit_file",
                &json!({"path":"a","old_text":"one","new_text":"two","dry_run":true}),
            )
            .unwrap();
        fs::write(&p.path, "one and more").unwrap();
        assert!(w.files("edit_file",&json!({"path":"a","old_text":"one","new_text":"two","expected_preview":x["preview_version"]})).is_err());
        assert!(r["change_id"].is_number());
    }
    #[test]
    fn two_file_patch_preflight_and_undo() {
        let (_t, w) = setup();
        let p = w.roots["work"].clone();
        fs::write(p.join("a"), b"old\n").unwrap();
        fs::write(p.join("b"), encoding_rs::WINDOWS_1251.encode("текст\n").0).unwrap();
        let bad = "*** Begin Patch\n*** Update File: a\n@@\n-old\n+new\n*** Update File: b\n@@\n-текст\n+текст 💡\n*** End Patch";
        assert!(w.files("apply_patch", &json!({"patch":bad})).is_err());
        assert_eq!(fs::read(p.join("a")).unwrap(), b"old\n");
        let patch = bad.replace("текст 💡", "новый");
        let prev = w
            .files("apply_patch", &json!({"patch":patch,"dry_run":true}))
            .unwrap();
        let c = w
            .files(
                "apply_patch",
                &json!({"patch":patch,"expected_preview":prev["preview_version"]}),
            )
            .unwrap();
        assert_eq!(fs::read(p.join("a")).unwrap(), b"new\n");
        w.files("undo_change", &json!({"change_id":c["change_id"]}))
            .unwrap();
        assert_eq!(fs::read(p.join("a")).unwrap(), b"old\n");
    }
    #[test]
    fn zero_context_and_mixed_eol() {
        let (_t, w) = setup();
        let p = w.roots["work"].join("a");
        fs::write(&p, b"first\r\nsecond\nthird\r\n").unwrap();
        w.files(
            "edit_file",
            &json!({"path":"a","old_text":"second","new_text":"middle"}),
        )
        .unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"first\r\nmiddle\nthird\r\n");
        let x = "--- a/a\n+++ b/a\n@@ -1,0 +2,1 @@\n+insert\n";
        w.files("apply_patch", &json!({"patch":x})).unwrap();
        assert_eq!(
            norm(&fs::read_to_string(p).unwrap()),
            "first\ninsert\nmiddle\nthird\n"
        );
    }
    #[test]
    fn delete_undo_dirs_no_force_over_external_change() {
        let (_t, w) = setup();
        let root = &w.roots["work"];
        fs::create_dir_all(root.join("d/empty")).unwrap();
        fs::write(root.join("d/a"), b"xyz").unwrap();
        let del = w
            .files("delete_path", &json!({"path":"d","recursive":true}))
            .unwrap();
        assert!(!root.join("d").exists());
        w.files("undo_change", &json!({"change_id":del["change_id"]}))
            .unwrap();
        assert!(root.join("d/empty").is_dir());
        assert_eq!(fs::read(root.join("d/a")).unwrap(), b"xyz");
    }
    #[test]
    fn negative_glob() {
        let (_t, w) = setup();
        for n in ["lib.js", "lib.min.js"] {
            fs::write(w.roots["work"].join(n), "needle").unwrap();
        }
        let x = w
            .files("search_code", &json!({"query":"needle","glob":"!*.min.js"}))
            .unwrap();
        assert_eq!(x["items"].as_array().unwrap().len(), 1);
        assert_eq!(x["items"][0]["path"], "@work/lib.js");
    }
    #[test]
    fn same_size_change_invalidates_handoff() {
        let (_t, w) = setup();
        let root = &w.roots["work"];
        fs::write(root.join("s"), "a").unwrap();
        fs::write(root.join("run.log"), "OK").unwrap();
        fs::write(root.join("change.diff"), "+a").unwrap();
        w.handoff(
            "save_checkpoint",
            &json!({"item":"x","goal":"check","next_step":"review","files":["s"]}),
        )
        .unwrap();
        let res=w.handoff("record_check",&json!({"item":"x","revision":1,"kind":"test","command_label":"cargo test","exit_code":0,"log":"run.log","diff":"change.diff"})).unwrap();
        assert_eq!(res["status"], "recorded_pass");
        fs::write(root.join("s"), "b").unwrap();
        let res = w.handoff("resume_work", &json!({})).unwrap();
        assert_eq!(res["items"][0]["status"], "stale");
        assert!(
            w.handoff(
                "save_checkpoint",
                &json!({"item":"x","goal":"dup","next_step":"n","files":["s"]})
            )
            .is_err()
        );
    }
    #[test]
    fn visual_needs_both_and_real_review() {
        let (_t, w) = setup();
        for (alias, n) in [("ref", "before.png"), ("work", "after.png")] {
            image::RgbImage::new(4, 3)
                .save(w.roots[alias].join(n))
                .unwrap();
        }
        fs::write(w.roots["work"].join("s"), "x").unwrap();
        w.handoff(
            "save_checkpoint",
            &json!({"item":"sheet","goal":"check","next_step":"view","files":["s"]}),
        )
        .unwrap();
        let one = json!({"item":"sheet","revision":1,"kind":"visual","before":"@ref/before.png","view":"1:1","reviewed":true});
        assert_eq!(
            w.handoff("record_check", &one).unwrap()["status"],
            "unverified"
        );
        let res=w.handoff("record_check",&json!({"item":"sheet","revision":2,"kind":"visual","before":"@ref/before.png","after":"after.png","view":"1:1","reviewed":true})).unwrap();
        assert_eq!(res["status"], "reviewed");
    }
    #[test]
    fn utf16_round_trip() {
        let mut bytes = vec![255, 254];
        for c in "а\r\nб".encode_utf16() {
            bytes.extend(c.to_le_bytes());
        }
        let d = Text::decode(&bytes).unwrap();
        assert_eq!(d.encode(&d.body, "").unwrap(), bytes);
    }
}

mod py_nav {
    use super::*;
    use tree_sitter::{Node as N, Parser, Tree};
    #[derive(Clone, Debug)]
    enum E {
        Var(String),
        Attr(Box<E>, String),
        Call(Box<E>),
        Unknown,
    }
    #[derive(Clone)]
    enum Bind {
        Q(String),
        Instance(String),
        Val(E, usize),
        Typed(E, usize),
        Unknown,
    }
    struct Scope {
        parent: Option<usize>,
        prefix: String,
        kind: &'static str,
        names: BTreeMap<String, Vec<Bind>>,
        star: bool,
    }
    #[derive(Clone)]
    struct Def {
        q: String,
        name: String,
        kind: &'static str,
        line: usize,
        end: usize,
        startb: usize,
        endb: usize,
    }
    struct Hit {
        e: E,
        scope: usize,
        line: usize,
        col: usize,
        kind: &'static str,
    }
    struct Unit {
        target: Target,
        module: String,
        defs: Vec<Def>,
        scopes: Vec<Scope>,
        hits: Vec<Hit>,
        imports: Vec<(String, usize, usize)>,
        partial: bool,
    }
    fn parse(src: &str) -> Result<Tree> {
        let mut p = Parser::new();
        p.set_language(&tree_sitter_python::LANGUAGE.into())?;
        let tree = p.parse(src, None).context("parser cancelled")?;
        ensure!(
            !tree.root_node().has_error(),
            "Python syntax error; refusing to infer symbols"
        );
        Ok(tree)
    }
    fn txt<'s>(n: N<'_>, src: &'s str) -> &'s str {
        src.get(n.byte_range()).unwrap_or("")
    }
    fn children<'t>(n: N<'t>) -> Vec<N<'t>> {
        let mut c = n.walk();
        n.named_children(&mut c).collect()
    }
    fn expr(n: N<'_>, src: &str, depth: usize) -> E {
        if depth > 24 {
            return E::Unknown;
        }
        let field = |s| {
            n.child_by_field_name(s)
                .map_or(E::Unknown, |n| expr(n, src, depth + 1))
        };
        match n.kind() {
            "identifier" => E::Var(txt(n, src).into()),
            "attribute" => E::Attr(
                Box::new(field("object")),
                n.child_by_field_name("attribute")
                    .map_or("", |n| txt(n, src))
                    .into(),
            ),
            "call" => E::Call(Box::new(field("function"))),
            "type" | "parenthesized_expression" if n.named_child_count() == 1 => {
                expr(n.named_child(0).unwrap(), src, depth + 1)
            }
            _ => E::Unknown,
        }
    }
    fn pycol(n: N<'_>, src: &str) -> usize {
        let pos = n.start_byte();
        let st = src[..pos].rfind('\n').map_or(0, |j| j + 1);
        src[st..pos].chars().count() + 1
    }
    fn prop(s: &str) -> bool {
        !s.is_empty()
            && s.chars().enumerate().all(|(i, c)| {
                c == '_'
                    || if i == 0 {
                        c.is_alphabetic()
                    } else {
                        c.is_alphanumeric()
                    }
            })
    }
    impl Unit {
        fn new(t: Target, module: String) -> Self {
            Self {
                target: t,
                module: module.clone(),
                defs: vec![],
                scopes: vec![Scope {
                    parent: None,
                    prefix: module,
                    kind: "module",
                    names: BTreeMap::new(),
                    star: false,
                }],
                hits: vec![],
                imports: vec![],
                partial: false,
            }
        }
        fn bind(&mut self, sc: usize, n: &str, v: Bind) {
            if prop(n) {
                self.scopes[sc].names.entry(n.into()).or_default().push(v);
            }
        }
        fn param_name<'a>(n: N<'a>) -> Option<N<'a>> {
            if n.kind() == "identifier" {
                Some(n)
            } else if let Some(name) = n.child_by_field_name("name") {
                Some(name)
            } else {
                children(n).into_iter().find(|c| c.kind() == "identifier")
            }
        }
        fn gather(&mut self, node: N<'_>, sc: usize, src: &str, depth: usize, call: bool) {
            if depth > 160 || self.hits.len() > 120_000 {
                self.partial = true;
                return;
            }
            let sub = |u: &mut Self, n: N<'_>, sc| u.gather(n, sc, src, depth + 1, false);
            match node.kind() {
                "class_definition" | "function_definition" => {
                    let Some(nn) = node.child_by_field_name("name") else {
                        return;
                    };
                    let name = txt(nn, src);
                    let q = format!("{}.{}", self.scopes[sc].prefix, name);
                    let class = node.kind() == "class_definition";
                    let method = !class && self.scopes[sc].kind == "class";
                    let outer = node
                        .parent()
                        .filter(|n| n.kind() == "decorated_definition")
                        .unwrap_or(node);
                    self.defs.push(Def {
                        q: q.clone(),
                        name: name.into(),
                        kind: if class {
                            "class"
                        } else if method {
                            "method"
                        } else {
                            "function"
                        },
                        line: outer.start_position().row + 1,
                        end: node.end_position().row + 1,
                        startb: outer.start_byte(),
                        endb: node.end_byte(),
                    });
                    self.bind(sc, name, Bind::Q(q.clone()));
                    let new = self.scopes.len();
                    self.scopes.push(Scope {
                        parent: if self.scopes[sc].kind == "class" {
                            self.scopes[sc].parent
                        } else {
                            Some(sc)
                        },
                        prefix: q,
                        kind: if class { "class" } else { "function" },
                        names: BTreeMap::new(),
                        star: false,
                    });
                    if let Some(params) = node.child_by_field_name("parameters") {
                        let dec = &src[outer.start_byte()..node.start_byte()];
                        let known = dec
                            .lines()
                            .filter(|l| l.trim_start().starts_with('@'))
                            .all(|l| matches!(l.trim(), "@classmethod" | "@property"));
                        for (i, p) in children(params).into_iter().enumerate() {
                            if let Some(n) = Self::param_name(p) {
                                let b = if method && i == 0 && known {
                                    Bind::Instance(self.scopes[sc].prefix.clone())
                                } else if let Some(ty) = p.child_by_field_name("type") {
                                    Bind::Typed(expr(ty, src, 0), sc)
                                } else {
                                    Bind::Unknown
                                };
                                self.bind(new, txt(n, src), b);
                            }
                            if let Some(v) = p.child_by_field_name("value") {
                                sub(self, v, sc)
                            }
                            if let Some(v) = p.child_by_field_name("type") {
                                sub(self, v, sc)
                            }
                        }
                    }
                    if let Some(body) = node.child_by_field_name("body") {
                        sub(self, body, new)
                    }
                }
                "import_statement" | "import_from_statement" => {
                    let value = txt(node, src).replace(['\n', '(', ')', '\\'], " ");
                    let from = node.kind() == "import_from_statement";
                    let (base, names) = if from {
                        let Some((b, n)) = value
                            .trim()
                            .strip_prefix("from ")
                            .and_then(|t| t.split_once(" import "))
                        else {
                            self.partial = true;
                            return;
                        };
                        let b = b.trim();
                        let dots = b.chars().take_while(|c| *c == '.').count();
                        let mut pkg = if self
                            .target
                            .path
                            .file_stem()
                            .is_some_and(|n| n == "__init__")
                        {
                            self.module.clone()
                        } else {
                            self.module.rsplit_once('.').map_or("", |x| x.0).into()
                        };
                        if dots == 0 {
                            (b.into(), n)
                        } else {
                            for _ in 1..dots {
                                pkg = pkg.rsplit_once('.').map_or("", |x| x.0).into()
                            }
                            let tail = b.trim_start_matches('.');
                            (
                                [pkg.as_str(), tail]
                                    .into_iter()
                                    .filter(|s| !s.is_empty())
                                    .collect::<Vec<_>>()
                                    .join("."),
                                n,
                            )
                        }
                    } else {
                        (
                            String::new(),
                            value.trim().strip_prefix("import ").unwrap_or(""),
                        )
                    };
                    for part in names.split(',') {
                        let toks = part.split_whitespace().collect::<Vec<_>>();
                        if toks.is_empty() {
                            continue;
                        }
                        let n = toks[0];
                        if n == "*" {
                            self.scopes[sc].star = true;
                            continue;
                        }
                        let alias = if toks.len() == 3 && toks[1] == "as" {
                            toks[2]
                        } else {
                            n.split('.').next().unwrap_or(n)
                        };
                        let fullname = if from && !base.is_empty() {
                            format!("{base}.{n}")
                        } else if !from && toks.len() == 1 {
                            alias.into()
                        } else {
                            n.into()
                        };
                        self.bind(sc, alias, Bind::Q(fullname.clone()));
                        if from {
                            self.imports.push((
                                fullname,
                                node.start_position().row + 1,
                                pycol(node, src),
                            ));
                        }
                    }
                }
                "assignment" | "augmented_assignment" => {
                    let left = node.child_by_field_name("left");
                    let rhs = node.child_by_field_name("right");
                    if let Some(l) = left {
                        if l.kind() == "identifier" {
                            let b = if node.kind() == "augmented_assignment" {
                                Bind::Unknown
                            } else if let Some(ann) = node.child_by_field_name("type") {
                                Bind::Typed(expr(ann, src, 0), sc)
                            } else if let Some(v) = rhs {
                                Bind::Val(expr(v, src, 0), sc)
                            } else {
                                Bind::Unknown
                            };
                            self.bind(sc, txt(l, src), b);
                        } else {
                            self.mark_targets(l, sc, src, 0)
                        }
                    }
                    if let Some(v) = rhs {
                        sub(self, v, sc)
                    }
                }
                "call" => {
                    if let Some(f) = node.child_by_field_name("function") {
                        self.gather(f, sc, src, depth + 1, true);
                    }
                    if let Some(args) = node.child_by_field_name("arguments") {
                        sub(self, args, sc)
                    }
                }
                "attribute" | "identifier" => {
                    let n = if node.kind() == "attribute" {
                        node.child_by_field_name("attribute").unwrap_or(node)
                    } else {
                        node
                    };
                    self.hits.push(Hit {
                        e: expr(node, src, 0),
                        scope: sc,
                        line: n.start_position().row + 1,
                        col: pycol(n, src),
                        kind: if call { "call" } else { "reference" },
                    });
                    if let Some(o) = node.child_by_field_name("object") {
                        sub(self, o, sc)
                    }
                }
                "lambda"
                | "list_comprehension"
                | "set_comprehension"
                | "dictionary_comprehension"
                | "generator_expression" => {
                    let ns = self.scopes.len();
                    self.scopes.push(Scope {
                        parent: Some(sc),
                        prefix: format!("{}.<local>", self.scopes[sc].prefix),
                        kind: "function",
                        names: BTreeMap::new(),
                        star: false,
                    });
                    if let Some(ps) = node.child_by_field_name("parameters") {
                        for p in children(ps) {
                            if let Some(n) = Self::param_name(p) {
                                self.bind(ns, txt(n, src), Bind::Unknown)
                            }
                        }
                    }
                    for c in children(node) {
                        if c.kind() == "lambda_parameters" {
                            continue;
                        }
                        if c.kind() == "for_in_clause" {
                            if let Some(l) = c.child_by_field_name("left") {
                                self.mark_targets(l, ns, src, 0)
                            }
                            if let Some(r) = c.child_by_field_name("right") {
                                sub(self, r, sc)
                            }
                        } else {
                            sub(self, c, ns)
                        }
                    }
                }
                "for_statement" => {
                    if let Some(l) = node.child_by_field_name("left") {
                        self.mark_targets(l, sc, src, 0)
                    }
                    for k in ["right", "body", "alternative"] {
                        if let Some(x) = node.child_by_field_name(k) {
                            sub(self, x, sc)
                        }
                    }
                }
                "global_statement" | "nonlocal_statement" => {
                    for n in children(node) {
                        self.bind(sc, txt(n, src), Bind::Unknown)
                    }
                }
                "comment" | "string" | "string_content" => {}
                _ => {
                    for c in children(node) {
                        sub(self, c, sc)
                    }
                }
            }
        }
        fn mark_targets(&mut self, n: N<'_>, sc: usize, src: &str, depth: usize) {
            if depth > 32 {
                return;
            }
            if n.kind() == "identifier" {
                self.bind(sc, txt(n, src), Bind::Unknown)
            } else if matches!(
                n.kind(),
                "list_pattern" | "tuple_pattern" | "pattern_list" | "tuple" | "list"
            ) {
                for c in children(n) {
                    self.mark_targets(c, sc, src, depth + 1)
                }
            }
        }
    }
    fn module_name(t: &Target, root: &Target) -> Result<String> {
        let mut parts = t
            .path
            .strip_prefix(&root.path)?
            .with_extension("")
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        if parts.first().is_some_and(|p| p == "src") && !root.path.join("src/__init__.py").exists()
        {
            parts.remove(0);
        }
        if parts.last().is_some_and(|p| p == "__init__") {
            parts.pop();
        }
        if root.path.join("__init__.py").is_file() {
            parts.insert(
                0,
                root.path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        ensure!(!parts.is_empty(), "cannot resolve import root");
        Ok(parts.join("."))
    }
    fn index_one(t: &Target, root: &Target) -> Result<(Unit, Text)> {
        let raw = read(&t.path, 512 * 1024)?;
        let doc = Text::decode(&raw)?;
        let tt = parse(&doc.body)?;
        let mut u = Unit::new(t.clone(), module_name(t, root)?);
        u.gather(tt.root_node(), 0, &doc.body, 0, false);
        Ok((u, doc))
    }
    struct Idx<'a> {
        units: &'a [Unit],
        defs: BTreeMap<String, Vec<&'a Def>>,
    }
    impl<'a> Idx<'a> {
        fn canonical(&self, q: &str, lvl: usize) -> Option<String> {
            if lvl > 20 {
                return None;
            }
            if let Some(ds) = self.defs.get(q) {
                return (ds.len() == 1).then(|| q.to_string());
            }
            if let Some((m, n)) = q.rsplit_once('.')
                && let Some(u) = self.units.iter().find(|u| u.module == m)
                && let Some(v) = u.scopes[0].names.get(n)
                && let [Bind::Q(to)] = &v[..]
                && to != q
            {
                return self.canonical(to, lvl + 1);
            }
            Some(q.into())
        }
        fn resolve(&self, e: &E, sc: usize, u: &Unit, lvl: usize) -> Option<(String, bool)> {
            if lvl > 24 {
                return None;
            }
            match e {
                E::Unknown => None,
                E::Var(n) => {
                    let mut i = Some(sc);
                    while let Some(s) = i {
                        let s = &u.scopes[s];
                        if s.star {
                            return None;
                        }
                        if let Some(v) = s.names.get(n) {
                            return match &v[..] {
                                [Bind::Q(q)] => self.canonical(q, 0).map(|x| (x, false)),
                                [Bind::Instance(q)] => Some((q.clone(), true)),
                                [Bind::Val(x, s)] => self.resolve(x, *s, u, lvl + 1),
                                [Bind::Typed(x, s)] => {
                                    let (q, _) = self.resolve(x, *s, u, lvl + 1)?;
                                    self.defs
                                        .get(&q)
                                        .is_some_and(|ds| ds.len() == 1 && ds[0].kind == "class")
                                        .then_some((q, true))
                                }
                                _ => None,
                            };
                        }
                        i = s.parent;
                    }
                    None
                }
                E::Call(x) => {
                    let (q, obj) = self.resolve(x, sc, u, lvl + 1)?;
                    (!obj
                        && self
                            .defs
                            .get(&q)
                            .is_some_and(|d| d.len() == 1 && d[0].kind == "class"))
                    .then_some((q, true))
                }
                E::Attr(o, n) => {
                    let (q, _) = self.resolve(o, sc, u, lvl + 1)?;
                    self.canonical(&format!("{q}.{n}"), 0).map(|q| (q, false))
                }
            }
        }
    }
    impl App {
        pub fn navigation(&self, tool: &str, a: &V) -> Result<V> {
            let file = if tool == "find_references" {
                "definition_path"
            } else {
                "path"
            };
            let r = self.resolve(s(a, file, "."), false)?;
            let root = if r.path.is_file() {
                self.resolve(
                    if tool == "find_references" && !s(a, "scan_root", "").is_empty() {
                        s(a, "scan_root", "").into()
                    } else {
                        format!("@{}", r.alias)
                    }
                    .as_str(),
                    false,
                )?
            } else {
                r.clone()
            };
            ensure!(within(&r.path, &root.path), "definition outside scan root");
            let lim = num(a, "max_results", 60, 200)?;
            if tool == "get_outline" && !r.path.extension().is_some_and(|x| x == "py" || x == "pyw")
            {
                let d = Text::decode(&read(&r.path, 2 * 1024 * 1024)?)?;
                let titles = d
                    .body
                    .lines()
                    .enumerate()
                    .filter(|(_, x)| {
                        x.starts_with('#')
                            || x.trim_start().starts_with("\\section")
                            || x.trim_start().starts_with("\\chapter")
                            || x.trim_start().starts_with("\\subsection")
                    })
                    .take(500)
                    .map(|(i, l)| json!({"line":i+1,"name":l}))
                    .collect::<Vec<_>>();
                return Ok(json!(titles));
            }
            if tool == "get_outline" || tool == "replace_symbol" {
                let (u, doc) = index_one(&r, &root)?;
                if tool == "get_outline" {
                    return Ok(json!(u.defs.iter().map(|d|json!({"name":d.q.trim_start_matches(&(u.module.clone()+".")),"kind":d.kind,"line":d.line,"end_line":d.end})).collect::<Vec<_>>()));
                }
                let needle = req(a, "symbol")?;
                let defs = u
                    .defs
                    .iter()
                    .filter(|d| d.q == format!("{}.{needle}", u.module))
                    .collect::<Vec<_>>();
                ensure!(defs.len() == 1, "definition missing or ambiguous");
                let d = defs[0];
                let mut edited = doc.body.clone();
                let start = doc.body[..d.startb].rfind('\n').map_or(0, |i| i + 1);
                let indent = &doc.body[start..d.startb];
                let code = norm(req(a, "new_code")?);
                let code = code.trim_matches('\n');
                let common = code
                    .lines()
                    .filter(|x| !x.trim().is_empty())
                    .map(|x| x.len() - x.trim_start().len())
                    .min()
                    .unwrap_or(0);
                let rebuilt = code
                    .lines()
                    .map(|x| {
                        if x.trim().is_empty() {
                            String::new()
                        } else {
                            format!("{indent}{}", &x[common..])
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(doc.eol());
                edited.replace_range(start..d.endb, &rebuilt);
                parse(&edited)?;
                let orig = self.version(&r)?;
                return self.transact(
                    tool,
                    vec![Change {
                        name: r.label,
                        before: orig,
                        after: Node::File(doc.encode(&edited, "")?),
                    }],
                    flag(a, "dry_run"),
                    s(a, "expected_preview", ""),
                    tool,
                );
            }
            let (listing, mut partial) = if r.path.is_file() && tool == "find_symbol" {
                (vec![(r.clone(), false)], false)
            } else {
                self.walk(&root, 48, false)?
            };
            let mut files = vec![];
            if tool == "find_references" {
                files.push(r.clone())
            }
            for (p, dir) in listing {
                if !dir
                    && p.path.extension().is_some_and(|x| x == "py" || x == "pyw")
                    && !(tool == "find_references" && p.path == r.path)
                {
                    files.push(p)
                }
            }
            let mut units = vec![];
            let mut budget = 8 * 1024 * 1024u64;
            for p in files {
                let n = fs::metadata(&p.path)?.len();
                if units.len() >= 400 || n > budget {
                    partial = true;
                    break;
                }
                if n > 512 * 1024 {
                    partial = true;
                    continue;
                }
                budget -= n;
                match index_one(&p, &root) {
                    Ok((u, _)) => {
                        partial |= u.partial;
                        units.push(u)
                    }
                    Err(e) if tool == "find_references" && p.path == r.path => return Err(e),
                    Err(_) => partial = true,
                }
            }
            if tool == "find_symbol" {
                let name = req(a, "name")?;
                let mut res = vec![];
                for u in &units {
                    for d in &u.defs {
                        if d.name == name || d.q == format!("{}.{name}", u.module) {
                            let mut row = json!({"path":u.target.label,"symbol":d.q,"line":d.line,"end_line":d.end});
                            if flag(a, "include_body") {
                                let x = Text::decode(&read(&u.target.path, 512 * 1024)?)?;
                                row["body"] = json!(
                                    x.body[d.startb..d.endb]
                                        .chars()
                                        .take(5000)
                                        .collect::<String>()
                                );
                            }
                            res.push(row);
                        }
                    }
                }
                let count = res.len();
                res.truncate(lim);
                return Ok(json!({"matches":res,"total":count,"partial_scan":partial}));
            }
            let target = units
                .iter()
                .find(|u| u.target.path == r.path)
                .context("definition skipped")?;
            let key = format!("{}.{}", target.module, req(a, "symbol")?);
            let mut defs: BTreeMap<String, Vec<&Def>> = BTreeMap::new();
            for u in &units {
                for d in &u.defs {
                    defs.entry(d.q.clone()).or_default().push(d);
                }
            }
            ensure!(
                defs.get(&key).is_some_and(|xs| xs.len() == 1),
                "definition not uniquely resolved"
            );
            let idx = Idx {
                units: &units,
                defs,
            };
            let mut results = vec![];
            let mut count = 0;
            let mut unknown = 0;
            let word = key.rsplit('.').next().unwrap();
            for u in &units {
                let mut note = |l: usize, c: usize, k: &str| {
                    count += 1;
                    if results.len() < lim {
                        results.push(json!({"path":u.target.label,"line":l,"column":c,"kind":k}));
                    }
                };
                for (q, l, c) in &u.imports {
                    if idx.canonical(q, 0).as_deref() == Some(key.as_str()) {
                        note(*l, *c, "import")
                    }
                }
                for h in &u.hits {
                    match idx.resolve(&h.e, h.scope, u, 0) {
                        Some((q, false)) if q == key => note(h.line, h.col, h.kind),
                        None if matches!(&h.e,E::Var(n)|E::Attr(_,n) if n==word) => unknown += 1,
                        _ => {}
                    }
                }
            }
            Ok(
                json!({"definition":{"path":r.label,"symbol":req(a,"symbol")?},"matches":results,"matched_in_scanned_files":count,"results_truncated":count>lim,"partial_scan":partial,"files_scanned":units.len(),"unresolved_same_spelling":unknown,"scope":"static, no Python execution"}),
            )
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn even_without_python() {
            let temp = tempfile::tempdir().unwrap();
            let p = temp.path().join("ws");
            fs::create_dir(&p).unwrap();
            fs::write(p.join("shapes.py"),"class A:\n    def size(self): return 1\n    def other(self): return self.size()\nclass B:\n    def size(self): return 2\n").unwrap();
            fs::write(p.join("use.py"),"from shapes import A as Left, B\nleft = Left()\nleft.size()\nB().size()\ndef dyn(x): return x.size()\n").unwrap();
            let app = App::load(
                json!({"workspaces":{"work":p},"mode":"developer"}),
                &temp.path().join("cfg"),
                &temp.path().join("s"),
            )
            .unwrap();
            let x = app
                .navigation(
                    "find_references",
                    &json!({"definition_path":"shapes.py","symbol":"A.size"}),
                )
                .unwrap();
            assert_eq!(x["matched_in_scanned_files"], 2);
            assert_eq!(x["unresolved_same_spelling"], 1);
            assert_eq!(x["partial_scan"], false);
        }
    }
}

impl App {
    /// Match workspace deny rules in Git output as well as in file reads. Keep literal private paths out even when tracked.
    pub fn git_exclusions(&self, top: &Path) -> Vec<String> {
        let mut patterns = vec![
            ".git",
            ".ssh",
            ".aws",
            ".gnupg",
            ".kube",
            ".env",
            ".env.*",
            ".netrc",
            ".npmrc",
            ".pypirc",
            ".git-credentials",
            "*.key",
            "*.pem",
            "*.pfx",
            "bridge-rust.json",
            ".bridge-rust-state",
        ];
        patterns.extend(
            self.cfg["extra_deny_globs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(V::as_str),
        );
        let mut out = Vec::new();
        for pat in patterns {
            let pat = pat.trim_matches('/');
            if pat.is_empty() {
                continue;
            }
            let prefix = format!(":(exclude,glob,icase)**/{pat}");
            out.push(prefix.clone());
            out.push(format!("{prefix}/**"));
        }
        for private in [&self.state, &self.cfg_path] {
            if let Ok(p) = private.strip_prefix(top) {
                out.push(format!(
                    ":(exclude,literal,icase){}",
                    p.to_string_lossy().replace('\\', "/")
                ));
            }
        }
        out
    }
}
