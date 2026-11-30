/// Splits inline `<think>...</think>` or `<thought>...</thought>` segments
/// out of a streaming LLM token sequence across arbitrary chunk boundaries.
pub struct ThinkTagStreamParser<FT, FA>
where
    FT: FnMut(&str),
    FA: FnMut(&str),
{
    on_thought: FT,
    on_answer: FA,
    buffer: String,
    in_think: bool,
    trim_next_answer_leading_whitespace: bool,
}

const OPEN_TAGS: &[&[u8]] = &[b"<think>", b"<thought>"];
const CLOSE_TAGS: &[&[u8]] = &[b"</think>", b"</thought>"];
const MAX_TAG_LENGTH: usize = 10; // "</thought>".len()

impl<FT, FA> ThinkTagStreamParser<FT, FA>
where
    FT: FnMut(&str),
    FA: FnMut(&str),
{
    pub fn new(on_thought: FT, on_answer: FA) -> Self {
        Self {
            on_thought,
            on_answer,
            buffer: String::new(),
            in_think: false,
            trim_next_answer_leading_whitespace: false,
        }
    }

    pub fn accept(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        self.buffer.push_str(chunk);
        self.drain(false);
    }

    pub fn flush(&mut self) {
        self.drain(true);
    }

    fn drain(&mut self, eof: bool) {
        while !self.buffer.is_empty() {
            let target_tags = if self.in_think { CLOSE_TAGS } else { OPEN_TAGS };

            if let Some((idx, tag_len)) = find_earliest_tag(self.buffer.as_bytes(), target_tags) {
                if idx > 0 {
                    let prefix = self.buffer[..idx].to_string();
                    self.emit_segment(&prefix);
                }
                self.buffer.drain(..idx + tag_len);
                if self.in_think {
                    self.in_think = false;
                    self.trim_next_answer_leading_whitespace = true;
                } else {
                    self.in_think = true;
                }
                continue;
            }

            if eof {
                let remaining = std::mem::take(&mut self.buffer);
                self.emit_segment(&remaining);
                break;
            }

            let holdback = compute_partial_tag_holdback(self.buffer.as_bytes(), target_tags);
            let safe_len = self.buffer.len().saturating_sub(holdback);
            if safe_len > 0 {
                // `holdback` only counts trailing ASCII bytes matching a tag prefix,
                // so `safe_len` is always on a valid UTF-8 char boundary.
                let safe = self.buffer[..safe_len].to_string();
                self.buffer.drain(..safe_len);
                self.emit_segment(&safe);
            }
            break;
        }
    }

    fn emit_segment(&mut self, segment: &str) {
        if segment.is_empty() {
            return;
        }
        if self.in_think {
            (self.on_thought)(segment);
            return;
        }
        if self.trim_next_answer_leading_whitespace {
            let trimmed = segment.trim_start();
            if trimmed.is_empty() {
                return;
            }
            self.trim_next_answer_leading_whitespace = false;
            (self.on_answer)(trimmed);
            return;
        }
        (self.on_answer)(segment);
    }
}

fn find_earliest_tag(haystack: &[u8], tags: &[&[u8]]) -> Option<(usize, usize)> {
    let mut earliest: Option<(usize, usize)> = None;
    for &tag in tags {
        if haystack.len() < tag.len() {
            continue;
        }
        for i in 0..=haystack.len() - tag.len() {
            if haystack[i..i + tag.len()].eq_ignore_ascii_case(tag) {
                if earliest.is_none_or(|(best, _)| i < best) {
                    earliest = Some((i, tag.len()));
                }
                break;
            }
        }
    }
    earliest
}

fn compute_partial_tag_holdback(haystack: &[u8], tags: &[&[u8]]) -> usize {
    let max_suffix = haystack.len().min(MAX_TAG_LENGTH - 1);
    for len in (1..=max_suffix).rev() {
        let suffix = &haystack[haystack.len() - len..];
        if tags
            .iter()
            .any(|tag| tag.len() >= len && tag[..len].eq_ignore_ascii_case(suffix))
        {
            return len;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_think_tags_across_chunks() {
        let mut thoughts = String::new();
        let mut answer = String::new();
        {
            let mut parser =
                ThinkTagStreamParser::new(|t| thoughts.push_str(t), |a| answer.push_str(a));
            let full =
                "<think>First, search for A.\nThen compare with B.</think>\n\nHere is the final answer.";
            let chars: Vec<char> = full.chars().collect();
            for chunk in chars.chunks(2) {
                let s: String = chunk.iter().collect();
                parser.accept(&s);
            }
            parser.flush();
        }
        assert_eq!(thoughts, "First, search for A.\nThen compare with B.");
        assert_eq!(answer, "Here is the final answer.");
    }

    #[test]
    fn supports_thought_tags_and_literal_angle_brackets() {
        let mut thoughts = String::new();
        let mut answer = String::new();
        {
            let mut parser =
                ThinkTagStreamParser::new(|t| thoughts.push_str(t), |a| answer.push_str(a));
            parser.accept("<thought>x < 5</thought>Value is x < 5.");
            parser.flush();
        }
        assert_eq!(thoughts, "x < 5");
        assert_eq!(answer, "Value is x < 5.");
    }

    #[test]
    fn passes_plain_text_directly() {
        let mut thoughts = String::new();
        let mut answer = String::new();
        {
            let mut parser =
                ThinkTagStreamParser::new(|t| thoughts.push_str(t), |a| answer.push_str(a));
            parser.accept("Direct answer without thinking tags.");
            parser.flush();
        }
        assert!(thoughts.is_empty());
        assert_eq!(answer, "Direct answer without thinking tags.");
    }

    #[test]
    fn handles_unicode_near_tags() {
        let mut thoughts = String::new();
        let mut answer = String::new();
        {
            let mut parser =
                ThinkTagStreamParser::new(|t| thoughts.push_str(t), |a| answer.push_str(a));
            parser.accept("<THINK>Análisis español ñ é</THINK>  ¡Hola mundo!");
            parser.flush();
        }
        assert_eq!(thoughts, "Análisis español ñ é");
        assert_eq!(answer, "¡Hola mundo!");
    }
}
