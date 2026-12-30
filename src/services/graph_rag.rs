use crate::config::AppConfig;
use crate::db::{is_unique_violation, record_id_to_uuid, rid, Db};
use crate::error::AppResult;
use crate::models::{DbSourceChunk, SourceChunkRow};
use crate::services::ai::{complete_structured, AiProvider};
use crate::services::embedding::EmbeddingProvider;
use crate::services::retrieval::RetrievedDocument;
use futures::stream::{self, StreamExt};
use serde::Deserialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use surrealdb::types::{RecordId, SurrealValue};
use uuid::Uuid;

const CHUNKS_PER_EXTRACTION_WINDOW: usize = 3;
const MAX_WINDOW_CHARS: usize = 6_500;
const EDGE_BATCH_SIZE: usize = 40;
const HYBRID_RRF_K: i64 = 60;
const MAX_ENTITY_NAME_CHARS: usize = 80;
const MAX_ENTITY_DESC_CHARS: usize = 360;
const MAX_RELATION_DESC_CHARS: usize = 240;
const MAX_ALIASES_PER_ENTITY: usize = 8;
const MAX_EVIDENCE_DOCS: usize = 8;
const MAX_EXPLORE_NEIGHBORS: usize = 24;
const MAX_EXPLORE_EVIDENCE_DOCS: usize = 10;
const MAX_PATH_RESULTS: usize = 3;
const MAX_NOTEBOOK_EDGES_FOR_PATHFINDING: i64 = 1_000;

const GRAPH_EXTRACTION_SYSTEM_PROMPT: &str = r#"You are a knowledge graph extraction engine for a research assistant.
Extract the most important domain entities (concepts, people, organizations, methods, theories, technologies, events, terms) and the explicit relationships between them from the provided document chunks.

RULES:
- Ground EVERY entity and relationship strictly in the provided text. Do not invent facts.
- Use clean, canonical, singular-preferred names (e.g., "Quantum Entanglement", "SurrealDB", "Bell Inequality"). Avoid generic words like "article", "section", "document", "system", "thing", or "author".
- Merge obvious coreferences inside the passage into one entity and place acronyms or alternate names in "aliases".
- Assign each entity a concise type from: CONCEPT, PERSON, ORGANIZATION, METHOD, THEORY, TECHNOLOGY, EVENT, LOCATION, ARTIFACT, TERM.
- For each entity, list the integer chunk indices from the [CHUNK N] headers where it is discussed in "chunkIndices".
- For each relationship, "source" and "target" MUST match entity names from your "entities" list.
- Use a short UPPER_SNAKE_CASE verb phrase for "relation" (e.g., CAUSES, DEPENDS_ON, PART_OF, USES, IMPLEMENTS, CONTRADICTS, COMPARED_WITH, CREATED_BY, REGULATES, RELATES_TO).
- Keep descriptions concise (1 short sentence).
- Extract up to 15 high-signal entities and up to 20 high-signal relationships per batch. If no meaningful entities exist, return empty arrays."#;

const GRAPH_EXTRACTION_SCHEMA: &str = r#"{
  "entities": [
    {
      "name": "string",
      "type": "CONCEPT|PERSON|ORGANIZATION|METHOD|THEORY|TECHNOLOGY|EVENT|LOCATION|ARTIFACT|TERM",
      "description": "string",
      "aliases": ["string"],
      "chunkIndices": [0]
    }
  ],
  "relations": [
    {
      "source": "string",
      "target": "string",
      "relation": "UPPER_SNAKE_CASE",
      "description": "string",
      "chunkIndex": 0
    }
  ]
}"#;

#[derive(Debug, Clone, Default)]
pub struct GraphIndexStats {
    pub entities_upserted: usize,
    pub mentions_created: usize,
    pub relations_created: usize,
    pub entities_embedded: usize,
}

#[derive(Debug, Clone)]
pub struct GraphEntityInfo {
    pub id: String,
    pub name: String,
    pub entity_type: String,
    pub description: String,
    pub aliases: Vec<String>,
    pub mention_count: i64,
}

#[derive(Debug, Clone)]
pub struct GraphRelationInfo {
    pub from_id: String,
    pub from_name: String,
    pub relation_type: String,
    pub to_id: String,
    pub to_name: String,
    pub description: String,
    pub source_id: String,
    pub chunk_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct GraphSearchResult {
    pub entities: Vec<GraphEntityInfo>,
    pub relations: Vec<GraphRelationInfo>,
    pub evidence_docs: Vec<RetrievedDocument>,
}

#[derive(Debug, Clone, Default)]
pub struct GraphExploreResult {
    pub focal: Option<GraphEntityInfo>,
    pub neighbors: Vec<GraphEntityInfo>,
    pub relations: Vec<GraphRelationInfo>,
    pub evidence_docs: Vec<RetrievedDocument>,
    pub depth: usize,
}

#[derive(Debug, Clone)]
pub struct GraphPath {
    pub hops: Vec<GraphRelationInfo>,
}

#[derive(Debug, Clone, Default)]
pub struct GraphPathsResult {
    pub from_entity: Option<GraphEntityInfo>,
    pub to_entity: Option<GraphEntityInfo>,
    pub paths: Vec<GraphPath>,
    pub evidence_docs: Vec<RetrievedDocument>,
}

// ======================== Extraction DTOs ========================

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ExtractedGraphBatch {
    #[serde(default)]
    entities: Vec<ExtractedEntity>,
    #[serde(default)]
    relations: Vec<ExtractedRelation>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExtractedEntity {
    #[serde(default)]
    name: String,
    #[serde(default, alias = "entity_type", alias = "entityType")]
    r#type: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default, alias = "chunk_indices")]
    chunk_indices: Vec<i32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExtractedRelation {
    #[serde(default)]
    source: String,
    #[serde(default)]
    target: String,
    #[serde(default, alias = "relation_type", alias = "relationType", alias = "type")]
    relation: String,
    #[serde(default)]
    description: String,
    #[serde(default, alias = "chunk_index")]
    chunk_index: Option<i32>,
}

// ======================== SurrealDB Wire Types ========================

#[derive(Debug, Clone, SurrealValue)]
struct DbKgEntity {
    id: RecordId,
    name: String,
    normalized_name: String,
    entity_type: String,
    description: String,
    aliases: Vec<String>,
    mention_count: i64,
}

impl From<DbKgEntity> for GraphEntityInfo {
    fn from(e: DbKgEntity) -> Self {
        let id = record_id_to_uuid(&e.id)
            .map(|u| u.to_string())
            .unwrap_or_else(|_| crate::db::record_id_to_string(&e.id));
        Self {
            id,
            name: e.name,
            entity_type: e.entity_type,
            description: e.description,
            aliases: e.aliases,
            mention_count: e.mention_count,
        }
    }
}

#[derive(Debug, Clone, SurrealValue)]
struct DbKgRelationEdge {
    from_id: RecordId,
    from_name: Option<String>,
    relation_type: String,
    to_id: RecordId,
    to_name: Option<String>,
    description: String,
    source: RecordId,
    chunk: Option<RecordId>,
}

impl DbKgRelationEdge {
    fn into_info(self) -> GraphRelationInfo {
        let from_id = record_id_to_uuid(&self.from_id)
            .map(|u| u.to_string())
            .unwrap_or_else(|_| crate::db::record_id_to_string(&self.from_id));
        let to_id = record_id_to_uuid(&self.to_id)
            .map(|u| u.to_string())
            .unwrap_or_else(|_| crate::db::record_id_to_string(&self.to_id));
        let source_id = record_id_to_uuid(&self.source)
            .map(|u| u.to_string())
            .unwrap_or_else(|_| crate::db::record_id_to_string(&self.source));
        let chunk_id = self.chunk.as_ref().map(|c| {
            record_id_to_uuid(c)
                .map(|u| u.to_string())
                .unwrap_or_else(|_| crate::db::record_id_to_string(c))
        });

        GraphRelationInfo {
            from_id: from_id.clone(),
            from_name: self.from_name.unwrap_or(from_id),
            relation_type: self.relation_type,
            to_id: to_id.clone(),
            to_name: self.to_name.unwrap_or(to_id),
            description: self.description,
            source_id,
            chunk_id,
        }
    }
}

#[derive(Debug, Clone, SurrealValue)]
struct MentionEdgeInput {
    entity: RecordId,
    chunk: RecordId,
    context: Option<String>,
}

#[derive(Debug, Clone, SurrealValue)]
struct RelationEdgeInput {
    from_entity: RecordId,
    to_entity: RecordId,
    chunk: Option<RecordId>,
    relation_type: String,
    description: String,
    weight: f64,
}

#[derive(Debug, Clone)]
struct MergedEntity {
    name: String,
    normalized_name: String,
    entity_type: String,
    description: String,
    aliases: Vec<String>,
    chunk_indices: Vec<i32>,
}

#[derive(Debug, Clone)]
struct MergedRelation {
    from_norm: String,
    to_norm: String,
    relation_type: String,
    description: String,
    chunk_index: Option<i32>,
    weight: f64,
}

// ======================== Service ========================

#[derive(Clone)]
pub struct GraphRagService {
    db: Db,
    ai: Arc<dyn AiProvider>,
    embedding: Arc<dyn EmbeddingProvider>,
    max_chunks: usize,
    parallelism: usize,
    embedding_batch_size: usize,
}

impl GraphRagService {
    pub fn new(
        db: Db,
        ai: Arc<dyn AiProvider>,
        embedding: Arc<dyn EmbeddingProvider>,
        config: &AppConfig,
    ) -> Self {
        Self {
            db,
            ai,
            embedding,
            max_chunks: config.graph_rag_max_chunks.clamp(1, 200),
            parallelism: config.graph_rag_parallelism.clamp(1, 16),
            embedding_batch_size: config.embedding_batch_size.clamp(1, 256),
        }
    }

    /// Extracts entities and relationships from a source's indexed chunks and merges them
    /// into the notebook's native SurrealDB 4 Knowledge Graph (`kg_entities`, `mentioned_in`, `related_to`).
    /// Safe to retry idempotently across queue redeliveries.
    pub async fn index_source_graph(
        &self,
        notebook_id: Uuid,
        source_id: Uuid,
    ) -> AppResult<GraphIndexStats> {
        let nb_rid = rid("notebooks", notebook_id);
        let src_rid = rid("sources", source_id);

        let mut res = self
            .db
            .query(
                r#"
                SELECT id, source, notebook, chunk_index, title, link, content
                FROM source_chunks
                WHERE notebook = $notebook AND source = $source
                ORDER BY chunk_index ASC
                "#,
            )
            .bind(("notebook", nb_rid.clone()))
            .bind(("source", src_rid.clone()))
            .await?
            .check()?;

        let chunks: Vec<SourceChunkRow> = res
            .take::<Vec<DbSourceChunk>>(0)?
            .into_iter()
            .filter_map(|r| SourceChunkRow::try_from(r).ok())
            .collect();

        if chunks.is_empty() {
            self.clear_source_edges(notebook_id, source_id).await?;
            let _ = self.cleanup_orphaned_entities(notebook_id).await;
            return Ok(GraphIndexStats::default());
        }

        let chunk_by_index: HashMap<i32, SourceChunkRow> =
            chunks.iter().map(|c| (c.chunk_index, c.clone())).collect();
        let selected_chunks = select_uniform_chunks(&chunks, self.max_chunks);
        let windows = group_chunks_into_windows(&selected_chunks);

        let parallelism = self.parallelism.min(windows.len()).max(1);
        let extraction_results: Vec<AppResult<(Vec<i32>, ExtractedGraphBatch)>> =
            stream::iter(windows)
                .map(|window| async move {
                    let window_indices: Vec<i32> = window.iter().map(|c| c.chunk_index).collect();
                    let batch = self.extract_window(&window).await?;
                    Ok((window_indices, batch))
                })
                .buffer_unordered(parallelism)
                .collect()
                .await;

        let mut parsed_windows = Vec::with_capacity(extraction_results.len());
        for result in extraction_results {
            parsed_windows.push(result?);
        }

        let (merged_entities, merged_relations) = merge_extracted_batches(parsed_windows);

        // Idempotently replace all graph edges originating from this source.
        self.clear_source_edges(notebook_id, source_id).await?;

        if merged_entities.is_empty() {
            let _ = self.cleanup_orphaned_entities(notebook_id).await;
            return Ok(GraphIndexStats::default());
        }

        // Load existing entities in this notebook that share normalized names so we can
        // merge descriptions and aliases cleanly across sources.
        let norm_names: Vec<String> = merged_entities
            .iter()
            .map(|e| e.normalized_name.clone())
            .collect();
        let mut existing_res = self
            .db
            .query(
                r#"
                SELECT id, name, normalized_name, entity_type, description, aliases, mention_count
                FROM kg_entities
                WHERE notebook = $notebook AND normalized_name IN $norms
                "#,
            )
            .bind(("notebook", nb_rid.clone()))
            .bind(("norms", norm_names))
            .await?
            .check()?;
        let existing_rows: Vec<DbKgEntity> = existing_res.take(0)?;
        let existing_map: HashMap<String, DbKgEntity> = existing_rows
            .into_iter()
            .map(|e| (e.normalized_name.clone(), e))
            .collect();

        let mut entity_rids: HashMap<String, RecordId> = HashMap::with_capacity(merged_entities.len());
        let mut entities_for_embedding: Vec<(RecordId, String, String, String)> = Vec::new();

        for entity in &merged_entities {
            let record_id = if let Some(existing) = existing_map.get(&entity.normalized_name) {
                let merged_desc = merge_descriptions(&existing.description, &entity.description);
                let merged_aliases = merge_aliases(&existing.aliases, &entity.aliases, &existing.name);
                let merged_type = if existing.entity_type == "CONCEPT" && entity.entity_type != "CONCEPT" {
                    entity.entity_type.clone()
                } else {
                    existing.entity_type.clone()
                };

                self.db
                    .query(
                        r#"
                        UPDATE $id SET
                            entity_type = $entity_type,
                            description = $description,
                            aliases = $aliases,
                            updated_at = time::now()
                        RETURN NONE
                        "#,
                    )
                    .bind(("id", existing.id.clone()))
                    .bind(("entity_type", merged_type.clone()))
                    .bind(("description", merged_desc.clone()))
                    .bind(("aliases", merged_aliases))
                    .await?
                    .check()?;

                entities_for_embedding.push((
                    existing.id.clone(),
                    existing.name.clone(),
                    merged_type,
                    merged_desc,
                ));
                existing.id.clone()
            } else {
                let new_id = rid("kg_entities", Uuid::now_v7());
                let create_res = self
                    .db
                    .query(
                        r#"
                        CREATE $id CONTENT {
                            notebook: $notebook,
                            name: $name,
                            normalized_name: $normalized_name,
                            entity_type: $entity_type,
                            description: $description,
                            aliases: $aliases,
                            mention_count: 1,
                            created_at: time::now(),
                            updated_at: time::now()
                        } RETURN NONE
                        "#,
                    )
                    .bind(("id", new_id.clone()))
                    .bind(("notebook", nb_rid.clone()))
                    .bind(("name", entity.name.clone()))
                    .bind(("normalized_name", entity.normalized_name.clone()))
                    .bind(("entity_type", entity.entity_type.clone()))
                    .bind(("description", entity.description.clone()))
                    .bind(("aliases", entity.aliases.clone()))
                    .await
                    .and_then(|r| r.check());

                match create_res {
                    Ok(_) => {
                        entities_for_embedding.push((
                            new_id.clone(),
                            entity.name.clone(),
                            entity.entity_type.clone(),
                            entity.description.clone(),
                        ));
                        new_id
                    }
                    Err(err) if is_unique_violation(&err) => {
                        // Concurrent source job created the same entity in this notebook; look it up.
                        let mut lookup = self
                            .db
                            .query(
                                "SELECT VALUE id FROM kg_entities WHERE notebook = $notebook AND normalized_name = $norm LIMIT 1",
                            )
                            .bind(("notebook", nb_rid.clone()))
                            .bind(("norm", entity.normalized_name.clone()))
                            .await?
                            .check()?;
                        let found: Vec<RecordId> = lookup.take(0)?;
                        let Some(found_id) = found.into_iter().next() else {
                            return Err(err.into());
                        };
                        found_id
                    }
                    Err(err) => return Err(err.into()),
                }
            };

            entity_rids.insert(entity.normalized_name.clone(), record_id);
        }

        // Build `mentioned_in` edges (kg_entities -> mentioned_in -> source_chunks)
        let mut mention_edges: Vec<MentionEdgeInput> = Vec::new();
        let mut seen_mentions: HashSet<(String, i32)> = HashSet::new();
        let fallback_chunk_idx = selected_chunks[0].chunk_index;

        for entity in &merged_entities {
            let Some(entity_rid) = entity_rids.get(&entity.normalized_name) else {
                continue;
            };
            let indices: Vec<i32> = if entity.chunk_indices.is_empty() {
                vec![fallback_chunk_idx]
            } else {
                entity.chunk_indices.clone()
            };
            for idx in indices {
                let Some(chunk) = chunk_by_index.get(&idx) else {
                    continue;
                };
                if seen_mentions.insert((entity.normalized_name.clone(), idx)) {
                    let ctx = (!entity.description.is_empty()).then(|| entity.description.clone());
                    mention_edges.push(MentionEdgeInput {
                        entity: entity_rid.clone(),
                        chunk: rid("source_chunks", chunk.id),
                        context: ctx,
                    });
                }
            }
        }

        for batch in mention_edges.chunks(EDGE_BATCH_SIZE) {
            self.db
                .query(
                    r#"
                    BEGIN TRANSACTION;
                    FOR $m IN $edges {
                        RELATE ($m.entity)->mentioned_in->($m.chunk) SET
                            notebook = $notebook,
                            source = $source,
                            context = $m.context,
                            created_at = time::now();
                    };
                    COMMIT TRANSACTION;
                    "#,
                )
                .bind(("edges", batch.to_vec()))
                .bind(("notebook", nb_rid.clone()))
                .bind(("source", src_rid.clone()))
                .await?
                .check()?;
        }

        // Build `related_to` edges (kg_entities -> related_to -> kg_entities)
        let mut relation_edges: Vec<RelationEdgeInput> = Vec::new();
        for rel in &merged_relations {
            let (Some(from_rid), Some(to_rid)) = (
                entity_rids.get(&rel.from_norm),
                entity_rids.get(&rel.to_norm),
            ) else {
                continue;
            };
            if from_rid == to_rid {
                continue;
            }
            let chunk_rid = rel
                .chunk_index
                .and_then(|idx| chunk_by_index.get(&idx))
                .map(|c| rid("source_chunks", c.id));
            relation_edges.push(RelationEdgeInput {
                from_entity: from_rid.clone(),
                to_entity: to_rid.clone(),
                chunk: chunk_rid,
                relation_type: rel.relation_type.clone(),
                description: rel.description.clone(),
                weight: rel.weight,
            });
        }

        for batch in relation_edges.chunks(EDGE_BATCH_SIZE) {
            self.db
                .query(
                    r#"
                    BEGIN TRANSACTION;
                    FOR $r IN $edges {
                        RELATE ($r.from_entity)->related_to->($r.to_entity) SET
                            notebook = $notebook,
                            source = $source,
                            chunk = $r.chunk,
                            relation_type = $r.relation_type,
                            description = $r.description,
                            weight = $r.weight,
                            created_at = time::now();
                    };
                    COMMIT TRANSACTION;
                    "#,
                )
                .bind(("edges", batch.to_vec()))
                .bind(("notebook", nb_rid.clone()))
                .bind(("source", src_rid.clone()))
                .await?
                .check()?;
        }

        // Refresh accurate `mention_count` on touched entities and remove any orphaned nodes.
        let touched_rids: Vec<RecordId> = entity_rids.values().cloned().collect();
        for batch in touched_rids.chunks(EDGE_BATCH_SIZE) {
            self.db
                .query(
                    r#"
                    FOR $eid IN $ids {
                        LET $cnt = count(SELECT VALUE id FROM mentioned_in WHERE in = $eid);
                        UPDATE $eid SET mention_count = $cnt RETURN NONE;
                    };
                    "#,
                )
                .bind(("ids", batch.to_vec()))
                .await?
                .check()?;
        }
        let _ = self.cleanup_orphaned_entities(notebook_id).await;

        // Embed newly created/updated entities when vector embeddings are enabled.
        let entities_embedded = if self.embedding.is_enabled() && !entities_for_embedding.is_empty() {
            match self.embed_entities(&entities_for_embedding).await {
                Ok(n) => n,
                Err(err) => {
                    tracing::warn!(
                        "Failed to embed knowledge graph entities for source {}: {}",
                        source_id,
                        err
                    );
                    0
                }
            }
        } else {
            0
        };

        Ok(GraphIndexStats {
            entities_upserted: entity_rids.len(),
            mentions_created: mention_edges.len(),
            relations_created: relation_edges.len(),
            entities_embedded,
        })
    }

    /// Removes all `kg_entities` in `notebook_id` that no longer have any `mentioned_in` edges
    /// (for example after a source is deleted or re-indexed) and refreshes `mention_count`
    /// on the remaining entities.
    pub async fn cleanup_orphaned_entities(&self, notebook_id: Uuid) -> AppResult<usize> {
        let nb_rid = rid("notebooks", notebook_id);
        let mut res = self
            .db
            .query(
                r#"
                LET $active = array::distinct(
                    SELECT VALUE in FROM mentioned_in WHERE notebook = $notebook
                );
                DELETE kg_entities
                WHERE notebook = $notebook AND id NOT IN $active
                RETURN BEFORE;
                FOR $eid IN $active {
                    LET $cnt = count(SELECT VALUE id FROM mentioned_in WHERE in = $eid);
                    UPDATE $eid SET mention_count = $cnt RETURN NONE;
                };
                "#,
            )
            .bind(("notebook", nb_rid))
            .await?
            .check()?;
        let deleted: Vec<DbKgEntity> = res.take(1).unwrap_or_default();
        Ok(deleted.len())
    }

    /// Searches the notebook's knowledge graph for entities relevant to `query` (or top hub
    /// entities when `query` is empty), returning matched entities, 1-hop relationships, and
    /// grounded evidence chunks scoped to `selected_source_ids`.
    pub async fn search_graph(
        &self,
        notebook_id: Uuid,
        selected_source_ids: Option<&[Uuid]>,
        query: &str,
        limit: usize,
    ) -> AppResult<GraphSearchResult> {
        let limit = limit.clamp(1, 20);
        let trimmed = query.trim();

        let entities = if trimmed.is_empty() {
            self.load_hub_entities(notebook_id, selected_source_ids, limit)
                .await?
        } else {
            self.find_matching_entities(notebook_id, selected_source_ids, trimmed, limit)
                .await?
        };

        if entities.is_empty() {
            return Ok(GraphSearchResult::default());
        }

        let entity_rids: Vec<RecordId> = entities
            .iter()
            .filter_map(|e| Uuid::parse_str(&e.id).ok().map(|u| rid("kg_entities", u)))
            .collect();

        let relations = self
            .fetch_relations_for_entities(notebook_id, selected_source_ids, &entity_rids, 24)
            .await?;

        let edge_chunk_rids: Vec<RecordId> = relations
            .iter()
            .filter_map(|r| {
                r.chunk_id
                    .as_deref()
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .map(|u| rid("source_chunks", u))
            })
            .collect();

        let evidence_docs = self
            .fetch_evidence_chunks(
                notebook_id,
                selected_source_ids,
                &entity_rids,
                &edge_chunk_rids,
                MAX_EVIDENCE_DOCS,
            )
            .await?;

        Ok(GraphSearchResult {
            entities,
            relations,
            evidence_docs,
        })
    }

    /// Explores the 1-hop or 2-hop neighborhood around a specific entity (by name, alias, or UUID)
    /// across all scoped sources in the notebook.
    pub async fn explore_entity(
        &self,
        notebook_id: Uuid,
        selected_source_ids: Option<&[Uuid]>,
        entity_ref: &str,
        depth: usize,
    ) -> AppResult<GraphExploreResult> {
        let clamped_depth = depth.clamp(1, 2);
        let Some(focal) = self
            .resolve_entity(notebook_id, selected_source_ids, entity_ref)
            .await?
        else {
            return Ok(GraphExploreResult {
                depth: clamped_depth,
                ..Default::default()
            });
        };

        let Ok(focal_uuid) = Uuid::parse_str(&focal.id) else {
            return Ok(GraphExploreResult {
                focal: Some(focal),
                depth: clamped_depth,
                ..Default::default()
            });
        };

        let mut visited: HashSet<String> = HashSet::new();
        visited.insert(focal.id.clone());
        let mut frontier: Vec<RecordId> = vec![rid("kg_entities", focal_uuid)];
        let mut all_relations: Vec<GraphRelationInfo> = Vec::new();
        let mut seen_rel_keys: HashSet<(String, String, String, String)> = HashSet::new();
        let mut neighbor_rids: Vec<RecordId> = Vec::new();

        for _hop in 0..clamped_depth {
            if frontier.is_empty() || neighbor_rids.len() >= MAX_EXPLORE_NEIGHBORS {
                break;
            }
            let hop_relations = self
                .fetch_relations_for_entities(notebook_id, selected_source_ids, &frontier, 40)
                .await?;

            let mut next_frontier = Vec::new();
            for rel in hop_relations {
                let key = (
                    rel.from_id.clone(),
                    rel.relation_type.clone(),
                    rel.to_id.clone(),
                    rel.source_id.clone(),
                );
                if seen_rel_keys.insert(key) {
                    for endpoint in [&rel.from_id, &rel.to_id] {
                        if visited.insert(endpoint.clone())
                            && neighbor_rids.len() < MAX_EXPLORE_NEIGHBORS
                            && let Ok(u) = Uuid::parse_str(endpoint)
                        {
                            let r = rid("kg_entities", u);
                            neighbor_rids.push(r.clone());
                            next_frontier.push(r);
                        }
                    }
                    all_relations.push(rel);
                }
            }
            frontier = next_frontier;
        }

        let neighbors = self.fetch_entities_by_rids(&neighbor_rids).await?;

        let mut evidence_entity_rids = vec![rid("kg_entities", focal_uuid)];
        evidence_entity_rids.extend(neighbor_rids.iter().take(6).cloned());

        let edge_chunk_rids: Vec<RecordId> = all_relations
            .iter()
            .filter_map(|r| {
                r.chunk_id
                    .as_deref()
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .map(|u| rid("source_chunks", u))
            })
            .collect();

        let evidence_docs = self
            .fetch_evidence_chunks(
                notebook_id,
                selected_source_ids,
                &evidence_entity_rids,
                &edge_chunk_rids,
                MAX_EXPLORE_EVIDENCE_DOCS,
            )
            .await?;

        Ok(GraphExploreResult {
            focal: Some(focal),
            neighbors,
            relations: all_relations,
            evidence_docs,
            depth: clamped_depth,
        })
    }

    /// Finds shortest multi-hop paths (up to `max_hops`, 1..=4) connecting two entities
    /// across the notebook's knowledge graph, along with grounded supporting passages.
    pub async fn find_entity_paths(
        &self,
        notebook_id: Uuid,
        selected_source_ids: Option<&[Uuid]>,
        from_ref: &str,
        to_ref: &str,
        max_hops: usize,
    ) -> AppResult<GraphPathsResult> {
        let clamped_hops = max_hops.clamp(1, 4);
        let from_entity = self
            .resolve_entity(notebook_id, selected_source_ids, from_ref)
            .await?;
        let to_entity = self
            .resolve_entity(notebook_id, selected_source_ids, to_ref)
            .await?;

        let (Some(start), Some(goal)) = (&from_entity, &to_entity) else {
            return Ok(GraphPathsResult {
                from_entity,
                to_entity,
                paths: Vec::new(),
                evidence_docs: Vec::new(),
            });
        };

        if start.id == goal.id {
            let entity_rids = Uuid::parse_str(&start.id)
                .ok()
                .map(|u| vec![rid("kg_entities", u)])
                .unwrap_or_default();
            let evidence_docs = self
                .fetch_evidence_chunks(
                    notebook_id,
                    selected_source_ids,
                    &entity_rids,
                    &[],
                    MAX_EVIDENCE_DOCS,
                )
                .await?;
            return Ok(GraphPathsResult {
                from_entity,
                to_entity,
                paths: Vec::new(),
                evidence_docs,
            });
        }

        let all_edges = self
            .load_notebook_relations(notebook_id, selected_source_ids)
            .await?;
        let paths = bfs_shortest_paths(&all_edges, &start.id, &goal.id, clamped_hops, MAX_PATH_RESULTS);

        let mut path_entity_ids: HashSet<String> = HashSet::new();
        let mut edge_chunk_rids: Vec<RecordId> = Vec::new();
        path_entity_ids.insert(start.id.clone());
        path_entity_ids.insert(goal.id.clone());

        for path in &paths {
            for hop in &path.hops {
                path_entity_ids.insert(hop.from_id.clone());
                path_entity_ids.insert(hop.to_id.clone());
                if let Some(cid) = hop
                    .chunk_id
                    .as_deref()
                    .and_then(|s| Uuid::parse_str(s).ok())
                {
                    edge_chunk_rids.push(rid("source_chunks", cid));
                }
            }
        }

        let path_entity_rids: Vec<RecordId> = path_entity_ids
            .iter()
            .filter_map(|s| Uuid::parse_str(s).ok().map(|u| rid("kg_entities", u)))
            .collect();

        let evidence_docs = self
            .fetch_evidence_chunks(
                notebook_id,
                selected_source_ids,
                &path_entity_rids,
                &edge_chunk_rids,
                MAX_EXPLORE_EVIDENCE_DOCS,
            )
            .await?;

        Ok(GraphPathsResult {
            from_entity,
            to_entity,
            paths,
            evidence_docs,
        })
    }

    // ======================== Internal Helpers ========================

    async fn clear_source_edges(&self, notebook_id: Uuid, source_id: Uuid) -> AppResult<()> {
        self.db
            .query(
                r#"
                BEGIN TRANSACTION;
                DELETE mentioned_in WHERE notebook = $notebook AND source = $source RETURN NONE;
                DELETE related_to WHERE notebook = $notebook AND source = $source RETURN NONE;
                COMMIT TRANSACTION;
                "#,
            )
            .bind(("notebook", rid("notebooks", notebook_id)))
            .bind(("source", rid("sources", source_id)))
            .await?
            .check()?;
        Ok(())
    }

    async fn extract_window(&self, window: &[SourceChunkRow]) -> AppResult<ExtractedGraphBatch> {
        let mut user_prompt = String::new();
        if let Some(first) = window.first() {
            let title = first.title.trim();
            if !title.is_empty() {
                user_prompt.push_str(&format!("Document title: {title}\n\n"));
            }
        }
        for chunk in window {
            user_prompt.push_str(&format!(
                "[CHUNK {}]\n{}\n\n",
                chunk.chunk_index,
                chunk.content.trim()
            ));
        }

        complete_structured(
            self.ai.as_ref(),
            Some(GRAPH_EXTRACTION_SYSTEM_PROMPT),
            &user_prompt,
            GRAPH_EXTRACTION_SCHEMA,
        )
        .await
    }

    async fn embed_entities(
        &self,
        entities: &[(RecordId, String, String, String)],
    ) -> AppResult<usize> {
        let model = self.embedding.model_name().to_string();
        let mut count = 0usize;

        for batch in entities.chunks(self.embedding_batch_size) {
            let inputs: Vec<String> = batch
                .iter()
                .map(|(_, name, etype, desc)| {
                    if desc.is_empty() {
                        format!("{name} ({etype})")
                    } else {
                        format!("{name} ({etype}): {desc}")
                    }
                })
                .collect();

            let vectors = self.embedding.embed_batch(&inputs).await?;

            let mut sql = String::from("BEGIN TRANSACTION;\n");
            for idx in 0..batch.len() {
                sql.push_str(&format!(
                    "UPDATE $id_{idx} SET embedding = $emb_{idx}, embedding_model = $model RETURN NONE;\n"
                ));
            }
            sql.push_str("COMMIT TRANSACTION;");

            let mut attempt = 0usize;
            let delays_ms = [50u64, 150, 300, 600];
            loop {
                let mut query = self.db.query(&sql).bind(("model", model.clone()));
                for (idx, ((id, _, _, _), vector)) in batch.iter().zip(vectors.iter()).enumerate() {
                    query = query
                        .bind((format!("id_{idx}"), id.clone()))
                        .bind((format!("emb_{idx}"), vector.clone()));
                }
                match query.await.and_then(|r| r.check()) {
                    Ok(_) => break,
                    Err(err) if attempt < delays_ms.len() && is_retryable_tx_error(&err) => {
                        crate::runtime::sleep(std::time::Duration::from_millis(delays_ms[attempt]))
                            .await;
                        attempt += 1;
                    }
                    Err(err) => return Err(err.into()),
                }
            }
            count += batch.len();
        }

        Ok(count)
    }

    async fn resolve_entity(
        &self,
        notebook_id: Uuid,
        selected_source_ids: Option<&[Uuid]>,
        entity_ref: &str,
    ) -> AppResult<Option<GraphEntityInfo>> {
        let trimmed = entity_ref.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }

        // 1. Direct UUID lookup
        if let Ok(uuid) = Uuid::parse_str(trimmed) {
            let mut res = self
                .db
                .query(
                    r#"
                    SELECT id, name, normalized_name, entity_type, description, aliases, mention_count
                    FROM ONLY $id
                    WHERE notebook = $notebook
                    "#,
                )
                .bind(("id", rid("kg_entities", uuid)))
                .bind(("notebook", rid("notebooks", notebook_id)))
                .await?
                .check()?;
            if let Some(entity) = res.take::<Option<DbKgEntity>>(0)? {
                let visible = self
                    .filter_entities_in_scope(notebook_id, selected_source_ids, vec![entity])
                    .await?;
                if let Some(found) = visible.into_iter().next() {
                    return Ok(Some(found.into()));
                }
                return Ok(None);
            }
        }

        // 2. Exact normalized_name lookup
        let norm = normalize_entity_key(trimmed);
        let mut res = self
            .db
            .query(
                r#"
                SELECT id, name, normalized_name, entity_type, description, aliases, mention_count
                FROM kg_entities
                WHERE notebook = $notebook AND normalized_name = $norm
                LIMIT 1
                "#,
            )
            .bind(("notebook", rid("notebooks", notebook_id)))
            .bind(("norm", norm.clone()))
            .await?
            .check()?;
        let exact: Vec<DbKgEntity> = res.take(0)?;
        if !exact.is_empty() {
            let visible = self
                .filter_entities_in_scope(notebook_id, selected_source_ids, exact)
                .await?;
            return Ok(visible.into_iter().next().map(GraphEntityInfo::from));
        }

        // 3. Lexical alias / name / token fallback (avoid unconstrained vector nearest-neighbor
        // drift when resolving an explicit entity name or alias).
        let lexical = self.fallback_entity_search(notebook_id, trimmed, 10).await?;
        let visible = self
            .filter_entities_in_scope(notebook_id, selected_source_ids, lexical)
            .await?;
        Ok(visible.into_iter().next().map(GraphEntityInfo::from))
    }

    async fn load_hub_entities(
        &self,
        notebook_id: Uuid,
        selected_source_ids: Option<&[Uuid]>,
        limit: usize,
    ) -> AppResult<Vec<GraphEntityInfo>> {
        let fetch_limit = if selected_source_ids.is_some_and(|s| !s.is_empty()) {
            (limit * 4).clamp(20, 120) as i64
        } else {
            limit as i64
        };

        let mut res = self
            .db
            .query(
                r#"
                SELECT id, name, normalized_name, entity_type, description, aliases, mention_count
                FROM kg_entities
                WHERE notebook = $notebook
                ORDER BY mention_count DESC, updated_at DESC
                LIMIT $limit
                "#,
            )
            .bind(("notebook", rid("notebooks", notebook_id)))
            .bind(("limit", fetch_limit))
            .await?
            .check()?;

        let rows: Vec<DbKgEntity> = res.take(0)?;
        let scoped = self
            .filter_entities_in_scope(notebook_id, selected_source_ids, rows)
            .await?;
        Ok(scoped.into_iter().take(limit).map(GraphEntityInfo::from).collect())
    }

    async fn find_matching_entities(
        &self,
        notebook_id: Uuid,
        selected_source_ids: Option<&[Uuid]>,
        query: &str,
        limit: usize,
    ) -> AppResult<Vec<GraphEntityInfo>> {
        let candidate_limit = (limit * 4).clamp(16, 80);

        // 1. Try hybrid vector + BM25 + RRF when embeddings are enabled
        if self.embedding.is_enabled() {
            match self.embedding.embed_one(query).await {
                Ok(qvec) => {
                    match self
                        .hybrid_entity_search(notebook_id, query, &qvec, candidate_limit)
                        .await
                    {
                        Ok(rows) if !rows.is_empty() => {
                            let scoped = self
                                .filter_entities_in_scope(notebook_id, selected_source_ids, rows)
                                .await?;
                            if !scoped.is_empty() {
                                return Ok(scoped
                                    .into_iter()
                                    .take(limit)
                                    .map(GraphEntityInfo::from)
                                    .collect());
                            }
                        }
                        Ok(_) => {}
                        Err(err) => {
                            tracing::debug!(
                                "SurrealDB hybrid KG entity search fell back to BM25: {}",
                                err
                            );
                        }
                    }
                }
                Err(err) => {
                    tracing::debug!("KG query embedding failed, falling back to BM25: {}", err);
                }
            }
        }

        // 2. BM25 fulltext search on entity name + description
        let ft_rows = match self
            .fulltext_entity_search(notebook_id, query, candidate_limit)
            .await
        {
            Ok(rows) => self
                .filter_entities_in_scope(notebook_id, selected_source_ids, rows)
                .await?,
            Err(err) => {
                tracing::debug!("FULLTEXT KG entity search fell back to substring scan: {}", err);
                Vec::new()
            }
        };

        if !ft_rows.is_empty() {
            return Ok(ft_rows
                .into_iter()
                .take(limit)
                .map(GraphEntityInfo::from)
                .collect());
        }

        // 3. Substring / alias / token scan fallback
        let fallback_rows = self
            .fallback_entity_search(notebook_id, query, candidate_limit)
            .await?;
        let scoped = self
            .filter_entities_in_scope(notebook_id, selected_source_ids, fallback_rows)
            .await?;
        Ok(scoped.into_iter().take(limit).map(GraphEntityInfo::from).collect())
    }

    async fn hybrid_entity_search(
        &self,
        notebook_id: Uuid,
        query: &str,
        query_vector: &[f32],
        limit: usize,
    ) -> Result<Vec<DbKgEntity>, surrealdb::Error> {
        let limit_i64 = limit as i64;
        let candidate_limit = ((limit * 3).clamp(20, 100)) as i64;
        let qdim = query_vector.len() as i64;
        let mut res = self
            .db
            .query(
                r#"
                LET $vs = (
                    SELECT id, vector::distance::cosine(embedding, $qvec) AS _dist
                    FROM kg_entities
                    WHERE notebook = $notebook
                      AND embedding IS NOT NONE
                      AND array::len(embedding) = $qdim
                    ORDER BY _dist ASC
                    LIMIT $candidate_limit
                );
                LET $ft_name = (
                    SELECT id, search::score(1) AS _score
                    FROM kg_entities
                    WHERE notebook = $notebook
                      AND name @1,OR@ $q
                    ORDER BY _score DESC
                    LIMIT $candidate_limit
                );
                LET $ft_desc = (
                    SELECT id, search::score(2) AS _score
                    FROM kg_entities
                    WHERE notebook = $notebook
                      AND description @2,OR@ $q
                    ORDER BY _score DESC
                    LIMIT $candidate_limit
                );
                LET $fused = search::rrf([$vs, $ft_name, $ft_desc], $limit, $rrf_k);
                SELECT
                    id.id AS id,
                    id.name AS name,
                    id.normalized_name AS normalized_name,
                    id.entity_type AS entity_type,
                    id.description AS description,
                    id.aliases AS aliases,
                    id.mention_count AS mention_count
                FROM $fused;
                "#,
            )
            .bind(("notebook", rid("notebooks", notebook_id)))
            .bind(("q", query.to_string()))
            .bind(("qvec", query_vector.to_vec()))
            .bind(("qdim", qdim))
            .bind(("candidate_limit", candidate_limit))
            .bind(("limit", limit_i64))
            .bind(("rrf_k", HYBRID_RRF_K))
            .await?
            .check()?;

        res.take(4)
    }

    async fn fulltext_entity_search(
        &self,
        notebook_id: Uuid,
        query: &str,
        limit: usize,
    ) -> Result<Vec<DbKgEntity>, surrealdb::Error> {
        let limit_i64 = limit as i64;
        let mut res = self
            .db
            .query(
                r#"
                SELECT id, name, normalized_name, entity_type, description, aliases, mention_count,
                       (search::score(1) * 2.0 + search::score(2)) AS _score
                FROM kg_entities
                WHERE notebook = $notebook
                  AND (name @1,OR@ $q OR description @2,OR@ $q)
                ORDER BY _score DESC, mention_count DESC
                LIMIT $limit
                "#,
            )
            .bind(("notebook", rid("notebooks", notebook_id)))
            .bind(("q", query.to_string()))
            .bind(("limit", limit_i64))
            .await?
            .check()?;

        res.take(0)
    }

    async fn fallback_entity_search(
        &self,
        notebook_id: Uuid,
        query: &str,
        limit: usize,
    ) -> AppResult<Vec<DbKgEntity>> {
        let lower_q = normalize_entity_key(query);
        let tokens = extract_query_tokens(&lower_q);
        if lower_q.is_empty() {
            return Ok(Vec::new());
        }

        let mut res = self
            .db
            .query(
                r#"
                SELECT id, name, normalized_name, entity_type, description, aliases, mention_count
                FROM kg_entities
                WHERE notebook = $notebook
                ORDER BY mention_count DESC
                LIMIT 250
                "#,
            )
            .bind(("notebook", rid("notebooks", notebook_id)))
            .await?
            .check()?;
        let candidates: Vec<DbKgEntity> = res.take(0)?;

        let mut scored: Vec<(DbKgEntity, usize)> = candidates
            .into_iter()
            .filter_map(|e| {
                let mut score = 0usize;
                if e.normalized_name == lower_q {
                    score += 100;
                } else if e.normalized_name.contains(&lower_q) || lower_q.contains(&e.normalized_name)
                {
                    score += 40;
                }
                for alias in &e.aliases {
                    let norm_alias = normalize_entity_key(alias);
                    if norm_alias == lower_q {
                        score += 90;
                    } else if norm_alias.contains(&lower_q) || lower_q.contains(&norm_alias) {
                        score += 30;
                    }
                }
                let lower_desc = e.description.to_lowercase();
                if lower_desc.contains(&lower_q) {
                    score += 15;
                }
                for tok in &tokens {
                    if e.normalized_name.contains(tok.as_str()) {
                        score += 10;
                    }
                    if lower_desc.contains(tok.as_str()) {
                        score += 4;
                    }
                }
                (score > 0).then_some((e, score))
            })
            .collect();

        scored.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.0.mention_count.cmp(&a.0.mention_count))
        });

        Ok(scored.into_iter().take(limit).map(|(e, _)| e).collect())
    }

    async fn filter_entities_in_scope(
        &self,
        notebook_id: Uuid,
        selected_source_ids: Option<&[Uuid]>,
        entities: Vec<DbKgEntity>,
    ) -> AppResult<Vec<DbKgEntity>> {
        let Some(selected) = selected_source_ids.filter(|s| !s.is_empty()) else {
            return Ok(entities);
        };
        if entities.is_empty() {
            return Ok(entities);
        }

        let entity_rids: Vec<RecordId> = entities.iter().map(|e| e.id.clone()).collect();
        let source_rids: Vec<RecordId> = selected.iter().map(|id| rid("sources", *id)).collect();

        let mut res = self
            .db
            .query(
                r#"
                SELECT VALUE in FROM mentioned_in
                WHERE notebook = $notebook
                  AND in IN $entities
                  AND source IN $sources
                "#,
            )
            .bind(("notebook", rid("notebooks", notebook_id)))
            .bind(("entities", entity_rids))
            .bind(("sources", source_rids))
            .await?
            .check()?;
        let allowed_ids: HashSet<String> = res
            .take::<Vec<RecordId>>(0)?
            .iter()
            .map(crate::db::record_id_to_string)
            .collect();

        Ok(entities
            .into_iter()
            .filter(|e| allowed_ids.contains(&crate::db::record_id_to_string(&e.id)))
            .collect())
    }

    async fn fetch_entities_by_rids(
        &self,
        rids: &[RecordId],
    ) -> AppResult<Vec<GraphEntityInfo>> {
        if rids.is_empty() {
            return Ok(Vec::new());
        }
        let mut res = self
            .db
            .query(
                r#"
                SELECT id, name, normalized_name, entity_type, description, aliases, mention_count
                FROM kg_entities
                WHERE id IN $ids
                ORDER BY mention_count DESC
                "#,
            )
            .bind(("ids", rids.to_vec()))
            .await?
            .check()?;
        let rows: Vec<DbKgEntity> = res.take(0)?;
        Ok(rows.into_iter().map(GraphEntityInfo::from).collect())
    }

    async fn fetch_relations_for_entities(
        &self,
        notebook_id: Uuid,
        selected_source_ids: Option<&[Uuid]>,
        entity_rids: &[RecordId],
        limit: i64,
    ) -> AppResult<Vec<GraphRelationInfo>> {
        if entity_rids.is_empty() {
            return Ok(Vec::new());
        }

        let mut res = if let Some(selected) = selected_source_ids.filter(|s| !s.is_empty()) {
            let source_rids: Vec<RecordId> =
                selected.iter().map(|id| rid("sources", *id)).collect();
            self.db
                .query(
                    r#"
                    SELECT
                        in AS from_id,
                        in.name AS from_name,
                        relation_type,
                        out AS to_id,
                        out.name AS to_name,
                        description,
                        source,
                        chunk
                    FROM related_to
                    WHERE notebook = $notebook
                      AND source IN $sources
                      AND (in IN $entities OR out IN $entities)
                    ORDER BY weight DESC, created_at DESC
                    LIMIT $limit
                    "#,
                )
                .bind(("notebook", rid("notebooks", notebook_id)))
                .bind(("sources", source_rids))
                .bind(("entities", entity_rids.to_vec()))
                .bind(("limit", limit))
                .await?
                .check()?
        } else {
            self.db
                .query(
                    r#"
                    SELECT
                        in AS from_id,
                        in.name AS from_name,
                        relation_type,
                        out AS to_id,
                        out.name AS to_name,
                        description,
                        source,
                        chunk
                    FROM related_to
                    WHERE notebook = $notebook
                      AND (in IN $entities OR out IN $entities)
                    ORDER BY weight DESC, created_at DESC
                    LIMIT $limit
                    "#,
                )
                .bind(("notebook", rid("notebooks", notebook_id)))
                .bind(("entities", entity_rids.to_vec()))
                .bind(("limit", limit))
                .await?
                .check()?
        };

        let rows: Vec<DbKgRelationEdge> = res.take(0)?;
        Ok(rows.into_iter().map(DbKgRelationEdge::into_info).collect())
    }

    async fn load_notebook_relations(
        &self,
        notebook_id: Uuid,
        selected_source_ids: Option<&[Uuid]>,
    ) -> AppResult<Vec<GraphRelationInfo>> {
        let mut res = if let Some(selected) = selected_source_ids.filter(|s| !s.is_empty()) {
            let source_rids: Vec<RecordId> =
                selected.iter().map(|id| rid("sources", *id)).collect();
            self.db
                .query(
                    r#"
                    SELECT
                        in AS from_id,
                        in.name AS from_name,
                        relation_type,
                        out AS to_id,
                        out.name AS to_name,
                        description,
                        source,
                        chunk
                    FROM related_to
                    WHERE notebook = $notebook
                      AND source IN $sources
                    ORDER BY weight DESC
                    LIMIT $limit
                    "#,
                )
                .bind(("notebook", rid("notebooks", notebook_id)))
                .bind(("sources", source_rids))
                .bind(("limit", MAX_NOTEBOOK_EDGES_FOR_PATHFINDING))
                .await?
                .check()?
        } else {
            self.db
                .query(
                    r#"
                    SELECT
                        in AS from_id,
                        in.name AS from_name,
                        relation_type,
                        out AS to_id,
                        out.name AS to_name,
                        description,
                        source,
                        chunk
                    FROM related_to
                    WHERE notebook = $notebook
                    ORDER BY weight DESC
                    LIMIT $limit
                    "#,
                )
                .bind(("notebook", rid("notebooks", notebook_id)))
                .bind(("limit", MAX_NOTEBOOK_EDGES_FOR_PATHFINDING))
                .await?
                .check()?
        };

        let rows: Vec<DbKgRelationEdge> = res.take(0)?;
        Ok(rows.into_iter().map(DbKgRelationEdge::into_info).collect())
    }

    async fn fetch_evidence_chunks(
        &self,
        notebook_id: Uuid,
        selected_source_ids: Option<&[Uuid]>,
        entity_rids: &[RecordId],
        priority_chunk_rids: &[RecordId],
        limit: usize,
    ) -> AppResult<Vec<RetrievedDocument>> {
        let mut ordered_chunk_rids: Vec<RecordId> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        for cid in priority_chunk_rids {
            if seen.insert(crate::db::record_id_to_string(cid)) {
                ordered_chunk_rids.push(cid.clone());
                if ordered_chunk_rids.len() >= limit {
                    break;
                }
            }
        }

        if ordered_chunk_rids.len() < limit && !entity_rids.is_empty() {
            let mention_limit = (limit * 3) as i64;
            let mut res = if let Some(selected) = selected_source_ids.filter(|s| !s.is_empty()) {
                let source_rids: Vec<RecordId> =
                    selected.iter().map(|id| rid("sources", *id)).collect();
                self.db
                    .query(
                        r#"
                        SELECT VALUE out FROM mentioned_in
                        WHERE notebook = $notebook
                          AND in IN $entities
                          AND source IN $sources
                        LIMIT $limit
                        "#,
                    )
                    .bind(("notebook", rid("notebooks", notebook_id)))
                    .bind(("entities", entity_rids.to_vec()))
                    .bind(("sources", source_rids))
                    .bind(("limit", mention_limit))
                    .await?
                    .check()?
            } else {
                self.db
                    .query(
                        r#"
                        SELECT VALUE out FROM mentioned_in
                        WHERE notebook = $notebook
                          AND in IN $entities
                        LIMIT $limit
                        "#,
                    )
                    .bind(("notebook", rid("notebooks", notebook_id)))
                    .bind(("entities", entity_rids.to_vec()))
                    .bind(("limit", mention_limit))
                    .await?
                    .check()?
            };

            let mention_chunks: Vec<RecordId> = res.take(0)?;
            for cid in mention_chunks {
                if seen.insert(crate::db::record_id_to_string(&cid)) {
                    ordered_chunk_rids.push(cid);
                    if ordered_chunk_rids.len() >= limit {
                        break;
                    }
                }
            }
        }

        if ordered_chunk_rids.is_empty() {
            return Ok(Vec::new());
        }

        let mut res = if let Some(selected) = selected_source_ids.filter(|s| !s.is_empty()) {
            let source_rids: Vec<RecordId> =
                selected.iter().map(|id| rid("sources", *id)).collect();
            self.db
                .query(
                    r#"
                    SELECT id, source, notebook, chunk_index, title, link, content
                    FROM source_chunks
                    WHERE id IN $ids
                      AND notebook = $notebook
                      AND source IN $sources
                    "#,
                )
                .bind(("ids", ordered_chunk_rids.clone()))
                .bind(("notebook", rid("notebooks", notebook_id)))
                .bind(("sources", source_rids))
                .await?
                .check()?
        } else {
            self.db
                .query(
                    r#"
                    SELECT id, source, notebook, chunk_index, title, link, content
                    FROM source_chunks
                    WHERE id IN $ids
                      AND notebook = $notebook
                    "#,
                )
                .bind(("ids", ordered_chunk_rids.clone()))
                .bind(("notebook", rid("notebooks", notebook_id)))
                .await?
                .check()?
        };

        let by_id: HashMap<String, SourceChunkRow> = res
            .take::<Vec<DbSourceChunk>>(0)?
            .into_iter()
            .filter_map(|r| {
                let key = crate::db::record_id_to_string(&r.id);
                SourceChunkRow::try_from(r).ok().map(|row| (key, row))
            })
            .collect();

        let docs = ordered_chunk_rids
            .into_iter()
            .filter_map(|cid| {
                let key = crate::db::record_id_to_string(&cid);
                by_id.get(&key).cloned().map(RetrievedDocument::from)
            })
            .take(limit)
            .collect();
        Ok(docs)
    }
}

// ======================== Pure Graph / Normalization Helpers ========================

fn select_uniform_chunks(chunks: &[SourceChunkRow], max_chunks: usize) -> Vec<SourceChunkRow> {
    if max_chunks == 0 || chunks.len() <= max_chunks {
        return chunks.to_vec();
    }
    if max_chunks == 1 {
        return vec![chunks[0].clone()];
    }
    let mut selected = Vec::with_capacity(max_chunks);
    for i in 0..max_chunks {
        let idx = ((i as f64) * ((chunks.len() - 1) as f64) / ((max_chunks - 1) as f64)).round()
            as usize;
        selected.push(chunks[idx.min(chunks.len() - 1)].clone());
    }
    selected
}

fn group_chunks_into_windows(chunks: &[SourceChunkRow]) -> Vec<Vec<SourceChunkRow>> {
    let mut windows = Vec::new();
    let mut current: Vec<SourceChunkRow> = Vec::new();
    let mut current_chars = 0usize;

    for chunk in chunks {
        let len = chunk.content.chars().count();
        if !current.is_empty()
            && (current.len() >= CHUNKS_PER_EXTRACTION_WINDOW
                || current_chars + len > MAX_WINDOW_CHARS)
        {
            windows.push(std::mem::take(&mut current));
            current_chars = 0;
        }
        current.push(chunk.clone());
        current_chars += len;
    }

    if !current.is_empty() {
        windows.push(current);
    }
    windows
}

fn merge_extracted_batches(
    batches: Vec<(Vec<i32>, ExtractedGraphBatch)>,
) -> (Vec<MergedEntity>, Vec<MergedRelation>) {
    let mut entities: HashMap<String, MergedEntity> = HashMap::new();
    let mut alias_to_norm: HashMap<String, String> = HashMap::new();
    let mut raw_relations: Vec<(Vec<i32>, ExtractedRelation)> = Vec::new();

    for (window_indices, batch) in batches {
        let window_set: HashSet<i32> = window_indices.iter().copied().collect();

        for ent in batch.entities {
            let clean_name = sanitize_text(&ent.name, MAX_ENTITY_NAME_CHARS);
            let norm = normalize_entity_key(&clean_name);
            if norm.chars().count() < 2 {
                continue;
            }
            let etype = normalize_entity_type(&ent.r#type);
            let desc = sanitize_text(&ent.description, MAX_ENTITY_DESC_CHARS);
            let valid_indices: Vec<i32> = ent
                .chunk_indices
                .into_iter()
                .filter(|idx| window_set.contains(idx))
                .collect();
            let resolved_indices = if valid_indices.is_empty() {
                window_indices.clone()
            } else {
                valid_indices
            };

            let clean_aliases: Vec<String> = ent
                .aliases
                .into_iter()
                .map(|a| sanitize_text(&a, MAX_ENTITY_NAME_CHARS))
                .filter(|a| {
                    let anorm = normalize_entity_key(a);
                    anorm.chars().count() >= 2 && anorm != norm
                })
                .collect();

            let entry = entities.entry(norm.clone()).or_insert_with(|| MergedEntity {
                name: clean_name.clone(),
                normalized_name: norm.clone(),
                entity_type: etype.clone(),
                description: desc.clone(),
                aliases: Vec::new(),
                chunk_indices: Vec::new(),
            });

            if entry.entity_type == "CONCEPT" && etype != "CONCEPT" {
                entry.entity_type = etype;
            }
            entry.description = merge_descriptions(&entry.description, &desc);
            entry.aliases = merge_aliases(&entry.aliases, &clean_aliases, &entry.name);
            for idx in resolved_indices {
                if !entry.chunk_indices.contains(&idx) {
                    entry.chunk_indices.push(idx);
                }
            }

            alias_to_norm.insert(norm.clone(), norm.clone());
            for alias in &entry.aliases {
                alias_to_norm
                    .entry(normalize_entity_key(alias))
                    .or_insert_with(|| norm.clone());
            }
        }

        for rel in batch.relations {
            raw_relations.push((window_indices.clone(), rel));
        }
    }

    let mut relation_map: HashMap<(String, String, String), MergedRelation> = HashMap::new();
    for (window_indices, rel) in raw_relations {
        let from_key = normalize_entity_key(&rel.source);
        let to_key = normalize_entity_key(&rel.target);
        let (Some(from_norm), Some(to_norm)) = (
            alias_to_norm.get(&from_key).cloned(),
            alias_to_norm.get(&to_key).cloned(),
        ) else {
            continue;
        };
        if from_norm == to_norm {
            continue;
        }
        let rel_type = normalize_relation_type(&rel.relation);
        let desc = sanitize_text(&rel.description, MAX_RELATION_DESC_CHARS);
        let chunk_index = rel
            .chunk_index
            .filter(|idx| window_indices.contains(idx))
            .or_else(|| window_indices.first().copied());

        let key = (from_norm.clone(), to_norm.clone(), rel_type.clone());
        relation_map
            .entry(key)
            .and_modify(|existing| {
                existing.weight += 1.0;
                if existing.description.len() < desc.len() {
                    existing.description = desc.clone();
                }
            })
            .or_insert(MergedRelation {
                from_norm,
                to_norm,
                relation_type: rel_type,
                description: desc,
                chunk_index,
                weight: 1.0,
            });
    }

    let mut entity_list: Vec<MergedEntity> = entities.into_values().collect();
    entity_list.sort_by(|a, b| a.normalized_name.cmp(&b.normalized_name));

    let mut relation_list: Vec<MergedRelation> = relation_map.into_values().collect();
    relation_list.sort_by(|a, b| {
        b.weight
            .partial_cmp(&a.weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.from_norm.cmp(&b.from_norm))
    });

    (entity_list, relation_list)
}

/// Finds up to `max_paths` shortest simple paths between `start_id` and `goal_id`
/// using BFS over an undirected view of the directed `related_to` edges (preserving
/// each edge's true `from_name -> relation_type -> to_name` direction in the result).
fn bfs_shortest_paths(
    edges: &[GraphRelationInfo],
    start_id: &str,
    goal_id: &str,
    max_hops: usize,
    max_paths: usize,
) -> Vec<GraphPath> {
    if start_id == goal_id || max_hops == 0 || max_paths == 0 {
        return Vec::new();
    }

    let mut adj: HashMap<&str, Vec<(&str, &GraphRelationInfo)>> = HashMap::new();
    for edge in edges {
        adj.entry(edge.from_id.as_str())
            .or_default()
            .push((edge.to_id.as_str(), edge));
        adj.entry(edge.to_id.as_str())
            .or_default()
            .push((edge.from_id.as_str(), edge));
    }

    let mut results: Vec<GraphPath> = Vec::new();
    let mut best_len: Option<usize> = None;
    let mut queue: VecDeque<(&str, Vec<String>, Vec<GraphRelationInfo>)> = VecDeque::new();
    queue.push_back((start_id, vec![start_id.to_string()], Vec::new()));

    while let Some((current, visited, path)) = queue.pop_front() {
        if let Some(best) = best_len
            && path.len() >= best
        {
            continue;
        }
        if path.len() >= max_hops {
            continue;
        }

        let Some(neighbors) = adj.get(current) else {
            continue;
        };

        for &(next_node, edge) in neighbors {
            if visited.iter().any(|v| v == next_node) {
                continue;
            }
            let mut next_path = path.clone();
            next_path.push(edge.clone());

            if next_node == goal_id {
                best_len = Some(next_path.len());
                results.push(GraphPath { hops: next_path });
                if results.len() >= max_paths {
                    return results;
                }
            } else if next_path.len() < max_hops {
                let mut next_visited = visited.clone();
                next_visited.push(next_node.to_string());
                queue.push_back((next_node, next_visited, next_path));
            }
        }
    }

    results
}

pub fn normalize_entity_key(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn sanitize_text(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > max_chars {
        collapsed.chars().take(max_chars).collect()
    } else {
        collapsed
    }
}

fn normalize_entity_type(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .to_ascii_uppercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let collapsed = cleaned
        .split('_')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    match collapsed.as_str() {
        "CONCEPT" | "PERSON" | "ORGANIZATION" | "METHOD" | "THEORY" | "TECHNOLOGY" | "EVENT"
        | "LOCATION" | "ARTIFACT" | "TERM" => collapsed,
        "" => "CONCEPT".to_string(),
        other => other.chars().take(32).collect(),
    }
}

fn normalize_relation_type(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .to_ascii_uppercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let collapsed = cleaned
        .split('_')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    if collapsed.is_empty() {
        "RELATES_TO".to_string()
    } else {
        collapsed.chars().take(48).collect()
    }
}

fn merge_descriptions(existing: &str, incoming: &str) -> String {
    let a = existing.trim();
    let b = incoming.trim();
    if a.is_empty() {
        return sanitize_text(b, MAX_ENTITY_DESC_CHARS);
    }
    if b.is_empty() || a.eq_ignore_ascii_case(b) || a.to_lowercase().contains(&b.to_lowercase()) {
        return sanitize_text(a, MAX_ENTITY_DESC_CHARS);
    }
    if b.to_lowercase().contains(&a.to_lowercase()) {
        return sanitize_text(b, MAX_ENTITY_DESC_CHARS);
    }
    if a.chars().count() + b.chars().count() < MAX_ENTITY_DESC_CHARS {
        format!("{a} {b}")
    } else if b.chars().count() > a.chars().count() {
        sanitize_text(b, MAX_ENTITY_DESC_CHARS)
    } else {
        sanitize_text(a, MAX_ENTITY_DESC_CHARS)
    }
}

fn merge_aliases(existing: &[String], incoming: &[String], canonical_name: &str) -> Vec<String> {
    let canonical_norm = normalize_entity_key(canonical_name);
    let mut seen: HashSet<String> = HashSet::new();
    seen.insert(canonical_norm);
    let mut out = Vec::new();
    for raw in existing.iter().chain(incoming.iter()) {
        let clean = sanitize_text(raw, MAX_ENTITY_NAME_CHARS);
        let norm = normalize_entity_key(&clean);
        if norm.chars().count() >= 2 && seen.insert(norm) {
            out.push(clean);
            if out.len() >= MAX_ALIASES_PER_ENTITY {
                break;
            }
        }
    }
    out
}

fn is_retryable_tx_error(err: &surrealdb::Error) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("failed transaction")
        || msg.contains("cancelled transaction")
        || msg.contains("conflict")
        || msg.contains("can be retried")
}

fn extract_query_tokens(lower_query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut tokens = Vec::new();
    for raw in lower_query.split(|c: char| !c.is_alphanumeric()) {
        if raw.chars().count() >= 3 && seen.insert(raw.to_string()) {
            tokens.push(raw.to_string());
            if tokens.len() >= 8 {
                break;
            }
        }
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_entities_aliases_and_deduplicates_relations() {
        let batch = ExtractedGraphBatch {
            entities: vec![
                ExtractedEntity {
                    name: "  Quantum   Entanglement ".to_string(),
                    r#type: "theory".to_string(),
                    description: "Nonlocal correlation between quantum states.".to_string(),
                    aliases: vec!["QE".to_string()],
                    chunk_indices: vec![0],
                },
                ExtractedEntity {
                    name: "Bell Inequality".to_string(),
                    r#type: "concept".to_string(),
                    description: "Statistical bound violated by entangled photons.".to_string(),
                    aliases: vec![],
                    chunk_indices: vec![1],
                },
            ],
            relations: vec![
                ExtractedRelation {
                    source: "QE".to_string(),
                    target: "Bell Inequality".to_string(),
                    relation: "violates".to_string(),
                    description: "Entangled photons violate Bell inequalities.".to_string(),
                    chunk_index: Some(1),
                },
                // Self-loop should be dropped
                ExtractedRelation {
                    source: "Quantum Entanglement".to_string(),
                    target: "QE".to_string(),
                    relation: "same_as".to_string(),
                    description: "Self reference".to_string(),
                    chunk_index: Some(0),
                },
            ],
        };

        let (entities, relations) = merge_extracted_batches(vec![(vec![0, 1], batch)]);
        assert_eq!(entities.len(), 2);
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].from_norm, "quantum entanglement");
        assert_eq!(relations[0].to_norm, "bell inequality");
        assert_eq!(relations[0].relation_type, "VIOLATES");
    }

    #[test]
    fn finds_shortest_multi_hop_paths_across_sources() {
        let edges = vec![
            GraphRelationInfo {
                from_id: "a".to_string(),
                from_name: "Enzyme A".to_string(),
                relation_type: "ACTIVATES".to_string(),
                to_id: "b".to_string(),
                to_name: "Pathway B".to_string(),
                description: "A activates B".to_string(),
                source_id: "src1".to_string(),
                chunk_id: Some("c1".to_string()),
            },
            GraphRelationInfo {
                from_id: "b".to_string(),
                from_name: "Pathway B".to_string(),
                relation_type: "REGULATES".to_string(),
                to_id: "c".to_string(),
                to_name: "Outcome C".to_string(),
                description: "B regulates C".to_string(),
                source_id: "src2".to_string(),
                chunk_id: Some("c2".to_string()),
            },
        ];

        let paths = bfs_shortest_paths(&edges, "a", "c", 3, 3);
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].hops.len(), 2);
        assert_eq!(paths[0].hops[0].relation_type, "ACTIVATES");
        assert_eq!(paths[0].hops[1].relation_type, "REGULATES");
    }
}
