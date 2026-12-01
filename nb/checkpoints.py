"""Local work handoffs. Store metadata and digests, never file content or executable jobs."""
import hashlib
import json
import os
import sqlite3
import stat
import time
from contextlib import closing
from datetime import datetime, timezone
from pathlib import Path

import config_manager
from nb import paths, runtime

MAX_FILE = 64 * 1024 * 1024
MAX_READ = 192 * 1024 * 1024
MAX_SOURCES = 12


def utc_now():
    return datetime.now(timezone.utc).isoformat(timespec="seconds")


def clean(value, name, limit, required=True):
    if not isinstance(value, str) or "\0" in value or len(value) > limit:
        raise ValueError(f"{name}: expected text of at most {limit} characters.")
    value = value.strip()
    if required and not value:
        raise ValueError(f"{name} is required.")
    for key in ("token", "cloudflare_tunnel_token"):
        secret = runtime.config.get(key)
        if isinstance(secret, str) and len(secret) >= 16 and secret in value:
            raise ValueError(f"{name} contains a bridge credential; omit it.")
    return value


def identity(path):
    return hashlib.sha256(os.fsencode(os.path.normcase(str(path)))).hexdigest()


def project_dir(project):
    p = paths.resolve(project, must_exist=True, reject_links=True)
    if not p.path.is_dir() or paths.is_write_denied(p.rel):
        raise ValueError("project must be an allowed workspace directory.")
    return p


def file_in(project, name, allow_reference):
    name = clean(name, "file", 1024).replace("\\", "/")
    if name.startswith("/") or ":" in name or ".." in name.split("/"):
        raise ValueError("Use a project-relative path or an explicit @workspace/path.")
    target = name if name.startswith("@") else f"@{project.alias}/{project.rel}/{name}".replace("//", "/")
    f = paths.resolve(target, must_exist=True, allow_root=False, reject_links=True)
    if paths.is_write_denied(f.rel) or not (paths.is_within(f.path, project.path) or
                                            (allow_reference and paths.is_reference(f.path))):
        raise ValueError("File is outside this project or its configured reference folders.")
    return f


class Fingerprints:
    def __init__(self):
        self.left = MAX_READ
        self.cache = {}

    def get(self, project, name, reference=False, image=False):
        r = file_in(project, name, reference)
        key = str(r.path), r.alias, image
        if key in self.cache:
            return self.cache[key]
        pre = r.path.stat()
        size = pre.st_size
        if not r.path.is_file() or size > MAX_FILE or size > self.left:
            raise ValueError("Not a regular file, or fingerprint size budget exceeded.")
        with r.path.open("rb") as stream:
            old = os.fstat(stream.fileno())
            if not stat.S_ISREG(old.st_mode) or old.st_size != size:
                raise ValueError("File changed before verification.")
            self.left -= size
            h, used = hashlib.sha256(), 0
            while used <= size:
                chunk = stream.read(min(1024 * 1024, size - used + 1))
                if not chunk:
                    break
                h.update(chunk)
                used += len(chunk)
            rec = {"path": f"@{r.alias}/{r.rel}", "root": identity(r.root), "sha256": h.hexdigest(), "bytes": size}
            if image:
                from PIL import Image, UnidentifiedImageError
                stream.seek(0)
                try:
                    with Image.open(stream, formats=("PNG", "JPEG", "WEBP")) as im:
                        if im.width * im.height > 32_000_000:
                            raise ValueError("Preview image exceeds 32 megapixels; use a crop.")
                        rec["pixels"] = list(im.size)
                        im.verify()
                except (UnidentifiedImageError, SyntaxError, Image.DecompressionBombError) as exc:
                    raise ValueError("Expected a valid PNG, JPEG or WebP comparison image.") from exc
            new = r.path.stat()
            def signature(s):
                return s.st_dev, s.st_ino, s.st_size, s.st_mtime_ns, s.st_ctime_ns
            if used != size or signature(pre) != signature(new):
                raise ValueError("File changed while fingerprinting; try again.")
        self.cache[key] = rec
        return rec


def db_path():
    return Path(config_manager.STATE_DIR) / "work-checkpoints.sqlite3"


def connect(write):
    p = db_path()
    if write:
        p.parent.mkdir(parents=True, exist_ok=True)
        con = sqlite3.connect(p, timeout=5)
        con.execute("""CREATE TABLE IF NOT EXISTS checkpoints (
          project TEXT NOT NULL, item TEXT NOT NULL, revision INTEGER NOT NULL, updated INTEGER NOT NULL,
          payload TEXT NOT NULL, PRIMARY KEY (project,item))""")
    else:
        if not p.is_file():
            return None
        con = sqlite3.connect(p.resolve().as_uri() + "?mode=ro", uri=True, timeout=5)
    return con


def read_one(p, item):
    con = connect(False)
    if con is not None:
        with closing(con):
            row = con.execute("SELECT revision,payload FROM checkpoints WHERE project=? AND item=?",
                              (identity(p.path), item)).fetchone()
            if row:
                return row[0], json.loads(row[1])
    raise ValueError("No such checkpoint in this project. Use resume_work or create a checkpoint.")


def put(p, item, expected, data):
    key = identity(p.path)
    if isinstance(expected, bool) or not isinstance(expected, int) or not 0 <= expected < 2**60:
        raise ValueError("revision must be a nonnegative integer.")
    with closing(connect(True)) as con, con:
        con.execute("BEGIN IMMEDIATE")
        row = con.execute("SELECT revision FROM checkpoints WHERE project=? AND item=?", (key, item)).fetchone()
        if expected != (row[0] if row else 0):
            raise ValueError("Checkpoint revision changed. Call resume_work before replacing it.")
        encoded = json.dumps(data, ensure_ascii=False)
        con.execute("""INSERT INTO checkpoints VALUES (?,?,?,?,?)
            ON CONFLICT(project,item) DO UPDATE SET revision=excluded.revision,updated=excluded.updated,
            payload=excluded.payload""", (key, item, expected + 1, time.time_ns(), encoded))
    return expected + 1


def save(project, item, goal, next_step, files, expected_revision):
    p = project_dir(project)
    item, goal, step = clean(item, "item", 96), clean(goal, "goal", 1000), clean(next_step, "next_step", 1000)
    if not isinstance(files, list) or not 1 <= len(files) <= MAX_SOURCES:
        raise ValueError(f"List 1 to {MAX_SOURCES} input files for this item.")
    cache = Fingerprints()
    src = [cache.get(p, f) for f in files]
    if len({(s["root"], s["path"].split("/", 1)[1]) for s in src}) != len(src):
        raise ValueError("An input file was listed twice.")
    payload = {"goal": goal, "next_step": step, "sources": src, "check": None, "saved_at": utc_now()}
    revision = put(p, item, expected_revision, payload)
    return {"item": item, "revision": revision, "status": "unverified", "next_step": step}


def compare(p, records, cache):
    issues = []
    for role, record in records:
        try:
            now = cache.get(p, record["path"], role == "before")
            if now["root"] != record["root"] or now["sha256"] != record["sha256"]:
                issues.append({"role": role, "path": record["path"], "reason": "changed"})
        except (ValueError, OSError, paths.PathError) as exc:
            reason = "missing" if isinstance(exc, FileNotFoundError) else "unavailable"
            issues.append({"role": role, "path": record["path"], "reason": reason})
    return issues


def checked(project, item, revision, kind, before, after, view, reviewed, command, exit_code, log, diff):
    p = project_dir(project)
    item = clean(item, "item", 96)
    current, data = read_one(p, item)
    if current != revision:
        raise ValueError("Checkpoint revision changed. Call resume_work.")
    cache = Fingerprints()
    if compare(p, [("source", r) for r in data["sources"]], cache):
        raise ValueError("Input changed or disappeared since checkpoint. Save a fresh checkpoint, then verify again.")
    artifacts = {}
    if kind == "visual":
        if command or log or diff or exit_code is not None:
            raise ValueError("Visual checks take before, after, view and reviewed, not test fields.")
        label = clean(view, "view (sheet, area and scale)", 240)
        for role, name in (("before", before), ("after", after)):
            if name:
                artifacts[role] = cache.get(p, name, role == "before", image=True)
        if not artifacts:
            raise ValueError("Provide at least one comparison image.")
        if len(artifacts) == 2:
            a, b = artifacts["before"], artifacts["after"]
            if a["pixels"] != b["pixels"]:
                raise ValueError("Different pixel dimensions; render comparable crops first.")
            if os.path.samefile(file_in(p, before, True).path, file_in(p, after, False).path):
                raise ValueError("Before and after must be separate files.")
        outcome = "reviewed" if len(artifacts) == 2 and reviewed else "unverified"
        check = {"kind": kind, "view": label, "outcome": outcome, "reported_review": bool(reviewed and len(artifacts) == 2)}
    elif kind == "test":
        if before or after or view or reviewed:
            raise ValueError("Test checks take a command label, exit_code, log and diff, not visual fields.")
        cmd = clean(command, "test command label (never executed)", 600)
        if type(exit_code) is not int or not -(2**31) <= exit_code < 2**32:
            raise ValueError("A recorded integer exit_code is required.")
        for role, name in (("log", log), ("diff", diff)):
            artifacts[role] = cache.get(p, name)
        if not artifacts["log"]["bytes"]:
            raise ValueError("Test log is empty.")
        if os.path.samefile(file_in(p, log, False).path, file_in(p, diff, False).path):
            raise ValueError("Log and diff must be separate files.")
        check = {"kind": kind, "command_label": cmd, "reported_exit_code": exit_code,
                 "outcome": "recorded_pass" if exit_code == 0 else "failed"}
    else:
        raise ValueError("kind must be visual or test.")
    check["artifacts"] = artifacts
    check["recorded_at"] = utc_now()
    data["check"] = check
    new = put(p, item, revision, data)
    return {"item": item, "revision": new, "status": check["outcome"]}


def resume(project, item, limit, offset):
    p = project_dir(project)
    item = clean(item, "item", 96, required=False)
    limit, offset = min(12, max(1, int(limit))), min(1_000_000, max(0, int(offset)))
    if item:
        rev, data = read_one(p, item)
        rows = [(item, rev, data)]
        total, offset = 1, 0
    else:
        rows, total = [], 0
        con = connect(False)
        if con is not None:
            with closing(con):
                k = identity(p.path)
                con.execute("BEGIN")
                total = con.execute("SELECT count(*) FROM checkpoints WHERE project=?", (k,)).fetchone()[0]
                result = con.execute("SELECT item,revision,payload FROM checkpoints WHERE project=? "
                                     "ORDER BY updated DESC,item LIMIT ? OFFSET ?", (k, limit, offset))
                rows = [(i, rev, json.loads(d)) for i, rev, d in result]
    cache = Fingerprints()
    out = []
    for key, rev, data in rows:
        check = data["check"]
        records = [("source", s) for s in data["sources"]]
        if check:
            records += list(check["artifacts"].items())
        issues = compare(p, records, cache)
        status = ("stale" if any(i["reason"] in ("changed", "missing") for i in issues) else "unverified") if issues else (
            check["outcome"] if check else "unverified")
        entry = {"item": key, "revision": rev, "goal": data["goal"], "next_step": data["next_step"], "status": status,
                 "saved_at": data.get("saved_at"), "source_versions": {s["path"]: s["sha256"] for s in data["sources"]},
                 "issues": issues}
        if check:
            entry["last_check"] = {**check, "artifacts": {
                k: {a: b for a, b in v.items() if a in ("path", "sha256", "pixels")} for k, v in check["artifacts"].items()}}
        out.append(entry)
    pending = next((e["item"] for e in out if e["status"] not in ("reviewed", "recorded_pass")), None)
    return {"project": f"@{p.alias}/{p.rel}".rstrip("/"),
            "project_file_access": "read_only" if paths.is_reference(p.path) or not runtime.has_cap("write") else "read_write",
            "reference_workspaces": [f"@{a}" for a in paths.workspaces() if a in (runtime.config.get("readonly_workspaces") or [])],
            "total": total, "items": out, "next_item_on_page": pending,
            "next_offset": offset + len(rows) if offset + len(rows) < total and not item else None}
