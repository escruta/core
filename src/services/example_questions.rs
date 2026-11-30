use crate::error::AppResult;
use crate::models::ExampleQuestions;
use crate::services::ai::{complete_structured, AiProvider};
use crate::services::notebook_context::NotebookContextService;
use std::sync::Arc;
use uuid::Uuid;

const DOCUMENT_LIMIT: usize = 15;
const MAX_QUESTIONS: usize = 3;

const SCHEMA_HINT: &str = r#"{"questions": ["string", "string", "string"]}"#;

#[derive(Clone)]
pub struct ExampleQuestionService {
    notebook_context: NotebookContextService,
    ai: Arc<dyn AiProvider>,
}

impl ExampleQuestionService {
    pub fn new(notebook_context: NotebookContextService, ai: Arc<dyn AiProvider>) -> Self {
        Self {
            notebook_context,
            ai,
        }
    }

    pub async fn get_example_questions(&self, notebook_id: Uuid) -> AppResult<Vec<String>> {
        if let Some(cached) = self
            .notebook_context
            .get_cached_example_questions(notebook_id)
            .await
        {
            return Ok(cached);
        }

        let context = self
            .notebook_context
            .get_context(notebook_id, DOCUMENT_LIMIT)
            .await;
        if context.trim().is_empty() {
            let empty = Vec::new();
            self.notebook_context
                .put_cached_example_questions(notebook_id, empty.clone())
                .await;
            return Ok(empty);
        }

        let prompt = format!(
            r#"You are an expert tutor. Based on the provided materials, generate exactly 3 questions that help a student understand the core concepts and the central theme of this subject.

RULES:
- Focus on **FUNDAMENTAL CONCEPTS** and key ideas that someone learning this topic must understand
- Ask about **DEFINITIONS**, **MECHANISMS**, **RELATIONSHIPS** between concepts, or **CAUSE-EFFECT**
- Questions must be about the **SUBJECT MATTER** itself, not about the text
- Do NOT mention "article", "document", "text", "source", or "Wikipedia"
- Do NOT ask what the topic is, what is covered, or ask for lists/summaries
- Use "why", "how", or "what is the relationship between" type questions
- Each question must be answerable using ONLY the provided information
- Make questions specific enough to require understanding, not vague general questions

BAD examples:
- "What is the main topic?" (too vague)
- "What does the text say about X?" (about the text)
- "List the types of X" (just listing)

GOOD examples:
- "Why does X happen when Y occurs?" (mechanism/cause-effect)
- "How is X different from Y?" (conceptual distinction)
- "What is the relationship between X and Y?" (interconnection)

MATERIALS:
{context}
"#
        );

        let parsed: ExampleQuestions =
            complete_structured(self.ai.as_ref(), None, &prompt, SCHEMA_HINT).await?;

        let questions: Vec<String> = parsed
            .questions
            .into_iter()
            .filter(|q| !q.trim().is_empty())
            .take(MAX_QUESTIONS)
            .collect();

        self.notebook_context
            .put_cached_example_questions(notebook_id, questions.clone())
            .await;

        Ok(questions)
    }
}
