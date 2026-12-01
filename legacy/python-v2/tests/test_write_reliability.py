import codecs
import difflib
import random
import re
import shutil
import tempfile
import threading
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from unittest.mock import patch

import config_manager
from nb import edit, history, latex, paths, runtime, textio, tools
from nb.patchtxn import Plan
from nb.bridge_api import install
install()


def update(path, old, new):
    return f'*** Update File: {path}\n@@\n-{old}\n+{new}'


def patch_of(*sections):
    return '*** Begin Patch\n' + '\n'.join(sections) + '\n*** End Patch'


class WriteReliability(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory(prefix='bridge-write-')
        self.addCleanup(t.cleanup)
        self.root = Path(t.name) / 'project'; self.root.mkdir()
        self.state = Path(t.name) / 'state'; self.hist = history.History(self.state)
        cfg = config_manager.default_config()
        cfg.update(mode='developer', workspaces={'demo':str(self.root)}, default_workspace='demo')
        for obj, key, v in ((runtime,'config',cfg),(tools,'HIST',self.hist),(tools,'RG','')):
            m=patch.object(obj,key,v); m.start(); self.addCleanup(m.stop)

    def put(self, name, data=b'old\n'):
        p=self.root/name; p.parent.mkdir(exist_ok=True,parents=True); p.write_bytes(data); return p

    def together(self):
        return patch_of(update('a.txt','old','new'),update('b.txt','old','new'))

    def test_write_failure_rolls_back_and_leaves_no_change_record(self):
        a,b=self.put('a.txt'),self.put('b.txt'); write=textio.atomic_write
        def flaky(p,d):
            if p==b: raise PermissionError('file in use')
            write(p,d)
        with patch.object(textio,'atomic_write',side_effect=flaky), self.assertRaises(PermissionError): tools.apply_patch(self.together())
        self.assertEqual((a.read_bytes(),b.read_bytes()),(b'old\n',b'old\n')); self.assertEqual(self.hist.list(),[])

    def test_rollback_failure_leaves_an_accurate_undo_record(self):
        a,b=self.put('a.txt'),self.put('b.txt'); write=textio.atomic_write
        def flaky(p,d):
            if p==b or (p==a and d==b'old\n'): raise PermissionError('locked')
            write(p,d)
        with patch.object(textio,'atomic_write',side_effect=flaky), self.assertRaisesRegex(edit.EditError,'Incomplete rollback'):
            tools.apply_patch(self.together())
        self.assertEqual(a.read_bytes(),b'new\n'); change,=self.hist.list()
        self.assertEqual([e['display'] for e in change['entries']],['a.txt'])
        history.History(self.state).undo(change['id']); self.assertEqual((a.read_bytes(),b.read_bytes()),(b'old\n',b'old\n'))

    def test_journal_write_error_rolls_back_no_phantom_change(self):
        a,b=self.put('a.txt'),self.put('b.txt')
        with patch.object(self.hist,'_append',side_effect=OSError('disk full')), self.assertRaises(OSError): tools.apply_patch(self.together())
        self.assertEqual((a.read_bytes(),b.read_bytes()),(b'old\n',b'old\n')); self.assertEqual(self.hist.list(),[])

    def test_backup_write_error_never_starts_deletion(self):
        a,b=self.put('dir/a'),self.put('dir/b',b'B'); original=self.hist.put_blob
        def fail(d):
            if d==b'B': raise OSError('backup unavailable')
            return original(d)
        with patch.object(self.hist,'put_blob',side_effect=fail), self.assertRaises(OSError): tools.delete_path('dir',recursive=True)
        self.assertEqual((a.read_bytes(),b.read_bytes()),(b'old\n',b'B')); self.assertEqual(self.hist.list(),[])

    def test_whole_directory_is_preflighted(self):
        runtime.config['backups']['max_file_mb']=1
        a,b=self.put('dir/a.txt'),self.put('dir/b.bin',b'X'*(1024*1024+1))
        with self.assertRaises(history.HistoryError): tools.delete_path('dir',recursive=True)
        self.assertEqual(a.read_bytes(),b'old\n'); self.assertEqual(b.stat().st_size,1024*1024+1); self.assertEqual(self.hist.list(),[])

    def test_disabled_backups_refuse_tracked_replacement_and_delete(self):
        a=self.put('a.txt'); runtime.config['backups']['enabled']=False
        for op in (lambda:tools.delete_path('a.txt'),lambda:tools.apply_patch(patch_of(update('a.txt','old','new')))):
            with self.assertRaises(history.HistoryError): op()
        self.assertEqual(a.read_bytes(),b'old\n'); self.assertEqual(self.hist.list(),[])

    def test_recursive_delete_undo_restores_empty_dirs_and_can_redo(self):
        a=self.put('tree/sub/file',b'\0binary'); empty=self.root/'tree/empty'; empty.mkdir()
        tools.delete_path('tree',recursive=True); self.assertFalse((self.root/'tree').exists())
        _,uid,_,_=self.hist.undo(); self.assertEqual(a.read_bytes(),b'\0binary'); self.assertTrue(empty.is_dir())
        self.hist.undo(uid); self.assertFalse((self.root/'tree').exists())

    def test_preview_includes_add_delete_and_has_no_side_effects(self):
        f=self.put('old.txt',b'old content\n'); proposal=patch_of('*** Delete File: old.txt','*** Add File: new/sub/f.txt\n+new content')
        seen=tools.apply_patch(proposal,dry_run=True); self.assertIn('-old content',seen); self.assertIn('+new content',seen)
        self.assertTrue(f.exists()); self.assertFalse((self.root/'new').exists()); self.assertEqual(list(self.hist.blobs.rglob('*.z')),[]); self.assertEqual(self.hist.list(),[])
        version=re.search(r'preview_version: ([0-9a-f]{64})',seen).group(1)
        tools.apply_patch(proposal,expected_preview=version); self.hist.undo(); self.assertEqual(f.read_bytes(),b'old content\n'); self.assertFalse((self.root/'new').exists())

    def test_stale_preview_preserves_edit_outside_hunk(self):
        a=self.put('a.txt',b'old\nheader\n'); proposal=patch_of(update('a.txt','old','new'))
        token=tools.apply_patch(proposal,dry_run=True).split('preview_version: ')[1].splitlines()[0]
        a.write_bytes(b'old\nchanged in editor\n')
        with self.assertRaisesRegex(edit.EditError,'since preview'): tools.apply_patch(proposal,expected_preview=token)
        self.assertEqual(a.read_bytes(),b'old\nchanged in editor\n'); self.assertEqual(self.hist.list(),[])

    def test_preview_is_bound_to_patch_contents(self):
        a=self.put('a.txt'); proposal=patch_of(update('a.txt','old','new'))
        token=tools.apply_patch(proposal,dry_run=True).split('preview_version: ')[1].splitlines()[0]
        with self.assertRaises(edit.EditError): tools.apply_patch(proposal.replace('+new','+different'),expected_preview=token)
        self.assertEqual(a.read_bytes(),b'old\n')

    def test_duplicate_target_is_not_applied_twice(self):
        a=self.put('a.txt')
        with self.assertRaises(edit.EditError): tools.apply_patch(patch_of(update('a.txt','old','one'),update('a.txt','old','two')))
        self.assertEqual(a.read_bytes(),b'old\n')

    def test_failed_add_cleans_new_parents(self):
        a=self.put('a.txt'); write=textio.atomic_write
        def flaky(p,d):
            if p==a: raise PermissionError('in use')
            write(p,d)
        with patch.object(textio,'atomic_write',side_effect=flaky), self.assertRaises(PermissionError):
            tools.apply_patch(patch_of('*** Add File: more/deep/b\n+yes',update('a.txt','old','new')))
        self.assertFalse((self.root/'more').exists()); self.assertEqual(a.read_bytes(),b'old\n')

    def test_contending_plans_do_not_mix_revisions(self):
        for f in ('a','b'): self.put(f)
        barrier=threading.Barrier(2)
        def worker(order,data):
            plan=Plan()
            for f in order: plan.add(paths.resolve(f,write=True),b'old\n',data)
            barrier.wait(timeout=5)
            try: plan.apply(self.hist,tools.file_lock,'test','two paths')
            except edit.EditError: return False
            return True
        with ThreadPoolExecutor(max_workers=2) as pool:
            fs=[pool.submit(worker,o,d) for o,d in [(('a','b'),b'A'),(('b','a'),b'B')]]
            self.assertEqual(sorted(f.result(timeout=10) for f in fs),[False,True])
        self.assertEqual((self.root/'a').read_bytes(),(self.root/'b').read_bytes()); self.assertEqual(len(self.hist.list()),1)

    def test_rename_with_edits_can_be_undone_after_restart(self):
        a=self.put('a.txt'); tools.apply_patch(patch_of('*** Update File: a.txt\n*** Move to: sub/b.txt\n@@\n-old\n+renamed'))
        self.assertFalse(a.exists()); self.assertEqual((self.root/'sub/b.txt').read_bytes(),b'renamed\n')
        history.History(self.state).undo(); self.assertEqual(a.read_bytes(),b'old\n'); self.assertFalse((self.root/'sub').exists())

    def test_atomic_replace_failure_does_not_truncate_original(self):
        a=self.put('held',b'original')
        with patch.object(textio.os,'replace',side_effect=PermissionError('in use')), patch.object(textio.time,'sleep'), self.assertRaises(PermissionError):
            textio.atomic_write(a,b'x')
        self.assertEqual(a.read_bytes(),b'original'); self.assertEqual(list(a.parent.glob('*.nbtmp')),[])

    def test_valid_write_modes_unchanged(self):
        tools.write_file('file','one',mode='create')
        with self.assertRaises(FileExistsError): tools.write_file('file','two',mode='create')
        tools.write_file('file','two',mode='append'); self.assertEqual((self.root/'file').read_bytes(),b'one\ntwo')
        tools.write_file('file','three',mode='rewrite'); self.assertEqual((self.root/'file').read_bytes(),b'three')

    def test_deleted_since_read_is_not_recreated_by_versioned_write(self):
        f=self.put('notes.txt'); v=textio.read_doc(f).version; f.unlink()
        with self.assertRaises(edit.EditError): tools.write_file('notes.txt','new',expected_version=v)
        self.assertFalse(f.exists()); self.assertEqual(self.hist.list(),[])

    def test_single_file_journal_error_restores_prior_bytes(self):
        f=self.put('notes.txt')
        with patch.object(self.hist,'_append',side_effect=OSError('journal unavailable')), self.assertRaises(OSError): tools.write_file('notes.txt','new')
        self.assertEqual(f.read_bytes(),b'old\n'); self.assertEqual(self.hist.list(),[])

    def test_single_file_edit_requires_a_recoverable_before_image(self):
        runtime.config['backups']['enabled']=False; f=self.put('notes.txt')
        with self.assertRaises(history.HistoryError): tools.edit_file('notes.txt',old_text='old',new_text='new')
        self.assertEqual(f.read_bytes(),b'old\n')

    def test_search_positive_negative_and_plain_fallback(self):
        for name in ['app.min.js','app.js','app.css']: self.put(name,b'tokenExample\n')
        for engine in ['']+([shutil.which('rg')] if shutil.which('rg') else []):
            with self.subTest(engine=engine or 'python'), patch.object(tools,'RG',engine):
                for glob,expected in [('*.js',{'app.js','app.min.js'}),('!*.min.js',{'app.js','app.css'})]:
                    got=tools.search_code('tokenExample',glob=glob,regex=False)
                    self.assertEqual({s.split(':',1)[0] for s in got.splitlines()},expected)

    def test_latex_up_to_date_is_still_a_success(self):
        main=self.put('main.tex',b'document\n'); self.put('main.pdf',b'%PDF-1.4'); self.put('main.log',b'Output written on main.pdf (1 page, 99 bytes).\n')
        with patch.object(latex.shutil,'which',side_effect=lambda n:'latexmk' if n=='latexmk' else None), patch.object(latex,'_run',return_value=(0,'up to date')):
            res=latex.build(main)
        self.assertTrue(res['ok']); self.assertEqual(res['pdf'],'main.pdf')

    def test_latex_manual_fallback_ignores_replaced_latexmk_failure(self):
        main=self.put('main.tex',b'document\n'); self.put('main.pdf',b'%PDF-1.4'); self.put('main.log',b'Output written on main.pdf (1 page, 99 bytes).\n')
        with patch.object(latex.shutil,'which',side_effect=lambda n:n if n in ('latexmk','pdflatex') else None), patch.object(latex,'_run',side_effect=[(1,'perl not found'),(0,'ok'),(0,'ok')]):
            self.assertTrue(latex.build(main)['ok'])

    def test_unknown_engine_is_not_launched(self):
        with patch.object(latex,'_run') as run, self.assertRaises(ValueError): latex.build(self.put('main.tex'),engine='not-a-tex-engine')
        run.assert_not_called()

    def test_tectonic_never_retries_without_untrusted(self):
        with patch.object(latex,'_run',return_value=(2,'unexpected argument')) as run:
            result=latex.build_tectonic(self.put('paper.tex'),'tectonic',20)
        self.assertFalse(result['ok']); run.assert_called_once(); self.assertIn('--untrusted',run.call_args.args[0])


class TextAndPatchFormats(unittest.TestCase):
    def test_seeded_zero_context_insertions_match_target_bytes(self):
        rng=random.Random(77442)
        for case in range(160):
            src=[f'line-{i}\n' for i in range(rng.randrange(0,25))]; dst=list(src)
            for j in range(1+case%4): dst.insert(rng.randrange(len(dst)+1),f'add-{case}-{j}\n')
            with self.subTest(case=case):
                diff=''.join(difflib.unified_diff(src,dst,'a/t','b/t',n=0)); fp,=edit.parse_patch(diff)
                self.assertEqual(edit.apply_hunks(''.join(src),fp.hunks,'t').text,''.join(dst))

    def test_insert_non_terminated_final_line(self):
        fp,=edit.parse_patch('--- a/x\n+++ b/x\n@@ -1,0 +2 @@\n+last\n\\ No newline at end of file\n')
        self.assertEqual(edit.apply_hunks('first\n',fp.hunks,'x').text,'first\nlast')

    def test_bad_zero_context_offset_returns_error(self):
        fp,=edit.parse_patch('--- a/x\n+++ b/x\n@@ -7,0 +8 @@\n+line\n')
        with self.assertRaises(edit.EditError): edit.apply_hunks('only\n',fp.hunks,'x')

    def test_preserve_mixed_eol_encodings_bom_and_no_final_newline(self):
        old='первая\r\nвторая\nтретья\r\nконец'; new=old.replace('вторая','другая')
        for enc,bom in [('utf-8',b''),('cp1251',b''),('utf-16-le',codecs.BOM_UTF16_LE)]:
            doc=textio.doc_from_bytes(bom+old.encode(enc)); self.assertEqual(textio.encode(doc,new.replace('\r\n','\n')),bom+new.encode(enc)); self.assertEqual(textio.encode(doc,doc.text),doc.raw)

    def test_inserted_lines_do_not_normalize_existing_ones(self):
        raw=b'a\r\nb\nc\r\n'; self.assertEqual(textio.encode(textio.doc_from_bytes(raw),'head\na\nb\nc\n'),b'head\r\n'+raw)
