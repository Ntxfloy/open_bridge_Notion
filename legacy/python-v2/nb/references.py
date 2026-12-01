"""Bounded, non-executing AST lookup. Resolve a conservative subset, not full Python dispatch."""
import ast
import keyword
import os
from collections import Counter, defaultdict
from pathlib import Path

from nb import paths, textio

MAX_FILES, MAX_ENTRIES, MAX_ONE, MAX_TOTAL = 400, 18000, 512 * 1024, 8 * 1024 * 1024
MAX_NODES = 220000


class Scope:
    def __init__(self, parent, prefix, kind="module"):
        self.parent, self.prefix, self.kind = parent, prefix, kind
        self.names = defaultdict(list)
        self.star = False

    def bind(self, name, binding=None):
        self.names[name].append(binding)


def point(node, lines, attribute=False):
    line = node.end_lineno if attribute else node.lineno
    col = node.end_col_offset - len(node.attr.encode()) if attribute else node.col_offset
    return line, 1 + len(lines[line - 1].encode()[:col].decode(errors="replace"))


class Facts(ast.NodeVisitor):
    def __init__(self, mod, package, tree, text, path):
        self.mod, self.package, self.path = mod, package, path
        self.lines = text.split("\n")
        self.root = self.scope = Scope(None, mod)
        self.defs, self.events, self.calls, self.imports = defaultdict(list), [], set(), []
        self.owners = {}
        self.visit(tree)

    def visit_Call(self, n):
        self.calls.add(n.func)
        self.generic_visit(n)

    def visit_Name(self, n):
        if isinstance(n.ctx, ast.Load):
            self.events.append((n, self.scope))
        else:
            self.scope.bind(n.id)

    def visit_Attribute(self, n):
        if isinstance(n.ctx, ast.Load):
            self.events.append((n, self.scope))
        self.visit(n.value)

    def visit_Import(self, n):
        for a in n.names:
            name = a.asname or a.name.partition(".")[0]
            self.scope.bind(name, ("name", a.name if a.asname else name))

    def visit_ImportFrom(self, n):
        parts = self.package.split(".") if self.package else []
        if n.level:
            parts = parts[:len(parts) - n.level + 1] if n.level <= len(parts) else ["<outside>"]
        else:
            parts = []
        if n.module:
            parts.append(n.module)
        for a in n.names:
            if a.name == "*":
                self.scope.star = True
            else:
                full = ".".join(parts + [a.name])
                self.scope.bind(a.asname or a.name, ("name", full))
                self.imports.append((full, a))

    def target(self, n, binding):
        if isinstance(n, ast.Name):
            self.scope.bind(n.id, binding)
        else:
            self.visit(n)

    def visit_Assign(self, n):
        self.visit(n.value)
        for t in n.targets:
            self.target(t, ("expr", n.value, self.scope))

    def visit_AnnAssign(self, n):
        self.visit(n.annotation)
        if n.value:
            self.visit(n.value)
        self.target(n.target, ("typed", n.annotation, self.scope))

    def visit_NamedExpr(self, n):
        self.visit(n.value)
        self.target(n.target, None)  # scopes in comprehensions make alias inference unsafe

    def visit_Global(self, n):
        for name in n.names:
            self.scope.bind(name)

    visit_Nonlocal = visit_Global

    def visit_ExceptHandler(self, n):
        if n.name:
            self.scope.bind(n.name)
        self.generic_visit(n)

    def visit_MatchAs(self, n):
        if n.name:
            self.scope.bind(n.name)
        self.generic_visit(n)

    visit_MatchStar = visit_MatchAs

    def visit_MatchMapping(self, n):
        if n.rest:
            self.scope.bind(n.rest)
        self.generic_visit(n)

    def visit_ClassDef(self, n):
        outer = self.scope
        full = outer.prefix + "." + n.name
        self.defs[full].append((n, "class"))
        self.owners[full] = outer
        outer.bind(n.name, ("name", full))
        for e in [*n.decorator_list, *n.bases, *n.keywords]:
            self.visit(e)
        self.scope = Scope(outer if outer.kind != "class" else outer.parent, full, "class")
        for step in n.body:
            self.visit(step)
        self.scope = outer

    def _function(self, n):
        outer = self.scope
        is_lambda = isinstance(n, ast.Lambda)
        full = outer.prefix + "." + ("<lambda>" if is_lambda else n.name)
        if not is_lambda:
            self.defs[full].append((n, "method" if outer.kind == "class" else "function"))
            self.owners[full] = outer
            outer.bind(n.name, ("name", full))
            for e in n.decorator_list:
                self.visit(e)
            if n.returns:
                self.visit(n.returns)
        positional = n.args.posonlyargs + n.args.args
        args = positional + n.args.kwonlyargs + [a for a in (n.args.vararg, n.args.kwarg) if a]
        for e in n.args.defaults + [e for e in n.args.kw_defaults if e]:
            self.visit(e)
        for a in args:
            if a.annotation:
                self.visit(a.annotation)
        scope = Scope(outer if outer.kind != "class" else outer.parent, full, "function")
        # Infer receivers only for normal methods or built-in classmethod/property.
        implicit = (not is_lambda and outer.kind == "class" and
                    all(isinstance(d, ast.Name) and d.id in {"classmethod", "property"} for d in n.decorator_list))
        for a in args:
            binding = ("typed", a.annotation, outer) if a.annotation else None
            if implicit and positional and a is positional[0]:
                binding = ("object", outer.prefix)
            scope.bind(a.arg, binding)
        self.scope = scope
        for e in ([n.body] if is_lambda else n.body):
            self.visit(e)
        self.scope = outer

    visit_Lambda = visit_FunctionDef = visit_AsyncFunctionDef = _function

    def _comprehension(self, n):
        outer = self.scope
        for i, gen in enumerate(n.generators):
            self.visit(gen.iter)
            if i == 0:
                self.scope = Scope(outer if outer.kind != "class" else outer.parent, outer.prefix + ".<comp>", "function")
            self.visit(gen.target)
            for e in gen.ifs:
                self.visit(e)
        for e in ((n.key, n.value) if isinstance(n, ast.DictComp) else (n.elt,)):
            self.visit(e)
        self.scope = outer

    visit_ListComp = visit_SetComp = visit_GeneratorExp = visit_DictComp = _comprehension


class Index:
    def __init__(self, units):
        self.defs = defaultdict(list)
        self.owners = {}
        self.units = {u.mod: u for u in units}
        for u in units:
            self.owners.update(u.owners)
            for qual, occurrences in u.defs.items():
                self.defs[qual].extend(occurrences)

    def canonical(self, q, seen):
        if q in self.defs:
            parent = self.owners[q]
            if parent.star or len(self.defs[q]) != 1 or len(parent.names[q.rsplit(".", 1)[-1]]) != 1:
                return None
            return ("name", q)
        if q in self.units or len(seen) > 24:
            return ("name", q)
        # Resolve a simple package/module re-export, without importing it.
        parts = q.split(".")
        for i in range(len(parts) - 1, 0, -1):
            u = self.units.get(".".join(parts[:i]))
            if not u:
                continue
            vals = u.root.names.get(parts[i], ())
            if not u.root.star and len(vals) == 1 and vals[0] and vals[0][0] == "name":
                nxt = ".".join([vals[0][1], *parts[i + 1:]])
                if nxt != q and nxt not in seen:
                    return self.canonical(nxt, seen | {q})
            break
        return ("name", q)

    def resolve(self, n, scope, seen=frozenset()):
        if len(seen) > 32 or n in seen:
            return None
        seen = seen | {n}
        if isinstance(n, ast.Name):
            while scope is not None:
                vals = scope.names.get(n.id, ())
                if scope.star:
                    return None
                if vals:
                    if len(vals) != 1 or vals[0] is None:
                        return None
                    v = vals[0]
                    if v[0] == "object":
                        return v
                    if v[0] == "name":
                        return self.canonical(v[1], seen)
                    source = v[1]
                    if v[0] == "typed" and isinstance(source, ast.Constant) and isinstance(source.value, str):
                        if len(source.value) > 256 or not all(p.isidentifier() and not keyword.iskeyword(p)
                                                               for p in source.value.split(".")):
                            return None
                        source = ast.parse(source.value, mode="eval").body
                    target = self.resolve(source, v[2], seen)
                    if v[0] == "expr":
                        return target
                    return self.instance(target)
                scope = scope.parent
        elif isinstance(n, ast.Call):
            return self.instance(self.resolve(n.func, scope, seen))
        elif isinstance(n, ast.Attribute):
            base = self.resolve(n.value, scope, seen)
            if base:
                return self.canonical(base[1] + "." + n.attr, seen)
        return None

    def instance(self, target):
        d = self.defs.get(target[1], ()) if target and target[0] == "name" else ()
        return ("object", target[1]) if len(d) == 1 and d[0][1] == "class" else None


def find(definition_path, symbol, scan_root="", max_results=60):
    if not symbol or len(symbol) > 240 or not all(p.isidentifier() for p in symbol.split(".")):
        raise ValueError("symbol must be a dotted Python name, e.g. Writer.save.")
    definition = paths.resolve(definition_path, must_exist=True, allow_root=False, reject_links=True)
    root = paths.resolve(scan_root or f"@{definition.alias}", must_exist=True, reject_links=True)
    if (root.alias != definition.alias or not root.path.is_dir() or not paths.is_within(definition.path, root.path)
            or definition.path.suffix.lower() not in (".py", ".pyw")
            or paths.is_write_denied(root.rel) or paths.is_write_denied(definition.rel)):
        raise ValueError("Definition must be a Python file within the selected project directory.")
    cap = min(200, max(1, int(max_results)))
    prefix = [root.path.name] if (root.path / "__init__.py").is_file() else []
    src_layout = not prefix and not (root.path / "src" / "__init__.py").is_file()
    skipped, units, module_counts = Counter(), [], Counter()
    total_bytes = node_count = entries = 0

    def consume(r):
        nonlocal total_bytes, node_count
        parts = list(r.path.relative_to(root.path).with_suffix("").parts)
        if src_layout and parts[:1] == ["src"] and len(parts) > 1:
            parts = parts[1:]
        pkg_file = parts[-1] == "__init__"
        mod = ".".join(prefix + (parts[:-1] if pkg_file else parts))
        if not mod:
            return
        package = mod if pkg_file else mod.rpartition(".")[0]
        size = r.path.stat().st_size
        if size > MAX_ONE or total_bytes + size > MAX_TOTAL:
            skipped["size_limit"] += 1
            return
        with r.path.open("rb") as f:
            blob = f.read(min(MAX_ONE, MAX_TOTAL - total_bytes) + 1)
        if len(blob) != size:
            skipped["changed_during_scan"] += 1
            return
        total_bytes += len(blob)
        text = textio.doc_from_bytes(blob, r.path).text.replace("\r", "\n")
        tree = ast.parse(text)
        count = sum(1 for _ in ast.walk(tree))
        if node_count + count > MAX_NODES:
            skipped["node_limit"] += 1
            return
        node_count += count
        unit = Facts(mod, package, tree, text, r)
        units.append(unit)
        module_counts[mod] += 1

    try:
        consume(definition)
    except (SyntaxError, RecursionError, textio.TextDecodeError) as exc:
        raise ValueError("The definition file could not be parsed.") from exc
    if not units:
        raise ValueError("Definition file exceeds the index limits or has no module name.")
    target_unit = units[0]
    def onerror(_):
        skipped["unreadable"] += 1

    for dpath, dirs, files in os.walk(root.path, onerror=onerror, followlinks=False):
        entries += 1 + len(dirs) + len(files)
        if entries > MAX_ENTRIES or node_count >= MAX_NODES or total_bytes >= MAX_TOTAL or len(units) >= MAX_FILES:
            skipped["project_limit"] += 1
            break
        here = Path(dpath)
        allowed_dirs = []
        for d in dirs:
            child = here / d
            if d.startswith(".") or d in paths.DEFAULT_IGNORED_DIRS or d in {"dist", "build", "site-packages"}:
                continue
            if textio.is_link_like(child):
                continue
            try:
                paths.resolve(f"@{root.alias}/{child.relative_to(root.root).as_posix()}",
                              must_exist=True, reject_links=True)
            except (OSError, paths.PathError):
                continue
            allowed_dirs.append(d)
        dirs[:] = sorted(allowed_dirs)
        for name in sorted(files):
            path = here / name
            if name.startswith(".") or path == definition.path or path.suffix.lower() not in (".py", ".pyw"):
                continue
            rel = path.relative_to(root.root).as_posix()
            if paths.is_denied(rel) or paths.is_write_denied(rel) or textio.is_link_like(path):
                continue
            if len(units) >= MAX_FILES:
                skipped["project_limit"] += 1
                break
            try:
                f = paths.resolve(f"@{root.alias}/{rel}", must_exist=True, reject_links=True)
                if f.path.is_file():
                    consume(f)
            except paths.PathError:
                continue
            except (OSError, UnicodeError, ValueError, SyntaxError, RecursionError, textio.TextDecodeError):
                skipped["unreadable_or_syntax"] += 1
    if module_counts[target_unit.mod] != 1:
        raise ValueError("Ambiguous module name. Narrow scan_root to one Python import root.")
    ambiguous = {m for m, n in module_counts.items() if n > 1}
    if ambiguous:
        skipped["duplicate_modules"] += len(ambiguous)
        units = [u for u in units if u.mod not in ambiguous]
    idx = Index(units)
    key = target_unit.mod + "." + symbol
    defs = idx.defs.get(key, ())
    if len(defs) != 1:
        raise ValueError(f"Expected one definition of {symbol} in the given file, found {len(defs)}. Use get_outline.")
    hits, total, unresolved = [], 0, 0
    word = symbol.rsplit(".", 1)[-1]
    for u in units:
        def note(node, kind):
            nonlocal total
            total += 1
            if len(hits) < cap:
                line, column = point(node, u.lines, isinstance(node, ast.Attribute))
                hits.append({"path": u.path.display, "line": line, "column": column, "kind": kind})
        for name, node in u.imports:
            if idx.canonical(name, set()) == ("name", key):
                note(node, "import")
        for expr, scope in u.events:
            ref = idx.resolve(expr, scope)
            if ref == ("name", key):
                note(expr, "call" if expr in u.calls else "reference")
            elif ref is None and (expr.attr if isinstance(expr, ast.Attribute) else expr.id) == word:
                unresolved += 1
    return {"definition": {"path": definition.display, "symbol": symbol, "line": defs[0][0].lineno},
            "matches": hits, "matched_in_scanned_files": total, "results_truncated": total > cap,
            "files_scanned": len(units), "partial_scan": bool(skipped), "skipped": dict(skipped),
            "unresolved_same_spelling": unresolved, "scope": "static; no execution or inference of dynamic dispatch"}
