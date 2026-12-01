"""The seven defects from the initial audit plus two successful controls, on temporary files."""
import difflib
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import config_manager
from nb import edit, history, latex, runtime, tools
from nb.bridge_api import install
install()


class BridgeRegressionTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix='nb-regression-')
        self.addCleanup(tmp.cleanup)
        self.ws = Path(tmp.name) / 'project'
        self.ws.mkdir()
        cfg = config_manager.default_config()
        cfg.update(mode='developer', workspaces={'main': str(self.ws)}, default_workspace='main')
        cfg['backups']['max_file_mb'] = 1
        self.hist = history.History(Path(tmp.name) / 'state')
        for m in (patch.object(runtime, 'config', cfg), patch.object(tools, 'HIST', self.hist), patch.object(tools, 'RG', '')):
            m.start()
            self.addCleanup(m.stop)

    def make(self, name, content):
        f = self.ws / name
        f.write_bytes(content)
        return f

    @staticmethod
    def change_two(first_old, first_new, second_old, second_new):
        return '\n'.join(('*** Begin Patch', '*** Update File: a.txt', '@@', '-' + first_old, '+' + first_new,
                          '*** Update File: b.txt', '@@', '-' + second_old, '+' + second_new, '*** End Patch'))

    def test_control_valid_patch_is_one_undoable_change(self):
        a = self.make('a.txt', b'old A\n')
        b = self.make('b.txt', b'old B\n')
        tools.apply_patch(self.change_two('old A','new A','old B','new B'))
        self.assertEqual((a.read_bytes(), b.read_bytes()), (b'new A\n', b'new B\n'))
        changes = self.hist.list()
        self.assertEqual(len(changes), 1)
        self.hist.undo(changes[0]['id'])
        self.assertEqual((a.read_bytes(), b.read_bytes()), (b'old A\n', b'old B\n'))

    def test_control_small_delete_can_be_undone(self):
        f = self.make('small.txt', b'original\n')
        tools.delete_path(f.name)
        self.assertFalse(f.exists())
        self.hist.undo()
        self.assertEqual(f.read_bytes(), b'original\n')

    def test_encoding_error_in_second_file_leaves_batch_untouched(self):
        a = self.make('a.txt', b'old A\n')
        orig = 'Привет\n'.encode('cp1251')
        b = self.make('b.txt', orig)
        with self.assertRaises(ValueError):
            tools.apply_patch(self.change_two('old A','new A','Привет','Привет 🙂'))
        self.assertEqual((a.read_bytes(), b.read_bytes()), (b'old A\n', orig))
        self.assertEqual(self.hist.list(), [])

    def test_oversize_recoverable_delete_refuses_or_undo_restores(self):
        data = b'a' * (1024 * 1024 + 1)
        f = self.make('large.bin', data)
        with self.assertRaises(history.HistoryError):
            tools.delete_path(f.name)
        self.assertEqual(f.read_bytes(), data)

    def test_invalid_write_mode_must_not_overwrite(self):
        f = self.make('notes.txt', b'original notes\n')
        with self.assertRaises(ValueError):
            tools.write_file(f.name, 'new line\n', mode='apend')
        self.assertEqual(f.read_bytes(), b'original notes\n')

    def test_zero_context_unified_diff_inserts_after_anchor(self):
        before, after = 'A\nB\n', 'A\nX\nB\n'
        diff = ''.join(difflib.unified_diff(before.splitlines(True), after.splitlines(True), 'a/x.txt', 'b/x.txt', n=0))
        fp, = edit.parse_patch(diff)
        self.assertEqual(edit.apply_hunks(before, fp.hunks, fp.path).text, after)

    def test_failed_latex_build_must_not_report_old_pdf_as_success(self):
        main = self.make('main.tex', b'\\documentclass{article}\n')
        self.make('main.pdf', b'%PDF-1.4\n% old\n%%EOF\n')
        self.make('main.log', b'Output written on main.pdf (1 page, 500 bytes).\n')
        with patch.object(latex.shutil, 'which', side_effect=lambda exe: 'latexmk' if exe == 'latexmk' else None), patch.object(latex, '_run', return_value=(1, 'build failed')) as compiler:
            result = latex.build(main)
        compiler.assert_called_once()
        self.assertFalse(result['ok'])
        self.assertIsNone(result['pdf'])

    def test_local_edit_preserves_mixed_endings_outside_changed_line(self):
        f = self.make('mixed.txt', b'first\r\nsecond\nthird\r\n')
        tools.edit_file(f.name, old_text='third', new_text='THIRD')
        self.assertEqual(f.read_bytes(), b'first\r\nsecond\nTHIRD\r\n')

    def test_python_search_honours_exclusion_glob(self):
        self.make('app.js', b'let needle = 1;\n')
        self.make('app.min.js', b'let needle=1;\n')
        result = tools.search_code('needle', glob='!*.min.js', regex=False)
        self.assertIn('app.js:', result)
        self.assertNotIn('app.min.js:', result)
