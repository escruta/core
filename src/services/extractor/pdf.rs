use crate::error::{AppError, AppResult};
use crate::services::extractor::clean::{
    clean_markdown, clean_title, extract_first_markdown_heading,
};
use pdf_oxide::converters::ConversionOptions;
use pdf_oxide::extractors::xmp::XmpExtractor;
use pdf_oxide::object::Object;
use pdf_oxide::PdfDocument;

/// Extracts a PDF document's metadata title and clean Markdown content using `pdf_oxide`.
pub fn extract_pdf_bytes(
    pdf_bytes: Vec<u8>,
    fallback_title: Option<&str>,
) -> AppResult<(Option<String>, String)> {
    let doc = PdfDocument::from_bytes(pdf_bytes)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("Failed to parse PDF document: {e}")))?;

    let meta_title = extract_pdf_title(&doc);

    let options = ConversionOptions {
        detect_headings: true,
        // Disabled because pdf_oxide 0.3.x's cross-page running-artifact pass scans every
        // page twice and can stall for minutes on large textbooks (700+ pages).
        strip_running_headers_footers: false,
        include_images: false,
        embed_images: false,
        ..Default::default()
    };

    let raw_md = doc
        .to_markdown_all(&options)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("Failed to extract PDF content: {e}")))?;

    let content = clean_markdown(&raw_md);
    let title = meta_title
        .or_else(|| extract_first_markdown_heading(&content))
        .or_else(|| clean_title(fallback_title));

    Ok((title, content))
}

fn extract_pdf_title(doc: &PdfDocument) -> Option<String> {
    if let Some(title) = extract_info_dict_title(doc) {
        return Some(title);
    }

    if let Ok(Some(xmp)) = XmpExtractor::extract(doc)
        && let Some(title) = clean_title(xmp.dc_title.as_deref())
    {
        return Some(title);
    }

    None
}

fn extract_info_dict_title(doc: &PdfDocument) -> Option<String> {
    let info_raw = doc.trailer().as_dict()?.get("Info")?;
    let info_owned;
    let info_obj = match info_raw {
        Object::Reference(obj_ref) => {
            info_owned = doc.load_object(*obj_ref).ok()?;
            &info_owned
        }
        other => other,
    };

    let title_raw = info_obj.as_dict()?.get("Title")?;
    let title_owned;
    let title_obj = match title_raw {
        Object::Reference(obj_ref) => {
            title_owned = doc.load_object(*obj_ref).ok()?;
            &title_owned
        }
        other => other,
    };

    let bytes = title_obj.as_string()?;
    let decoded = decode_pdf_string(bytes);
    clean_title(Some(&decoded))
}

fn decode_pdf_string(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let utf16: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_be_bytes(pair))
            .collect();
        return String::from_utf16_lossy(&utf16);
    }
    if bytes.len() >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    let (decoded, _, _) = encoding_rs::WINDOWS_1252.decode(bytes);
    decoded.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdf_oxide::writer::DocumentBuilder;

    #[test]
    fn extracts_markdown_and_title_from_generated_pdf() {
        let mut builder = DocumentBuilder::new().title("Quantum Computing Primer");
        builder
            .page(pdf_oxide::writer::PageSize::Letter)
            .heading(1, "Introduction to Qubits")
            .text("Qubits can exist in superposition states unlike classical bits.")
            .done();
        let bytes = builder.build().expect("build test PDF");

        let (title, md) = extract_pdf_bytes(bytes, Some("fallback")).expect("extract PDF");
        assert_eq!(title.as_deref(), Some("Quantum Computing Primer"));
        assert!(md.contains("Introduction to Qubits"), "markdown was:\n{md}");
        assert!(md.contains("superposition"), "markdown was:\n{md}");
    }
}
