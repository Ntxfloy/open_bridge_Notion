//! Black-box integration tests. Every fixture is created inside a temporary directory.
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};
const BIN: &str = env!("CARGO_BIN_EXE_OpenNotionBridge-Rust");
struct Fx {
    tmp: tempfile::TempDir,
    ws: PathBuf,
    cfg: PathBuf,
}
impl Fx {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("work");
        let reference = tmp.path().join("ref");
        fs::create_dir(&ws).unwrap();
        fs::create_dir(&reference).unwrap();
        let cfg = tmp.path().join("bridge-rust.json");
        fs::write(&cfg,serde_json::to_vec(&json!({"mode":"developer","workspaces":{"work":ws,"ref":reference},"default_workspace":"work","readonly_workspaces":["ref"],"tunnel_mode":"none","kompas_live":false})).unwrap()).unwrap();
        Self { tmp, ws, cfg }
    }
    fn raw(&self, name: &str, v: Value) -> std::process::Output {
        let mut f = tempfile::NamedTempFile::new_in(self.tmp.path()).unwrap();
        serde_json::to_writer(&mut f, &v).unwrap();
        f.flush().unwrap();
        Command::new(BIN)
            .arg("--config")
            .arg(&self.cfg)
            .args(["--call", name, "--args-file"])
            .arg(f.path())
            .output()
            .unwrap()
    }
    fn call(&self, n: &str, v: Value) -> Value {
        let o = self.raw(n, v);
        assert!(
            o.status.success(),
            "{n}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        serde_json::from_slice(&o.stdout).unwrap()
    }
    fn config(&self, change: impl FnOnce(&mut Value)) {
        let mut cfg = serde_json::from_slice(&fs::read(&self.cfg).unwrap()).unwrap();
        change(&mut cfg);
        fs::write(&self.cfg, serde_json::to_vec(&cfg).unwrap()).unwrap();
    }
}
fn archive(p: &Path, files: &[(&str, &str)]) {
    let mut z = zip::ZipWriter::new(fs::File::create(p).unwrap());
    for (n, x) in files {
        z.start_file(
            *n,
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        z.write_all(x.as_bytes()).unwrap();
    }
    z.finish().unwrap();
}
#[test]
fn docx_extracts_text_and_entities() {
    let f = Fx::new();
    archive(
        &f.ws.join("a.docx"),
        &[(
            "word/document.xml",
            "<document><p><t>Привет &amp; Rust</t></p><p><t>строка 2</t></p></document>",
        )],
    );
    let d = f.call("read_document", json!({"path":"a.docx"}));
    let s = d["text"].as_str().unwrap();
    assert!(s.contains("Привет & Rust") && s.contains("строка 2"));
}
#[test]
fn xlsx_reads_shared_strings_and_numbers() {
    let f = Fx::new();
    archive(
        &f.ws.join("a.xlsx"),
        &[
            ("xl/sharedStrings.xml", "<sst><si><t>время</t></si></sst>"),
            (
                "xl/worksheets/sheet1.xml",
                "<worksheet><row><c t='s'><v>0</v></c><c><v>42</v></c></row></worksheet>",
            ),
        ],
    );
    let d = f.call("read_document", json!({"path":"a.xlsx"}));
    assert!(d["text"].as_str().unwrap().contains("время\t42"));
}
#[test]
fn pptx_orders_slides_numerically() {
    let f = Fx::new();
    archive(
        &f.ws.join("a.pptx"),
        &[
            (
                "ppt/slides/slide10.xml",
                "<slide><p><t>tenth</t></p></slide>",
            ),
            (
                "ppt/slides/slide2.xml",
                "<slide><p><t>second</t></p></slide>",
            ),
        ],
    );
    let d = f.call("read_document", json!({"path":"a.pptx"}));
    let s = d["text"].as_str().unwrap();
    assert!(s.find("second").unwrap() < s.find("tenth").unwrap());
}
#[test]
fn pdf_uses_only_requested_page() {
    use lopdf::{
        Document, Object, Stream,
        content::{Content, Operation},
        dictionary,
    };
    let f = Fx::new();
    let mut d = Document::with_version("1.5");
    let pages = d.new_object_id();
    let font =
        d.add_object(dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica"});
    let res = d.add_object(dictionary! {"Font"=>dictionary!{"F1"=>font}});
    let mut ids = Vec::new();
    for word in ["first-page", "second-page"] {
        let ops = Content {
            operations: vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
                Operation::new("Tj", vec![Object::string_literal(word)]),
                Operation::new("ET", vec![]),
            ],
        };
        let body = d.add_object(Stream::new(dictionary! {}, ops.encode().unwrap()));
        let id=d.add_object(dictionary!{"Type"=>"Page","Parent"=>pages,"MediaBox"=>vec![0.into(),0.into(),400.into(),500.into()],"Resources"=>res,"Contents"=>body});
        ids.push(Object::Reference(id));
    }
    d.objects.insert(
        pages,
        Object::Dictionary(dictionary! {"Type"=>"Pages","Count"=>2,"Kids"=>ids}),
    );
    let cat = d.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages});
    d.trailer.set("Root", cat);
    d.save(f.ws.join("a.pdf")).unwrap();
    let o = f.call("read_document", json!({"path":"a.pdf","pages":"2"}));
    let s = o["text"].as_str().unwrap();
    assert!(s.contains("second-page") && !s.contains("first-page"));
}
#[test]
fn real_git_workflow_on_temporary_repository() {
    let f = Fx::new();
    for args in [
        vec!["init", "-q", "-b", "trunk"],
        vec!["config", "core.autocrlf", "false"],
        vec!["config", "user.name", "Bridge QA"],
        vec!["config", "user.email", "bridge-qa@example.invalid"],
    ] {
        assert!(
            Command::new("git")
                .current_dir(&f.ws)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    fs::write(f.ws.join("note.txt"), "base\n").unwrap();
    f.call("git_add", json!({"paths":["note.txt"]}));
    f.call("git_commit", json!({"message":"fixture base"}));
    f.call(
        "git_branch",
        json!({"action":"create","name":"test-feature"}),
    );
    fs::write(f.ws.join("note.txt"), "changed\n").unwrap();
    assert!(
        f.call("git_diff", json!({}))["stdout"]
            .as_str()
            .unwrap()
            .contains("+changed")
    );
    f.call("git_restore", json!({"paths":["note.txt"]}));
    assert_eq!(fs::read_to_string(f.ws.join("note.txt")).unwrap(), "base\n");
    assert!(
        f.call("git_log", json!({"max_count":1}))["stdout"]
            .as_str()
            .unwrap()
            .contains("fixture base")
    );
    assert!(
        f.call("git_status", json!({}))["stdout"]
            .as_str()
            .unwrap()
            .contains("test-feature")
    );
}
#[test]
fn mode_ref_and_unreviewed_commands_fail_without_mutation() {
    let f = Fx::new();
    assert!(
        !f.raw("write_file", json!({"path":"@ref/a.txt","content":"x"}))
            .status
            .success()
    );
    assert!(!f.raw("take_screenshot", json!({})).status.success());
    f.config(|c| {
        c["mode"] = json!("safe");
    });
    assert!(
        !f.raw("write_file", json!({"path":"a.txt","content":"x"}))
            .status
            .success()
    );
    assert!(!f.ws.join("a.txt").exists());
    assert_eq!(f.call("get_status", json!({}))["mode"], "safe");
}
#[test]
fn named_build_recipe_is_not_a_shell() {
    let f = Fx::new();
    f.config(|v|{v["readonly_workspaces"]=json!([]);v["recipes"]=json!({"compiler-info":{"program":env!("CARGO"),"args":["--version"],"timeout_sec":10}});});
    let r = f.call("run_command", json!({"command":"compiler-info"}));
    assert_eq!(r["exit_code"], 0);
    assert!(r["stdout"].as_str().unwrap().contains("cargo"));
    assert!(
        !f.raw("run_command", json!({"command":"unregistered-name"}))
            .status
            .success()
    );
}
#[test]
fn copy_move_directory_roundtrip_on_disk() {
    let f = Fx::new();
    fs::create_dir_all(f.ws.join("tree/a/empty")).unwrap();
    fs::write(f.ws.join("tree/a/data"), [0, 1, 255]).unwrap();
    f.call("copy_path", json!({"source":"tree","destination":"copy"}));
    assert_eq!(fs::read(f.ws.join("copy/a/data")).unwrap(), [0, 1, 255]);
    let c = f.call("move_path", json!({"source":"copy","destination":"dest"}));
    assert!(!f.ws.join("copy").exists());
    assert!(f.ws.join("dest/a/empty").is_dir());
    f.call("undo_change", json!({"change_id":c["change_id"]}));
    assert!(f.ws.join("copy/a/empty").is_dir());
    assert!(!f.ws.join("dest").exists());
}
#[test]
fn no_default_kompas_dependency() {
    let f = Fx::new();
    let s = f.call("get_status", json!({}));
    assert_eq!(s["python_runtime"], false);
    assert_eq!(s["kompas_compiled"], cfg!(feature = "kompas"));
    assert!(!f.raw("kompas_edit_copy", json!({})).status.success());
    if !cfg!(feature = "kompas") {
        assert!(!f.raw("kompas_status", json!({})).status.success());
    }
}

#[test]
fn journal_limit_refuses_before_changing_project() {
    let f = Fx::new();
    let p = f.ws.join("doc.txt");
    fs::write(&p, "before\n").unwrap();
    f.config(|v| v["backups"] = json!({"enabled":true,"max_total_mb":0}));
    let out = f.raw(
        "write_file",
        json!({"path":"doc.txt","content":"changed\n"}),
    );
    assert!(!out.status.success());
    assert_eq!(fs::read(p).unwrap(), b"before\n");
}
#[test]
fn read_pagination_never_repeats_on_one_oversize_line() {
    let f = Fx::new();
    fs::write(f.ws.join("long.txt"), vec![b'x'; 910000]).unwrap();
    assert!(
        !f.raw("read_file", json!({"path":"long.txt","max_lines":1}))
            .status
            .success()
    );
    let v = f.call(
        "read_document",
        json!({"path":"long.txt","max_chars":8,"offset_chars":50}),
    );
    assert_eq!(v["text"], "xxxxxxxx");
}
#[test]
fn git_obeys_project_filter_and_requested_path() {
    let f = Fx::new();
    for args in [
        vec!["init", "-q"],
        vec!["config", "core.autocrlf", "false"],
        vec!["config", "user.name", "Fixture"],
        vec!["config", "user.email", "fixture@example.invalid"],
    ] {
        assert!(
            Command::new("git")
                .current_dir(&f.ws)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    for n in ["first.txt", "second.txt", "excluded-note.txt"] {
        fs::write(f.ws.join(n), "initial\n").unwrap();
    }
    for args in [
        vec!["add", "--", "first.txt", "second.txt", "excluded-note.txt"],
        vec!["-c", "commit.gpgsign=false", "commit", "-qm", "fixture"],
    ] {
        assert!(
            Command::new("git")
                .current_dir(&f.ws)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    f.config(|v| v["extra_deny_globs"] = json!(["excluded-*"]));
    for (n, value) in [
        ("first.txt", "FIRST"),
        ("second.txt", "SECOND"),
        ("excluded-note.txt", "PRIVATE_TEST_MARKER"),
    ] {
        fs::write(f.ws.join(n), value).unwrap();
    }
    let diff = f.call("git_diff", json!({}));
    let d = diff["stdout"].as_str().unwrap();
    assert!(d.contains("FIRST") && d.contains("SECOND") && !d.contains("PRIVATE_TEST_MARKER"));
    let single = f.call("git_diff", json!({"path":"first.txt"}));
    let d = single["stdout"].as_str().unwrap();
    assert!(d.contains("FIRST") && !d.contains("SECOND"));
    assert!(
        !f.raw("git_show", json!({"path":"excluded-note.txt","ref":"HEAD"}))
            .status
            .success()
    );
}
