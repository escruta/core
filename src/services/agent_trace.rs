use crate::models::AgentStep;
use crate::runtime::Instant;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;

pub type StepListener = Arc<dyn Fn(&AgentStep) + Send + Sync>;
pub type ThoughtListener = Arc<dyn Fn(&str, &str) + Send + Sync>;

struct TraceState {
    turn_start: Instant,
    step_order: Vec<String>,
    steps: HashMap<String, AgentStep>,
    step_starts: HashMap<String, Instant>,
    step_counter: usize,
    active_thought_step_id: Option<String>,
    active_text_step_id: Option<String>,
    active_thought_text: String,
    active_text_buffer: String,
    last_turn_reasoning: String,
}

/// Thread-safe per-turn recorder for chronological agent execution steps,
/// streamed model thoughts, and generated text segments.
#[derive(Clone)]
pub struct AgentTraceRecorder {
    inner: Arc<Mutex<TraceState>>,
    step_listener: Option<StepListener>,
    thought_listener: Option<ThoughtListener>,
}

impl AgentTraceRecorder {
    pub fn new(
        step_listener: Option<StepListener>,
        thought_listener: Option<ThoughtListener>,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(TraceState {
                turn_start: Instant::now(),
                step_order: Vec::new(),
                steps: HashMap::new(),
                step_starts: HashMap::new(),
                step_counter: 0,
                active_thought_step_id: None,
                active_text_step_id: None,
                active_thought_text: String::new(),
                active_text_buffer: String::new(),
                last_turn_reasoning: String::new(),
            })),
            step_listener,
            thought_listener,
        }
    }

    pub fn start_step(
        &self,
        step_type: &str,
        title: &str,
        detail: Option<String>,
        rationale: Option<String>,
    ) -> String {
        let mut to_emit = Vec::new();
        let id = {
            let mut st = self.inner.lock();
            if let Some(closed) = close_active_thought_locked(&mut st) {
                to_emit.push(closed);
            }
            close_active_text_locked(&mut st);
            st.last_turn_reasoning.clear();

            st.step_counter += 1;
            let id = format!("step-{}", st.step_counter);
            let step = AgentStep::running(id.clone(), step_type, title, detail, rationale);
            st.step_order.push(id.clone());
            st.steps.insert(id.clone(), step.clone());
            st.step_starts.insert(id.clone(), Instant::now());
            to_emit.push(step);
            id
        };

        for step in &to_emit {
            self.emit_step(step);
        }
        id
    }

    pub fn complete_step(
        &self,
        step_id: &str,
        result: Option<String>,
        sources: Option<Vec<String>>,
    ) {
        let updated = {
            let mut st = self.inner.lock();
            let elapsed = elapsed_ms(&st, step_id);
            let Some(existing) = st.steps.get(step_id).cloned() else {
                return;
            };
            let updated = existing.complete(result, sources, Some(elapsed));
            st.steps.insert(step_id.to_string(), updated.clone());
            updated
        };
        self.emit_step(&updated);
    }

    pub fn complete_step_with_detail(
        &self,
        step_id: &str,
        detail: Option<String>,
        result: Option<String>,
        sources: Option<Vec<String>>,
    ) {
        let updated = {
            let mut st = self.inner.lock();
            let elapsed = elapsed_ms(&st, step_id);
            let Some(existing) = st.steps.get(step_id).cloned() else {
                return;
            };
            let updated = existing.with_detail(detail).complete(result, sources, Some(elapsed));
            st.steps.insert(step_id.to_string(), updated.clone());
            updated
        };
        self.emit_step(&updated);
    }

    pub fn fail_step(&self, step_id: &str, error_message: Option<String>) {
        let updated = {
            let mut st = self.inner.lock();
            let elapsed = elapsed_ms(&st, step_id);
            let Some(existing) = st.steps.get(step_id).cloned() else {
                return;
            };
            let updated = existing.fail(error_message, Some(elapsed));
            st.steps.insert(step_id.to_string(), updated.clone());
            updated
        };
        self.emit_step(&updated);
    }

    pub fn append_thought(&self, incoming: &str) {
        if incoming.is_empty() {
            return;
        }
        let mut new_step_to_emit = None;
        let thought_emit: Option<(String, String)>;
        {
            let mut st = self.inner.lock();
            let delta = extract_new_thought_delta_locked(&mut st, incoming);
            if delta.is_empty() {
                return;
            }

            close_active_text_locked(&mut st);

            if st.active_thought_step_id.is_none() {
                if delta.trim().is_empty() {
                    return;
                }
                st.step_counter += 1;
                let id = format!("step-{}", st.step_counter);
                st.active_thought_step_id = Some(id.clone());
                st.active_thought_text.clear();
                let step = AgentStep::running(
                    id.clone(),
                    "thought",
                    "Thought",
                    Some(String::new()),
                    None,
                );
                st.step_order.push(id.clone());
                st.steps.insert(id.clone(), step.clone());
                st.step_starts.insert(id, Instant::now());
                new_step_to_emit = Some(step);
            }

            let step_id = st.active_thought_step_id.clone().unwrap();
            st.active_thought_text.push_str(&delta);
            let full_thought = st.active_thought_text.clone();
            if let Some(current) = st.steps.get(&step_id).cloned() {
                st.steps
                    .insert(step_id.clone(), current.with_detail(Some(full_thought)));
            }
            thought_emit = Some((step_id, delta));
        }

        if let Some(step) = &new_step_to_emit {
            self.emit_step(step);
        }
        if let (Some(listener), Some((step_id, delta))) = (&self.thought_listener, thought_emit) {
            listener(&step_id, &delta);
        }
    }

    pub fn append_answer(&self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        let closed_thought = {
            let mut st = self.inner.lock();
            let closed = close_active_thought_locked(&mut st);

            if st.active_text_step_id.is_none() {
                if delta.trim().is_empty() {
                    return;
                }
                st.step_counter += 1;
                let id = format!("step-{}", st.step_counter);
                st.active_text_step_id = Some(id.clone());
                st.active_text_buffer.clear();
                let step = AgentStep::running(id.clone(), "text", "", Some(String::new()), None);
                st.step_order.push(id.clone());
                st.steps.insert(id.clone(), step);
                st.step_starts.insert(id, Instant::now());
            }

            let step_id = st.active_text_step_id.clone().unwrap();
            st.active_text_buffer.push_str(delta);
            let full_text = st.active_text_buffer.clone();
            if let Some(current) = st.steps.get(&step_id).cloned() {
                st.steps
                    .insert(step_id, current.with_detail(Some(full_text)));
            }
            closed
        };

        if let Some(step) = &closed_thought {
            self.emit_step(step);
        }
    }

    pub fn complete(&self) {
        let to_emit = {
            let mut st = self.inner.lock();
            let mut emits = Vec::new();
            if let Some(closed) = close_active_thought_locked(&mut st) {
                emits.push(closed);
            }
            close_active_text_locked(&mut st);

            let order = st.step_order.clone();
            for id in order {
                if let Some(step) = st.steps.get(&id).cloned()
                    && step.status == "running" {
                        let elapsed = elapsed_ms(&st, &id);
                        let updated =
                            step.complete(step.result.clone(), step.sources.clone(), Some(elapsed));
                        st.steps.insert(id, updated.clone());
                        if updated.step_type != "text" {
                            emits.push(updated);
                        }
                    }
            }
            emits
        };

        for step in &to_emit {
            self.emit_step(step);
        }
    }

    pub fn get_steps_snapshot(&self) -> Vec<AgentStep> {
        let st = self.inner.lock();
        let mut result = Vec::with_capacity(st.step_order.len());
        for id in &st.step_order {
            if let Some(step) = st.steps.get(id) {
                if (step.step_type == "thought" || step.step_type == "text")
                    && step
                        .detail
                        .as_deref()
                        .map(|d| d.trim().is_empty())
                        .unwrap_or(true)
                {
                    continue;
                }
                result.push(step.clone());
            }
        }
        result
    }

    pub fn get_total_duration_ms(&self) -> i64 {
        let st = self.inner.lock();
        st.turn_start.elapsed().as_millis() as i64
    }

    fn emit_step(&self, step: &AgentStep) {
        if let Some(listener) = &self.step_listener {
            listener(step);
        }
    }
}

fn extract_new_thought_delta_locked(st: &mut TraceState, incoming: &str) -> String {
    if st.last_turn_reasoning.is_empty() {
        st.last_turn_reasoning = incoming.to_string();
        return incoming.to_string();
    }
    if incoming == st.last_turn_reasoning {
        return String::new();
    }
    let trimmed_incoming = incoming.trim();
    let trimmed_last = st.last_turn_reasoning.trim();
    if !trimmed_last.is_empty() && trimmed_incoming == trimmed_last {
        return String::new();
    }
    if incoming.len() > st.last_turn_reasoning.len()
        && incoming.starts_with(&st.last_turn_reasoning)
    {
        let suffix = incoming[st.last_turn_reasoning.len()..].to_string();
        st.last_turn_reasoning = incoming.to_string();
        return suffix;
    }
    if st.last_turn_reasoning.starts_with(incoming) && incoming.chars().count() >= 8 {
        return String::new();
    }
    st.last_turn_reasoning.push_str(incoming);
    incoming.to_string()
}

fn close_active_thought_locked(st: &mut TraceState) -> Option<AgentStep> {
    let thought_id = st.active_thought_step_id.take()?;
    let trimmed = st.active_thought_text.trim().to_string();
    st.active_thought_text.clear();

    let existing = st.steps.get(&thought_id).cloned()?;
    if trimmed.is_empty() {
        st.steps.remove(&thought_id);
        return None;
    }
    let elapsed = elapsed_ms(st, &thought_id);
    let updated = AgentStep::done(
        thought_id.clone(),
        existing.step_type,
        existing.title,
        Some(trimmed),
        existing.rationale,
        None,
        None,
        Some(elapsed),
    );
    st.steps.insert(thought_id, updated.clone());
    Some(updated)
}

fn close_active_text_locked(st: &mut TraceState) {
    let Some(text_id) = st.active_text_step_id.take() else {
        return;
    };
    let text = std::mem::take(&mut st.active_text_buffer);
    if st.steps.contains_key(&text_id) {
        if text.trim().is_empty() {
            st.steps.remove(&text_id);
        } else {
            let elapsed = elapsed_ms(st, &text_id);
            st.steps.insert(
                text_id.clone(),
                AgentStep::done(text_id, "text", "", Some(text), None, None, None, Some(elapsed)),
            );
        }
    }
}

fn elapsed_ms(st: &TraceState, step_id: &str) -> i64 {
    st.step_starts
        .get(step_id)
        .map(|s| s.elapsed().as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_interleaved_blocks_in_order() {
        let emitted_steps = Arc::new(Mutex::new(Vec::<AgentStep>::new()));
        let thought_deltas = Arc::new(Mutex::new(Vec::<String>::new()));

        let es = emitted_steps.clone();
        let td = thought_deltas.clone();
        let recorder = AgentTraceRecorder::new(
            Some(Arc::new(move |s| es.lock().push(s.clone()))),
            Some(Arc::new(move |id, d| td.lock().push(format!("{id}:{d}")))),
        );

        recorder.append_thought("Let me ");
        recorder.append_thought("search for X.");

        let search_id = recorder.start_step(
            "search",
            "Searching sources",
            Some("X".to_string()),
            Some("Need definition of X".to_string()),
        );
        recorder.complete_step(
            &search_id,
            Some("Found 3 passages".to_string()),
            Some(vec!["Source A".to_string()]),
        );

        recorder.append_answer("First part of the answer.");
        recorder.append_thought("Wait, let me also verify Y.");
        recorder.append_answer("Second part of the answer.");
        recorder.complete();

        let snapshot = recorder.get_steps_snapshot();
        let types: Vec<&str> = snapshot.iter().map(|s| s.step_type.as_str()).collect();
        assert_eq!(types, vec!["thought", "search", "text", "thought", "text"]);
        assert!(snapshot.iter().all(|s| s.status == "done"));
        assert_eq!(snapshot[0].detail.as_deref(), Some("Let me search for X."));
        assert_eq!(
            snapshot[2].detail.as_deref(),
            Some("First part of the answer.")
        );
        assert_eq!(
            snapshot[3].detail.as_deref(),
            Some("Wait, let me also verify Y.")
        );
        assert_eq!(
            snapshot[4].detail.as_deref(),
            Some("Second part of the answer.")
        );
        assert_eq!(thought_deltas.lock().len(), 3);
        assert!(!emitted_steps.lock().is_empty());
    }

    #[test]
    fn deduplicates_cumulative_and_repeated_reasoning() {
        let recorder = AgentTraceRecorder::new(None, None);

        recorder.append_thought("Let");
        recorder.append_thought("Let me search the sources.");
        recorder.append_thought("Let me search the sources.");
        recorder.append_answer("Hello");
        recorder.append_thought("Let me search the sources.");
        recorder.append_answer(" world.");
        recorder.complete();

        let snapshot = recorder.get_steps_snapshot();
        let types: Vec<&str> = snapshot.iter().map(|s| s.step_type.as_str()).collect();
        assert_eq!(types, vec!["thought", "text"]);
        assert_eq!(
            snapshot[0].detail.as_deref(),
            Some("Let me search the sources.")
        );
        assert_eq!(snapshot[1].detail.as_deref(), Some("Hello world."));
    }
}
