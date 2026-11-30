/// Removes XML/HTML-incompatible ASCII control characters while preserving tabs and line breaks.
pub fn strip_control_characters(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let code = ch as u32;
        if (code <= 0x08)
            || code == 0x0b
            || code == 0x0c
            || (0x0e..=0x1f).contains(&code)
            || code == 0x7f
        {
            continue;
        }
        out.push(ch);
    }
    out
}

/// Normalizes line endings, strips control characters, trims trailing whitespace per line,
/// and collapses runs of 3+ blank lines down to a single blank line.
pub fn clean_markdown(content: &str) -> String {
    let stripped = strip_control_characters(content);
    let normalized = stripped.replace("\r\n", "\n").replace('\r', "\n");

    let mut out = String::with_capacity(normalized.len());
    let mut consecutive_blank = 0usize;

    for (idx, raw_line) in normalized.split('\n').enumerate() {
        let line = raw_line.trim_end();
        if line.is_empty() {
            consecutive_blank += 1;
            if consecutive_blank > 1 {
                continue;
            }
        } else {
            consecutive_blank = 0;
        }
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }

    out.trim().to_string()
}

/// Extracts the first top-level Markdown heading (`#`, `##`, or `###`) if it appears as
/// the first non-empty line in the document.
pub fn extract_first_markdown_heading(markdown: &str) -> Option<String> {
    for line in markdown.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let rest = trimmed
            .strip_prefix("### ")
            .or_else(|| trimmed.strip_prefix("## "))
            .or_else(|| trimmed.strip_prefix("# "))
            .map(str::trim);

        if let Some(heading_raw) = rest {
            let cleaned: String = heading_raw
                .chars()
                .filter(|c| !matches!(c, '*' | '_' | '`' | '~'))
                .collect();
            return clean_title(Some(&cleaned));
        }

        break;
    }
    None
}

/// Normalizes a candidate document title: collapses whitespace, rejects blank or
/// generic `"Untitled..."` titles, and truncates safely to 200 characters (fitting `varchar(255)`).
pub fn clean_title(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let stripped = strip_control_characters(raw);
    let collapsed = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() || trimmed.to_ascii_lowercase().starts_with("untitled") {
        return None;
    }
    Some(trimmed.chars().take(200).collect())
}

/// Decodes raw bytes into UTF-8 text using BOM detection, an optional HTTP charset hint,
/// UTF-8 validation, and Windows-1252 fallback.
pub fn decode_text_bytes(bytes: &[u8], charset_hint: Option<&str>) -> String {
    if let Some((encoding, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        let (decoded, _, _) = encoding.decode(&bytes[bom_len..]);
        return decoded.into_owned();
    }

    if let Some(label) = charset_hint
        && let Some(encoding) = encoding_rs::Encoding::for_label(label.trim().as_bytes())
    {
        let (decoded, _, _) = encoding.decode(bytes);
        return decoded.into_owned();
    }

    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.to_string();
    }

    let (decoded, _, _) = encoding_rs::WINDOWS_1252.decode(bytes);
    decoded.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_markdown_normalizes_whitespace_and_control_chars() {
        let input = "Hello\x00 World  \r\n\r\n\r\n\r\nSecond\tline\x07  \rThird\n\n\n";
        assert_eq!(clean_markdown(input), "Hello World\n\nSecond\tline\nThird");
    }

    #[test]
    fn extract_first_markdown_heading_strips_formatting_and_truncates() {
        assert_eq!(
            extract_first_markdown_heading("\n\n## **Quantum** `Entanglement`\n\nBody"),
            Some("Quantum Entanglement".to_string())
        );
        assert_eq!(extract_first_markdown_heading("Not a heading\n# Later"), None);
        assert_eq!(extract_first_markdown_heading("# Untitled Document"), None);
    }

    #[test]
    fn decode_text_bytes_handles_utf8_bom_and_latin1() {
        let utf8_bom = b"\xEF\xBB\xBFHola mundo";
        assert_eq!(decode_text_bytes(utf8_bom, None), "Hola mundo");

        // "café" in Windows-1252 / ISO-8859-1
        let latin1 = b"caf\xe9";
        assert_eq!(decode_text_bytes(latin1, None), "café");
    }
}
