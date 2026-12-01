"""Guard adapter contract and fixed recipes tested with fake COM, never a user's CAD session."""
import ast
import hashlib
import json
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace as S
from unittest.mock import Mock, patch
from PIL import Image
from pypdf import PdfWriter
import config_manager
from nb import history, kompas as k, paths, runtime, tools
from nb.bridge_api import install
install()


class Kompas(unittest.TestCase):
    def setUp(self):
        t=tempfile.TemporaryDirectory(); self.addCleanup(t.cleanup); self.home=Path(t.name)
        self.work,self.ref=self.home/'work',self.home/'ref'; self.work.mkdir(); self.ref.mkdir()
        cfg=config_manager.default_config(); cfg.update(workspaces={'work':str(self.work),'ref':str(self.ref)},default_workspace='work',mode='developer',kompas_live=True,readonly_workspaces=['ref'])
        for p in (patch.object(runtime,'config',cfg),patch.object(k,'_check_platform'),patch.object(k,'_guard'),patch.object(tools,'HIST',history.History(self.home/'state'))):
            m=p.start(); self.addCleanup(p.stop)
            if p.attribute=='_guard': self.guard=m.return_value
        self.commands={name:fn.__wrapped__ for name,_,fn,_ in tools._TOOLS if name.startswith('kompas_')}
        self.src=self.ref/'model.cdw'; self.src.write_bytes(b'native original'); self.sha=hashlib.sha256(self.src.read_bytes()).hexdigest()
        self.args=[]; self.guard.run.side_effect=self.success

    def success(self,code,setup,timeout_s):
        self.assertEqual(setup,['kompas_running']); self.assertLessEqual(timeout_s,180)
        a=ast.literal_eval(next(n.value for n in ast.parse(code).body[0].body if isinstance(n,ast.Assign)))
        self.args.append(a); self.assertNotEqual(Path(a['input']),self.src); self.assertEqual(Path(a['input']).read_bytes(),self.src.read_bytes())
        if a['op']=='inspect': data={'kind':'spw' if a['spec'] else 'cdw','total':0,'items':[]}
        elif a['op']=='edit':
            data={'old':a['old'],'new':a['new'],'reopened':not a['preview']}
            if not a['preview']: Path(a['input']).write_bytes(b'new native copy'); data['observed']=a['new']
        else:
            data={'format':a['format'],'converted':True}
            if a['format']=='pdf':
                pdf=PdfWriter(); pdf.add_blank_page(width=842,height=595); pdf.write(a['output'])
            else: Image.new('RGB',(80,40)).save(a['output'])
        Path(a['report']).write_text(json.dumps({'op':a['op'],'nonce':a['nonce'],'data':data}),encoding='utf-8')
        return S(value_repr="'ok'",exception_type=None)

    def call(self,operation,**kwargs): return json.loads(self.commands['kompas_'+operation](**kwargs))

    def edit(self,**kw):
        args=dict(path='@ref/model.cdw',kind='roughness',old_text='RZ5',new_text='Rz 5',view_number=1,reference=3)
        return self.call('edit_copy',**{**args,**kw})

    def test_all_registered(self):
        self.assertEqual(set(self.commands),{'kompas_status','kompas_api_search','kompas_enum_values','kompas_document_info','kompas_export','kompas_edit_copy'})

    def test_search_uses_real_sdk_signature(self):
        self.guard.search.return_value=[S(owner='IRoughParams',symbol='ShelfDirection',member_kind='property',return_type='enum',parameters=[],summary='shelf')]
        rows=self.call('api_search',query='IRoughParams.ShelfDirection'); self.guard.search.assert_called_once_with('IRoughParams.ShelfDirection',k=6,api='API7')
        self.assertEqual(rows[0]['symbol'],'ShelfDirection'); self.guard.run.assert_not_called()

    def test_enum_uses_sdk_numbers(self):
        self.guard.enum_values.return_value=S(name='ksExample',source='API7',values=[S(name='left',value=7)])
        self.assertEqual(self.call('enum_values',name='ksExample')['values'],[{'name':'left','value':7}])
        with self.assertRaises(ValueError): self.call('enum_values',name='not an identifier')

    def test_info_receipt_hash_and_cleanup(self):
        r=self.call('document_info',path='@ref/model.cdw'); self.assertEqual(r['source_sha256'],self.sha); self.assertFalse(Path(self.args[0]['input']).exists())

    def test_bare_ok_is_not_accepted(self):
        self.guard.run.side_effect=None; self.guard.run.return_value=S(exception_type=None,value_repr="'ok'")
        with self.assertRaisesRegex(RuntimeError,'no verified report'): self.call('export',path='@ref/model.cdw',output_path='result.pdf')
        self.assertFalse((self.work/'result.pdf').exists())

    def test_error_inside_receipt_not_accepted(self):
        def incomplete(*args,**kw):
            resp=self.success(*args,**kw); p=Path(self.args[-1]['report']); r=json.loads(p.read_text()); r['data']={'pdf_err':'failed'}; p.write_text(json.dumps(r),encoding='utf-8'); return resp
        self.guard.run.side_effect=incomplete
        with self.assertRaisesRegex(ValueError,'not confirmed'): self.call('export',path='@ref/model.cdw',output_path='result.pdf')
        self.assertFalse((self.work/'result.pdf').exists())

    def test_pdf_png_parsed_and_output_undoable(self):
        for f in ('pdf','png'):
            name='out.'+f; r=self.call('export',path='@ref/model.cdw',format=f,output_path=name)
            self.assertEqual(r['pages'] if f=='pdf' else r['width'],1 if f=='pdf' else 80)
            self.assertEqual(r['output_sha256'],hashlib.sha256((self.work/name).read_bytes()).hexdigest()); tools.HIST.undo(r['change_id']); self.assertFalse((self.work/name).exists())
        self.assertEqual(self.src.read_bytes(),b'native original')

    def test_no_overwrites_or_write_to_reference(self):
        f=self.work/'exists.pdf';f.write_bytes(b'previous')
        for name,exc in [('exists.pdf',ValueError),('@ref/out.pdf',paths.PathError)]:
            with self.assertRaises(exc): self.call('export',path='@ref/model.cdw',output_path=name)
        self.assertEqual(f.read_bytes(),b'previous');self.guard.run.assert_not_called()

    def test_preview_then_copy_and_reopen(self):
        r=self.edit(); self.assertFalse(r['reopened']); self.assertFalse(list(self.work.iterdir()))
        a=self.edit(dry_run=False,expected_sha256=r['source_sha256'],output_path='review.cdw')
        self.assertTrue(a['reopened']); self.assertEqual(a['observed'],'Rz 5'); self.assertEqual(self.src.read_bytes(),b'native original')

    def test_stale_hash_and_no_hash_both_fail_before_guard(self):
        for digest in ('','b'*64):
            with self.assertRaises(ValueError): self.edit(dry_run=False,expected_sha256=digest,output_path='out.cdw')
        self.guard.run.assert_not_called()

    def test_missing_readback_and_wrong_nonce_do_not_publish(self):
        for problem in ('nonce','reopened','observed'):
            def tamper(*args,**kw):
                resp=self.success(*args,**kw); p=Path(self.args[-1]['report']); r=json.loads(p.read_text())
                if problem=='nonce': r['nonce']='old'
                else: r['data'][problem]=False
                p.write_text(json.dumps(r),encoding='utf-8'); return resp
            self.guard.run.side_effect=tamper
            with self.assertRaises(ValueError): self.edit(dry_run=False,expected_sha256=self.sha,output_path='out.cdw')
            self.assertFalse((self.work/'out.cdw').exists())

    def test_source_changes_mid_read(self):
        def late(*args,**kw):
            r=self.success(*args,**kw); self.src.write_bytes(b'externally updated'); return r
        self.guard.run.side_effect=late
        with self.assertRaisesRegex(ValueError,'changed during'): self.call('export',path='@ref/model.cdw',output_path='out.pdf')
        self.assertFalse((self.work/'out.pdf').exists())

    def test_recipe_reopens_real_selection_on_fake_com(self):
        rough=S(Reference=7,RoughParamText='RZ5',Update=Mock()); col=S(Count=1,Item=lambda _:rough); v=S(Roughs=col)
        doc=S(ViewsAndLayersManager=S(Views=S(ViewByNumber=lambda n:v)),Save=Mock(),Close=Mock()); docs=S(Open=Mock(return_value=doc)); out=self.home/'r.json'
        a=dict(op='edit',spec=False,preview=False,input='private.cdw',kind='roughness',view=3,ref=7,old='RZ5',new='Rz 5',nonce='unit',report=str(out))
        scope={'cast':lambda ob,iface:ob}; exec(k.RECIPE.replace('    a = None  # ADAPTER_PARAMETERS','    a = '+repr(a),1),scope); scope['run'](S(Documents=docs))
        self.assertEqual(docs.Open.call_args_list[0].args,('private.cdw',False,False)); self.assertEqual(docs.Open.call_args_list[1].args,('private.cdw',False,True)); self.assertEqual(doc.Close.call_count,2)
        self.assertEqual(json.loads(out.read_text())['data']['observed'],'Rz 5')

    def test_spw_recipe_preserves_multiline_and_skips_unsupported_type(self):
        c=S(ColumnType=5,Text=S(Str='line one\nline two')); rows=[S(ObjectType=2,Columns=S(Count=1,Item=lambda n:c)),S(ObjectType=9)]
        desc=S(Objects=S(Count=2,Item=rows.__getitem__)); doc=S(SpecificationDescriptions=S(Item=lambda _:desc),Close=Mock()); out=self.home/'r.json'
        a=dict(op='inspect',spec=True,description=0,offset=0,limit=10,input='copy.spw',nonce='q',report=str(out))
        scope={'cast':lambda ob,iface:ob}; exec(k.RECIPE.replace('    a = None  # ADAPTER_PARAMETERS','    a = '+repr(a),1),scope);scope['run'](S(Documents=S(Open=lambda *args:doc)))
        data=json.loads(out.read_text())['data']; self.assertEqual(data['items'][0]['columns'][0]['text'],'line one\nline two'); self.assertNotIn('columns',data['items'][1]); self.assertEqual(data['total'],2)

    def test_parallel_call_fails_before_touching_cad(self):
        with k.BUSY:
            with self.assertRaisesRegex(RuntimeError,'active'): self.call('document_info',path='@ref/model.cdw')
        self.guard.run.assert_not_called()
