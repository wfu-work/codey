use super::{FileKind, format_bytes, parse_delimited};
use super::browser_export::{
    escape_html, write_csv_browser_html, write_markdown_browser_html, write_svg_preview_html,
    write_text_browser_html,
};
use super::loader::cache_key;
use super::ViewMode;
use std::path::Path;

#[test]
fn classifies_file_kinds() {
    assert_eq!(FileKind::from_path(Path::new("outline.md")), FileKind::Markdown);
    assert_eq!(FileKind::from_path(Path::new("index.HTML")), FileKind::Html);
    assert_eq!(FileKind::from_path(Path::new("diagram.svg")), FileKind::Svg);
    assert_eq!(FileKind::from_path(Path::new("report.pdf")), FileKind::Pdf);
    assert_eq!(FileKind::from_path(Path::new("shot.png")), FileKind::Image);
    assert_eq!(FileKind::from_path(Path::new("data.csv")), FileKind::Csv);
    assert_eq!(FileKind::from_path(Path::new("table.tsv")), FileKind::Csv);
    assert_eq!(FileKind::from_path(Path::new("main.rs")), FileKind::Text);
    assert_eq!(FileKind::from_path(Path::new("archive.zip")), FileKind::Binary);

    assert!(FileKind::Markdown.supports_toggle());
    assert!(FileKind::Html.uses_webview());
    assert!(FileKind::Svg.uses_webview());
    assert!(FileKind::Pdf.uses_webview());
    assert!(!FileKind::Image.supports_toggle());
    assert!(!FileKind::Binary.can_open_in_editor());
    assert_eq!(FileKind::Text.default_mode(), ViewMode::Source);
    assert_eq!(FileKind::Markdown.default_mode(), ViewMode::Preview);
}

#[test]
fn parses_quoted_csv() {
    let input = "name,note\r\n\"Alice, A.\",\"Line 1\n\"\"quoted\"\"\"\nBob,ok";
    let rows = parse_delimited(input, b',', 10, 10);
    assert_eq!(
        rows,
        vec![
            vec!["name", "note"],
            vec!["Alice, A.", "Line 1\n\"quoted\""],
            vec!["Bob", "ok"],
        ]
    );
}

#[test]
fn parses_tsv_and_enforces_row_and_col_limits() {
    let tsv = "a\tb\tc\td\n1\t2\t3\t4\n5\t6\t7\t8\n";
    let rows = parse_delimited(tsv, b'\t', 2, 3);
    assert_eq!(rows, vec![vec!["a", "b", "c"], vec!["1", "2", "3"]]);
}

#[test]
fn formats_byte_sizes() {
    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(1536), "1.5 KB");
    assert_eq!(format_bytes(2 * 1024 * 1024), "2.0 MB");
    assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GB");
}

#[test]
fn escapes_html_and_builds_distinct_cache_keys_and_browser_exports() {
    assert_eq!(
        escape_html(r#"<script>&"a'b"</script>"#),
        "&lt;script&gt;&amp;&quot;a&#39;b&quot;&lt;/script&gt;"
    );

    let local_key = cache_key(None, Path::new("/tmp/a.md"), "html");
    let remote_key = cache_key(Some("ssh:srv1"), Path::new("/tmp/a.md"), "html");
    assert_ne!(local_key, remote_key);
    assert!(local_key.to_string_lossy().ends_with(".html"));

    let md_path = write_markdown_browser_html(Path::new("notes.md"), "# Hello <world>", true).unwrap();
    let md_html = std::fs::read_to_string(&md_path).unwrap();
    assert!(md_html.contains("notes.md") && md_html.contains("Hello"));
    let _ = std::fs::remove_file(&md_path);

    let csv_path = write_csv_browser_html(
        Path::new("data.csv"),
        &[vec!["col".into()], vec!["<val>".into()]],
        false,
    )
    .unwrap();
    let csv_html = std::fs::read_to_string(&csv_path).unwrap();
    assert!(csv_html.contains("&lt;val&gt;"));
    let _ = std::fs::remove_file(&csv_path);

    let txt_path = write_text_browser_html(Path::new("lib.rs"), "fn a() -> bool { 1 < 2 }", true).unwrap();
    let txt_html = std::fs::read_to_string(&txt_path).unwrap();
    assert!(txt_html.contains("1 &lt; 2"));
    let _ = std::fs::remove_file(&txt_path);

    let svg_path = write_svg_preview_html(None, Path::new("icon.svg"), "<svg></svg>", true).unwrap();
    let svg_html = std::fs::read_to_string(&svg_path).unwrap();
    assert!(svg_html.contains("<svg></svg>"));
    let _ = std::fs::remove_file(&svg_path);
}
