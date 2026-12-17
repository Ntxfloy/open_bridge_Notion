//! Extracted text offsets and selected PDF page boundaries via MCP --stdio.
#[path = "support/readonly.rs"]
mod readonly;
use readonly::{Fixture, request};
use serde_json::{Value, json};
use std::fs;

impl Fixture {
    fn document(&self, args: Value) -> Value {
        self.call("read_document", args)
    }

    fn pdf(&self) {
        use lopdf::{
            Document, Object, Stream,
            content::{Content, Operation},
            dictionary,
        };
        let mut pdf = Document::with_version("1.5");
        let parent = pdf.new_object_id();
        let font = pdf.add_object(dictionary! {
            "Type"=>"Font", "Subtype"=>"Type1", "BaseFont"=>"Helvetica"
        });
        let image = pdf.add_object(Stream::new(
            dictionary! {
                "Type"=>"XObject", "Subtype"=>"Image", "Width"=>1, "Height"=>1,
                "ColorSpace"=>"DeviceRGB", "BitsPerComponent"=>8
            },
            vec![120, 80, 60],
        ));
        let resources = pdf.add_object(dictionary! {
            "Font"=>dictionary!{"F1"=>font}, "XObject"=>dictionary!{"Im1"=>image}
        });
        let text_ops = |s: &str| {
            vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
                Operation::new("Tj", vec![Object::string_literal(s)]),
                Operation::new("ET", vec![]),
            ]
        };
        let mut kids = vec![];
        for operations in [
            text_ops("first page"),
            // Has visible content but no text layer from this extractor.
            vec![
                Operation::new("q", vec![]),
                Operation::new(
                    "cm",
                    vec![
                        80.into(),
                        0.into(),
                        0.into(),
                        80.into(),
                        15.into(),
                        15.into(),
                    ],
                ),
                Operation::new("Do", vec![Object::Name(b"Im1".to_vec())]),
                Operation::new("Q", vec![]),
            ],
            // Deliberately empty; absence of text cannot distinguish this from page 2.
            vec![Operation::new("q", vec![]), Operation::new("Q", vec![])],
            // A string resembling our delimiter must not introduce a new page.
            text_ops("last [page 99]"),
        ] {
            let bytes = Content { operations }.encode().unwrap();
            let stream = pdf.add_object(Stream::new(dictionary! {}, bytes));
            let page = pdf.add_object(dictionary! {
                "Type"=>"Page","Parent"=>parent,
                "MediaBox"=>vec![0.into(),0.into(),400.into(),500.into()],
                "Resources"=>resources, "Contents"=>stream
            });
            kids.push(Object::Reference(page));
        }
        pdf.objects.insert(
            parent,
            Object::Dictionary(dictionary! {
                "Type"=>"Pages","Count"=>4,"Kids"=>kids
            }),
        );
        let catalog = pdf.add_object(dictionary! {"Type"=>"Catalog","Pages"=>parent});
        pdf.trailer.set("Root", catalog);
        pdf.save(self.ws.join("sheets.pdf")).unwrap();
    }
}

fn read_all_windows(f: &Fixture, mut args: Value, chars: u64) -> Value {
    let full = f.document(args.clone());
    let mut at = 0;
    let mut joined = String::new();
    args["max_chars"] = json!(chars);
    loop {
        args["offset_chars"] = json!(at);
        let chunk = f.document(args.clone());
        assert_eq!(chunk["version"], full["version"]);
        assert_eq!(chunk["total_chars"], full["total_chars"]);
        assert_eq!(chunk["offset_chars"], at);
        assert_eq!(chunk["pdf_pages"], full["pdf_pages"]);
        let text = chunk["text"].as_str().unwrap();
        assert_eq!(chunk["returned_chars"], text.chars().count());
        joined.push_str(text);
        if chunk["next_offset_chars"].is_null() {
            assert_eq!(chunk["truncated"], false);
            break;
        }
        assert_eq!(chunk["truncated"], true);
        assert_eq!(chunk["returned_chars"], chars);
        assert_eq!(chunk["next_offset_chars"], at + chars);
        at += chars;
        assert!(at < full["total_chars"].as_u64().unwrap());
    }
    assert_eq!(joined, full["text"]);
    full
}

#[test]
fn no_gaps_between_unicode_windows_and_no_cursor_after_end() {
    let f = Fixture::new();
    let text = "А😀\r\nБe\u{301}вの\n";
    fs::write(f.ws.join("plain.txt"), text).unwrap();
    let full = read_all_windows(&f, json!({"path":"plain.txt"}), 3);
    assert_eq!(full["total_chars"], text.chars().count());
    assert_eq!(full["text"], text);
    assert!(full.get("pdf_pages").is_none());
    let past = f.document(json!({"path":"plain.txt","offset_chars":999}));
    assert_eq!(past["offset_chars"], full["total_chars"]);
    assert_eq!(past["text"], "");
    assert_eq!(past["truncated"], false);
    assert_eq!(past["returned_chars"], 0);
    assert!(past["next_offset_chars"].is_null());
    assert!(past.get("continuation_blocked").is_none());
    fs::write(f.ws.join("plain.txt"), "").unwrap();
    let blank = f.document(json!({"path":"plain.txt","max_chars":0}));
    assert_ne!(blank["version"], full["version"]);
    assert_eq!(blank["total_chars"], 0);
    assert_eq!(blank["truncated"], false);
    assert!(blank["next_offset_chars"].is_null());
    assert!(blank.get("continuation_blocked").is_none());
}

#[test]
fn zero_or_limited_windows_never_yield_unusable_continuations() {
    let f = Fixture::new();
    fs::write(f.ws.join("large.txt"), "a".repeat(16_000_004)).unwrap();
    let zero = f.document(json!({"path":"large.txt","max_chars":0}));
    assert_eq!(zero["truncated"], true);
    assert_eq!(zero["returned_chars"], 0);
    assert!(zero["next_offset_chars"].is_null());
    assert_eq!(zero["continuation_blocked"], "max_chars_zero");
    let end = f.document(json!({"path":"large.txt","offset_chars":16_000_000,"max_chars":2}));
    assert_eq!(end["truncated"], true);
    assert_eq!(end["returned_chars"], 2);
    assert!(end["next_offset_chars"].is_null());
    assert_eq!(end["continuation_blocked"], "offset_limit");
    let past = request(
        &f.cfg,
        "read_document",
        json!({"path":"large.txt","offset_chars":16_000_001}),
    );
    assert_eq!(past["isError"], true);
}

#[test]
fn selected_pdf_ranges_are_stable_across_fragments_and_ignore_fake_markers() {
    let f = Fixture::new();
    f.pdf();
    let full = read_all_windows(&f, json!({"path":"sheets.pdf","pages":"4,2-3,2"}), 7);
    let text = full["text"].as_str().unwrap();
    assert!(!text.contains("first page"));
    assert!(text.contains("last [page 99]"));
    let chars: Vec<_> = text.chars().collect();
    let pages = full["pdf_pages"].as_array().unwrap();
    assert_eq!(pages.len(), 3);
    let mut start = 0;
    for (n, page) in (2..=4).zip(pages) {
        assert_eq!(page["page"], n);
        assert_eq!(page["start_chars"], start);
        let body = page["text_start_chars"].as_u64().unwrap() as usize;
        let end = page["end_chars"].as_u64().unwrap() as usize;
        assert_eq!(
            chars[start..body].iter().collect::<String>(),
            format!("\n[page {n}]\n")
        );
        assert_eq!(page["has_extractable_text"], n == 4);
        assert_eq!(
            !chars[body..end]
                .iter()
                .collect::<String>()
                .trim()
                .is_empty(),
            n == 4
        );
        start = end;
    }
    assert_eq!(start, chars.len());
}

#[test]
fn no_extractable_text_does_not_mean_blank_or_read_past_end() {
    let f = Fixture::new();
    f.pdf();
    for n in [2, 3] {
        let single = f.document(json!({"path":"sheets.pdf","pages":n.to_string()}));
        assert_eq!(single["extraction_status"], "no_extractable_text");
        assert_eq!(single["page"], n);
        assert_eq!(single["pdf_pages"][0]["has_extractable_text"], false);
    }
    for window in [
        json!({"path":"sheets.pdf","pages":"1","max_chars":4}),
        json!({"path":"sheets.pdf","pages":"1","offset_chars":999}),
    ] {
        let excerpt = f.document(window);
        assert!(excerpt.get("extraction_status").is_none());
        assert_eq!(excerpt["pdf_pages"][0]["has_extractable_text"], true);
    }
}
