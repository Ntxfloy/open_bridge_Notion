"""2.1 bridge extensions. Install once during startup, before FastMCP registers the tool catalog.
The dashboard and existing editing commands share the original module's journal, lock map and path policy.
No source files are patched or generated at runtime.
"""
import fnmatch
import functools
import inspect
import json
import os
import re
import threading
from pathlib import Path
from typing import Annotated, List, Literal, Optional

from pydantic import Field
from nb import checkpoints, kompas, paths, references, runtime, textio, tools
from nb import edit as E
from nb.patchtxn import Plan

_EXTENSIONS = []
_base_write_file = tools.write_file
_base_status = tools.get_status
_base_summary = tools._summ


def extension(cap, title, **options):
    def declare(fn):
        _EXTENSIONS.append((fn, cap, title, options))
        return fn
    return declare


def file_lock(p: Path):
    key = os.path.normcase(str(p))
    with tools._locks_guard:
        return tools._locks.setdefault(key, threading.RLock())


def _write(r: paths.Resolved, doc: Optional[textio.TextDoc], new_text: str, tool_name: str, summary: str, encoding: str = ""):
    """Encode + backup + atomic write. Returns (change_id or None, bytes)."""
    base = doc if doc is not None else textio.new_doc(r.path, encoding)
    data = textio.encode(base, new_text, encoding if doc is not None else "")
    plan = Plan()
    plan.add(r, doc.raw if doc is not None else None, data)
    return plan.apply(tools.HIST, file_lock, tool_name, summary), data


def _check_version(doc, expected_version):
    if expected_version and doc is None:
        raise E.EditError("The previously read file no longer exists. Nothing was written.")
    if expected_version and doc is not None and doc.version != expected_version.strip():
        raise E.EditError(f"File changed since you read it (version {doc.version}, expected {expected_version}). "
                          "Read it again before editing.")


def _py_search(r, query, regex, case, context, limit, glob, include_ignored):
    flags = re.IGNORECASE if case == "insensitive" or (case == "smart" and query == query.lower()) else 0
    try:
        rx = re.compile(query if regex else re.escape(query), flags)
    except re.error:
        rx = re.compile(re.escape(query), flags)
    out = []
    for f in (tools._walk_files(r.root, r.path, include_ignored) if r.path.is_dir() else [r.rel]):
        if glob:
            exclude = glob.startswith("!")
            pattern = glob[1:] if exclude else glob
            subject = f if "/" in pattern else f.rsplit("/", 1)[-1]
            if fnmatch.fnmatchcase(subject, pattern) == exclude:
                continue
        p = r.root / f
        try:
            if p.stat().st_size > 20 * 1024 * 1024:
                continue
            doc = textio.read_doc(p)
        except (OSError, textio.TextDecodeError):
            continue
        ls = doc.text.split("\n")
        for i, line in enumerate(ls):
            if rx.search(line):
                for j in range(max(0, i - context), min(len(ls), i + context + 1)):
                    sep = ":" if j == i else "-"
                    out.append(f"{f}{sep}{j + 1}{sep}{ls[j][:300]}")
                if len(out) >= limit:
                    return out
    return out


def _plan_file_deletion(plan, r):
    if not r.path.is_file():
        raise ValueError(f"{r.display} is not a regular file.")
    size = r.path.stat().st_size
    tools.HIST.require_backup(size, r.display)
    if plan.byte_count + size > plan.MAX_BYTES:
        raise ValueError("Tracked batch exceeds 128 MiB; split the batch.")
    plan.add(r, r.path.read_bytes(), None)


@extension("write", "Apply patch (multi-file)", destructive=True)
def apply_patch(patch: Annotated[str, Field(description="Unified diff or '*** Begin Patch' with file sections and hunks")],
                dry_run: bool = False, expected_preview: str = "") -> str:
    """Apply one tracked patch (add, change, rename, delete). Preflight all files and roll back on write failure.
    dry_run shows proposed changes without writing. Pass its preview_version as expected_preview to reject stale
    previews. One undo_change reverts a successful patch. Not a crash-proof filesystem transaction."""
    fps = E.parse_patch(patch)
    plan, report = Plan(), []
    for fp in fps:
        if fp.kind == "add":
            r = paths.resolve(fp.path, write=True, allow_root=False, reject_links=True)
            if r.path.exists():
                raise FileExistsError(f"{r.display} already exists (patch tries to add it).")
            plan.add(r, None, textio.encode(textio.new_doc(r.path), E.norm_newlines(fp.content)))
            report.append(f"add    {r.display} (+{fp.content.count(chr(10))})")
        elif fp.kind == "delete":
            r = paths.resolve(fp.path, write=True, must_exist=True, allow_root=False, reject_links=True)
            _plan_file_deletion(plan, r)
            report.append(f"delete {r.display}")
        else:
            r = paths.resolve(fp.path, write=True, must_exist=True, allow_root=False, reject_links=True)
            doc = tools._load_doc(r)
            res = E.apply_hunks(doc.text, fp.hunks, r.display) if fp.hunks else E.EditResult(doc.text)
            dst = paths.resolve(fp.new_path, write=True, allow_root=False, reject_links=True) if fp.new_path else None
            if dst and dst.path.exists():
                raise FileExistsError(f"Rename target {dst.display} already exists.")
            data = textio.encode(doc, res.text)
            if dst:
                plan.add(dst, None, data)
                plan.add(r, doc.raw, None)
            else:
                plan.add(r, doc.raw, data)
            a, d = E.diffstat(doc.text, res.text)
            report.append(f"update {r.display}{(' -> ' + dst.display) if dst else ''} (+{a} -{d})" +
                          (f"  [{'; '.join(n for n in res.notes if '[' in n)}]" if any('[' in n for n in res.notes) else ""))
            report += [f"  warning: {w}" for w in res.warnings] + ["  " + w for w in tools._extra_warnings(r, doc.text, res.text)]
    plan.validate(tools.HIST)
    if dry_run or expected_preview:
        version = plan.version(patch)
        if expected_preview and expected_preview != version:
            raise E.EditError("Patch or target contents changed since preview. Nothing was written; request a new dry_run.")
        if dry_run:
            return f"DRY RUN (nothing written)\npreview_version: {version}\n" + "\n".join(report) + "\n\n" + plan.preview()
    cid = plan.apply(tools.HIST, file_lock, "apply_patch", f"{len(fps)} file section(s)")
    return "Patch applied" + tools._change_note(cid) + ":\n" + "\n".join(report)


@extension("write", "Delete (recoverable)", destructive=True)
def delete_path(path: str, recursive: Annotated[bool, Field(description="Required to delete a non-empty folder")] = False) -> str:
    """Delete a file or folder. Contents are backed up first, so undo_change restores them."""
    r = paths.resolve(path, write=True, must_exist=True, allow_root=False, reject_links=True)
    plan = Plan()
    if r.path.is_dir():
        if not recursive and next(r.path.iterdir(), None) is not None:
            raise ValueError(f"{r.display} is not empty. Pass recursive=true to delete it.")
        folders = []

        def resolve_child(p):
            if textio.is_link_like(p):
                raise ValueError(f"Refused: a link inside {r.display} cannot be restored as a link.")
            return paths.resolve(f"@{r.alias}/{p.relative_to(r.root).as_posix()}", write=True,
                                 must_exist=True, allow_root=False, reject_links=True)

        def walk_error(exc):
            raise exc

        for dp, dn, fn in os.walk(r.path, onerror=walk_error, followlinks=False):
            d = Path(dp)
            folders.append(resolve_child(d))
            if len(plan.changes) + len(folders) + len(fn) > plan.MAX_ITEMS:
                raise ValueError("Tracked deletion exceeds 5000 paths.")
            for name in dn:
                resolve_child(d / name)
            for name in fn:
                _plan_file_deletion(plan, resolve_child(d / name))
        count = len(plan.changes)
        for folder in reversed(folders):
            plan.add(folder, None, None, remove_dir=True)
        msg = f"Deleted folder {r.display} ({count} files backed up)"
    else:
        _plan_file_deletion(plan, r)
        msg = f"Deleted {r.display}"
    cid = plan.apply(tools.HIST, file_lock, "delete_path", r.display)
    return msg + tools._change_note(cid)


@extension("write", "Save work checkpoint", destructive=False)
def save_checkpoint(item: str, goal: str, next_step: str, files: List[str], project: str = ".",
                    expected_revision: int = 0) -> str:
    """Save a named local handoff with 1-12 input file fingerprints, after editing but BEFORE running a check.
    Use revision 0 for a new item; to replace it pass the current revision from resume_work.
    Replacing clears previous verification; does not change any project file. No secrets or chat transcripts."""
    return json.dumps(checkpoints.save(project, item, goal, next_step, files, expected_revision), ensure_ascii=False)


@extension("write", "Attach verification to checkpoint", destructive=False)
def record_check(item: str, revision: int, kind: Literal["visual", "test"], project: str = ".",
                 before: str = "", after: str = "", view: str = "", reviewed: bool = False,
                 command_label: str = "", exit_code: Optional[int] = None, log: str = "", diff: str = "") -> str:
    """Record evidence IF the checkpoint's inputs are still current. Never runs a command.
    visual: before/after images and a named sheet, crop and scale; mark reviewed ONLY after actual inspection.
    An incomplete pair is unverified. test: command label, observed exit code, distinct log and diff files.
    Results are reported, not independently certified. Obtain the revision from save_checkpoint or resume_work."""
    return json.dumps(checkpoints.checked(project, item, revision, kind, before, after, view, reviewed,
                                          command_label, exit_code, log, diff), ensure_ascii=False)


@extension("read", "Resume project work", ro=True, idempotent=True)
def resume_work(project: str = ".", item: str = "", limit: int = 6, offset: int = 0) -> str:
    """Resume in a fresh chat: return goal, next step, versions, previous check and current evidence status.
    Rehash the named files; changed/missing evidence never counts as verified. No actions are run or replayed.
    Omit item for a recent-first page. Follow next_offset for older items; next_item_on_page is a suggestion."""
    return json.dumps(checkpoints.resume(project, item, limit, offset), ensure_ascii=False)


@extension("read", "Find Python references", ro=True, idempotent=True)
def find_references(definition_path: str, symbol: str, scan_root: str = "", max_results: int = 60) -> str:
    """List statically resolved Python references to a function, class or dotted method in definition_path.
    Resolves common imports, aliases, constructors, annotated arguments and self/cls; excludes comments/strings.
    Reports path, line, column, type and incomplete coverage. No imports or execution of project code.
    Set scan_root to the project's Python import root if source roots overlap."""
    return json.dumps(references.find(definition_path, symbol, scan_root, max_results), ensure_ascii=False)


@extension("write", "Write file", destructive=True)
def write_file(path: str, content: str, mode: Literal["rewrite", "append", "create"] = "rewrite",
               encoding: str = "", expected_version: str = "", force: bool = False) -> str:
    """Create, rewrite or append using the tracked writer. An unknown mode never overwrites a file."""
    if mode not in ("rewrite", "append", "create"):
        raise ValueError("mode must be rewrite, append, or create; nothing was written.")
    return _base_write_file(path, content, mode=mode, encoding=encoding, expected_version=expected_version, force=force)


@extension("read", "Bridge status", ro=True, idempotent=True)
def get_status() -> str:
    """Bridge capabilities, versions, reference policy and next-session tools."""
    refs = sorted(a for a in paths.workspaces() if a in (runtime.config.get("readonly_workspaces") or []))
    result = _base_status() + "\nTo continue work in a new chat: resume_work(project=...)."
    if refs:
        result += "\n[READ-ONLY REFERENCE] " + ", ".join("@" + a for a in refs)
    return result + "\nOptional native CAD: kompas_status()"


def _protect(name, fn):
    """Preserve the MCP signature while checking policy before any old command starts."""
    def preflight(args, kwargs):
        bound = inspect.signature(fn).bind(*args, **kwargs)
        bound.apply_defaults()
        a = bound.arguments
        if name in {"git_add", "git_restore"}:
            for path in a["paths"]:
                r = paths.resolve(path)
                paths.guard_reference_write(tools.gitops.top_for(tools._existing_dir(r.path)))
        elif name in {"git_commit", "git_branch"} and (name != "git_branch" or a["action"] != "list"):
            r, _, _ = tools._git_ctx(a["repo_path"])
            paths.guard_reference_write(tools.gitops.repo_root(r))
        elif name == "latex_build":
            r = paths.resolve(a["main_file"], must_exist=True)
            paths.guard_reference_write(r.path.parent)
    def gate():
        if (name in {"run_command", "start_process", "send_process_input", "latex_build"}
                and runtime.config.get("readonly_workspaces") and runtime.config.get("allow_programs_with_readonly_workspaces") is not True):
            raise ValueError("Reference folders are enabled. General programs are disabled unless OS permissions are configured.")
    if inspect.iscoroutinefunction(fn):
        @functools.wraps(fn)
        async def guarded(*args, **kwargs):
            gate()
            if runtime.config.get("readonly_workspaces"):
                preflight(args, kwargs)
            return await fn(*args, **kwargs)
    else:
        @functools.wraps(fn)
        def guarded(*args, **kwargs):
            gate()
            if runtime.config.get("readonly_workspaces"):
                preflight(args, kwargs)
            return fn(*args, **kwargs)
    return guarded


def install():
    if getattr(tools, "_extensions_21", False):
        return tools
    # Existing edit_file/edit_lines/replace_symbol call these shared hooks at execution time.
    tools.file_lock, tools._write = file_lock, _write
    tools._py_search, tools._check_version = _py_search, _check_version
    sensitive = {"goal", "next_step", "command_label", "view", "old_text", "new_text"}
    tools._summ = lambda args: _base_summary({k: ("<redacted>" if k in sensitive else v) for k,v in args.items()})
    protected = {"run_command": ("exec", "Run command", True, True), "start_process": ("exec", "Start process", True, True),
                 "send_process_input": ("exec", "Send input", True, False), "latex_build": ("exec", "Build LaTeX", False, False),
                 "git_add": ("git_write", "git add", False, False), "git_restore": ("git_write", "git restore", True, False),
                 "git_commit": ("git_write", "git commit", False, False), "git_branch": ("git_write", "git branch", False, False)}
    replacement = {fn.__name__ for fn,*_ in _EXTENSIONS} | set(protected)
    tools._TOOLS[:] = [r for r in tools._TOOLS if r[0] not in replacement]
    for fn, cap, title, options in _EXTENSIONS:
        setattr(tools, fn.__name__, tools.tool(cap, title, **options)(fn))
    for name, (cap, title, destructive, external) in protected.items():
        fn = _protect(name, getattr(tools, name))
        setattr(tools, name, tools.tool(cap, title, destructive=destructive, open_world=external,
                                        idempotent=(name == "git_add"))(fn))
    kompas.install(tools.tool, lambda: (tools.HIST, file_lock))
    tools._extensions_21 = True
    return tools
