//! Format-preserving, atomic config writer for slate.toml.
//!
//! All mutating functions take a `&mut DocumentMut` so the caller controls when
//! to load and save, making it straightforward to batch several edits into one
//! atomic write.

use anyhow::{bail, Result};
use slate_plugin_sdk::Position;
use std::path::Path;
use toml_edit::{value, DocumentMut, InlineTable, Item, Table, Value};

// ── document I/O ─────────────────────────────────────────────────────────────

/// Parse an existing file into a `DocumentMut`, or return an empty document
/// when the file does not exist yet.
pub fn load_document(path: &Path) -> Result<DocumentMut> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(s.parse::<DocumentMut>()?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DocumentMut::new()),
        Err(e) => Err(e.into()),
    }
}

/// Write `doc` to `path` atomically: write to a sibling temp file, then rename.
///
/// Creates parent directories if they do not exist.
pub fn save_document(path: &Path, doc: &DocumentMut) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("config path has no parent directory"))?;
    std::fs::create_dir_all(parent)?;

    // Temp file sits next to the target so the rename is on the same filesystem.
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, doc.to_string())?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

// ── layout ───────────────────────────────────────────────────────────────────

/// Overwrite `[layout] rows` in the document.
pub fn set_layout_rows(doc: &mut DocumentMut, rows: u16) {
    doc["layout"]["rows"] = value(i64::from(rows));
}

// ── widgets ───────────────────────────────────────────────────────────────────

/// Append a `[[widget]]` table entry.
///
/// `position` is written as an inline table with `row_span`/`col_span` omitted
/// when they equal 1 (matching the project's example config style).
pub fn add_widget(
    doc: &mut DocumentMut,
    widget_type: &str,
    position: Position,
    refresh_interval: Option<u64>,
) -> Result<()> {
    let mut tbl = Table::new();
    tbl.set_implicit(false);
    tbl["type"] = value(widget_type);

    let mut pos = InlineTable::new();
    pos.insert("row", Value::from(i64::from(position.row)));
    pos.insert("col", Value::from(i64::from(position.col)));
    if position.row_span != 1 {
        pos.insert("row_span", Value::from(i64::from(position.row_span)));
    }
    if position.col_span != 1 {
        pos.insert("col_span", Value::from(i64::from(position.col_span)));
    }
    tbl["position"] = Item::Value(Value::InlineTable(pos));

    if let Some(ri) = refresh_interval {
        tbl["refresh_interval"] = value(ri as i64);
    }

    doc["widget"]
        .or_insert(Item::ArrayOfTables(toml_edit::ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or_else(|| anyhow::anyhow!("'widget' key is not an array of tables"))?
        .push(tbl);
    Ok(())
}

/// Remove the first `[[widget]]` whose `type` equals `widget_type`.
///
/// Returns `true` if a widget was removed, `false` if none matched.
pub fn remove_widget(doc: &mut DocumentMut, widget_type: &str) -> Result<bool> {
    let Some(aot) = doc
        .get_mut("widget")
        .and_then(|i| i.as_array_of_tables_mut())
    else {
        return Ok(false);
    };

    let idx = aot.iter().position(|t| {
        t.get("type")
            .and_then(|v| v.as_str())
            .map(|s| s == widget_type)
            .unwrap_or(false)
    });

    if let Some(i) = idx {
        aot.remove(i);
        Ok(true)
    } else {
        Ok(false)
    }
}

// ── registries ───────────────────────────────────────────────────────────────

/// Append a `[[registry]]` entry.
///
/// Returns an error if a registry with the same `name` already exists, because
/// duplicate names would make plugin resolution ambiguous.
pub fn add_registry(doc: &mut DocumentMut, name: &str, url: &str) -> Result<()> {
    // Check for duplicates first.
    if let Some(aot) = doc.get("registry").and_then(|i| i.as_array_of_tables()) {
        if aot.iter().any(|t| {
            t.get("name")
                .and_then(|v| v.as_str())
                .map(|s| s == name)
                .unwrap_or(false)
        }) {
            bail!("registry '{}' already exists", name);
        }
    }

    let mut tbl = Table::new();
    tbl["name"] = value(name);
    tbl["url"] = value(url);

    doc["registry"]
        .or_insert(Item::ArrayOfTables(toml_edit::ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or_else(|| anyhow::anyhow!("'registry' key is not an array of tables"))?
        .push(tbl);
    Ok(())
}

/// Remove the first `[[registry]]` whose `name` matches.
///
/// Returns `true` if removed, `false` if not found.
pub fn remove_registry(doc: &mut DocumentMut, name: &str) -> Result<bool> {
    let Some(aot) = doc
        .get_mut("registry")
        .and_then(|i| i.as_array_of_tables_mut())
    else {
        return Ok(false);
    };

    let idx = aot.iter().position(|t| {
        t.get("name")
            .and_then(|v| v.as_str())
            .map(|s| s == name)
            .unwrap_or(false)
    });

    if let Some(i) = idx {
        aot.remove(i);
        Ok(true)
    } else {
        Ok(false)
    }
}

// ── auto-placement ────────────────────────────────────────────────────────────

/// Return the first free `Position` in a `rows × cols` grid, reading occupied
/// cells from the document's `[[widget]]` array.
///
/// Each widget claims every cell in its `[row .. row+row_span) × [col ..
/// col+col_span)` rectangle.  Cells are scanned in row-major order.
///
/// When the grid is completely full, returns a position in a new row
/// (`row == rows`).  The caller is responsible for calling
/// [`set_layout_rows`] to persist the grown row count.
pub fn find_free_position(doc: &DocumentMut, rows: u16, cols: u16) -> Position {
    let mut occupied = std::collections::HashSet::new();

    if let Some(aot) = doc.get("widget").and_then(|i| i.as_array_of_tables()) {
        for tbl in aot.iter() {
            let (r, c, rs, cs) = read_position(tbl);
            for dr in 0..rs {
                for dc in 0..cs {
                    occupied.insert((r + dr, c + dc));
                }
            }
        }
    }

    for r in 0..rows {
        for c in 0..cols {
            if !occupied.contains(&(r, c)) {
                return Position {
                    row: r,
                    col: c,
                    row_span: 1,
                    col_span: 1,
                };
            }
        }
    }

    // Grid is full — grow.
    Position {
        row: rows,
        col: 0,
        row_span: 1,
        col_span: 1,
    }
}

/// Read `(row, col, row_span, col_span)` from a widget table, defaulting spans to 1.
fn read_position(tbl: &Table) -> (u16, u16, u16, u16) {
    let pos = tbl.get("position");

    let get_u16 = |key: &str, default: u16| -> u16 {
        pos.and_then(|p| match p {
            Item::Value(Value::InlineTable(it)) => it
                .get(key)
                .and_then(|v| v.as_integer())
                .and_then(|n| u16::try_from(n).ok()),
            Item::Table(t) => t
                .get(key)
                .and_then(|v| v.as_integer())
                .and_then(|n| u16::try_from(n).ok()),
            _ => None,
        })
        .unwrap_or(default)
    };

    (
        get_u16("row", 0),
        get_u16("col", 0),
        get_u16("row_span", 1),
        get_u16("col_span", 1),
    )
}

// ── tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use slate_plugin_sdk::Position;

    fn pos(row: u16, col: u16) -> Position {
        Position {
            row,
            col,
            row_span: 1,
            col_span: 1,
        }
    }

    fn pos_span(row: u16, col: u16, row_span: u16, col_span: u16) -> Position {
        Position {
            row,
            col,
            row_span,
            col_span,
        }
    }

    // ── add_widget ────────────────────────────────────────────────────────────

    #[test]
    fn add_widget_to_empty_document() {
        let mut doc = DocumentMut::new();
        add_widget(&mut doc, "builtin:clock", pos(0, 0), None).unwrap();

        let aot = doc["widget"].as_array_of_tables().unwrap();
        assert_eq!(aot.len(), 1);
        assert_eq!(
            aot.iter().next().unwrap()["type"].as_str().unwrap(),
            "builtin:clock"
        );
    }

    #[test]
    fn add_widget_with_refresh_interval() {
        let mut doc = DocumentMut::new();
        add_widget(&mut doc, "builtin:clock", pos(0, 0), Some(30)).unwrap();

        let aot = doc["widget"].as_array_of_tables().unwrap();
        assert_eq!(
            aot.iter().next().unwrap()["refresh_interval"]
                .as_integer()
                .unwrap(),
            30
        );
    }

    #[test]
    fn add_widget_position_omits_unit_spans() {
        let mut doc = DocumentMut::new();
        add_widget(&mut doc, "builtin:clock", pos(0, 0), None).unwrap();

        let aot = doc["widget"].as_array_of_tables().unwrap();
        let pos_item = aot.iter().next().unwrap()["position"]
            .as_inline_table()
            .unwrap();
        assert!(pos_item.get("row_span").is_none());
        assert!(pos_item.get("col_span").is_none());
    }

    #[test]
    fn add_widget_position_includes_non_unit_spans() {
        let mut doc = DocumentMut::new();
        add_widget(&mut doc, "builtin:news", pos_span(0, 1, 1, 2), None).unwrap();

        let aot = doc["widget"].as_array_of_tables().unwrap();
        let pos_item = aot.iter().next().unwrap()["position"]
            .as_inline_table()
            .unwrap();
        assert!(pos_item.get("row_span").is_none());
        assert_eq!(pos_item.get("col_span").unwrap().as_integer().unwrap(), 2);
    }

    #[test]
    fn add_multiple_widgets_appends() {
        let mut doc = DocumentMut::new();
        add_widget(&mut doc, "builtin:a", pos(0, 0), None).unwrap();
        add_widget(&mut doc, "builtin:b", pos(0, 1), None).unwrap();

        let aot = doc["widget"].as_array_of_tables().unwrap();
        assert_eq!(aot.len(), 2);
        assert_eq!(
            aot.iter().nth(1).unwrap()["type"].as_str().unwrap(),
            "builtin:b"
        );
    }

    #[test]
    fn add_widget_preserves_comments() {
        let src = "# my comment\n[global]\nrefresh_interval = 60\n";
        let mut doc = src.parse::<DocumentMut>().unwrap();
        add_widget(&mut doc, "builtin:clock", pos(0, 0), None).unwrap();

        let out = doc.to_string();
        assert!(out.starts_with("# my comment\n"));
        assert!(out.contains("builtin:clock"));
    }

    // ── remove_widget ─────────────────────────────────────────────────────────

    #[test]
    fn remove_widget_returns_true_when_found() {
        let mut doc = DocumentMut::new();
        add_widget(&mut doc, "builtin:clock", pos(0, 0), None).unwrap();
        let removed = remove_widget(&mut doc, "builtin:clock").unwrap();
        assert!(removed);
        assert_eq!(
            doc["widget"]
                .as_array_of_tables()
                .map(|a| a.len())
                .unwrap_or(0),
            0
        );
    }

    #[test]
    fn remove_widget_returns_false_when_not_found() {
        let mut doc = DocumentMut::new();
        let removed = remove_widget(&mut doc, "builtin:missing").unwrap();
        assert!(!removed);
    }

    #[test]
    fn remove_widget_removes_first_match_only() {
        let mut doc = DocumentMut::new();
        add_widget(&mut doc, "builtin:clock", pos(0, 0), None).unwrap();
        add_widget(&mut doc, "builtin:clock", pos(0, 1), None).unwrap();
        remove_widget(&mut doc, "builtin:clock").unwrap();

        let aot = doc["widget"].as_array_of_tables().unwrap();
        assert_eq!(aot.len(), 1);
    }

    #[test]
    fn remove_widget_no_widget_key_returns_false() {
        let src = "[global]\nrefresh_interval = 60\n";
        let mut doc = src.parse::<DocumentMut>().unwrap();
        assert!(!remove_widget(&mut doc, "builtin:clock").unwrap());
    }

    // ── add_registry ──────────────────────────────────────────────────────────

    #[test]
    fn add_registry_appends() {
        let mut doc = DocumentMut::new();
        add_registry(&mut doc, "myrepo", "https://example.com/index.toml").unwrap();

        let aot = doc["registry"].as_array_of_tables().unwrap();
        assert_eq!(aot.len(), 1);
        let entry = aot.iter().next().unwrap();
        assert_eq!(entry["name"].as_str().unwrap(), "myrepo");
        assert_eq!(
            entry["url"].as_str().unwrap(),
            "https://example.com/index.toml"
        );
    }

    #[test]
    fn add_registry_duplicate_name_errors() {
        let mut doc = DocumentMut::new();
        add_registry(&mut doc, "myrepo", "https://a.com").unwrap();
        let err = add_registry(&mut doc, "myrepo", "https://b.com").unwrap_err();
        assert!(err.to_string().contains("already exists"));
    }

    // ── remove_registry ───────────────────────────────────────────────────────

    #[test]
    fn remove_registry_returns_true_when_found() {
        let mut doc = DocumentMut::new();
        add_registry(&mut doc, "myrepo", "https://example.com").unwrap();
        assert!(remove_registry(&mut doc, "myrepo").unwrap());
        assert_eq!(
            doc["registry"]
                .as_array_of_tables()
                .map(|a| a.len())
                .unwrap_or(0),
            0
        );
    }

    #[test]
    fn remove_registry_returns_false_when_not_found() {
        let mut doc = DocumentMut::new();
        assert!(!remove_registry(&mut doc, "missing").unwrap());
    }

    #[test]
    fn remove_registry_no_registry_key_returns_false() {
        let src = "[global]\nrefresh_interval = 60\n";
        let mut doc = src.parse::<DocumentMut>().unwrap();
        assert!(!remove_registry(&mut doc, "missing").unwrap());
    }

    // ── find_free_position ────────────────────────────────────────────────────

    #[test]
    fn find_free_position_empty_grid() {
        let doc = DocumentMut::new();
        let p = find_free_position(&doc, 2, 3);
        assert_eq!(p.row, 0);
        assert_eq!(p.col, 0);
    }

    #[test]
    fn find_free_position_partially_filled() {
        let mut doc = DocumentMut::new();
        add_widget(&mut doc, "a", pos(0, 0), None).unwrap();
        add_widget(&mut doc, "b", pos(0, 1), None).unwrap();
        let p = find_free_position(&doc, 2, 3);
        assert_eq!((p.row, p.col), (0, 2));
    }

    #[test]
    fn find_free_position_skips_spanned_cells() {
        let mut doc = DocumentMut::new();
        // Widget spanning cols 0-1 in row 0
        add_widget(&mut doc, "a", pos_span(0, 0, 1, 2), None).unwrap();
        let p = find_free_position(&doc, 2, 3);
        assert_eq!((p.row, p.col), (0, 2));
    }

    #[test]
    fn find_free_position_row_span_blocks_cells_below() {
        let mut doc = DocumentMut::new();
        // Widget spans rows 0-1 in col 0
        add_widget(&mut doc, "a", pos_span(0, 0, 2, 1), None).unwrap();
        let p = find_free_position(&doc, 2, 2);
        assert_eq!((p.row, p.col), (0, 1));
    }

    #[test]
    fn find_free_position_full_grid_grows_row() {
        let mut doc = DocumentMut::new();
        add_widget(&mut doc, "a", pos(0, 0), None).unwrap();
        add_widget(&mut doc, "b", pos(0, 1), None).unwrap();
        let p = find_free_position(&doc, 1, 2);
        assert_eq!(p.row, 1); // new row
        assert_eq!(p.col, 0);
    }

    // ── set_layout_rows ───────────────────────────────────────────────────────

    #[test]
    fn set_layout_rows_creates_and_updates() {
        let mut doc = DocumentMut::new();
        set_layout_rows(&mut doc, 4);
        assert_eq!(doc["layout"]["rows"].as_integer().unwrap(), 4);

        set_layout_rows(&mut doc, 5);
        assert_eq!(doc["layout"]["rows"].as_integer().unwrap(), 5);
    }

    // ── load_document ─────────────────────────────────────────────────────────

    #[test]
    fn load_document_returns_empty_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nonexistent.toml");
        let doc = load_document(&path).unwrap();
        assert_eq!(doc.to_string(), "");
    }

    #[test]
    fn load_document_parses_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slate.toml");
        std::fs::write(&path, "[global]\nrefresh_interval = 60\n").unwrap();
        let doc = load_document(&path).unwrap();
        assert_eq!(doc["global"]["refresh_interval"].as_integer().unwrap(), 60);
    }

    #[test]
    fn load_document_returns_error_on_malformed_toml() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bad.toml");
        std::fs::write(&path, "[[[\n").unwrap();
        assert!(load_document(&path).is_err());
    }

    // ── save_document ─────────────────────────────────────────────────────────

    #[test]
    fn save_document_writes_correct_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slate.toml");

        let mut doc = DocumentMut::new();
        add_widget(&mut doc, "builtin:clock", pos(0, 0), None).unwrap();
        save_document(&path, &doc).unwrap();

        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("builtin:clock"));
    }

    #[test]
    fn save_document_overwrites_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slate.toml");
        std::fs::write(&path, "# old content\n").unwrap();

        let doc = "[global]\nrefresh_interval = 99\n"
            .parse::<DocumentMut>()
            .unwrap();
        save_document(&path, &doc).unwrap();

        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("99"));
        assert!(!on_disk.contains("old content"));
    }

    #[test]
    fn save_document_creates_parent_directories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a").join("b").join("slate.toml");
        let doc = DocumentMut::new();
        save_document(&path, &doc).unwrap();
        assert!(path.exists());
    }

    // ── round-trip comment preservation ───────────────────────────────────────

    #[test]
    fn round_trip_preserves_comments_and_formatting() {
        let original = "\
# Top-level comment
[global]
# interval comment
refresh_interval = 300

[layout]
rows = 2
cols = 3

[[widget]]
# widget comment
type = \"builtin:resource_usage\"
position = { row = 0, col = 0 }
";
        let mut doc = original.parse::<DocumentMut>().unwrap();
        add_widget(&mut doc, "builtin:clock", pos(0, 1), None).unwrap();

        let out = doc.to_string();

        // All original comments must survive verbatim.
        assert!(out.contains("# Top-level comment"));
        assert!(out.contains("# interval comment"));
        assert!(out.contains("# widget comment"));
        // Original value untouched.
        assert!(out.contains("refresh_interval = 300"));
        // New widget present.
        assert!(out.contains("builtin:clock"));
    }

    #[test]
    fn round_trip_remove_widget_preserves_unrelated() {
        let original = "\
# header
[global]
refresh_interval = 60

[[widget]]
type = \"builtin:a\"
position = { row = 0, col = 0 }

[[widget]]
type = \"builtin:b\"
position = { row = 0, col = 1 }
";
        let mut doc = original.parse::<DocumentMut>().unwrap();
        remove_widget(&mut doc, "builtin:a").unwrap();

        let out = doc.to_string();
        assert!(out.contains("# header"));
        assert!(out.contains("refresh_interval = 60"));
        assert!(!out.contains("builtin:a"));
        assert!(out.contains("builtin:b"));
    }

    // ── add_widget with no existing layout key ────────────────────────────────

    #[test]
    fn add_widget_no_layout_key_does_not_create_layout() {
        let mut doc = DocumentMut::new();
        add_widget(&mut doc, "builtin:clock", pos(0, 0), None).unwrap();
        // We must NOT inadvertently create a [layout] section.
        assert!(doc.get("layout").is_none());
    }

    // ── find_free_position with no widgets ────────────────────────────────────

    #[test]
    fn find_free_position_no_widget_key() {
        let src = "[global]\nrefresh_interval = 60\n";
        let doc = src.parse::<DocumentMut>().unwrap();
        let p = find_free_position(&doc, 2, 2);
        assert_eq!((p.row, p.col), (0, 0));
    }
}
