//! Round trips through MCP stdio. Each request starts the built executable with
//! a disposable config, so no result can depend on an in-memory checkpoint.
use serde_json::{Value, json};
#[path = "support/mcp_stdio.rs"]
mod mcp_stdio;
use mcp_stdio::request;
use std::{fs, path::PathBuf};

struct Workspace {
    _temp: tempfile::TempDir,
    project: PathBuf,
    cfg: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("work");
        let project = root.join("app");
        fs::create_dir_all(&project).unwrap();
        let cfg = t.path().join("bridge-rust.json");
        fs::write(
            &cfg,
            serde_json::to_vec(&json!({
                "mode":"developer","workspaces":{"test":root},"default_workspace":"test",
                "tunnel_mode":"none","kompas_live":false,"allow_shell":false
            }))
            .unwrap(),
        )
        .unwrap();
        Self {
            _temp: t,
            project,
            cfg,
        }
    }

    fn read_only(&self) {
        let mut cfg: Value = serde_json::from_slice(&fs::read(&self.cfg).unwrap()).unwrap();
        cfg["mode"] = json!("safe");
        fs::write(&self.cfg, serde_json::to_vec(&cfg).unwrap()).unwrap();
    }

    fn send(&self, tool: &str, mut args: Value) -> Value {
        args["project"] = json!("@test/app");
        request(&self.cfg, tool, args)
    }

    fn call(&self, tool: &str, args: Value) -> Value {
        let res = self.send(tool, args);
        assert_eq!(res["isError"], false, "{res}");
        serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    fn save(&self, item: &str, file: &str) {
        fs::write(self.project.join(file), "old").unwrap();
        let receipt = self.call(
            "save_checkpoint",
            json!({
                "item":item,"goal":"compare sheet","next_step":"review dimensions","files":[file]
            }),
        );
        assert_eq!(receipt["revision"], 1);
    }
}

#[test]
fn compact_is_smaller_and_stale_evidence_invalidates_a_reported_pass() {
    let t = Workspace::new();
    t.save("drawing", "sheet.cdw");
    fs::write(t.project.join("tests.log"), "pass").unwrap();
    fs::write(t.project.join("before.diff"), "dimensions changed").unwrap();
    t.call(
        "record_check",
        json!({
            "item":"drawing","revision":1,"kind":"test","exit_code":0,
            "command_label":"example-only label","log":"tests.log","diff":"before.diff"
        }),
    );
    t.read_only();
    let full = t.call("resume_work", json!({"item":"drawing"}));
    let brief = t.call("resume_work", json!({"item":"drawing","compact":true}));
    assert!(brief.to_string().len() < full.to_string().len());
    assert_eq!(
        brief["items"][0]["source_paths"],
        json!(["@test/app/sheet.cdw"])
    );
    for label in [
        "sha256",
        "last_check",
        "example-only label",
        "tests.log",
        "before.diff",
    ] {
        assert!(!brief.to_string().contains(label), "{label}");
    }
    assert_eq!(full["items"][0]["last_check"]["outcome"], "recorded_pass");
    assert_eq!(brief["page_summary"]["recorded_pass"], 1);
    assert_eq!(brief["items"][0]["next_action"], "none");
    assert!(brief["next_item_on_page"].is_null());
    fs::write(t.project.join("tests.log"), "edit").unwrap();
    let evidence = t.call("resume_work", json!({"compact":true}));
    assert_eq!(evidence["items"][0]["status"], "stale");
    assert_eq!(evidence["items"][0]["next_action"], "refresh_evidence");
    assert_eq!(evidence["items"][0]["issues"][0]["role"], "log");
    fs::remove_file(t.project.join("sheet.cdw")).unwrap();
    let source = t.call("resume_work", json!({"compact":true}));
    assert_eq!(source["items"][0]["next_action"], "refresh_sources");
    assert_eq!(source["items"][0]["issues"][0]["reason"], "missing");
    assert_eq!(source["items"][0]["revision"], 2);
}

#[test]
fn name_filter_is_literal_unicode_page_local_and_exclusive_of_item() {
    let t = Workspace::new();
    t.save("Чертёж.01", "a.txt");
    t.save("чертёж.02", "b.txt");
    t.save("ЧЕРТЁЖ_03", "c.txt");
    let page = t.call(
        "resume_work",
        json!({"query":"ЧЕРТЁЖ.","compact":true,"limit":1}),
    );
    assert_eq!(page["total"], 2);
    assert_eq!(page["page_summary"]["unverified"], 1);
    assert_eq!(page["next_offset"], 1);
    let next = t.call(
        "resume_work",
        json!({"query":"ЧЕРТЁЖ.","limit":1,"offset":1}),
    );
    assert_eq!(next["total"], 2);
    assert_ne!(page["items"][0]["item"], next["items"][0]["item"]);
    assert!(next["next_offset"].is_null());
    let empty = t.call("resume_work", json!({"query":"missing"}));
    assert_eq!(empty["total"], 0);
    assert_eq!(empty["items"], json!([]));
    assert_eq!(empty["page_summary"]["unverified"], 0);
    assert!(empty["next_item_on_page"].is_null());
    let invalid = t.send(
        "resume_work",
        json!({"item":"Чертёж.01", "query":"ЧЕРТЁЖ."}),
    );
    assert_eq!(invalid["isError"], true);
    let other = request(
        &t.cfg,
        "resume_work",
        json!({"project":"@test","compact":true}),
    );
    assert_eq!(other["isError"], false);
    let out: Value = serde_json::from_str(other["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(out["total"], 0);
}

#[test]
fn page_recommends_a_verified_failure_before_unchecked_work() {
    let t = Workspace::new();
    t.save("failing test", "app.rs");
    fs::write(t.project.join("result.log"), "failure").unwrap();
    fs::write(t.project.join("test.diff"), "test").unwrap();
    t.call(
        "record_check",
        json!({
            "item":"failing test","revision":1,"kind":"test","exit_code":1,
            "command_label":"example-only failure","log":"result.log","diff":"test.diff"
        }),
    );
    t.save("unfinished review", "review.txt");
    t.save("outdated source", "view.rs");
    fs::write(t.project.join("view.rs"), "new").unwrap();
    let page = t.call("resume_work", json!({"compact":true}));
    assert_eq!(
        page["page_summary"],
        json!({
            "failed":1, "stale":1, "unverified":1, "reviewed":0, "recorded_pass":0
        })
    );
    assert_eq!(page["next_item_on_page"], "failing test");
    let failure = t.call("resume_work", json!({"item":"failing test"}));
    assert_eq!(failure["items"][0]["next_action"], "review_failure");
    fs::write(t.project.join("app.rs"), "new").unwrap();
    let stale = t.call("resume_work", json!({"item":"failing test"}));
    assert_eq!(stale["items"][0]["status"], "stale");
    assert_eq!(stale["items"][0]["next_action"], "refresh_sources");
}

#[test]
fn two_matching_views_need_explicit_review_and_stale_images_cannot_stay_reviewed() {
    let t = Workspace::new();
    t.save("drawing", "sheet.cdw");
    for name in ["before.png", "after.png"] {
        image::RgbImage::new(4, 3)
            .save(t.project.join(name))
            .unwrap();
    }
    let one = t.call(
        "record_check",
        json!({
            "item":"drawing","revision":1,"kind":"visual","before":"before.png",
            "view":"front","reviewed":true
        }),
    );
    assert_eq!(one["status"], "unverified");
    let pair = t.call(
        "record_check",
        json!({
            "item":"drawing","revision":2,"kind":"visual","before":"before.png",
            "after":"after.png","view":"front"
        }),
    );
    assert_eq!(pair["status"], "unverified");
    let pending = t.call("resume_work", json!({"compact":true}));
    assert_eq!(pending["items"][0]["next_action"], "review_visual");
    let reviewed = t.call(
        "record_check",
        json!({
            "item":"drawing","revision":3,"kind":"visual","before":"before.png",
            "after":"after.png","view":"front","reviewed":true
        }),
    );
    assert_eq!(reviewed["status"], "reviewed");
    t.read_only();
    let finished = t.call("resume_work", json!({"compact":true}));
    assert_eq!(finished["page_summary"]["reviewed"], 1);
    assert_eq!(finished["items"][0]["next_action"], "none");
    assert!(finished["next_item_on_page"].is_null());
    image::RgbImage::new(5, 3)
        .save(t.project.join("after.png"))
        .unwrap();
    let stale = t.call("resume_work", json!({}));
    assert_eq!(stale["items"][0]["status"], "stale");
    assert_eq!(
        stale["items"][0]["issues"],
        json!([
            {"role":"after","reason":"changed","path":"@test/app/after.png"}
        ])
    );
    assert_eq!(stale["items"][0]["next_action"], "refresh_evidence");
}

#[test]
fn query_is_bounded_in_bytes_and_exact_item_ignores_list_offset() {
    let t = Workspace::new();
    let name = "я".repeat(64);
    t.save(&name, "src.rs");
    t.save("second", "ui.rs");
    let page = t.call("resume_work", json!({"query":name}));
    assert_eq!(page["items"][0]["item"], name);
    let exact = t.call("resume_work", json!({"item":name,"offset":1_000_000}));
    assert_eq!(exact["items"][0]["item"], name);
    assert!(exact["next_offset"].is_null());
    let brief = t.call("resume_work", json!({"limit":0}));
    assert_eq!(brief["items"].as_array().unwrap().len(), 1);
    assert_eq!(brief["next_offset"], 1);
    for args in [
        json!({"query":"я".repeat(65)}),
        json!({"query":"a\nb"}),
        json!({"limit":13}),
        json!({"offset":1_000_001}),
    ] {
        assert_eq!(t.send("resume_work", args)["isError"], true);
    }
}

#[test]
fn large_sources_are_hashed_to_the_last_chunk_on_every_resume() {
    use sha2::{Digest, Sha256};
    let t = Workspace::new();
    let mut bytes: Vec<u8> = (0..=255).cycle().take(2 * 64 * 1024 + 749).collect();
    fs::write(t.project.join("assembly.cdw"), &bytes).unwrap();
    t.call(
        "save_checkpoint",
        json!({
            "item":"assembly","goal":"verify the assembly","next_step":"inspect the view",
            "files":["assembly.cdw"]
        }),
    );
    t.read_only();
    let first = t.call("resume_work", json!({"item":"assembly"}));
    let src = &first["items"][0]["sources"][0];
    let expected: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(src["bytes"], bytes.len());
    assert_eq!(src["sha256"], expected);
    assert_eq!(first["items"][0]["issues"], json!([]));
    let last = bytes.last_mut().unwrap();
    *last = last.wrapping_add(1);
    fs::write(t.project.join("assembly.cdw"), &bytes).unwrap();
    let stale = t.call("resume_work", json!({"item":"assembly","compact":true}));
    assert_eq!(stale["items"][0]["status"], "stale");
    assert_eq!(stale["items"][0]["next_action"], "refresh_sources");
    assert_eq!(stale["items"][0]["issues"][0]["reason"], "changed");
    // Restoring the original bytes makes the original evidence current again,
    // without saving a new record or changing its revision.
    let last = bytes.last_mut().unwrap();
    *last = last.wrapping_sub(1);
    fs::write(t.project.join("assembly.cdw"), &bytes).unwrap();
    let restored = t.call("resume_work", json!({"item":"assembly"}));
    assert_eq!(first, restored);
}
