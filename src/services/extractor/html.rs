use crate::services::extractor::clean::{
    clean_markdown, clean_title, extract_first_markdown_heading, strip_control_characters,
};
use dom_query::Document;
use htmd::HtmlToMarkdown;
use std::sync::LazyLock;
use trafilatura::{ExtractionFocus, Options};
use url::Url;

const MIN_TRAFILATURA_LEN: usize = 80;

static ARTICLE_HTMD: LazyLock<HtmlToMarkdown> = LazyLock::new(|| {
    HtmlToMarkdown::builder()
        .skip_tags(vec![
            "script", "style", "noscript", "svg", "iframe", "template",
        ])
        .build()
});

static FALLBACK_HTMD: LazyLock<HtmlToMarkdown> = LazyLock::new(|| {
    HtmlToMarkdown::builder()
        .skip_tags(vec![
            "head", "script", "style", "noscript", "nav", "footer", "aside", "svg", "iframe",
            "form", "template",
        ])
        .build()
});

struct PreprocessedHtml {
    html: String,
    math_tokens: Vec<(String, String)>,
    dom_title: Option<String>,
}

/// Replaces common web math representations (Wikipedia, KaTeX, MathJax) with
/// opaque alphanumeric placeholders that survive HTML extraction and Markdown
/// escaping verbatim, and extracts a fallback document title from `<meta>` / `<title>`.
fn preprocess_html_math(html: &str) -> PreprocessedHtml {
    let cleaned = strip_control_characters(html);
    let doc = Document::from(cleaned);

    let dom_title = doc
        .select_single("meta[property='og:title']")
        .attr("content")
        .map(|s| s.to_string())
        .and_then(|s| clean_title(Some(&s)))
        .or_else(|| {
            let t = doc.select_single("title").text().to_string();
            clean_title(Some(&t))
        });

    let mut math_tokens: Vec<(String, String)> = Vec::new();
    let mut push_token = |latex: String| -> String {
        let token = format!("ESCRUTAMATHTOKEN{}END", math_tokens.len());
        math_tokens.push((token.clone(), latex));
        token
    };

    // 1. Wikipedia / MediaWiki math blocks
    for el in doc.select(".mwe-math-element").iter() {
        let tex = el
            .select_single("annotation[encoding='application/x-tex']")
            .text()
            .to_string();
        let tex = tex.trim();
        let formula = if !tex.is_empty() {
            Some(tex.to_string())
        } else {
            el.select_single("img")
                .attr("alt")
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty())
        };
        if let Some(formula) = formula {
            let token = push_token(format!("$${formula}$$"));
            el.replace_with_html(format!("<span>{token}</span>"));
        }
    }

    // 2. Display KaTeX blocks (handle before inline .katex)
    for el in doc.select(".katex-display").iter() {
        let tex = el
            .select_single("annotation[encoding='application/x-tex']")
            .text()
            .to_string();
        let tex = tex.trim();
        if !tex.is_empty() {
            let token = push_token(format!("$${tex}$$"));
            el.replace_with_html(format!("<p>{token}</p>"));
        }
    }

    // 3. Inline KaTeX spans
    for el in doc.select(".katex").iter() {
        let tex = el
            .select_single("annotation[encoding='application/x-tex']")
            .text()
            .to_string();
        let tex = tex.trim();
        if !tex.is_empty() {
            let token = push_token(format!("${tex}$"));
            el.replace_with_html(format!("<span>{token}</span>"));
        }
    }

    // 4. MathJax <script type="math/tex"> tags
    for el in doc.select("script[type^='math/tex']").iter() {
        let tex = el.text().to_string();
        let tex = tex.trim();
        if !tex.is_empty() {
            let is_display = el
                .attr("type")
                .map(|t| t.contains("mode=display"))
                .unwrap_or(false);
            let (delim, tag) = if is_display {
                ("$$", "p")
            } else {
                ("$", "span")
            };
            let token = push_token(format!("{delim}{tex}{delim}"));
            el.replace_with_html(format!("<{tag}>{token}</{tag}>"));
        }
    }

    PreprocessedHtml {
        html: doc.html().to_string(),
        math_tokens,
        dom_title,
    }
}

fn restore_math_tokens(mut markdown: String, tokens: &[(String, String)]) -> String {
    for (token, latex) in tokens {
        if markdown.contains(token.as_str()) {
            markdown = markdown.replace(token.as_str(), latex);
        }
    }
    markdown
}

/// Extracts main article content and title from an HTML document into clean Markdown.
pub fn extract_html(html: &str, url: &str) -> (Option<String>, String) {
    let preprocessed = preprocess_html_math(html);

    let mut opts = Options::default();
    opts.original_url = if url.is_empty() {
        None
    } else {
        Url::parse(url).ok()
    };
    opts.enable_fallback = true;
    opts.include_links = true;
    opts.exclude_comments = true;
    opts.exclude_tables = false;
    opts.focus = ExtractionFocus::FavorRecall;

    let mut title: Option<String> = None;
    let mut content = String::new();

    if let Ok(result) = trafilatura::extract(&preprocessed.html, &opts) {
        title = clean_title(Some(&result.metadata.title));

        let html_md = if !result.content_html.trim().is_empty() {
            ARTICLE_HTMD.convert(&result.content_html).unwrap_or_default()
        } else {
            String::new()
        };

        content = if !html_md.trim().is_empty() {
            html_md
        } else {
            result.content_text
        };
    }

    if content.trim().len() < MIN_TRAFILATURA_LEN
        && let Ok(fallback_md) = FALLBACK_HTMD.convert(&preprocessed.html)
        && fallback_md.trim().len() > content.trim().len()
    {
        content = fallback_md;
    }

    let content = restore_math_tokens(content, &preprocessed.math_tokens);
    let content = clean_markdown(&content);

    let final_title = title
        .or(preprocessed.dom_title)
        .or_else(|| extract_first_markdown_heading(&content));

    (final_title, content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_article_markdown_strips_nav_and_preserves_math_verbatim() {
        let html = r#"
        <!DOCTYPE html>
        <html>
        <head>
            <title>Linear Algebra Notes</title>
        </head>
        <body>
            <nav><a href="/home">Home</a><a href="/about">About</a></nav>
            <article>
                <h1>Eigenvalues and Eigenvectors</h1>
                <p>For a square matrix A, an eigenvector satisfies the following core equation in linear algebra and spectral theory across finite-dimensional vector spaces:</p>
                <span class="mwe-math-element">
                    <math><semantics><annotation encoding="application/x-tex">A v_i = \lambda_i v_i</annotation></semantics></math>
                </span>
                <p>Where <span class="katex"><annotation encoding="application/x-tex">\lambda_i &lt; 0</annotation></span> indicates decay, and MathJax inline <script type="math/tex">x_1 + x_2</script> works too.</p>
                <p>This property is foundational in quantum mechanics, principal component analysis, stability analysis of differential equations, and graph spectral clustering.</p>
            </article>
            <footer>Copyright 2026 Example</footer>
        </body>
        </html>
        "#;

        let (title, md) = extract_html(html, "https://example.com/linear-algebra");
        assert_eq!(title.as_deref(), Some("Eigenvalues and Eigenvectors"));
        assert!(md.contains("$$A v_i = \\lambda_i v_i$$"), "markdown was:\n{md}");
        assert!(md.contains("$\\lambda_i < 0$"), "markdown was:\n{md}");
        assert!(md.contains("$x_1 + x_2$"), "markdown was:\n{md}");
        assert!(!md.contains("ESCRUTAMATHTOKEN"), "markdown was:\n{md}");
        assert!(!md.contains("Copyright 2026 Example"), "markdown was:\n{md}");
    }

    #[test]
    fn preserves_tables_links_and_display_katex() {
        let html = r#"
        <!DOCTYPE html>
        <html>
        <head><meta property="og:title" content="Benchmarks Overview" /></head>
        <body>
            <article>
                <p>See the <a href="https://example.com/spec">full specification</a> for detailed performance benchmarks across multiple document parsers and runtimes.</p>
                <div class="katex-display"><span class="katex"><annotation encoding="application/x-tex">E = mc^2</annotation></span></div>
                <table>
                    <thead><tr><th>Library</th><th>Speed</th></tr></thead>
                    <tbody><tr><td>pdf_oxide</td><td>0.8ms</td></tr></tbody>
                </table>
                <p>These measurements were recorded across three thousand real-world files from standard PDF conformance suites without warmup.</p>
            </article>
        </body>
        </html>
        "#;

        let (title, md) = extract_html(html, "https://example.com/bench");
        assert_eq!(title.as_deref(), Some("Benchmarks Overview"));
        assert!(md.contains("$$E = mc^2$$"), "markdown was:\n{md}");
        assert!(md.contains("https://example.com/spec"), "markdown was:\n{md}");
        assert!(
            md.contains("| Library") && md.contains("0.8ms"),
            "markdown was:\n{md}"
        );
    }

    #[test]
    fn falls_back_to_htmd_for_short_pages() {
        let html = r#"<html><head><title>Short Note</title></head><body><main><p>Just a brief note with <strong>bold</strong> text.</p></main></body></html>"#;
        let (title, md) = extract_html(html, "");
        assert_eq!(title.as_deref(), Some("Short Note"));
        assert!(md.contains("**bold**"), "markdown was:\n{md}");
    }
}
