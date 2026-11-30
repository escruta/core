use crate::error::{AppError, AppResult};
use crate::services::extractor::clean::{
    clean_markdown, clean_title, extract_first_markdown_heading,
};
use office_oxide::{Document, DocumentFormat};
use std::io::Cursor;

/// Resolves a Microsoft Office `DocumentFormat` from MIME type and/or file extension.
pub fn detect_office_format(
    content_type: Option<&str>,
    extension: Option<&str>,
) -> Option<DocumentFormat> {
    if let Some(ext) = extension {
        let trimmed = ext.trim().trim_start_matches('.');
        if let Some(fmt) = DocumentFormat::from_extension(trimmed) {
            return Some(fmt);
        }
    }

    if let Some(ct) = content_type {
        let normalized = ct
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        return match normalized.as_str() {
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => {
                Some(DocumentFormat::Docx)
            }
            "application/msword" => Some(DocumentFormat::Doc),
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => {
                Some(DocumentFormat::Xlsx)
            }
            "application/vnd.ms-excel" => Some(DocumentFormat::Xls),
            "application/vnd.openxmlformats-officedocument.presentationml.presentation" => {
                Some(DocumentFormat::Pptx)
            }
            "application/vnd.ms-powerpoint" => Some(DocumentFormat::Ppt),
            _ => None,
        };
    }

    None
}

/// Extracts metadata title and clean Markdown from DOCX, DOC, XLSX, XLS, PPTX, or PPT bytes.
pub fn extract_office_bytes(
    bytes: Vec<u8>,
    format: DocumentFormat,
    fallback_title: Option<&str>,
) -> AppResult<(Option<String>, String)> {
    let doc = Document::from_reader(Cursor::new(bytes), format).map_err(|e| {
        AppError::Internal(anyhow::anyhow!(
            "Failed to parse {} document: {e}",
            format.extension().to_uppercase()
        ))
    })?;

    let ir = doc.to_ir();
    let raw_md = ir.to_markdown();
    let content = clean_markdown(&raw_md);

    let title = clean_title(ir.metadata.title.as_deref())
        .or_else(|| extract_first_markdown_heading(&content))
        .or_else(|| clean_title(fallback_title));

    Ok((title, content))
}

#[cfg(test)]
mod tests {
    use super::*;
    use office_oxide::create::create_from_markdown_to_writer;
    use office_oxide::pptx::write::PptxWriter;
    use office_oxide::xlsx::write::{CellData, XlsxWriter};

    #[test]
    fn extracts_docx_xlsx_and_pptx_to_markdown() {
        // DOCX
        let mut docx_buf = Cursor::new(Vec::new());
        create_from_markdown_to_writer(
            "# Quarterly Report\n\nRevenue grew in every region.\n",
            DocumentFormat::Docx,
            &mut docx_buf,
        )
        .expect("create docx");
        let (title, md) = extract_office_bytes(
            docx_buf.into_inner(),
            DocumentFormat::Docx,
            Some("report"),
        )
        .expect("extract docx");
        assert_eq!(title.as_deref(), Some("Quarterly Report"));
        assert!(md.contains("Revenue grew in every region."), "md:\n{md}");

        // XLSX
        let mut xlsx = XlsxWriter::new();
        {
            let mut sheet = xlsx.add_sheet("Metrics");
            sheet.set_cell(0, 0, CellData::String("Metric".into()));
            sheet.set_cell(0, 1, CellData::String("Value".into()));
            sheet.set_cell(1, 0, CellData::String("Latency".into()));
            sheet.set_cell(1, 1, CellData::Number(12.5));
        }
        let mut xlsx_buf = Cursor::new(Vec::new());
        xlsx.write_to(&mut xlsx_buf).expect("write xlsx");
        let (title, md) = extract_office_bytes(
            xlsx_buf.into_inner(),
            DocumentFormat::Xlsx,
            Some("metrics"),
        )
        .expect("extract xlsx");
        assert!(title.is_some());
        assert!(md.contains("Latency"), "md:\n{md}");
        assert!(md.contains("12.5"), "md:\n{md}");

        // PPTX
        let mut pptx = PptxWriter::new();
        let slide = pptx.add_slide();
        slide.set_title("Architecture Overview");
        slide.add_text("Native Rust extraction pipeline.");
        let mut pptx_buf = Cursor::new(Vec::new());
        pptx.write_to(&mut pptx_buf).expect("write pptx");
        let (_, md) = extract_office_bytes(
            pptx_buf.into_inner(),
            DocumentFormat::Pptx,
            Some("deck"),
        )
        .expect("extract pptx");
        assert!(md.contains("Architecture Overview"), "md:\n{md}");
        assert!(md.contains("Native Rust extraction pipeline."), "md:\n{md}");
    }
}
