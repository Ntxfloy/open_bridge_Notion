//! Fixed Windows Automation recipes. No Python, scripting host, pywin32, user code, or edits to an original CAD file.
use crate::project::App;
use anyhow::{Result, bail};
use serde_json::{Value as V, json};
#[cfg(not(windows))]
pub fn handle(_: &App, name: &str, _: &V) -> Result<V> {
    if name == "kompas_status" {
        Ok(
            json!({"installed":false,"windows":false,"live_enabled":false,"application_running":"not probed","backend":"native Rust COM"}),
        )
    } else {
        bail!("KOMPAS COM requires Windows")
    }
}
#[cfg(windows)]
mod win {
    use super::*;
    use crate::project::{self, Change, Node, num, req, s};
    use anyhow::{Context, ensure};
    use std::{
        fs,
        io::Cursor,
        path::{Path, PathBuf},
    };
    use windows::{
        Win32::System::{Com::*, Ole::*, Variant::*},
        core::{BSTR, GUID, IUnknown, Interface, PCWSTR},
    };
    struct Apt;
    impl Apt {
        fn init() -> Result<Self> {
            unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            }
            Ok(Self)
        }
    }
    impl Drop for Apt {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }
    fn bin(app: &App) -> Option<PathBuf> {
        if let Some(v) = app.cfg["kompas_bin"].as_str() {
            let p = PathBuf::from(v);
            return (p.is_absolute() && p.join("kAPI7.tlb").is_file()).then_some(p);
        }
        let ascon = PathBuf::from(std::env::var_os("ProgramFiles")?).join("ASCON");
        let mut v = fs::read_dir(ascon)
            .ok()?
            .flatten()
            .filter_map(|d| {
                let name = d.file_name().to_string_lossy().into_owned();
                let n = name.strip_prefix("KOMPAS-3D v")?.parse::<u32>().ok()?;
                let p = d.path().join("Bin");
                p.join("kAPI7.tlb").is_file().then_some((n, p))
            })
            .collect::<Vec<_>>();
        v.sort_by_key(|x| x.0);
        v.pop().map(|x| x.1)
    }
    fn lib(path: &Path) -> Result<ITypeLib> {
        let n = wide(&path.to_string_lossy());
        unsafe { Ok(LoadTypeLibEx(PCWSTR(n.as_ptr()), REGKIND_NONE)?) }
    }
    fn title(t: &ITypeInfo, m: i32) -> Result<(String, String)> {
        unsafe {
            let (mut n, mut d) = (BSTR::new(), BSTR::new());
            t.GetDocumentation(m, Some(&mut n), Some(&mut d), std::ptr::null_mut(), None)?;
            Ok((n.to_string(), d.to_string()))
        }
    }
    fn attr(t: &ITypeInfo) -> Result<(GUID, TYPEKIND, u16, u16)> {
        unsafe {
            let p = t.GetTypeAttr()?;
            let a = &*p;
            let out = (a.guid, a.typekind, a.cFuncs, a.cVars);
            t.ReleaseTypeAttr(p);
            Ok(out)
        }
    }
    fn members(t: &ITypeInfo, n: u16) -> Result<Vec<(i32, i32, u16, String)>> {
        let mut out = vec![];
        for j in 0..n {
            unsafe {
                let f = t.GetFuncDesc(j.into())?;
                let desc = &*f;
                let ret = desc.elemdescFunc.tdesc;
                let vt = ret.vt;
                let user = if vt == VT_USERDEFINED {
                    t.GetRefTypeInfo(ret.Anonymous.hreftype)
                        .ok()
                        .and_then(|x| title(&x, -1).ok())
                        .map(|x| x.0)
                } else {
                    None
                };
                let r = (
                    desc.memid,
                    desc.invkind.0,
                    desc.cParams.max(0) as u16,
                    user.unwrap_or_else(|| format!("VT_{}", vt.0)),
                );
                t.ReleaseFuncDesc(f);
                out.push(r);
            }
        }
        Ok(out)
    }
    fn lookup(bin: &Path, a: &V, name: &str) -> Result<V> {
        let _apt = Apt::init()?;
        let api = s(a, "api", "API7");
        ensure!(matches!(api, "API5" | "API7"), "choose API5 or API7");
        let query = req(
            a,
            if name == "kompas_enum_values" {
                "name"
            } else {
                "query"
            },
        )?
        .trim()
        .to_lowercase();
        ensure!(!query.is_empty() && query.len() < 256, "invalid query");
        let lim = num(a, "k", 6, 20)?.max(1);
        let libs: &[&str] = if name == "kompas_enum_values" {
            &[
                "ksConstants.tlb",
                "ksConstants3D.tlb",
                "kAPI7.tlb",
                "kAPI5.tlb",
            ]
        } else if api == "API7" {
            &["kAPI7.tlb"]
        } else {
            &["kAPI5.tlb", "kAPI2D5COM.tlb", "kAPI3D5COM.tlb"]
        };
        let mut rows = vec![];
        for fname in libs {
            if !bin.join(fname).is_file() {
                continue;
            }
            let l = lib(&bin.join(fname))?;
            for i in 0..unsafe { l.GetTypeInfoCount() } {
                let t = unsafe { l.GetTypeInfo(i)? };
                let (owner, _) = title(&t, -1)?;
                let (_, kind, nf, nv) = attr(&t)?;
                if name == "kompas_enum_values" {
                    if !owner.eq_ignore_ascii_case(&query) || kind != TKIND_ENUM {
                        continue;
                    }
                    let mut vs = vec![];
                    for j in 0..nv.min(256) {
                        unsafe {
                            let p = t.GetVarDesc(j.into())?;
                            let d = &*p;
                            let row = if d.varkind == VAR_CONST && !d.Anonymous.lpvarValue.is_null()
                            {
                                let nm = title(&t, d.memid).map(|x| x.0);
                                let val = i32::try_from(&*d.Anonymous.lpvarValue);
                                nm.ok().zip(val.ok())
                            } else {
                                None
                            };
                            t.ReleaseVarDesc(p);
                            if let Some((nm, v)) = row {
                                vs.push(json!({"name":nm,"value":v}))
                            }
                        }
                    }
                    return Ok(json!({"name":owner,"source":fname,"values":vs,"truncated":nv>256}));
                }
                if query.contains('.') && !query.starts_with(&(owner.to_lowercase() + ".")) {
                    continue;
                }
                for (id, k, n, ret) in members(&t, nf)? {
                    let (mn, doc) = title(&t, id)?;
                    let sym = format!("{owner}.{mn}");
                    let score = if sym.eq_ignore_ascii_case(&query) {
                        0
                    } else if mn.eq_ignore_ascii_case(&query) {
                        1
                    } else if sym.to_lowercase().contains(&query) {
                        2
                    } else {
                        continue;
                    };
                    if rows.len() < 4096 {
                        rows.push((score,json!({"owner":owner,"symbol":sym,"member_kind":match k{2=>"property_get",4|8=>"property_put",_=>"method"},"return_type":ret,"parameters":n,"summary":doc.chars().take(500).collect::<String>(),"source":fname})))
                    }
                }
            }
        }
        ensure!(
            name != "kompas_enum_values",
            "enum not found in installed KOMPAS type libraries"
        );
        rows.sort_by_key(|x| x.0);
        Ok(json!(
            rows.into_iter().take(lim).map(|r| r.1).collect::<Vec<_>>()
        ))
    }
    fn dispatchable(t: &ITypeInfo, depth: u16) -> Result<bool> {
        if depth > 16 {
            return Ok(false);
        }
        unsafe {
            let p = t.GetTypeAttr()?;
            let a = &*p;
            let id = a.guid;
            let kind = a.typekind;
            let dual = (a.wTypeFlags & (TYPEFLAG_FDUAL.0 as u16)) != 0;
            let count = a.cImplTypes;
            t.ReleaseTypeAttr(p);
            if id == IDispatch::IID || kind == TKIND_DISPATCH || dual {
                return Ok(true);
            }
            if kind == TKIND_INTERFACE {
                for i in 0..count.min(16) {
                    if let Ok(h) = t.GetRefTypeOfImplType(i.into())
                        && let Ok(b) = t.GetRefTypeInfo(h)
                        && dispatchable(&b, depth + 1)?
                    {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        }
    }
    struct Types(std::collections::HashMap<String, GUID>);
    impl Types {
        fn new(bin: &Path) -> Result<Self> {
            let l = lib(&bin.join("kAPI7.tlb"))?;
            let mut map = std::collections::HashMap::new();
            for i in 0..unsafe { l.GetTypeInfoCount() } {
                let t = unsafe { l.GetTypeInfo(i)? };
                let (id, k, _, _) = attr(&t)?;
                if (k == TKIND_DISPATCH || k == TKIND_INTERFACE) && dispatchable(&t, 0)? {
                    map.insert(title(&t, -1)?.0, id);
                }
            }
            Ok(Self(map))
        }
        fn cast(&self, obj: &IDispatch, name: &str) -> Result<IDispatch> {
            let id = self
                .0
                .get(name)
                .with_context(|| format!("no type {name}"))?;
            unsafe {
                let mut p = std::ptr::null_mut();
                obj.query(id, &mut p)
                    .ok()
                    .with_context(|| format!("KOMPAS does not implement {name}"))?;
                ensure!(!p.is_null(), "null {name}");
                Ok(IDispatch::from_raw(p))
            }
        }
    }
    fn active(prog: &str, allow_activation: bool) -> Result<IDispatch> {
        let n = wide(prog);
        unsafe {
            let id = CLSIDFromProgID(PCWSTR(n.as_ptr()))?;
            let mut u: Option<IUnknown> = None;
            match GetActiveObject(&id,None,&mut u){Ok(())=>Ok(u.context("no active CAD application")?.cast()?),Err(_) if allow_activation=>Ok(CoCreateInstance(&id,None,CLSCTX_LOCAL_SERVER).context("KOMPAS COM activation failed")?),Err(e)=>Err(e).context("no KOMPAS entry in the running object table; start it in the same user session, or explicitly set kompas_allow_activation=true") }
        }
    }
    fn invoke(o: &IDispatch, name: &str, mut args: Vec<VARIANT>, put: bool) -> Result<VARIANT> {
        let w = wide(name);
        let p = PCWSTR(w.as_ptr());
        let nil = GUID::zeroed();
        let mut id = 0;
        unsafe {
            o.GetIDsOfNames(&nil, &p, 1, 0, &mut id)
                .with_context(|| format!("KOMPAS property {name}"))?;
        }
        args.reverse();
        let mut key = -3i32;
        let d = DISPPARAMS {
            rgvarg: if args.is_empty() {
                std::ptr::null_mut()
            } else {
                args.as_mut_ptr()
            },
            cArgs: args.len() as u32,
            rgdispidNamedArgs: if put { &mut key } else { std::ptr::null_mut() },
            cNamedArgs: u32::from(put),
        };
        let mut ret = VARIANT::default();
        unsafe {
            o.Invoke(
                id,
                &nil,
                0,
                if put {
                    DISPATCH_PROPERTYPUT
                } else {
                    DISPATCH_METHOD | DISPATCH_PROPERTYGET
                },
                &d,
                Some(&mut ret),
                None,
                None,
            )
            .with_context(|| format!("native COM: {name}"))?;
        }
        Ok(ret)
    }
    fn object(v: &VARIANT) -> Result<IDispatch> {
        if let Ok(x) = IDispatch::try_from(v) {
            return Ok(x);
        }
        Ok(IUnknown::try_from(v)?.cast()?)
    }
    fn ob(o: &IDispatch, p: &str) -> Result<IDispatch> {
        object(&invoke(o, p, vec![], false)?)
    }
    fn item(o: &IDispatch, n: i32) -> Result<IDispatch> {
        object(&invoke(o, "Item", vec![n.into()], false)?)
    }
    fn int(o: &IDispatch, n: &str) -> Result<i32> {
        Ok(i32::try_from(&invoke(o, n, vec![], false)?)?)
    }
    fn txt(o: &IDispatch, n: &str) -> Result<String> {
        let v = invoke(o, n, vec![], false)?;
        if let Ok(t) = object(&v) {
            return Ok(BSTR::try_from(&invoke(&t, "Str", vec![], false)?)?.to_string());
        }
        Ok(BSTR::try_from(&v)?.to_string())
    }
    fn set_txt(o: &IDispatch, n: &str, val: &str) -> Result<()> {
        let v = invoke(o, n, vec![], false)?;
        if let Ok(t) = object(&v) {
            invoke(&t, "Str", vec![val.into()], true)?;
        } else {
            invoke(o, n, vec![val.into()], true)?;
        }
        Ok(())
    }
    fn edit_target(
        d: &Open,
        ty: &Types,
        spw: bool,
        kind: &str,
        a: &V,
        apply_new: Option<&str>,
    ) -> Result<String> {
        match kind {
            "roughness" => {
                ensure!(!spw, "roughness edit requires a .cdw drawing");
                let view_num = num(a, "view_number", 0, i32::MAX as u64)? as i32;
                let ref_id = num(a, "reference", 0, i32::MAX as u64)? as i32;
                let vs = views(&d.doc, ty)?;
                let nv = int(&vs, "Count")?;
                let mut found_view = None;
                for i in 0..nv {
                    let v = ty.cast(&item(&vs, i)?, "IView")?;
                    if int(&v, "Number")? == view_num {
                        found_view = Some(v);
                        break;
                    }
                }
                let view = found_view.context("view_number not found in drawing")?;
                let sc = ty.cast(&view, "ISymbols2DContainer")?;
                let rr = ob(&sc, "Roughs")?;
                let nr = int(&rr, "Count")?;
                let mut matches = vec![];
                for j in 0..nr {
                    let r = ty.cast(&item(&rr, j)?, "IRough")?;
                    if int(&r, "Reference")? == ref_id {
                        matches.push(r);
                    }
                }
                ensure!(
                    matches.len() == 1,
                    "expected exactly one roughness with reference {ref_id} in view {view_num}"
                );
                let obj = &matches[0];
                let param = ty.cast(obj, "IRoughParams")?;
                let cur = txt(&param, "RoughParamText")?;
                if let Some(new_val) = apply_new {
                    set_txt(&param, "RoughParamText", new_val)?;
                    invoke(obj, "Update", vec![], false)?;
                }
                Ok(cur)
            }
            "spec_cell" => {
                ensure!(spw, "spec_cell edit requires a .spw specification");
                let desc = num(a, "description", 0, 255)?;
                let row_idx = num(a, "row_index", 0, i32::MAX as u64)? as i32;
                let col_type = num(a, "column_type", 0, i32::MAX as u64)? as i32;
                let objs = base_objects(&d.doc, ty, desc)?;
                let n = int(&objs, "Count")?;
                ensure!(row_idx < n, "row_index out of range");
                let raw = item(&objs, row_idx)?;
                let obj = ty.cast(&raw, "ISpecificationBaseObject").unwrap_or(raw);
                let cs = cols(&obj, ty)?;
                let nc = int(&cs, "Count")?;
                let mut matches = vec![];
                for j in 0..nc {
                    let c = item(&cs, j)?;
                    if int(&c, "ColumnType")? == col_type {
                        matches.push(c);
                    }
                }
                ensure!(
                    matches.len() == 1,
                    "expected exactly one column with column_type {col_type} in row {row_idx}"
                );
                let col = &matches[0];
                let cur = txt(col, "Text")?;
                if let Some(new_val) = apply_new {
                    set_txt(col, "Text", new_val)?;
                    invoke(&obj, "Update", vec![], false)?;
                }
                Ok(cur)
            }
            "stamp_cell" => {
                let sheet_idx = num(a, "view_number", 0, 255)? as i32;
                let cell_id = num(a, "cell_id", 0, i32::MAX as u64)? as i32;
                ensure!(cell_id > 0, "cell_id > 0 required for stamp_cell");
                let base = d.base.as_ref().context("base document unavailable")?;
                let sheets = ob(base, "LayoutSheets")?;
                let ns = int(&sheets, "Count")?;
                ensure!(sheet_idx < ns, "sheet index out of range");
                let sheet = item(&sheets, sheet_idx)?;
                let stamp = ob(&sheet, "Stamp")?;
                let text = object(&invoke(&stamp, "Text", vec![cell_id.into()], false)?)?;
                let cur = BSTR::try_from(&invoke(&text, "Str", vec![], false)?)?.to_string();
                if let Some(new_val) = apply_new {
                    invoke(&text, "Str", vec![new_val.into()], true)?;
                    invoke(&stamp, "Update", vec![], false)?;
                }
                Ok(cur)
            }
            _ => bail!("kind must be roughness, spec_cell, or stamp_cell"),
        }
    }
    struct Open {
        base: Option<IDispatch>,
        doc: IDispatch,
    }
    impl Open {
        fn new(app: &IDispatch, ty: &Types, p: &Path, spw: bool, ro: bool) -> Result<Self> {
            let docs = ty.cast(&ob(app, "Documents")?, "IDocuments")?;
            let d = object(&invoke(
                &docs,
                "Open",
                vec![p.to_string_lossy().as_ref().into(), false.into(), ro.into()],
                false,
            )?)?;
            let mut g = Self {
                base: Some(d.clone()),
                doc: d.clone(),
            };
            g.doc = ty.cast(
                &d,
                if spw {
                    "ISpecificationDocument"
                } else {
                    "IDrawingDocument"
                },
            )?;
            Ok(g)
        }
        fn close(mut self) -> Result<()> {
            if let Some(o) = &self.base {
                invoke(o, "Close", vec![0i32.into()], false)?;
            }
            self.base = None;
            Ok(())
        }
    }
    impl Drop for Open {
        fn drop(&mut self) {
            if let Some(o) = self.base.take() {
                let _ = invoke(&o, "Close", vec![0i32.into()], false);
            }
        }
    }
    fn views(d: &IDispatch, ty: &Types) -> Result<IDispatch> {
        ty.cast(&ob(&ob(d, "ViewsAndLayersManager")?, "Views")?, "IViews")
    }
    fn base_objects(d: &IDispatch, ty: &Types, desc: usize) -> Result<IDispatch> {
        let parent = ob(d, "SpecificationDescriptions")?;
        let x = ty.cast(&item(&parent, desc as i32)?, "ISpecificationDescription")?;
        let coll = ob(&x, "BaseObjects").or_else(|_| ob(&x, "Objects"))?;
        ty.cast(&coll, "ISpecificationBaseObjects").or(Ok(coll))
    }
    fn cols(o: &IDispatch, ty: &Types) -> Result<IDispatch> {
        let b = ty
            .cast(o, "ISpecificationBaseObject")
            .unwrap_or_else(|_| o.clone());
        let c = ob(&b, "Columns")?;
        Ok(ty.cast(&c, "ISpecificationColumns").unwrap_or(c))
    }
    fn inspect(d: &IDispatch, ty: &Types, spw: bool, a: &V) -> Result<V> {
        let start = num(a, "offset", 0, 1_000_000)? as i32;
        let lim = num(a, "limit", 15, 32)?.max(1) as i32;
        let collection = if spw {
            base_objects(d, ty, num(a, "description", 0, 255)?)?
        } else {
            views(d, ty)?
        };
        let n = int(&collection, "Count")?;
        let mut rows = vec![];
        for i in start..n.min(start + lim) {
            let o = item(&collection, i)?;
            if spw {
                let b = ty.cast(&o, "ISpecificationBaseObject").unwrap_or(o);
                let mut r = json!({"index":i,"object_type":int(&b,"ObjectType")?});
                let c = cols(&b, ty)?;
                let nc = int(&c, "Count")?;
                let mut vs = vec![];
                for j in 0..nc.min(32) {
                    let v = item(&c, j)?;
                    vs.push(json!({"type":int(&v,"ColumnType")?,"text":txt(&v,"Text")?.chars().take(1024).collect::<String>()}));
                }
                r["columns"] = json!(vs);
                r["columns_truncated"] = json!(nc > 32);
                rows.push(r);
            } else {
                let v = ty.cast(&o, "IView")?;
                let dc = ty.cast(&v, "IDrawingContainer")?;
                let sc = ty.cast(&v, "ISymbols2DContainer")?;
                let mut row = json!({"index":i,"number":int(&v,"Number")?,"name":txt(&v,"Name")?,"scale":f64::try_from(&invoke(&v,"Scale",vec![],false)?)?});
                for (out, p, owner) in [
                    ("lines", "LineSegments", &dc),
                    ("ellipses", "Ellipses", &dc),
                    ("circles", "Circles", &dc),
                    ("hatches", "Hatches", &dc),
                    ("leaders", "Leaders", &sc),
                    ("linear_dims", "LineDimensions", &sc),
                    ("angle_dims", "AngleDimensions", &sc),
                ] {
                    row[out] = json!(int(&ob(owner, p)?, "Count")?);
                }
                let rr = ob(&sc, "Roughs")?;
                let count = int(&rr, "Count")?;
                let mut rs = vec![];
                for j in 0..count.min(24) {
                    let raw = item(&rr, j)?;
                    let v = ty.cast(&raw, "IRough")?;
                    rs.push(json!({"reference":int(&v,"Reference")?,"text":txt(&ty.cast(&v,"IRoughParams")?,"RoughParamText")?}));
                }
                row["rough_count"] = json!(count);
                row["roughs"] = json!(rs);
                rows.push(row);
            }
        }
        Ok(json!({"kind":if spw{"spw"}else{"cdw"},"total":n,"items":rows}))
    }
    fn perform(app: &App, name: &str, a: &V, bin: &Path) -> Result<V> {
        ensure!(
            app.cfg["kompas_live"] == true && app.mode != "safe",
            "set kompas_live=true and use developer/agent mode for live CAD"
        );
        let src = app.resolve(req(a, "path")?, false)?;
        let ext = src
            .path
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        ensure!(matches!(ext.as_str(), "cdw" | "spw"), "requires CDW/SPW");
        let spw = ext == "spw";
        let b = project::read(&src.path, project::MAX)?;
        let sha = project::hash(&b);
        let exp = s(a, "expected_sha256", "");
        ensure!(exp.is_empty() || sha == exp, "source changed");
        let fmt = s(a, "format", "pdf");
        let dry_run =
            name == "kompas_edit_copy" && a.get("dry_run").and_then(V::as_bool).unwrap_or(true);
        let publish = name == "kompas_export" || (name == "kompas_edit_copy" && !dry_run);
        if name == "kompas_edit_copy" && !dry_run {
            ensure!(
                !exp.is_empty() && exp == sha,
                "expected_sha256 matching source required when dry_run=false"
            );
        }
        let dst = if publish {
            let p = app.resolve(req(a, "output_path")?, true)?;
            let extension = if name == "kompas_edit_copy" {
                ext.as_str()
            } else {
                fmt
            };
            ensure!(
                p.path
                    .extension()
                    .and_then(|x| x.to_str())
                    .is_some_and(|x| x.eq_ignore_ascii_case(extension))
                    && !p.path.exists(),
                "new output with matching extension required"
            );
            Some(p)
        } else {
            None
        };
        let temp = tempfile::Builder::new()
            .prefix("bridge-rust-cad-")
            .tempdir()?;
        let work = temp.path().join(format!("input.{ext}"));
        fs::write(&work, &b)?;
        let out = temp.path().join(format!("print.{fmt}"));
        let _apt = Apt::init()?;
        let api = active(
            "KOMPAS.Application.7",
            app.cfg["kompas_allow_activation"] == true,
        )?;
        let ty = Types::new(bin)?;
        let mut result = match name {
            "kompas_document_info" => {
                let d = Open::new(&api, &ty, &work, spw, true)?;
                let r = inspect(&d.doc, &ty, spw, a)?;
                d.close()?;
                r
            }
            "kompas_export" => {
                ensure!(
                    matches!(fmt, "pdf" | "png") && !(fmt == "png" && spw),
                    "use PDF for SPW; PDF or PNG for CDW"
                );
                let dpi = num(a, "dpi", 300, 400)?;
                ensure!(dpi >= 72, "minimum 72 DPI");
                let ok = if fmt == "pdf" {
                    let dll = bin.join("Pdf2d.dll");
                    ensure!(dll.is_file(), "Pdf2d.dll not installed");
                    let cv = object(&invoke(
                        &api,
                        "Converter",
                        vec![dll.to_string_lossy().as_ref().into()],
                        false,
                    )?)?;
                    bool::try_from(&invoke(
                        &cv,
                        "Convert",
                        vec![
                            work.to_string_lossy().as_ref().into(),
                            out.to_string_lossy().as_ref().into(),
                            0i32.into(),
                            false.into(),
                        ],
                        false,
                    )?)?
                } else {
                    let d = Open::new(&api, &ty, &work, false, true)?;
                    invoke(&d.doc, "Active", vec![true.into()], true)?;
                    let actual = txt(&ob(&api, "ActiveDocument")?, "PathName")?;
                    ensure!(
                        fs::canonicalize(actual)? == fs::canonicalize(&work)?,
                        "temporary drawing not active"
                    );
                    let k5 = active(
                        "KOMPAS.Application.5",
                        app.cfg["kompas_allow_activation"] == true,
                    )?;
                    let d2 = ob(&k5, "ActiveDocument2D")?;
                    let pp = ob(&d2, "RasterFormatParam")?;
                    invoke(&pp, "Init", vec![], false)?;
                    for (n, v) in [
                        ("format", 3),
                        ("colorBPP", 24),
                        ("colorType", 0),
                        ("extResolution", dpi as i32),
                        ("multiPageOutput", 0),
                        ("onlyThinLine", 0),
                    ] {
                        invoke(&pp, n, vec![v.into()], true)?;
                    }
                    invoke(&pp, "extScale", vec![1.0f64.into()], true)?;
                    let ok = bool::try_from(&invoke(
                        &d2,
                        "SaveAsToRasterFormat",
                        vec![out.to_string_lossy().as_ref().into(), pp.into()],
                        false,
                    )?)?;
                    d.close()?;
                    ok
                };
                ensure!(ok, "native converter returned failure");
                json!({"format":fmt,"converted":true})
            }
            "kompas_edit_copy" => {
                let kind = req(a, "kind")?;
                let old_text = s(a, "old_text", "");
                let new_text = s(a, "new_text", "");
                ensure!(
                    !old_text.contains(['\r', '\n']) && !new_text.contains(['\r', '\n']),
                    "single-line text only"
                );
                ensure!(
                    old_text.len() <= 512 && new_text.len() <= 512,
                    "text too long (max 512 bytes)"
                );
                if !dry_run {
                    ensure!(
                        old_text != new_text,
                        "old_text and new_text must differ when dry_run=false"
                    );
                }
                let d = Open::new(&api, &ty, &work, spw, dry_run)?;
                let cur = edit_target(&d, &ty, spw, kind, a, None)?;
                if dry_run {
                    d.close()?;
                    json!({
                        "dry_run": true,
                        "kind": kind,
                        "observed": cur,
                        "old_text": old_text,
                        "new_text": new_text,
                        "matches": old_text.is_empty() || cur == old_text,
                        "reopened": false
                    })
                } else {
                    ensure!(
                        cur == old_text,
                        "old_text does not match current value ({cur:?}); nothing published"
                    );
                    edit_target(&d, &ty, spw, kind, a, Some(new_text))?;
                    if let Some(base) = &d.base {
                        invoke(base, "Save", vec![], false)?;
                    }
                    d.close()?;
                    let verify = Open::new(&api, &ty, &work, spw, true)?;
                    let observed = edit_target(&verify, &ty, spw, kind, a, None)?;
                    verify.close()?;
                    ensure!(
                        observed == new_text,
                        "saved copy did not pass reopened readback ({observed:?})"
                    );
                    json!({
                        "dry_run": false,
                        "kind": kind,
                        "old": cur,
                        "new": new_text,
                        "observed": observed,
                        "reopened": true
                    })
                }
            }
            _ => bail!("unknown KOMPAS operation"),
        };
        ensure!(
            project::hash(&project::read(&src.path, project::MAX)?) == sha,
            "source changed during CAD operation"
        );
        if name == "kompas_document_info" && spw && result["total"] == 0 {
            result["note"] = json!(
                "No BaseObjects were returned for this specification description. This is not proof that the sheet has no visible positions."
            );
        }
        result["source"] = json!(src.label);
        result["source_sha256"] = json!(sha);
        if let Some(dst) = dst {
            let src_out = if name == "kompas_edit_copy" {
                &work
            } else {
                &out
            };
            let data = project::read(src_out, project::MAX)?;
            ensure!(!data.is_empty(), "empty CAD output");
            if name == "kompas_export" {
                if fmt == "pdf" {
                    let n = lopdf::Document::load_mem(&data)?.get_pages().len();
                    ensure!(n > 0, "empty PDF");
                    result["pages"] = json!(n);
                } else {
                    let rr = image::ImageReader::new(Cursor::new(&data)).with_guessed_format()?;
                    ensure!(rr.format() == Some(image::ImageFormat::Png), "expected PNG");
                    let (w, h) = rr.into_dimensions()?;
                    ensure!(
                        u64::from(w) * u64::from(h) <= 120_000_000,
                        "image too large"
                    );
                    image::load_from_memory_with_format(&data, image::ImageFormat::Png)?;
                    result["pixels"] = json!([w, h]);
                }
            }
            result["output"] = json!(dst.label);
            result["output_sha256"] = json!(project::hash(&data));
            result["change_id"] = app.transact(
                name,
                vec![Change {
                    name: dst.label,
                    before: None,
                    after: Node::File(data),
                }],
                false,
                "",
                name,
            )?["change_id"]
                .clone();
        }
        Ok(result)
    }
    pub fn handle(app: &App, name: &str, a: &V) -> Result<V> {
        let bin = bin(app);
        if name == "kompas_status" {
            return Ok(
                json!({"installed":bin.is_some(),"windows":true,"live_enabled":app.cfg["kompas_live"]==true,"backend":"native IDispatch / installed type libraries; no Python","application_running":"not probed"}),
            );
        }
        let bin = bin.context(
            "KOMPAS type libraries unavailable; set kompas_bin to the installed Bin folder",
        )?;
        if matches!(name, "kompas_api_search" | "kompas_enum_values") {
            lookup(&bin, a, name)
        } else {
            perform(app, name, a, &bin)
        }
    }
}
#[cfg(windows)]
pub use win::handle;
