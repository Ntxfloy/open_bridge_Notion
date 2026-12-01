"""Optional KompasGuard adapter. Only fixed recipes receive COM access; originals are never opened in CAD."""
import hashlib
import io
import json
import os
import re
import stat
import tempfile
import threading
import uuid
from importlib import metadata, util
from pathlib import Path
from typing import Literal

from nb import paths, runtime
from nb.patchtxn import Plan

CAD_EXT = {".cdw", ".spw"}
MAX_FILE = 64 * 1024 * 1024
MAX_REPORT = 2 * 1024 * 1024
BUSY = threading.Lock()


def _guard():
    try:
        from kompas_guard import KompasGuard
    except ImportError as e:
        raise RuntimeError("KompasGuard is optional. Install the trusted 0.6.5 distribution in the bridge Python environment.") from e
    return KompasGuard()


def _json(obj):
    return json.dumps(obj, ensure_ascii=False, allow_nan=False)


def _text(s, limit=192):
    if not isinstance(s, str) or not s.strip() or len(s) > limit or any(ord(c) < 32 for c in s):
        raise ValueError(f"Use nonempty single-line text, at most {limit} characters.")
    return s


def _cad_path(name):
    r = paths.resolve(name, allow_root=False, must_exist=True, reject_links=True)
    if paths.is_write_denied(r.rel) or r.path.suffix.lower() not in CAD_EXT or not r.path.is_file():
        raise ValueError("Choose a regular .cdw or .spw file inside a permitted workspace.")
    return r


def _bytes(p, limit=MAX_FILE):
    if not p.is_file() or p.is_symlink() or not 0 < p.stat().st_size <= limit:
        raise ValueError("Expected a nonempty regular file within the size limit.")
    with p.open("rb") as f:
        st = os.fstat(f.fileno())
        if not stat.S_ISREG(st.st_mode) or st.st_size > limit:
            raise ValueError("Invalid file.")
        blob = f.read(st.st_size + 1)
    if not blob or len(blob) != st.st_size:
        raise ValueError("File changed during read.")
    return blob


def _sha(blob):
    return hashlib.sha256(blob).hexdigest()


def kompas_status() -> str:
    """Report optional Guard availability and live opt-in; does not open COM or start KOMPAS."""
    try:
        version = metadata.version("kompas-guard")
    except metadata.PackageNotFoundError:
        version = None
    return _json({"installed": util.find_spec("kompas_guard") is not None, "version": version, "adapter_for": "0.6.5",
                  "windows": os.name == "nt", "live_enabled": runtime.config.get("kompas_live") is True,
                  "application_running": "not probed"})


def kompas_api_search(query: str, api: Literal["API7", "API5"] = "API7", k: int = 6) -> str:
    """Find documented KOMPAS members. No CAD document or COM session is opened."""
    _text(query)
    if api not in ("API7", "API5") or type(k) is not int or not 1 <= k <= 20:
        raise ValueError("api must be API5/API7 and k must be 1..20.")
    rows = _guard().search(query, k=k, api=api)
    from itertools import islice
    fields = ("owner", "symbol", "member_kind", "return_type", "parameters", "summary")
    return _json([{f: str(getattr(row, f, "") or "")[:600] for f in fields} for row in islice(rows, k)])


def kompas_enum_values(name: str) -> str:
    """Return documented enum names and numeric values, without guessing COM constants."""
    if not isinstance(name, str) or not re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]{0,126}", name):
        raise ValueError("Expected a KOMPAS enum identifier.")
    e = _guard().enum_values(name)
    from itertools import islice
    values = list(islice(e.values, 257))
    return _json({"name": str(e.name)[:128], "source": str(e.source)[:256], "truncated": len(values) > 256,
                  "values": [{"name": str(v.name)[:128], "value": int(v.value)} for v in values[:256]]})


# Fixed Python supplied by the adapter; user data is inserted only via repr(dict).
# A unique report is mandatory. Guard's return string, by itself, is not evidence.
RECIPE = r'''def run(app):
    import json, os
    a = None  # ADAPTER_PARAMETERS
    def casted(ob, iface):
        return cast(ob, iface)
    def count(col):
        return int(col.Count)
    def view(doc, number):
        return casted(doc.ViewsAndLayersManager.Views.ViewByNumber(number), 'IView')
    def row(obj, idx):
        d = casted(obj.SpecificationDescriptions.Item(a['description']), 'ISpecificationDescription')
        objs = casted(getattr(d, 'BaseObjects', None) or d.Objects, 'ISpecificationBaseObjects')
        if not 0 <= idx < count(objs):
            raise ValueError('SPW object index not found')
        raw = objs.Item(idx)
        if int(raw.ObjectType) != 2:
            raise ValueError('Not a supported SPW comment row (ObjectType=2)')
        return casted(raw, 'ISpecificationCommentObject')
    def text_str(v):
        return str(v.Str) if hasattr(v, 'Str') else str(v)
    def selection(doc):
        if a['kind'] == 'roughness':
            v = view(doc, a['view'])
            roughs = casted(v, 'ISymbols2DContainer').Roughs
            found = []
            for i in range(count(roughs)):
                o = casted(roughs.Item(i), 'IRough')
                if int(o.Reference) == a['ref']:
                    found.append(o)
            if len(found) != 1:
                raise ValueError('Expected exactly one roughness with that reference in the selected view')
            o = found[0]
            param = casted(o, 'IRoughParams')
            return o, param, text_str(param.RoughParamText)
        obj = row(doc, a['row'])
        cols = [obj.Columns.Item(i) for i in range(count(obj.Columns))]
        found = [c for c in cols if int(c.ColumnType) == a['column']]
        if len(found) != 1:
            raise ValueError('Expected exactly one column of that type')
        text = found[0].Text
        if '\r' in text_str(text) or '\n' in text_str(text):
            raise ValueError('Multiline SPW cell is read-only in this adapter')
        return obj, text, text_str(text)
    def open_copy(readonly):
        docs = casted(app.Documents, 'IDocuments')
        d = docs.Open(a['input'], False, readonly)
        try:
            return casted(d, 'ISpecificationDocument' if a['spec'] else 'IDrawingDocument')
        except Exception:
            d.Close(0)
            raise
    def inspect_doc(d):
        if a['spec']:
            sd = casted(d.SpecificationDescriptions.Item(a['description']), 'ISpecificationDescription')
            objs = casted(getattr(sd, 'BaseObjects', None) or sd.Objects, 'ISpecificationBaseObjects')
            total = count(objs)
            rows = []
            for i in range(a['offset'], min(total, a['offset'] + a['limit'])):
                ob = casted(objs.Item(i), 'ISpecificationBaseObject')
                t = int(getattr(ob, 'ObjectType', 0))
                rec = {'index': i, 'object_type': t}
                try:
                    co = casted(ob.Columns, 'ISpecificationColumns')
                    rec['columns'] = [{'type': int(co.Item(j).ColumnType), 'text': text_str(co.Item(j).Text)[:1024]}
                                      for j in range(min(count(co), 32))]
                    rec['columns_truncated'] = count(co) > 32
                except Exception:
                    pass
                rows.append(rec)
            return {'kind': 'spw', 'total': total, 'items': rows}
        views = casted(d.ViewsAndLayersManager.Views, 'IViews')
        total = count(views)
        rows = []
        for i in range(a['offset'], min(total, a['offset'] + a['limit'])):
            v = casted(views.Item(i), 'IView')
            dc, sc = casted(v, 'IDrawingContainer'), casted(v, 'ISymbols2DContainer')
            rs = sc.Roughs
            rows.append({'index': i, 'number': int(v.Number), 'name': str(v.Name)[:160], 'scale': float(v.Scale),
                         'x': float(v.X), 'y': float(v.Y), 'lines': count(dc.LineSegments), 'ellipses': count(dc.Ellipses),
                         'circles': count(dc.Circles), 'leaders': count(sc.Leaders), 'hatches': count(dc.Hatches),
                         'linear_dims': count(sc.LineDimensions), 'angle_dims': count(sc.AngleDimensions),
                         'rough_count': count(rs), 'roughs': [{'reference': int(rs.Item(j).Reference),
                         'text': text_str(casted(rs.Item(j), 'IRoughParams').RoughParamText)[:160]}
                         for j in range(min(count(rs), 24))]})
        return {'kind': 'cdw', 'total': total, 'items': rows}
    if a['op'] == 'inspect':
        d = open_copy(True)
        try:
            data = inspect_doc(d)
        finally:
            d.Close(0)
    elif a['op'] == 'edit':
        d = open_copy(bool(a['preview']))
        try:
            obj, target, old = selection(d)
            if old != a['old']:
                raise ValueError('Old value does not match; nothing published')
            if not a['preview']:
                if a['kind'] == 'roughness':
                    if hasattr(target.RoughParamText, 'Str'):
                        target.RoughParamText.Str = a['new']
                    else:
                        target.RoughParamText = a['new']
                else:
                    target.Str = a['new']
                obj.Update()
                d.Save()
        finally:
            d.Close(0)
        data = {'old': old, 'new': a['new'], 'reopened': False}
        if not a['preview']:
            d = open_copy(True)
            try:
                actual = selection(d)[2]
            finally:
                d.Close(0)
            if actual != a['new']:
                raise ValueError('Saved copy did not pass reopened object readback')
            data.update(reopened=True, observed=actual)
    else:
        import pythoncom, win32com.client
        api5 = win32com.client.gencache.EnsureModule('{0422828C-F174-495E-AC5D-D31014DBBE87}', 0, 1, 0)
        obj = win32com.client.Dispatch('Kompas.Application.5')
        k5 = api5.KompasObject(obj._oleobj_.QueryInterface(api5.KompasObject.CLSID, pythoncom.IID_IDispatch))
        if a['format'] == 'pdf':
            conv = app.Converter(os.path.join(str(k5.ksSystemPath(5)), 'Pdf2d.dll'))
            ok = bool(conv.Convert(a['input'], a['output'], 0, False))
        else:
            d = open_copy(True)
            try:
                d.Active = True
                active = casted(app.ActiveDocument, 'IKompasDocument')
                if os.path.normcase(os.path.realpath(str(active.PathName))) != os.path.normcase(os.path.realpath(a['input'])):
                    raise ValueError('Active document is not the private copy')
                doc = k5.ActiveDocument2D()
                p = doc.RasterFormatParam()
                p.Init()
                p.format, p.colorBPP, p.colorType = 3, 24, 0
                p.extResolution, p.extScale, p.multiPageOutput, p.onlyThinLine = a['dpi'], 1.0, 0, 0
                ok = bool(doc.SaveAsToRasterFormat(a['output'], p))
            finally:
                d.Close(0)
        if not ok:
            raise ValueError('Native converter reported failure')
        data = {'format': a['format'], 'converted': True}
    with open(a['report'], 'x', encoding='utf-8') as f:
        json.dump({'nonce': a['nonce'], 'op': a['op'], 'data': data}, f, ensure_ascii=False, allow_nan=False)
    return 'ok'
'''


def _check_platform():
    if os.name != "nt" or runtime.config.get("kompas_live") is not True or not runtime.has_cap("exec"):
        raise ValueError("Live CAD needs Windows, developer/agent mode, kompas_live=true, and running KOMPAS-3D.")


def _validate_report(a, data):
    if not isinstance(data, dict):
        raise ValueError("Guard returned no structured result.")
    if a["op"] == "inspect":
        if (data.get("kind") != ("spw" if a["spec"] else "cdw") or type(data.get("total")) is not int
                or data["total"] < 0 or not isinstance(data.get("items"), list)
                or len(data["items"]) != min(a["limit"], max(0, data["total"] - a["offset"]))):
            raise ValueError("Incomplete CAD inventory.")
    elif a["op"] == "export":
        if data.get("converted") is not True or data.get("format") != a["format"]:
            raise ValueError("Native export not confirmed.")
    elif (data.get("old") != a["old"] or data.get("new") != a["new"] or
          data.get("reopened") is not (not a["preview"]) or (not a["preview"] and data.get("observed") != a["new"])):
        raise ValueError("Edited field did not pass verification.")


def _export_check(blob, fmt):
    if fmt == "pdf":
        from pypdf import PdfReader
        if not blob.startswith(b"%PDF-"):
            raise ValueError("Output is not a PDF.")
        n = len(PdfReader(io.BytesIO(blob), strict=True).pages)
        if n < 1:
            raise ValueError("Export has no pages.")
        return {"pages": n}
    from PIL import Image
    with Image.open(io.BytesIO(blob), formats=("PNG",)) as im:
        w, h = im.size
        if w * h > 120_000_000:
            raise ValueError("PNG exceeds preview pixel limit; reduce DPI.")
        im.verify()
    return {"width": w, "height": h}


def _execute(path, a, expected="", dest="", store=None):
    _check_platform()
    src = _cad_path(path)
    if dest:
        dst = paths.resolve(dest, write=True, allow_root=False, reject_links=True)
        suffix = "." + a["format"] if a["op"] == "export" else src.path.suffix.lower()
        if dst.path.exists() or dst.path.suffix.lower() != suffix:
            raise ValueError("Destination must be a NEW file with the correct extension.")
    if a["op"] == "export" and a["format"] == "png" and src.path.suffix.lower() != ".cdw":
        raise ValueError("PNG is supported for CDW; use PDF for SPW.")
    if a["op"] == "edit" and (src.path.suffix.lower() == ".spw") != (a["kind"] == "spec_cell"):
        raise ValueError("Use roughness on CDW and spec_cell on SPW.")
    if not BUSY.acquire(blocking=False):
        raise RuntimeError("Another KOMPAS operation is active; retry after it finishes.")
    try:
        raw = _bytes(src.path)
        digest = _sha(raw)
        if expected and expected != digest:
            raise ValueError("Input SHA-256 changed. Inspect or preview the current revision.")
        with tempfile.TemporaryDirectory(prefix="bridge-cad-", ignore_cleanup_errors=True) as td:
            folder = Path(td)
            work = folder / ("input" + src.path.suffix.lower())
            work.write_bytes(raw)
            report, output = folder / "receipt.json", folder / ("print." + a.get("format", "tmp"))
            a = {**a, "nonce": uuid.uuid4().hex, "input": str(work), "report": str(report), "output": str(output),
                 "spec": work.suffix == ".spw"}
            code = RECIPE.replace("    a = None  # ADAPTER_PARAMETERS", "    a = " + repr(a), 1)
            response = _guard().run(code, setup=["kompas_running"], timeout_s=180 if a["op"] == "export" else 90)
            if response is None or getattr(response, "exception_type", None) or not report.is_file():
                et = getattr(response, "exception_type", None)
                em = getattr(response, "exception_message", None) or getattr(response, "error", None)
                detail = f" ({et}: {em})" if et or em else ""
                raise RuntimeError(f"KOMPAS operation failed or timed out; no verified report, no file published.{detail}")
            receipt = json.loads(_bytes(report, MAX_REPORT).decode("utf-8"))
            if not isinstance(receipt, dict) or receipt.get("nonce") != a["nonce"] or receipt.get("op") != a["op"]:
                raise ValueError("Unexpected KOMPAS verification report.")
            result = receipt.get("data")
            _validate_report(a, result)
            if _sha(_bytes(_cad_path(path).path)) != digest:
                raise ValueError("Source changed during the operation; no output published.")
            changed_copy = a["op"] == "edit" and not a["preview"]
            if not changed_copy and _sha(_bytes(work)) != digest:
                raise ValueError("Read-only copy changed unexpectedly.")
            result = {"source": src.display, "source_sha256": digest, **result}
            if dest:
                if store is None:
                    raise ValueError("Tracked output store is unavailable.")
                blob = _bytes(work if changed_copy else output)
                if changed_copy and _sha(blob) == digest:
                    raise ValueError("Copy is identical to the input after a requested edit.")
                if not changed_copy:
                    result.update(_export_check(blob, a["format"]))
                plan = Plan()
                plan.add(dst, None, blob)
                hist, lock = store()
                cid = plan.apply(hist, lock, "kompas_" + a["op"], dst.display)
                result.update(output=dst.display, output_sha256=_sha(blob), change_id=cid)
        return _json(result)
    finally:
        BUSY.release()


def install(tool, store):
    for fn, title in ((kompas_status, "KOMPAS adapter status"), (kompas_api_search, "Search KOMPAS API"),
                      (kompas_enum_values, "Read KOMPAS enum values")):
        tool("read", title, ro=True, idempotent=True)(fn)

    @tool("exec", "Inspect native KOMPAS document", ro=True)
    def kompas_document_info(path: str, offset: int = 0, limit: int = 15, description: int = 0) -> str:
        """Read explicit CDW views or SPW objects and columns from a private read-only copy. Includes source SHA-256."""
        if not (0 <= offset <= 1_000_000 and 1 <= limit <= 32 and 0 <= description <= 255):
            raise ValueError("Invalid page range or specification description index.")
        return _execute(path, {"op": "inspect", "offset": offset, "limit": limit, "description": description})

    @tool("write", "Export fresh native KOMPAS PDF or PNG")
    def kompas_export(path: str, output_path: str, format: Literal["pdf", "png"] = "pdf", dpi: int = 300,
                      expected_sha256: str = "") -> str:
        """Export to a NEW output. Vector PDF via Pdf2d; PNG via API5 for single CDW drawings. No overwrite.
        Validates receipt and PDF/PNG, fingerprints the result and journals the output for undo."""
        if format not in ("pdf", "png") or type(dpi) is not int or not 72 <= dpi <= 400 or not output_path.strip():
            raise ValueError("Provide a new output file; use pdf/png and 72..400 DPI.")
        return _execute(path, {"op": "export", "format": format, "dpi": dpi}, expected_sha256, output_path, store)

    @tool("write", "Preview or edit one KOMPAS field in a new copy")
    def kompas_edit_copy(path: str, kind: Literal["roughness", "spec_cell"], old_text: str, new_text: str,
                         output_path: str = "", dry_run: bool = True, expected_sha256: str = "",
                         view_number: int = 0, reference: int = 0, description: int = 0,
                         row_index: int = 0, column_type: int = 0) -> str:
        """Preview by default. roughness: view_number + reference; spec_cell: description + row_index + column_type.
        Requires exactly one object/column and exact old value. To apply: dry_run=false, source SHA, NEW output.
        Saves, closes and reopens only the private copy. No caller-supplied Python, no edits to the original."""
        if kind not in ("roughness", "spec_cell") or _text(old_text, 512) == _text(new_text, 512):
            raise ValueError("Choose a supported operation and two different single-line values.")
        if not all(type(i) is int and 0 <= i <= 2**31 - 1 for i in (view_number, reference, description, row_index, column_type)):
            raise ValueError("Selectors must be nonnegative integers.")
        if not dry_run and (not output_path.strip() or not re.fullmatch(r"[0-9a-f]{64}", expected_sha256)):
            raise ValueError("To apply, supply the reviewed input SHA-256 and a NEW output_path.")
        return _execute(path, {"op": "edit", "kind": kind, "old": old_text, "new": new_text, "view": view_number,
                              "ref": reference, "description": description, "row": row_index, "column": column_type,
                              "preview": dry_run}, expected_sha256, "" if dry_run else output_path, store)
