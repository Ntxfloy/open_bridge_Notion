import json
import tempfile
import textwrap
import unittest
from pathlib import Path
from unittest.mock import patch

import config_manager
from nb import references as refs, runtime, tools
from nb.bridge_api import install
install()


class References(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.root = Path(t.name)
        cfg = config_manager.default_config()
        cfg.update(workspaces={"demo": t.name}, default_workspace="demo")
        p = patch.object(runtime, "config", cfg)
        p.start()
        self.addCleanup(p.stop)

    def put(self, name, text):
        f = self.root / name
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text(textwrap.dedent(text).lstrip("\n"), encoding="utf-8")
        return f

    def find(self, name, symbol, **kw):
        return json.loads(tools.find_references(name, symbol, **kw))

    def test_aliases_self_cls_receiver_and_same_named_class(self):
        self.put("model.py", """
            class A:
                def update(self): pass
                def do_it(self): self.update()
                @classmethod
                def cls_action(cls): cls.update(None)
            class B:
                def update(self): pass
                def do_it(self): self.update()
        """)
        self.put("run.py", """
            from model import A as First, B
            import model as m
            named = First()
            named.update()
            m.A().update()
            B().update()
            def known(x: First): x.update()
            def unknown(x): x.update()
        """)
        result = self.find("model.py", "A.update")
        points = {(r["path"], r["line"]) for r in result["matches"]}
        self.assertEqual(points, {("model.py", 3), ("model.py", 5), ("run.py", 4), ("run.py", 5), ("run.py", 7)})
        self.assertEqual(result["unresolved_same_spelling"], 1)

    def test_import_function_alias_comments_strings_and_shadowing(self):
        self.put("calc.py", "def area(): return 1\n")
        self.put("use.py", """
            from calc import area as measure
            measure()
            def unrelated(measure): return measure()
            # measure()
            note = "measure()"
            def function_with_assignment():
                measure = lambda: 4
                return measure()
        """)
        res = self.find("calc.py", "area")
        self.assertEqual([(h["line"], h["kind"]) for h in res["matches"]], [(1, "import"), (2, "call")])

    def test_relative_import_and_reexport_in_src_layout(self):
        self.put("src/pack/core.py", "class Engine:\n    def run(self): pass\n")
        self.put("src/pack/__init__.py", "from .core import Engine as Motor\n")
        self.put("src/pack/consumer.py", "from . import Motor\nMotor().run()\n")
        self.put("app.py", "from pack import Motor as M\nM().run()\n")
        r = self.find("src/pack/core.py", "Engine.run")
        self.assertEqual({e["path"] for e in r["matches"]}, {"src/pack/consumer.py", "app.py"})

    def test_lexical_scopes_comprehension_lambda_and_staticmethod(self):
        self.put("lib.py", """
            def target(): return 1
            class C:
                def action(self): return 1
                @staticmethod
                def not_a_receiver(self): return self.action()
        """)
        self.put("use.py", """
            from lib import target
            a = (lambda target: target())(str)
            b = [target() for target in [int]]
            c = target()
        """)
        self.assertEqual([h["line"] for h in self.find("lib.py", "target")["matches"]], [1, 4])
        r = self.find("lib.py", "C.action")
        self.assertEqual((len(r["matches"]), r["unresolved_same_spelling"]), (0, 1))

    def test_invalid_file_marks_coverage_partial_and_caps_reported(self):
        self.put("base.py", "def task(): return 2\ntask()\ntask()\n")
        self.put("other.py", "def broken(:")
        r = self.find("base.py", "task", max_results=1)
        self.assertEqual(len(r["matches"]), 1)
        self.assertTrue(r["results_truncated"])
        self.assertTrue(r["partial_scan"])
        self.assertEqual(r["skipped"]["unreadable_or_syntax"], 1)

    def test_no_execution_and_skips_protected_or_generated_folders(self):
        marker = self.root / "unexpected.txt"
        self.put("app.py", "def main(): pass\n")
        self.put("consumer.py", f"from app import main\nopen({str(marker)!r}, 'w').close()\nmain()\n")
        self.put(".venv/tests.py", "from app import main\nmain()\n")
        self.put("private/tool.py", "from app import main\nmain()\n")
        runtime.config["extra_deny_globs"] = ["private"]
        result = self.find("app.py", "main")
        self.assertEqual({h["path"] for h in result["matches"]}, {"consumer.py"})
        self.assertFalse(marker.exists())

    def test_cyrillic_columns_are_editor_columns(self):
        self.put("ui.py", "def найти(): pass\nтекст = 0; найти()\n")
        h, = self.find("ui.py", "найти")["matches"]
        self.assertEqual((h["line"], h["column"]), (2, 12))

    def test_overridden_export_and_opaque_forward_annotation_do_not_create_matches(self):
        self.put("library.py", "def f(): pass\nf = print\nclass A:\n    def same(self): pass\n")
        self.put("client.py", "from library import f\nf()\ndef odd(x: 'class'): x.same()\n")
        self.assertEqual(self.find("library.py", "f")["matched_in_scanned_files"], 0)
        self.assertEqual(self.find("library.py", "A.same")["unresolved_same_spelling"], 1)

    def test_cr_only_source_coordinates(self):
        (self.root / "old.py").write_bytes(b"def example(): pass\rexample()\r")
        h, = self.find("old.py", "example")["matches"]
        self.assertEqual((h["line"], h["column"]), (2, 1))

    def test_bad_target_and_duplicate_definition_are_explicit(self):
        self.put("x.py", "def fn(): pass\ndef fn(): pass\n")
        with self.assertRaisesRegex(ValueError, "found 2"):
            self.find("x.py", "fn")
        with self.assertRaisesRegex(ValueError, "found 0"):
            self.find("x.py", "other")

    def test_file_count_limit_never_claims_complete(self):
        self.put("m.py", "def f(): return 0\n")
        for i in range(3):
            self.put(f"child{i}.py", "from m import f\nf()\n")
        with patch.object(refs, "MAX_FILES", 2):
            r = self.find("m.py", "f")
        self.assertTrue(r["partial_scan"])
        self.assertEqual(r["files_scanned"], 2)
