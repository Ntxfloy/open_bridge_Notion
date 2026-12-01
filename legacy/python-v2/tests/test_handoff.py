import asyncio
import importlib
import json
import os
import sqlite3
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from unittest.mock import patch
from PIL import Image
import config_manager
from nb import checkpoints as cp
from nb import history, paths, runtime, tools
from nb.bridge_api import install
install()


class Handoff(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.root = Path(t.name) / 'working'
        self.ref = Path(t.name) / 'baseline'
        self.state = Path(t.name) / 'state'
        self.other = Path(t.name) / 'another-project'
        for p in (self.root, self.ref, self.other): p.mkdir()
        cfg = config_manager.default_config()
        cfg.update(workspaces={'work': str(self.root), 'ref': str(self.ref), 'other': str(self.other)}, readonly_workspaces=['ref'], default_workspace='work', mode='developer')
        for obj, name, value in ((config_manager,'STATE_DIR',self.state),(runtime,'config',cfg)):
            m = patch.object(obj, name, value); m.start(); self.addCleanup(m.stop)
        (self.root/'drawing.txt').write_bytes(b'page 1\n')

    def save(self,item='sheet-1',rev=0):
        return json.loads(tools.save_checkpoint(item,'check sheet 1','compare the top left crop',['drawing.txt'],expected_revision=rev))

    def current(self,item='sheet-1'):
        return json.loads(tools.resume_work(item=item))['items'][0]

    def check(self,rev,kind='visual',**kw):
        return json.loads(tools.record_check('sheet-1',rev,kind,**kw))

    def images(self,size=(60,30)):
        Image.new('RGB',(60,30),'white').save(self.ref/'before.png')
        Image.new('RGB',size,'green').save(self.root/'after.png')

    def visual(self,rev=1,reviewed=True):
        return self.check(rev,before='@ref/before.png',after='after.png',view='Sheet 1, top left, 1:2',reviewed=reviewed)

    def test_empty_resume_is_read_only(self):
        r = json.loads(tools.resume_work())
        self.assertEqual((r['total'],r['next_item_on_page'],r['reference_workspaces']),(0,None,['@ref']))
        self.assertFalse(self.state.exists())

    def test_survives_module_restart_without_an_open_chat(self):
        self.save(); importlib.reload(cp)
        self.assertEqual(self.current()['next_step'],'compare the top left crop')
        self.assertEqual(self.current()['status'],'unverified')
        self.assertTrue(cp.db_path().is_file()); self.assertFalse((self.root/cp.db_path().name).exists())

    def test_revision_conflicts_never_overwrite_another_session(self):
        self.save()
        def attempt(n):
            try: cp.save('.','sheet-1','goal',n,['drawing.txt'],1); return True
            except ValueError: return False
        with ThreadPoolExecutor(2) as pool: self.assertEqual(sorted(pool.map(attempt,('A','B'))),[False,True])
        self.assertEqual(self.current()['revision'],2)

    def test_same_item_in_another_project_is_independent(self):
        self.save(); (self.other/'drawing.txt').write_text('other')
        cp.save('@other','sheet-1','other goal','different action',['drawing.txt'],0)
        self.assertEqual(cp.resume('@other','sheet-1',1,0)['items'][0]['goal'],'other goal')
        self.assertEqual(self.current()['goal'],'check sheet 1')

    def test_source_edit_before_evidence_is_refused(self):
        self.save(); (self.root/'drawing.txt').write_bytes(b'new version'); self.images()
        with self.assertRaisesRegex(ValueError,'fresh checkpoint'): self.visual()
        self.assertEqual(self.current()['status'],'stale')

    def test_one_image_or_no_review_does_not_verify(self):
        self.save(); self.images()
        self.assertEqual(self.check(1,before='@ref/before.png',view='crop',reviewed=True)['status'],'unverified')
        self.assertEqual(self.visual(2,reviewed=False)['status'],'unverified')
        self.assertEqual(self.current()['revision'],3)

    def test_visual_evidence_and_damaged_evidence_in_fresh_chat(self):
        self.save(); self.images(); self.assertEqual(self.visual()['status'],'reviewed')
        live=self.current(); self.assertEqual(live['last_check']['artifacts']['after']['pixels'],[60,30])
        self.assertEqual(len(live['source_versions']['@work/drawing.txt']),64)
        (self.root/'after.png').write_bytes(b'not an image now'); live=self.current()
        self.assertEqual(live['status'],'stale'); self.assertEqual(live['issues'],[{'role':'after','path':'@work/after.png','reason':'changed'}])

    def test_dimensions_and_distinct_sides_required(self):
        self.save(); self.images((30,30))
        with self.assertRaisesRegex(ValueError,'dimensions'): self.visual()
        with self.assertRaisesRegex(ValueError,'separate files'): self.check(1,before='after.png',after='after.png',view='crop',reviewed=True)
        self.assertEqual(self.current()['revision'],1)

    def test_missing_evidence_reopens_finished_item(self):
        self.save(); self.images(); self.visual()
        self.assertIsNone(json.loads(tools.resume_work())['next_item_on_page'])
        (self.ref/'before.png').unlink(); out=json.loads(tools.resume_work())
        self.assertEqual(out['next_item_on_page'],'sheet-1'); self.assertEqual(out['items'][0]['issues'][0]['reason'],'missing')

    def test_test_result_is_versioned_and_reported_not_executed(self):
        self.save(); (self.root/'last.log').write_text('1 test, OK'); (self.root/'copy.diff').write_text('+new\n')
        k=dict(command_label='python -m unittest',exit_code=0,log='last.log',diff='copy.diff')
        self.assertEqual(self.check(1,'test',**k)['status'],'recorded_pass')
        k['exit_code']=1; self.assertEqual(self.check(2,'test',**k)['status'],'failed')
        (self.root/'copy.diff').write_text('different'); self.assertEqual(self.current()['status'],'stale')
        self.assertEqual(self.save(rev=3)['status'],'unverified'); self.assertNotIn('last_check',self.current())

    def test_log_and_diff_names_and_evidence_content_required(self):
        self.save(); (self.root/'empty.log').touch()
        k=dict(command_label='test',exit_code=0,log='empty.log',diff='empty.log')
        with self.assertRaisesRegex(ValueError,'empty'): self.check(1,'test',**k)
        (self.root/'empty.log').write_text('log')
        with self.assertRaisesRegex(ValueError,'separate'): self.check(1,'test',**k)

    def test_session_inputs_stay_in_scope_and_no_raw_file_content_is_saved(self):
        runtime.config['token']='nb_'+'aVeryDistinctExampleCredentialForThisTest'
        (self.root/'drawing.txt').write_text('unique raw document content not in db'); self.save(); self.images()
        (self.other/'other.txt').touch()
        with self.assertRaises(ValueError): cp.save('.','other','goal','next',['@other/other.txt'],0)
        with self.assertRaises(ValueError): cp.save('.','oops','token='+runtime.config['token'],'next',['drawing.txt'],0)
        db=sqlite3.connect(cp.db_path())
        try:
            payload,=db.execute('select payload from checkpoints').fetchone()
            self.assertNotIn('unique raw document',payload); self.assertNotIn(runtime.config['token'],payload)
        finally:
            db.close()

    def test_subproject_relative_paths_and_pages(self):
        (self.root/'a').mkdir(); (self.root/'a/source').write_text('v1')
        for item in ('earliest','latest'): cp.save('a',item,'goal','next',['source'],0)
        page=cp.resume('a','',1,0); self.assertEqual((page['total'],page['items'][0]['item'],page['next_offset']),(2,'latest',1))
        self.assertEqual(cp.resume('a','',1,1)['items'][0]['item'],'earliest'); self.assertEqual(cp.resume('.','',1,0)['total'],0)

    def test_allowed_reference_alias_retarget_invalidates_record(self):
        self.save(); self.images(); self.visual()
        (self.other/'before.png').write_bytes((self.ref/'before.png').read_bytes()); runtime.config['workspaces']['ref']=str(self.other)
        self.assertEqual(self.current()['status'],'stale')

    def test_changed_source_without_size_or_mtime_change_is_detected(self):
        self.save(); f=self.root/'drawing.txt'; old=f.stat(); f.write_bytes(b'page 2\n'); os.utime(f,ns=(old.st_atime_ns,old.st_mtime_ns))
        self.assertEqual(self.current()['status'],'stale')

    def test_readonly_ref_allows_read_but_file_write_and_undo_refused(self):
        f=self.ref/'ref.txt'; f.write_text('reference'); self.assertEqual(paths.resolve('@ref/ref.txt').path,f)
        with self.assertRaises(paths.PathError): tools.write_file('@ref/ref.txt','modified')
        h=history.History(self.state); b=h.begin('old','previous revision'); b.record(f,'@ref/ref.txt',b'older',f.read_bytes()); bid=b.commit()
        with self.assertRaises(paths.PathError): h.undo(bid,force=True)
        self.assertEqual(f.read_text(),'reference')

    def test_safe_mode_can_resume_but_cannot_change_checkpoint(self):
        self.save(); runtime.config['mode']='safe'; wrappers={n: fn for n,_,fn,_ in tools._TOOLS}
        out=asyncio.run(wrappers['resume_work'](project='.',item='sheet-1')); self.assertEqual(json.loads(out)['project_file_access'],'read_only')
        with self.assertRaisesRegex(Exception,'Permission denied'): asyncio.run(wrappers['save_checkpoint'](item='X',goal='goal',next_step='n',files=['drawing.txt']))
        self.assertEqual(self.current()['revision'],1)

    def test_reference_policy_blocks_general_programs_before_launch(self):
        wrappers={n: fn for n,_,fn,_ in tools._TOOLS}
        for n in ('run_command','start_process','send_process_input','latex_build'):
            with self.subTest(n=n), self.assertRaisesRegex(Exception,'Reference folders'): asyncio.run(wrappers[n]())

    def test_invalid_readonly_configuration_fails_closed(self):
        cfg={**runtime.config,'readonly_workspaces':['missing']}; validated,warnings,_=config_manager.validate(cfg)
        self.assertEqual(validated['mode'],'safe'); self.assertTrue(any('readonly_workspaces' in w for w in warnings))
