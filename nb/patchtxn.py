"""Preflight and compensating rollback for tracked file operations.

This is not a filesystem transaction: readers can see individual replacements
and abrupt process termination is outside the recovery guarantee.
"""
import hashlib
import os
from contextlib import ExitStack
from dataclasses import dataclass
from pathlib import Path
from typing import Optional

from nb import paths, textio
from nb import edit as E


@dataclass(frozen=True)
class Change:
    target: paths.Resolved
    before: Optional[bytes]
    after: Optional[bytes]
    remove_dir: bool = False


class Plan:
    MAX_ITEMS = 5000
    MAX_BYTES = 128 * 1024 * 1024

    def __init__(self):
        self.changes = []
        self.keys = set()
        self.byte_count = 0

    def add(self, target, before, after, *, remove_dir=False):
        key = os.path.normcase(str(target.path))
        if key in self.keys:
            raise E.EditError(f"Repeated path in one change: {target.display}. Combine its edits first.")
        self.byte_count += len(before or b"") + len(after or b"")
        if len(self.changes) >= self.MAX_ITEMS or self.byte_count > self.MAX_BYTES:
            raise E.EditError("Tracked batch exceeds 5000 paths or 128 MiB of combined snapshots; split the batch.")
        self.keys.add(key)
        self.changes.append(Change(target, before, after, remove_dir))

    def validate(self, hist):
        file_paths = {c.target.path for c in self.changes if not c.remove_dir}
        for c in self.changes:
            if any(parent in file_paths for parent in c.target.path.parents):
                raise E.EditError(f"A file in the same batch is a parent of {c.target.display}.")
            if c.before is not None and c.before != c.after:
                hist.require_backup(len(c.before), c.target.display)

    def version(self, patch):
        h = hashlib.sha256()
        h.update(patch.encode("utf-8", "surrogatepass"))
        for c in self.changes:
            h.update(b"\0" + os.fsencode(os.path.normcase(str(c.target.path))) + b"\0")
            h.update(b"d" if c.remove_dir else b"f")
            for data in (c.before, c.after):
                h.update(b"-" if data is None else b"+" + hashlib.sha256(data).digest())
        return h.hexdigest()

    def preview(self):
        bits, remaining = [], 48000
        for c in self.changes:
            if remaining <= 0:
                bits.append("[remaining diffs omitted: preview size limit]")
                break
            if c.remove_dir or c.before == c.after:
                continue
            old, new = c.before or b"", c.after or b""
            try:
                if len(old) + len(new) > 2 * 1024 * 1024:
                    raise textio.TextDecodeError("large file")
                snippet = E.unified_diff(textio.doc_from_bytes(old).text, textio.doc_from_bytes(new).text,
                                         c.target.rel, max_lines=60)
            except textio.TextDecodeError:
                snippet = f"[{c.target.display}: binary/large file, {len(old)} -> {len(new)} bytes]"
            if len(snippet) > remaining:
                snippet = snippet[:remaining] + "\n[diff truncated]"
            remaining -= len(snippet)
            bits.append(snippet)
        return textio.for_display("\n".join(bits))

    @staticmethod
    def _same(c, expected):
        r = c.target
        current = paths.resolve(f"@{r.alias}/{r.rel}", write=True, allow_root=False, reject_links=True)
        if current.path != r.path:
            return False
        if c.remove_dir:
            return r.path.is_dir() if expected == "directory" else not r.path.exists()
        try:
            st = r.path.stat()
        except FileNotFoundError:
            return expected is None
        return expected is not None and r.path.is_file() and st.st_size == len(expected) and r.path.read_bytes() == expected

    def apply(self, hist, file_lock, name, summary):
        self.validate(hist)
        batch = hist.begin(name, summary)
        planned, completed, created = [], [], []
        with ExitStack() as locks:
            for c in sorted(self.changes, key=lambda c: os.path.normcase(str(c.target.path))):
                locks.enter_context(file_lock(c.target.path))
            # Save *all* before-images before changing the first file.
            for c in self.changes:
                if not self._same(c, "directory" if c.remove_dir else c.before):
                    raise E.EditError(f"{c.target.display} changed while planning; read it again.")
                if c.remove_dir:
                    batch.record_rmdir(c.target.path, c.target.display)
                elif c.before != c.after:
                    batch.record(c.target.path, c.target.display, c.before, c.after, require_backup=True)
                else:
                    continue
                planned.append((c, batch.entries[-1]))

            def parents(r):
                missing = []
                p = r.path.parent
                while not p.exists():
                    if p == r.root or not paths.is_within(p, r.root):
                        raise E.EditError(f"Workspace for {r.display} disappeared.")
                    missing.append(p)
                    p = p.parent
                for p in reversed(missing):
                    try:
                        p.mkdir()
                    except FileExistsError:
                        if not p.is_dir():
                            raise
                    else:
                        created.append((p, {"kind": "mkdir", "abs": str(p), "display": paths.display_for(p)}))

            try:
                for c, rec in planned:
                    if not self._same(c, "directory" if c.remove_dir else c.before):
                        raise E.EditError(f"{c.target.display} changed before write; retry from a fresh preview.")
                    if c.remove_dir:
                        textio.remove_dir(c.target.path)
                    elif c.after is None:
                        textio.remove_file(c.target.path)
                    else:
                        parents(c.target)
                        textio.atomic_write(c.target.path, c.after)
                    completed.append((c, rec))
                batch.entries[:0] = [rec for _, rec in created]
                return batch.commit()
            except Exception as original:
                # Never replace a later external edit during rollback. Retain recovery records on failure.
                outstanding = []
                for c, rec in reversed(completed):
                    try:
                        if not self._same(c, c.after):
                            raise E.EditError("contents changed after our write")
                        if c.remove_dir:
                            c.target.path.mkdir()
                        elif c.before is None:
                            textio.remove_file(c.target.path)
                        else:
                            textio.atomic_write(c.target.path, c.before)
                    except Exception:
                        outstanding.append(rec)
                for p, rec in reversed(created):
                    try:
                        p.rmdir()
                    except FileNotFoundError:
                        pass
                    except OSError:
                        outstanding.append(rec)
                if outstanding:
                    batch.entries = list(reversed(outstanding))
                    batch.summary = "Incomplete rollback: " + summary
                    names = ", ".join(r["display"] for r in batch.entries)
                    try:
                        bid = batch.commit()
                    except Exception as journal_error:
                        raise E.EditError(f"Incomplete rollback for {names}; recovery journal failed: {journal_error}") from original
                    raise E.EditError(f"Incomplete rollback for {names}; inspect change #{bid} before retrying.") from original
                raise
