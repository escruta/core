use crate::services::extractor::clean::{
    clean_markdown, clean_title, decode_text_bytes, extract_first_markdown_heading,
};

/// Extracts plain text or Markdown bytes into clean Markdown with optional heading title.
pub fn extract_plain_text(
    bytes: &[u8],
    charset: Option<&str>,
    fallback_title: Option<&str>,
) -> (Option<String>, String) {
    let decoded = decode_text_bytes(bytes, charset);
    let content = clean_markdown(&decoded);
    let title = extract_first_markdown_heading(&content).or_else(|| clean_title(fallback_title));
    (title, content)
}

/// Extracts CSV bytes as a clean GitHub-Flavored Markdown table, falling back to
/// plain text if the input cannot be parsed as tabular records.
pub fn extract_csv(
    bytes: &[u8],
    charset: Option<&str>,
    fallback_title: Option<&str>,
) -> (Option<String>, String) {
    let decoded = decode_text_bytes(bytes, charset);
    let title = clean_title(fallback_title);

    if let Some(table_md) = csv_to_markdown_table(&decoded) {
        let cleaned = clean_markdown(&table_md);
        if !cleaned.is_empty() {
            return (title, cleaned);
        }
    }

    extract_plain_text(bytes, charset, fallback_title)
}

fn csv_to_markdown_table(input: &str) -> Option<String> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(input.as_bytes());

    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut max_cols = 0usize;

    for record in reader.records() {
        let record = record.ok()?;
        let row: Vec<String> = record.iter().map(escape_markdown_cell).collect();
        if row.iter().all(|c| c.is_empty()) {
            continue;
        }
        max_cols = max_cols.max(row.len());
        rows.push(row);
    }

    if rows.is_empty() || max_cols == 0 {
        return None;
    }

    let mut out = String::new();
    for (row_idx, row) in rows.iter().enumerate() {
        out.push('|');
        for col in 0..max_cols {
            let cell = row.get(col).map(String::as_str).unwrap_or("");
            out.push(' ');
            out.push_str(cell);
            out.push_str(" |");
        }
        out.push('\n');

        if row_idx == 0 {
            out.push('|');
            for _ in 0..max_cols {
                out.push_str(" --- |");
            }
            out.push('\n');
        }
    }

    Some(out)
}

fn escape_markdown_cell(raw: &str) -> String {
    raw.trim()
        .replace('\r', "")
        .replace('\n', " ")
        .replace('|', "\\|")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_csv_into_gfm_table() {
        let csv_data = b"Name,Role,Note\nAlice,Engineer,\"Uses | pipes\"\nBob,Researcher,Line1\n";
        let (title, md) = extract_csv(csv_data, None, Some("team"));
        assert_eq!(title.as_deref(), Some("team"));
        assert!(md.contains("| Name | Role | Note |"));
        assert!(md.contains("| --- | --- | --- |"));
        assert!(md.contains("| Alice | Engineer | Uses \\| pipes |"));
    }
}
