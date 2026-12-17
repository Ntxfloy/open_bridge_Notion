//! Exercise bounded code search through the real MCP client protocol in safe mode.
#[path = "support/readonly.rs"]
mod readonly;
use readonly::{Fixture, request};
use serde_json::{Value, json};
use std::fs;

impl Fixture {
    fn search(&self, args: Value) -> Value {
        self.call("search_code", args)
    }
}

#[test]
fn late_unicode_match_is_visible_with_real_columns_and_context() {
    let t = Fixture::new();
    let prefix = "ю🥑".repeat(800);
    let line = format!("{prefix}Ёжик[1]{}", "я".repeat(900));
    fs::write(
        t.ws.join("карта.txt"),
        format!("before\r\n{line}\r\nafter\r\n"),
    )
    .unwrap();
    let result = t.search(json!({"query":"ёжик[1]","regex":false,"context":2}));
    let hit = &result["items"][0];
    assert_eq!(hit["path"], "@demo/карта.txt");
    assert_eq!(hit["line"], 2);
    assert_eq!(hit["column"], 1601);
    assert_eq!(hit["match_chars"], 7);
    assert_eq!(hit["text_truncated"], true);
    let start = hit["text_start_column"].as_u64().unwrap() as usize - 1;
    let excerpt = hit["text"].as_str().unwrap();
    assert!(start > 0 && excerpt.contains("Ёжик[1]"));
    assert_eq!(
        excerpt,
        line.chars().skip(start).take(800).collect::<String>()
    );
    assert_eq!(hit["context_start_line"], 1);
    assert_eq!(hit["context"][0], "before");
    assert!(hit["context"][1].as_str().unwrap().contains("Ёжик[1]"));
    assert_eq!(hit["context"][2], "after");
    assert_eq!(result["partial"], false);
}

#[test]
fn unchanged_tree_pages_by_matching_line_not_occurrence() {
    let t = Fixture::new();
    fs::write(t.ws.join("a.py"), "one\nx x x\nother\nx").unwrap();
    fs::write(t.ws.join("b.py"), "x\n---\nx").unwrap();
    fs::write(t.ws.join("ignored.min.js"), "x").unwrap();
    let first = t.search(json!({"query":"x","glob":"!*.min.js","max_results":2,"compact":true}));
    let second = t.search(json!({"query":"x","glob":"!*.min.js","max_results":2,
        "compact":true,"offset":first["next_offset"]}));
    assert_eq!(first["partial_reasons"], json!(["max_results"]));
    assert_eq!(first["next_offset"], 2);
    assert_eq!(first["items"][0]["text"], "x x x");
    assert_eq!(first["items"][0]["context"], json!([]));
    assert_eq!(first["items"][1]["line"], 4);
    assert_eq!(second["items"][0]["path"], "@demo/b.py");
    assert_eq!(second["items"][1]["line"], 3);
    assert_eq!(second["partial"], false);
    assert!(second["next_offset"].is_null());
    let all = t.search(json!({"query":"x","glob":"*.py","compact":true}));
    assert_eq!(
        all["items"],
        json!([
            first["items"][0],
            first["items"][1],
            second["items"][0],
            second["items"][1]
        ])
    );
    // Skipped matches still count as adjacent context near a page boundary.
    let with_context =
        t.search(json!({"query":"x","glob":"*.py","offset":1,"context":2,"compact":true}));
    assert_eq!(
        with_context["items"][0]["context"],
        json!(["x x x", "other", "x"])
    );
    assert_eq!(with_context["items"][0]["context_start_line"], 2);
    let beyond = t.search(json!({"query":"x","offset":99}));
    assert_eq!(beyond["items"], json!([]));
    assert!(beyond["next_offset"].is_null());
}

#[test]
fn byte_limit_yields_continuation_without_dropping_a_row() {
    let t = Fixture::new();
    let body = format!("find {} \n", "я".repeat(245)).repeat(170);
    fs::write(t.ws.join("many.txt"), body).unwrap();
    let mut offset = 0;
    let mut pages = 0;
    loop {
        let result =
            t.search(json!({"query":"find","max_results":1000,"context":10,"offset":offset}));
        assert!(result["items"].to_string().len() <= 900_001);
        let rows = result["items"].as_array().unwrap();
        assert!(!rows.is_empty());
        for row in rows {
            offset += 1;
            assert_eq!(row["line"], offset);
        }
        pages += 1;
        if result["next_offset"].is_null() {
            assert_eq!(result["partial"], false);
            break;
        }
        assert_eq!(result["partial_reasons"], json!(["response_budget"]));
        assert_eq!(result["next_offset"], offset);
        assert!(pages < 10);
    }
    assert!(pages > 1);
    assert_eq!(offset, 170);
}

#[test]
fn hard_limits_are_not_cursor_pages_and_binary_files_are_not_hits() {
    let t = Fixture::new();
    fs::write(t.ws.join("a.txt"), "find").unwrap();
    fs::write(t.ws.join("b.bin"), b"\0find").unwrap();
    fs::write(t.ws.join("c.txt"), "x".repeat(1024 * 1024 + 1)).unwrap();
    let result = t.search(json!({"query":"find"}));
    assert_eq!(result["items"].as_array().unwrap().len(), 1);
    assert_eq!(result["items"][0]["context"], json!(["find"]));
    assert_eq!(result["items"][0]["text_truncated"], false);
    assert_eq!(result["skipped_non_text"], 1);
    assert_eq!(result["partial_reasons"], json!(["file_too_large"]));
    assert!(result["next_offset"].is_null());
    for args in [
        json!({"query":"find","offset":-1}),
        json!({"query":"find","offset":16_777_217}),
        json!({"query":"find","max_results":1001}),
        json!({"query":"find","context":11}),
    ] {
        assert_eq!(request(&t.cfg, "search_code", args)["isError"], true);
    }
}

#[test]
fn empty_and_overwide_regex_match_do_not_break_column_math() {
    let t = Fixture::new();
    fs::write(t.ws.join("edge.txt"), format!("\n{}", "ß".repeat(1200))).unwrap();
    let ends = t.search(json!({"query":"$","compact":true}));
    assert_eq!(ends["items"][0]["column"], 1);
    assert_eq!(ends["items"][0]["text"], "");
    assert_eq!(ends["items"][1]["column"], 1201);
    assert_eq!(ends["items"][1]["text_start_column"], 401);
    assert_eq!(ends["items"][1]["match_chars"], 0);
    let wide = t.search(json!({"query":".+"}));
    assert_eq!(wide["items"][0]["match_chars"], 1200);
    assert_eq!(wide["items"][0]["text_start_column"], 1);
    assert_eq!(
        wide["items"][0]["text"].as_str().unwrap().chars().count(),
        800
    );
}

#[test]
fn legacy_zero_row_preview_has_no_cursor_and_reads_no_file_contents() {
    let t = Fixture::new();
    let preview = json!({"query":"hit","max_results":0});
    let empty = t.search(preview.clone());
    assert_eq!(empty["partial"], false);
    assert_eq!(empty["items"], json!([]));
    fs::write(t.ws.join("test.bin"), b"\0hit").unwrap();
    let out = t.search(preview);
    assert_eq!(out["partial"], true);
    assert_eq!(out["partial_reasons"], json!(["max_results"]));
    assert_eq!(out["skipped_non_text"], 0);
    assert_eq!(out["items"], json!([]));
    assert!(out["next_offset"].is_null());
}

#[test]
fn exact_file_and_scan_ceilings_require_a_narrower_query() {
    let t = Fixture::new();
    let page = "x".repeat(1024 * 1024);
    for k in 0..16 {
        fs::write(t.ws.join(format!("{k:02}.txt")), &page).unwrap();
    }
    fs::write(t.ws.join("16.txt"), "after ceiling").unwrap();
    let result = t.search(json!({"query":"after ceiling","regex":false}));
    assert_eq!(result["items"], json!([]));
    assert_eq!(result["partial_reasons"], json!(["scan_budget"]));
    assert!(result["next_offset"].is_null());
    let last = t.search(json!({"query":"after ceiling","glob":"16.txt"}));
    assert_eq!(last["items"][0]["path"], "@demo/16.txt");
    assert_eq!(last["partial"], false);
    let at_cap = t.search(json!({"query":"x","glob":"00.txt","offset":16_777_216}));
    assert_eq!(at_cap["items"], json!([]));
    assert_eq!(at_cap["partial"], false);
}

#[test]
fn project_search_decodes_common_windows_text_and_matches_source_coordinates() {
    let t = Fixture::new();
    let src = t.ws.join("src");
    fs::create_dir(&src).unwrap();
    let body = "начало\r\nСлой: Образец\r\nконец";
    fs::write(src.join("a.txt"), encoding_rs::WINDOWS_1251.encode(body).0).unwrap();
    fs::write(src.join("b.txt"), format!("\u{feff}{body}")).unwrap();
    for (name, little_endian) in [("c.txt", true), ("d.txt", false)] {
        let bytes: Vec<u8> = std::iter::once(0xfeff)
            .chain(body.encode_utf16())
            .flat_map(|x| {
                if little_endian {
                    x.to_le_bytes()
                } else {
                    x.to_be_bytes()
                }
            })
            .collect();
        fs::write(src.join(name), bytes).unwrap();
    }
    fs::write(t.ws.join("outside.txt"), body).unwrap();
    let result = t.search(json!({"query":"образец","glob":"src/*.txt","context":1}));
    let rows = result["items"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    for (hit, path) in rows.iter().zip(["a", "b", "c", "d"]) {
        assert_eq!(hit["path"], format!("@demo/src/{path}.txt"));
        assert_eq!(hit["column"], 7);
        assert_eq!(hit["line"], 2);
        assert_eq!(hit["text"], "Слой: Образец");
        assert_eq!(hit["context"], json!(["начало", "Слой: Образец", "конец"]));
    }
    let smart = t.search(json!({"query":"ОБРАЗЕЦ","path":"@demo/src","case":"smart"}));
    assert_eq!(smart["items"], json!([]));
    let insensitive = t.search(json!({"query":"ОБРАЗЕЦ","path":"@demo/src","case":"insensitive"}));
    assert_eq!(insensitive["items"].as_array().unwrap().len(), 4);
}
