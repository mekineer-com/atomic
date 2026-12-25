//! Chat agent loop with tool calling and streaming
//!
//! Provides the agentic chat loop that searches the knowledge base,
//! retrieves atoms, and generates responses with citations.
//! Uses a callback-based event system (same pattern as EmbeddingEvent).

use crate::atom_edit::{AtomEditOperation, apply_atom_edits};
use crate::chunking::count_tokens;
use crate::embedding::EmbeddingEvent;
use crate::models::{
    Atom, AtomKind, AtomWithTags, ChatCitation, ChatMessageWithContext, ChatToolCall,
    SemanticSearchResult, Tag,
};
use crate::providers::traits::LlmConfig;
use crate::providers::types::{
    GenerationParams, Message, MessageRole, StreamDelta, ToolCall, ToolDefinition,
};
use crate::providers::{ProviderConfig, ProviderType, create_streaming_llm_provider};
use crate::search::{SearchMode, SearchOptions};
use crate::storage::StorageBackend;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use uuid::Uuid;

type ChatEventCallback = Arc<dyn Fn(ChatEvent) + Send + Sync + 'static>;
pub const CHAT_RESPONSE_MAX_TOKENS: u32 = 4000;

#[derive(Clone, Debug)]
pub struct MemuToolConfig {
    pub base_url: String,
    pub user_id: String,
    pub soul_id: String,
}

#[derive(Serialize)]
struct AtomicPromptLogRequest<'a> {
    conversation_id: &'a str,
    model: &'a str,
    messages: &'a [Message],
}

// ==================== Chat Events ====================

/// Events emitted during the chat agent loop.
/// Consumers (Tauri, HTTP server) bridge these to their own event systems.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type")]
pub enum ChatEvent {
    /// Streaming content delta (accumulated)
    StreamDelta {
        conversation_id: String,
        content: String,
    },
    /// Tool execution started
    ToolStart {
        conversation_id: String,
        tool_call_id: String,
        tool_name: String,
        tool_input: serde_json::Value,
    },
    /// Tool execution completed
    ToolComplete {
        conversation_id: String,
        tool_call_id: String,
        results_count: i32,
        is_error: bool,
    },
    /// Full message completed
    Complete {
        conversation_id: String,
        message: ChatMessageWithContext,
    },
    /// Canvas action requested by the agent (executed on frontend)
    CanvasAction {
        conversation_id: String,
        action: String,
        params: serde_json::Value,
    },
    /// Atom created by a chat tool
    AtomCreated {
        conversation_id: String,
        atom: AtomWithTags,
    },
    /// Atom updated by a chat tool
    AtomUpdated {
        conversation_id: String,
        atom: AtomWithTags,
    },
    MemuCommitted {
        change: MemuCommittedChange,
        user_id: String,
        soul_id: String,
    },
    /// Embedding/tagging pipeline event for an atom mutated by a chat tool
    AtomPipelineEvent {
        conversation_id: String,
        event: EmbeddingEvent,
    },
    /// Error during chat
    Error {
        conversation_id: String,
        error: String,
    },
}

// ==================== Tool Definitions ====================

const MEMORY_LINK_RELATIONS: [&str; 7] = [
    "evolved_into", "causes", "shapes", "parallels", "evokes", "conflicts_with", "part_of",
];
const DOSSIER_REMINDER: &str =
    "Check the listed dossiers and correct any outdated prose or timeline entries now.";

fn get_tools(memu_backed: bool) -> Vec<ToolDefinition> {
    let mut tools = vec![
        ToolDefinition::new(
            "search_atoms",
            "Search for relevant atoms using hybrid keyword and semantic search. Use this to find information related to a specific topic or question. Set since_days when the user is asking about recent notes (e.g., 7 for last week, 30 for last month).",
            json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "The search query to find relevant atoms"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of results to return (default: 5)",
                        "default": 5
                    },
                    "since_days": {
                        "type": "integer",
                        "description": "Optional recency filter: only return atoms created within the last N days. Use when the user's question is time-sensitive (e.g., 7 for last week, 30 for last month).",
                        "minimum": 1
                    }
                },
                "required": ["query"]
            }),
        ),
        ToolDefinition::new(
            "get_atom",
            "Get the content of a specific atom by its ID. Returns up to `limit` lines starting at `offset` (defaults: offset=0, limit=500). If the atom has more content, the response includes a line-count header indicating how to continue reading via a follow-up call with a higher offset.",
            json!({
                "type": "object",
                "properties": {
                    "atom_id": {
                        "type": "string",
                        "description": "The ID of the atom to retrieve."
                    },
                    "offset": {
                        "type": "integer",
                        "description": "Line number to start reading from (0-indexed). Use the value from a prior response's header to continue reading a truncated atom.",
                        "minimum": 0,
                        "default": 0
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of lines to return. Defaults to 500; prefer the default unless you know you need more.",
                        "minimum": 1,
                        "maximum": 2000,
                        "default": 500
                    }
                },
                "required": ["atom_id"]
            }),
        ),
        ToolDefinition::new(
            "create_atom",
            "Create a new atom with markdown content. Only use this when the user explicitly asks you to create, save, draft, or add a new atom/note. Do not call this for ordinary answers. After creating an atom, mention it in your final response using [[atom_id]] so the UI can link to it.",
            json!({
                "type": "object",
                "properties": {
                    "content": {
                        "type": "string",
                        "description": "Full markdown content for the new atom"
                    },
                    "source_url": {
                        "type": "string",
                        "description": "Optional source URL for the atom"
                    },
                    "published_at": {
                        "type": "string",
                        "description": "Optional ISO 8601 publication date"
                    },
                    "tag_ids": {
                        "type": "array",
                        "description": "Optional existing tag IDs to assign",
                        "items": { "type": "string" },
                        "default": []
                    }
                },
                "required": ["content"]
            }),
        ),
        ToolDefinition::new(
            "edit_atom",
            "Apply edits to an existing atom. Only use this when the user explicitly asks you to modify an atom. Supports replace, insert_after, append, and replace_all operations. Prefer targeted edits. Use replace_all only when the user explicitly asks for a full rewrite or provides complete replacement content. replace and insert_after require exact text that appears exactly once in the current atom; call get_atom first if you need context.",
            json!({
                "type": "object",
                "properties": {
                    "atom_id": {
                        "type": "string",
                        "description": "The ID of the atom to edit"
                    },
                    "edits": {
                        "type": "array",
                        "description": "One or more edits applied in order to the atom content. The whole operation fails without saving if any edit is invalid.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "operation": {
                                    "type": "string",
                                    "enum": ["replace", "insert_after", "append", "replace_all"],
                                    "description": "replace swaps exact old_text for new_text; insert_after inserts text after exact anchor_text; append adds text to the end of the atom; replace_all replaces the full atom content."
                                },
                                "old_text": {
                                    "type": "string",
                                    "description": "Exact text to replace. Required for replace and must occur exactly once."
                                },
                                "new_text": {
                                    "type": "string",
                                    "description": "Replacement text for replace."
                                },
                                "anchor_text": {
                                    "type": "string",
                                    "description": "Exact text to insert after. Required for insert_after and must occur exactly once."
                                },
                                "text": {
                                    "type": "string",
                                    "description": "Text to insert for insert_after or append. Include leading newlines/spaces exactly as desired."
                                },
                                "content": {
                                    "type": "string",
                                    "description": "Full replacement markdown content. Required for replace_all."
                                }
                            },
                            "required": ["operation"]
                        },
                        "minItems": 1
                    }
                },
                "required": ["atom_id", "edits"]
            }),
        ),
    ];
    if memu_backed {
        tools.push(ToolDefinition::new(
            "search_entities",
            "Find entities by name or alias. Read a namesake with get_atom to see its linked memories. Respect ignored matches; don't recreate them.",
            json!({"type":"object", "properties":{
                "query":{"type":"string","description":"Name or alias to look for."},
                "offset":{"type":"integer","minimum":0,"description":"Next offset from a previous page."}
            }, "required":["query"]}),
        ));
        tools.push(ToolDefinition::new(
            "create_entity",
            "Create an entity only when search_entities finds no matching identity. Use its returned entity ID to link a memory.",
            json!({"type":"object","properties":{
                "name":{"type":"string"}, "entity_type":{"type":"string","description":"For example: person, place, or vessel."},
                "aliases":{"type":"array","items":{"type":"string"}}
            },"required":["name","entity_type"]}),
        ));
        tools.push(ToolDefinition::new(
            "set_entity_mention",
            "Attach or detach an entity mentioned by a memory. This does not change the speaker or the wording.",
            json!({"type":"object","properties":{
                "atom_id":{"type":"string","description":"The memory's [M#]."},
                "entity_id":{"type":"string","description":"Exact entity: ID from read, search, or creation."},
                "action":{"type":"string","enum":["attach","detach"]}
            },"required":["atom_id","entity_id","action"]}),
        ));
        tools.push(ToolDefinition::new(
            "set_memory_link",
            r#"Read both memories with `get_atom` before adding or removing a link. Both memories stay visible.

| Link | Meaning | From → To |
|---|---|---|
| `evolved_into` | Changed over time | Earlier → Later |
| `causes` | Direct cause | Cause → Effect |
| `shapes` | Lasting influence | Influence → Outcome |
| `parallels` | Shared pattern | Either order |
| `evokes` | Emotional association | Trigger → What's remembered |
| `conflicts_with` | Unresolved contradiction | Either order |
| `part_of` | Belongs to an episode | Memory → Episode |"#,
            json!({"type":"object","additionalProperties":false,"properties":{
                "action":{"type":"string","enum":["add","remove"]},
                "relation":{"type":"string","enum":MEMORY_LINK_RELATIONS,"description":"The link from the table."},
                "from":{"type":"string","description":"The first [M#] in the order shown above."},
                "to":{"type":"string","description":"The second [M#] in the order shown above."}
            },"required":["action","relation","from","to"]}),
        ));
        tools.push(ToolDefinition::new(
            "merge_entities",
            "Read both entities' linked memories and relationship details; a shared name doesn't prove identity. Preview first. Prefer the name you usually use. The keeper retains its ID, name and type, and the duplicate is permanently removed. If unsure, ask.",
            json!({"type":"object","properties":{
                "keep_id":{"type":"string","description":"Exact entity: ID of the keeper."},
                "duplicate_id":{"type":"string","description":"Exact entity: ID of the duplicate to absorb."},
                "action":{"type":"string","enum":["preview","apply"],"default":"preview",
                    "description":"Omit for a read-only preview. Use apply to commit the merge."}
            },"required":["keep_id","duplicate_id"]}),
        ));
        for tool in tools.iter_mut().filter(|t| matches!(t.name.as_str(), "get_atom" | "edit_atom")) {
            tool.parameters["properties"]["atom_id"]["description"] =
                json!("For a memory, use its [M#], e.g. [M42]. Otherwise use the atom ID.");
        }
        let create = tools.iter_mut().find(|tool| tool.name == "create_atom").unwrap();
        create.description = "Tool to create a new memory. It is saved immediately for review. Use the first line's [M#] to cite it or work with it. Similar memories, if shown, are suggestions only.".into();
        create.parameters = json!({"type":"object", "properties":{
            "content":{"type":"string","description":"The memory in your own words, first person for yourself."},
            "memory_type":{"type":"string","enum":["profile","behavior","social","knowledge","episode"],
                "description":"Profile: what someone says about themselves. Behavior: how a being acts; observed, not stated. Social: dynamics between beings. Knowledge: a world fact. Episode: a mini-story."},
            "source_role":{"type":"string","enum":["soul","user","peer","entity","environment"],
                "description":"Source, not who entered it. Peer is another participant; entity is a being not present. Omit if unknown."},
            "day":{"type":"string","description":"Day of the experience (YYYY-MM-DD), if known. Not a date merely mentioned in the text."}
        }, "required":["content","memory_type"], "additionalProperties":false});
        let memory_type = create.parameters["properties"]["memory_type"].clone();
        let edit = tools.iter_mut().find(|tool| tool.name == "edit_atom").unwrap();
        edit.description = "Edit memory or dossier wording with edits. For memories, you can also change the type, day or source independently. Use the latest receipt for this record. If it changed, reread it with get_atom and reconsider.".into();
        edit.parameters["required"] = json!(["atom_id"]);
        edit.parameters["additionalProperties"] = json!(false);
        edit.parameters["properties"]["memory_type"] = memory_type;
        edit.parameters["properties"]["day"] = json!({"type":["string","null"],"description":"For a memory, set the day of the experience (YYYY-MM-DD) or pass null to clear it. Omit to keep it."});
        edit.parameters["properties"]["source_role"] = json!({
            "type":["string","null"], "enum":["soul","user","peer","entity","environment",null],
            "description":"Where the information came from, not who entered it. Peer is a participant, entity an absent being, environment a world source. Omit to preserve, null to clear."
        });
        edit.parameters["properties"]["source_entity_id"] = json!({"type":"string",
            "description":"With peer or entity, include the exact entity: ID to keep or set a named speaker. The role alone clears the name and ID."
        });
        edit.parameters["properties"]["updated_at"] =
            json!({"type":"string","description":"Required for a memory: copy updated_at from get_atom or a successful edit_atom for this memory."});
        edit.parameters["properties"]["dossier_version"] =
            json!({"type":"string","description":"Required for a dossier: copy dossier_version from get_atom, edit_atom, or file_memory for this dossier."});
        tools.push(ToolDefinition::new(
            "file_memory",
            "Attach or detach a memory without editing dossier prose. Only active memories can be attached. Remove the memory's citation from the dossier prose before detaching it. Returns the saved dossier_version. Anchor membership is managed by consolidation.",
            json!({"type":"object", "properties":{
                "atom_id":{"type":"string","description":"The [M#] of the memory to attach or detach"},
                "category_id":{"type":"string","description":"The category: ID of the dossier"},
                "action":{"type":"string","enum":["attach","detach"],"default":"attach","description":"Omit to attach. Set to detach to remove membership, not the memory."},
                "dossier_version":{"type":"string","description":"Copy dossier_version from get_atom, edit_atom, or file_memory for this dossier."}
            },"required":["atom_id","category_id","dossier_version"]}),
        ));
        tools.push(ToolDefinition::new(
            "delete_memory",
            "Permanently remove a memory and its older versions. Preserve distinct facts, applicable entity links and dossier filings on the keeper; update citations first. Respect ignored entities. The removal appears in Approvals.",
            json!({
                "type": "object",
                "properties": {
                    "atom_id": {"type": "string", "description": "The [M#] of the duplicate to remove"},
                    "updated_at": {"type": "string", "description": "Copy updated_at from the get_atom result you reviewed"}
                },
                "required": ["atom_id", "updated_at"]
            }),
        ));
    }
    tools
}

// ==================== UI Context ====================

/// Context about the user's current app view, passed from the frontend with a
/// chat turn. This stays compact so the agent can explicitly retrieve full
/// content through tools instead of receiving hidden prompt content.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PageContext {
    #[serde(default)]
    pub view: Option<String>,
    #[serde(default)]
    pub atom_id: Option<String>,
    #[serde(default)]
    pub atom_title: Option<String>,
    #[serde(default)]
    pub atom_snippet: Option<String>,
    #[serde(default)]
    pub wiki_tag_id: Option<String>,
    #[serde(default)]
    pub wiki_tag_name: Option<String>,
    #[serde(default)]
    pub selected_tag_id: Option<String>,
}

fn get_page_context_tools() -> Vec<ToolDefinition> {
    vec![ToolDefinition::new(
        "get_current_page_context",
        "Get compact context about what the user is currently viewing in Atomic, such as the visible atom, wiki page, selected tag, and a short atom snippet. Use this first when the user says things like \"this atom\", \"the note I'm reading\", \"this page\", \"what I'm looking at\", or otherwise refers to visible UI context.",
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
    )]
}

fn get_page_context_system_prompt() -> &'static str {
    r#"

You can inspect the user's current Atomic UI context with get_current_page_context.
Use it before answering when the user refers to "this", "current", "open", "visible", or the note/page they are reading. If it returns an atom_id and you need more than the snippet, call get_atom with that atom_id before answering."#
}

async fn execute_get_current_page_context(
    storage: &StorageBackend,
    page_context: Option<&PageContext>,
    scope_tag_ids: &[String],
    memu_tool_config: Option<&MemuToolConfig>,
) -> Result<Option<serde_json::Value>, String> {
    let Some(ctx) = page_context else {
        return Ok(None);
    };

    let mut visible_atom = serde_json::Value::Null;
    if let Some(atom_id) = ctx.atom_id.as_deref().filter(|id| !id.is_empty()) {
        if let Some(config) = memu_tool_config.filter(|_| is_memu_id(atom_id)) {
            visible_atom = match fetch_memu_node(config, atom_id).await? {
                Some(node) => {
                    let title = if node.label.is_empty() {
                        node.display_id()
                    } else {
                        node.label.clone()
                    };
                    json!({
                        "id": node.id,
                        "title": title,
                        "snippet": node.summary,
                        "kind": node.kind,
                        "memory_ref": node.memory_ref,
                        "historical": node.historical,
                        "successor_ids": node.successor_handles(),
                    })
                }
                None => json!({
                    "id": atom_id,
                    "title": ctx.atom_title.as_deref(),
                    "snippet": ctx.atom_snippet.as_deref(),
                    "not_found": true,
                }),
            };
            return Ok(Some(json!({
                "view": ctx.view.as_deref(),
                "visible_atom": visible_atom,
                "wiki": {
                    "tag_id": ctx.wiki_tag_id.as_deref(),
                    "tag_name": ctx.wiki_tag_name.as_deref(),
                },
                "selected_tag_id": ctx.selected_tag_id.as_deref(),
            })));
        }
        if !atom_matches_scope(storage, atom_id, scope_tag_ids).await? {
            return Err(format!(
                "Atom {atom_id} is outside this conversation's scope"
            ));
        }
        let stored_atom = storage
            .get_atom_impl(atom_id)
            .await
            .map_err(|e| e.to_string())?;

        visible_atom = match stored_atom {
            Some(atom_with_tags) => json!({
                "id": atom_with_tags.atom.id,
                "title": atom_with_tags.atom.title,
                "snippet": atom_with_tags.atom.snippet,
                "source_url": atom_with_tags.atom.source_url,
                "tags": atom_with_tags
                    .tags
                    .into_iter()
                    .map(|tag| json!({ "id": tag.id, "name": tag.name }))
                    .collect::<Vec<_>>(),
            }),
            None => json!({
                "id": atom_id,
                "title": ctx.atom_title.as_deref(),
                "snippet": ctx.atom_snippet.as_deref(),
                "not_found": true,
            }),
        };
    }

    Ok(Some(json!({
        "view": ctx.view.as_deref(),
        "visible_atom": visible_atom,
        "wiki": {
            "tag_id": ctx.wiki_tag_id.as_deref(),
            "tag_name": ctx.wiki_tag_name.as_deref(),
        },
        "selected_tag_id": ctx.selected_tag_id.as_deref(),
    })))
}

// ==================== Canvas Context ====================

/// Context about the canvas state, passed from the frontend when chatting from the canvas.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CanvasContext {
    pub clusters: Vec<CanvasClusterSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CanvasClusterSummary {
    pub label: String,
    pub atom_count: i32,
}

fn get_canvas_tools(memu_backed: bool) -> Vec<ToolDefinition> {
    vec![
        ToolDefinition::new(
            "zoom_to_cluster",
            "Zoom the canvas camera to center on a single cluster of related atoms. The canvas can only show one view at a time — each call replaces the previous view. Use this when the user asks about a topic area visible on their knowledge graph.",
            json!({
                "type": "object",
                "properties": {
                    "cluster_label": {
                        "type": "string",
                        "description": "The label of the cluster to zoom to"
                    }
                },
                "required": ["cluster_label"]
            }),
        ),
        ToolDefinition::new(
            "focus_atom",
            "Zoom to a specific atom on the canvas and show its preview. The canvas can only focus on one atom at a time. Use this after searching to highlight a specific result on the graph.",
            json!({
                "type": "object",
                "properties": {
                    "atom_id": {
                        "type": "string",
                        "description": if memu_backed {
                            "For a memory, use its [M#], e.g. [M42]. Otherwise use the atom ID."
                        } else {
                            "The ID of the atom to focus on"
                        }
                    }
                },
                "required": ["atom_id"]
            }),
        ),
    ]
}

const MAX_CANVAS_CLUSTERS: usize = 30;

fn get_canvas_system_prompt(ctx: &CanvasContext) -> String {
    // Take the largest clusters by atom count
    let mut sorted: Vec<&CanvasClusterSummary> = ctx.clusters.iter().collect();
    sorted.sort_by(|a, b| b.atom_count.cmp(&a.atom_count));
    let cluster_list: Vec<String> = sorted
        .iter()
        .take(MAX_CANVAS_CLUSTERS)
        .map(|c| format!("- \"{}\" ({} atoms)", c.label, c.atom_count))
        .collect();
    format!(
        r#"

You are also viewing the user's knowledge graph canvas. The following topic clusters are visible:
{}

You have canvas interaction tools available:
- zoom_to_cluster: Animate the camera to center on a cluster. Use when discussing a topic area.
- focus_atom: Zoom to a specific atom and show its preview. Use after searching to highlight results on the canvas.

The canvas shows a single view at a time — each navigation call replaces the previous one. If the user asks about multiple clusters or atoms, pick the most relevant one or navigate sequentially, not simultaneously.

Use these tools proactively when they would help the user navigate their knowledge visually."#,
        cluster_list.join("\n")
    )
}

// ==================== Tool Execution ====================

#[derive(Debug, Deserialize)]
struct MemuSearchResponse {
    #[serde(default)]
    nodes: Vec<MemuNode>,
}

#[derive(Debug, Deserialize)]
struct MemuNode {
    id: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    summary: String,
    memory_ref: Option<i64>,
    #[serde(default)]
    historical: bool,
    #[serde(default)]
    successor_ids: Vec<String>,
    #[serde(default)]
    successor_refs: HashMap<String, String>,
    #[serde(default)]
    memory_links: Vec<MemoryLink>,
    #[serde(default)]
    dossier_usages: Vec<MemuDossierUsage>,
    #[serde(default)]
    members: Vec<MemuDossierMember>,
    #[serde(default)]
    memory_type: Option<String>,
    source_role: Option<String>,
    speaker_id: Option<String>,
    speaker_label: Option<String>,
    #[serde(default)]
    happened_at: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    category_ids: Vec<String>,
    #[serde(default)]
    category_names: Vec<String>,
    #[serde(default)]
    entity_ids: Vec<String>,
    #[serde(default)]
    entity_names: Vec<String>,
    #[serde(default)]
    ignored_entity_mentions: Vec<EntityMention>,
    #[serde(default)]
    score: Option<f32>,
}

#[derive(Debug, Deserialize)]
struct MemoryLink {
    from: i64,
    relation: String,
    to: i64,
    day: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MemuDossierUsage {
    id: String,
    name: String,
    cited: bool,
}

fn add_dossier_feedback(result: &mut serde_json::Value, usages: &[MemuDossierUsage]) {
    if usages.is_empty() { return; }
    for (cited, key) in [(true, "citing_dossiers"), (false, "filed_not_cited")] {
        let names: Vec<_> = usages.iter().filter(|usage| usage.cited == cited)
            .map(|usage| format!("{} ({})", usage.name, usage.id)).collect();
        if !names.is_empty() { result[key] = json!(names); }
    }
    result["reminder"] = json!(DOSSIER_REMINDER);
}

#[derive(Debug, Deserialize)]
struct EntityMention { id: String, name: String }

#[derive(Debug, Deserialize)]
struct MemuDossierMember {
    id: String,
    memory_ref: Option<String>,
    summary: String,
    status: String,
    cited: bool,
}

impl MemuNode {
    fn display_id(&self) -> String {
        self.memory_ref.map_or_else(|| self.id.clone(), |reference| format!("[M{reference}]"))
    }

    fn successor_handles(&self) -> Vec<&str> {
        self.successor_ids.iter().map(|id| self.successor_refs.get(id).unwrap_or(id).as_str()).collect()
    }
}

fn dossier_version(id: &str, updated_at: Option<&str>) -> Option<String> {
    let updated_at = updated_at.filter(|stamp| !stamp.is_empty())?;
    id.starts_with("category:").then(|| format!("{id}@{updated_at}"))
}

fn is_memu_id(atom_id: &str) -> bool {
    atom_id.starts_with("memory:")
        || chat_memory_ref(atom_id).is_some()
        || atom_id.starts_with("category:")
        || atom_id.starts_with("entity:")
}

fn chat_memory_ref(id: &str) -> Option<i64> {
    parse_memory_ref(id.strip_prefix('[')?.strip_suffix(']')?)
}

fn parse_memory_ref(marker: &str) -> Option<i64> {
    let digits = marker.strip_prefix('M')?;
    if digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn slice_text(content: &str, offset: usize, limit: usize) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let total = lines.len();
    if total == 0 {
        return String::new();
    }
    if offset >= total {
        return format!(
            "[offset={} is past end of atom ({} total lines)]",
            offset, total
        );
    }

    let end = (offset + limit).min(total);
    let slice = lines[offset..end].join("\n");
    if offset == 0 && end == total {
        return slice;
    }

    let header = if end < total {
        format!(
            "[lines {}-{} of {}. {} more lines. Call get_atom again with offset={} to continue.]\n",
            offset + 1,
            end,
            total,
            total - end,
            end,
        )
    } else {
        format!(
            "[lines {}-{} of {} (end of atom).]\n",
            offset + 1,
            end,
            total
        )
    };
    format!("{}{}", header, slice)
}

fn source_entity_id(speaker_id: Option<&str>) -> Option<&str> {
    speaker_id.filter(|id| id.starts_with("entity:"))
}

fn append_memory_links(lines: &mut Vec<String>, node: &MemuNode) {
    if node.memory_links.is_empty() { return; }
    lines.push("Memory links (other memory's day):".into());
    for link in &node.memory_links {
        lines.push(format!("[M{}] {} [M{}] ({})", link.from, link.relation, link.to,
            link.day.as_deref().unwrap_or("day unknown")));
    }
}

fn render_memu_node(node: &MemuNode) -> String {
    let mut lines = vec![format!("kind: {}", node.kind)];
    if node.memory_ref.is_none() {
        lines.push(format!("id: {}", node.id));
    }
    if let Some(version) = dossier_version(&node.id, node.updated_at.as_deref()) {
        lines.push(format!("dossier_version: {version}"));
    }
    if let Some(reference) = node.memory_ref {
        lines.push(format!("Memory: [M{reference}]"));
    }
    if node.historical {
        lines.push("Older version (read-only).".into());
        if !node.successor_ids.is_empty() {
            lines.push(format!("Read the newer record with get_atom: {}", node.successor_handles().join(", ")));
        }
    } else {
        append_memory_links(&mut lines, node);
    }
    for dossier in &node.dossier_usages {
        let usage = if dossier.cited { "Cited in" } else { "Filed in (not cited)" };
        lines.push(format!("{usage}: {} ({})", dossier.name, dossier.id));
    }
    for (id, name) in node.entity_ids.iter().zip(&node.entity_names) {
        lines.push(format!("Mentions: {name} ({id})"));
    }
    for entity in &node.ignored_entity_mentions {
        lines.push(format!("Ignored mention: {} ({})", entity.name, entity.id));
    }
    if let Some(memory_type) = node
        .memory_type
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        lines.push(format!("memory_type: {}", memory_type));
        lines.push(format!("source_role: {}", node.source_role.as_deref().unwrap_or("unknown")));
        if let Some(label) = &node.speaker_label {
            lines.push(format!("speaker: {label}"));
        } else if node.speaker_id.is_none() {
            lines.push("speaker: unknown".into());
        }
        if let Some(id) = source_entity_id(node.speaker_id.as_deref()) {
            lines.push(format!("source_entity_id: {id}"));
        }
    }
    if !node.category_names.is_empty() {
        lines.push(format!("categories: {}", node.category_names.join(", ")));
    }
    if let Some(happened_at) = node
        .happened_at
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        lines.push(format!("happened_at: {}", happened_at));
    }
    if let Some(created_at) = node.created_at.as_deref().filter(|value| !value.is_empty()) {
        lines.push(format!("created_at: {}", created_at));
    }
    if let Some(updated_at) = &node.updated_at {
        lines.push(format!("updated_at: {updated_at}"));
    }
    let summary = node.summary.trim();
    if !summary.is_empty() {
        lines.push(String::new());
        lines.push(summary.to_string());
    }
    if !node.members.is_empty() {
        lines.push("\nDossier members (not part of the dossier prose):".into());
        for member in &node.members {
            let reference = member.memory_ref.as_ref().unwrap_or(&member.id);
            let citation = if member.cited { "cited" } else { "not cited" };
            lines.push(format!("- {reference} | {} | {citation}", member.status));
            lines.push(member.summary.clone());
        }
    }
    lines.join("\n")
}

fn memu_node_timestamp(node: &MemuNode) -> String {
    node.updated_at
        .as_deref()
        .or(node.happened_at.as_deref())
        .or(node.created_at.as_deref())
        .unwrap_or("1970-01-01T00:00:00Z")
        .to_string()
}

fn memu_node_to_atom(node: MemuNode) -> AtomWithTags {
    let text = node.summary.clone();
    let title = if node.label.is_empty() {
        node.display_id()
    } else {
        node.label.clone()
    };
    let timestamp = memu_node_timestamp(&node);
    let tags = node
        .category_ids
        .iter()
        .zip(node.category_names.iter())
        .map(|(id, name)| Tag {
            id: format!("category:{id}"),
            name: name.clone(),
            parent_id: None,
            created_at: "1970-01-01T00:00:00Z".to_string(),
            is_autotag_target: false,
            autotag_description: String::new(),
        })
        .collect();
    AtomWithTags {
        atom: Atom {
            id: node.id,
            content: text.clone(),
            title,
            snippet: text,
            source_url: None,
            source: node.memory_type.or(Some(node.kind)),
            published_at: node.happened_at,
            created_at: node.created_at.unwrap_or_else(|| timestamp.clone()),
            updated_at: timestamp,
            embedding_status: "complete".to_string(),
            tagging_status: "skipped".to_string(),
            embedding_error: None,
            tagging_error: None,
            kind: AtomKind::Captured,
        },
        tags,
    }
}

fn memu_node_to_search_result(node: MemuNode) -> SemanticSearchResult {
    let score = node.score.unwrap_or(1.0);
    let mut lines = vec![node.summary.clone()];
    append_memory_links(&mut lines, &node);
    SemanticSearchResult {
        atom: memu_node_to_atom(node),
        similarity_score: score,
        matching_chunk_content: lines.join("\n"),
        matching_chunk_index: 0,
        match_snippet: None,
        match_offsets: None,
        match_count: None,
    }
}

fn memu_tool_url(config: &MemuToolConfig, segments: &[&str]) -> Result<reqwest::Url, String> {
    let mut url = reqwest::Url::parse(&config.base_url).map_err(|e| e.to_string())?;
    url.path_segments_mut().map_err(|_| "Invalid memU URL".to_string())?
        .pop_if_empty().extend(segments);
    Ok(url)
}

async fn fetch_memu_node(
    config: &MemuToolConfig,
    atom_id: &str,
) -> Result<Option<MemuNode>, String> {
    let reference = if let Some(raw) = atom_id.strip_prefix("memory-ref:") {
        let Some(reference) = parse_memory_ref(raw) else {
            return Ok(None);
        };
        Some(reference)
    } else {
        chat_memory_ref(atom_id)
    };
    let lookup = reference.map(|number| format!("memory-ref:M{number}"));
    let mut url = memu_tool_url(config, &["memory", lookup.as_deref().unwrap_or(atom_id)])?;
    if reference.is_some() || atom_id.starts_with("memory:") {
        url.query_pairs_mut().append_pair("include_ignored_mentions", "true");
    }
    let node: Option<MemuNode> = get_memu_detail(config, url).await?;
    Ok(node.filter(|node| match reference {
        Some(reference) => node.id.starts_with("memory:") && node.memory_ref == Some(reference),
        None => node.id == atom_id,
    }))
}

async fn get_memu_detail<T: serde::de::DeserializeOwned>(
    config: &MemuToolConfig, url: reqwest::Url,
) -> Result<Option<T>, String> {
    let response = reqwest::Client::new()
        .get(url)
        .timeout(Duration::from_secs(30))
        .query(&[
            ("user_id", config.user_id.as_str()),
            ("soul_id", config.soul_id.as_str()),
        ])
        .send()
        .await
        .map_err(|e| format!("memU get_atom request failed: {e}"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let status = response.status();
    if !status.is_success() {
        return Err(format!("memU get_atom failed ({status})"));
    }
    response
        .json::<T>()
        .await
        .map(Some)
        .map_err(|e| format!("memU get_atom returned invalid JSON: {e}"))
}

// HTTP writes and canvas focus use the canonical ID; chat normally supplies [M#].
async fn resolve_tool_atom_id(config: Option<&MemuToolConfig>, id: &str) -> Result<String, String> {
    if let Some(config) = config.filter(|_| chat_memory_ref(id).is_some()) {
        return fetch_memu_node(config, id).await?.map(|node| node.id)
            .ok_or_else(|| format!("Memory {id} not found"));
    }
    Ok(id.to_string())
}

async fn forward_atomic_prompt_log(
    config: &MemuToolConfig,
    conversation_id: &str,
    model: &str,
    messages: &[Message],
) {
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
    else {
        return;
    };
    let _ = client
        .post(format!("{}/integration/atomic/prompt_log", config.base_url))
        .json(&AtomicPromptLogRequest {
            conversation_id,
            model,
            messages,
        })
        .send()
        .await;
}

#[derive(Deserialize)]
struct EntityMatch {
    atom_id: String,
    name: String,
    entity_type: String,
    ignored: bool,
    properties: EntityProperties,
}

#[derive(Deserialize)]
struct EntityProperties {
    aliases: Option<Vec<String>>,
    relationship: Option<String>,
}

impl EntityMatch {
    fn label(&self) -> String {
        let mut label = format!("{} ({})", self.name, self.entity_type);
        if let Some(aliases) = self.properties.aliases.as_ref().filter(|a| !a.is_empty()) {
            label.push_str(&format!("; aliases: {}", aliases.join(", ")));
        }
        if self.ignored { label.push_str("; ignored by owner"); }
        label
    }
}

#[derive(Deserialize)]
struct EntityDetail {
    #[serde(flatten)]
    entity: EntityMatch,
    is_relationship: bool,
    memories: Vec<LinkedMemory>,
}

#[derive(Deserialize)]
struct LinkedMemory { id: String, memory_ref: Option<String>, summary: String }

async fn search_entities(config: &MemuToolConfig, query: &str) -> Result<Vec<EntityMatch>, String> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Err("Enter a name or alias.".into());
    }
    #[derive(Deserialize)]
    struct EntityList { entities: Vec<EntityMatch> }
    let url = memu_tool_url(config, &["integration", "atomic", "entities"])?;
    let list = reqwest::Client::new().get(url).timeout(Duration::from_secs(30))
        .query(&[("user_id", &config.user_id), ("soul_id", &config.soul_id)])
        .send().await.and_then(|r| r.error_for_status()).map_err(|e| e.to_string())?
        .json::<EntityList>().await.map_err(|e| e.to_string())?;
    Ok(list.entities.into_iter().filter(|entity| {
        entity.name.to_lowercase().contains(&query)
            || entity.properties.aliases.iter().flatten().any(|alias| alias.to_lowercase().contains(&query))
    }).collect())
}

async fn execute_search_atoms(
    storage: &StorageBackend,
    query: &str,
    limit: i32,
    since_days: Option<i32>,
    scope_tag_ids: &[String],
    external_settings: Option<std::collections::HashMap<String, String>>,
    memu_tool_config: Option<&MemuToolConfig>,
) -> Result<Vec<(SemanticSearchResult, Option<i64>)>, String> {
    if let Some(config) = memu_tool_config {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| format!("memU client failed: {e}"))?;
        let mut params = vec![
            ("q", query.to_string()),
            ("user_id", config.user_id.clone()),
            ("soul_id", config.soul_id.clone()),
            ("limit", limit.max(1).to_string()),
        ];
        if let Some(days) = since_days {
            params.push(("since_days", days.to_string()));
        }
        let response = client
            .get(format!("{}/integration/atomic/search", config.base_url))
            .query(&params)
            .send()
            .await
            .map_err(|e| format!("memU search request failed: {e}"))?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("memU search failed ({status})"));
        }
        return response
            .json::<MemuSearchResponse>()
            .await
            .map(|body| {
                body.nodes
                    .into_iter()
                    .map(|node| {
                        let reference = node.memory_ref;
                        (memu_node_to_search_result(node), reference)
                    })
                    .collect()
            })
            .map_err(|e| format!("memU search returned invalid JSON: {e}"));
    }

    // Try SQLite path first (uses full search module with settings resolution)
    if let Some(sqlite) = storage.as_sqlite() {
        let options = SearchOptions::new(query, SearchMode::Hybrid, limit)
            .with_threshold(0.3)
            .with_scope(scope_tag_ids.to_vec())
            .with_since_days(since_days);
        return crate::search::search_atoms_with_settings(&sqlite.db, options, external_settings)
            .await.map(|rows| rows.into_iter().map(|row| (row, None)).collect());
    }

    // Postgres path: use storage dispatch methods
    let settings = match external_settings {
        Some(s) => s,
        None => storage
            .get_all_settings_sync()
            .await
            .map_err(|e| e.to_string())?,
    };
    let config = ProviderConfig::from_settings(&settings);
    let tag_id = scope_tag_ids.first().map(|s| s.as_str());

    // Generate query embedding
    let provider = crate::providers::get_embedding_provider(&config).map_err(|e| e.to_string())?;
    let embed_config = crate::providers::EmbeddingConfig::new(config.embedding_model());
    let embeddings = provider
        .embed_batch(&[query.to_string()], &embed_config)
        .await
        .map_err(|e| e.to_string())?;

    let cutoff = since_days.map(crate::search::since_days_cutoff);
    let cutoff_ref = cutoff.as_deref();

    // Chat is an in-app conversational surface over the user's own KB;
    // finding atoms participate as first-class context just like captured
    // ones (mirrors the SQLite path that goes through SearchOptions with
    // its default KindFilter::All).
    let kinds = crate::models::KindFilter::All;
    let keyword = storage
        .keyword_search_sync(query, limit * 2, tag_id, cutoff_ref, &kinds)
        .await
        .map_err(|e| e.to_string())?;
    let semantic = if !embeddings.is_empty() && !embeddings[0].is_empty() {
        storage
            .vector_search_sync(&embeddings[0], limit * 2, 0.3, tag_id, cutoff_ref, &kinds)
            .await
            .map_err(|e| e.to_string())?
    } else {
        vec![]
    };

    Ok(crate::search::merge_search_results_rrf(
        semantic, keyword, limit,
    ).into_iter().map(|row| (row, None)).collect())
}

/// Default line limit for a single `get_atom` call. Chosen to keep context
/// usage bounded on long atoms (imports, pasted articles) while being large
/// enough that most notes fit in one call.
const GET_ATOM_DEFAULT_LIMIT: usize = 500;
const GET_ATOM_MAX_LIMIT: usize = 2000;

async fn atom_matches_scope(
    storage: &StorageBackend,
    atom_id: &str,
    scope_tag_ids: &[String],
) -> Result<bool, String> {
    if scope_tag_ids.is_empty() {
        return Ok(true);
    }
    let atom_tags = storage
        .get_tag_ids_for_atoms_batch_impl(&[atom_id.to_string()])
        .await
        .map_err(|e| e.to_string())?;
    for scope_tag_id in scope_tag_ids {
        let hierarchy = storage
            .get_tag_hierarchy_impl(scope_tag_id)
            .await
            .map_err(|e| e.to_string())?;
        if hierarchy.iter().any(|tag_id| atom_tags.contains(tag_id)) {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn execute_get_atom(
    storage: &StorageBackend,
    atom_id: &str,
    offset: usize,
    limit: usize,
    scope_tag_ids: &[String],
    memu_tool_config: Option<&MemuToolConfig>,
) -> Result<Option<(String, String, Option<i64>, Option<String>)>, String> {
    if let Some(config) = memu_tool_config.filter(|_| is_memu_id(atom_id) || atom_id.starts_with("memory-ref:")) {
        if let Some(id) = atom_id.strip_prefix("entity:") {
            let url = memu_tool_url(config, &["integration", "atomic", "entities", id])?;
            let detail: Option<EntityDetail> = get_memu_detail(config, url).await?;
            return Ok(detail.filter(|d| d.entity.atom_id == atom_id).map(|d| {
                let mut lines = vec![d.entity.label()];
                if d.is_relationship {
                    lines.push(match d.entity.properties.relationship.as_deref().filter(|s| !s.is_empty()) {
                        Some(text) => format!("Owner-declared relationship: {text}"),
                        None => "Owner-declared relationship".into(),
                    });
                }
                lines.push(format!("Linked memories: {}", d.memories.len()));
                for m in d.memories {
                    lines.push(format!("{}: {}", m.memory_ref.unwrap_or(m.id), m.summary));
                }
                (d.entity.atom_id, slice_text(&lines.join("\n"), offset, limit), None, None)
            }));
        }
        return Ok(fetch_memu_node(config, atom_id)
            .await?
            .map(|node| {
                let content = slice_text(&render_memu_node(&node), offset, limit);
                (node.id, content, node.memory_ref, Some(node.summary))
            }));
    }
    if !atom_matches_scope(storage, atom_id, scope_tag_ids).await? {
        return Err(format!(
            "Atom {atom_id} is outside this conversation's scope"
        ));
    }

    let Some(content) = storage
        .get_atom_content_impl(atom_id)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };

    Ok(Some((atom_id.to_string(), slice_text(&content, offset, limit), None, None)))
}

fn parse_optional_string_arg(args: &serde_json::Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn parse_tag_ids_arg(args: &serde_json::Value) -> Vec<String> {
    args.get("tag_ids")
        .and_then(|value| value.as_array())
        .map(|values| {
            values
                .iter()
                .filter_map(|value| value.as_str())
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

async fn execute_create_atom(
    storage: &StorageBackend,
    tool_args: &serde_json::Value,
    external_settings: Option<std::collections::HashMap<String, String>>,
    canvas_cache: Option<&crate::CanvasCache>,
    on_embedding_event: Arc<dyn Fn(EmbeddingEvent) + Send + Sync + 'static>,
) -> Result<AtomWithTags, String> {
    let content = tool_args["content"].as_str().unwrap_or("").to_string();
    if content.trim().is_empty() {
        return Err("Cannot create an empty atom".to_string());
    }

    let id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let request = crate::CreateAtomRequest {
        content: content.clone(),
        source_url: parse_optional_string_arg(tool_args, "source_url"),
        published_at: parse_optional_string_arg(tool_args, "published_at"),
        tag_ids: parse_tag_ids_arg(tool_args),
        skip_if_source_exists: false,
    };

    let atom = storage
        .insert_atom_impl(&id, &request, &now)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(cache) = canvas_cache {
        cache.invalidate();
    }

    enqueue_agent_pipeline_in_background(
        storage.clone(),
        id.clone(),
        "agent_create_atom".to_string(),
        external_settings,
        canvas_cache.cloned(),
        on_embedding_event,
    );

    Ok(atom)
}

async fn enqueue_and_process_agent_pipeline(
    storage: &StorageBackend,
    atom_id: &str,
    reason: &str,
    external_settings: Option<std::collections::HashMap<String, String>>,
    canvas_cache: Option<&crate::CanvasCache>,
    on_embedding_event: Arc<dyn Fn(EmbeddingEvent) + Send + Sync + 'static>,
) -> Result<(), String> {
    let job = crate::models::AtomPipelineJobRequest {
        atom_id: atom_id.to_string(),
        embed_requested: true,
        tag_requested: true,
        not_before: None,
        reason: reason.to_string(),
        replace_existing: false,
    };
    storage
        .enqueue_pipeline_jobs_sync(&[job])
        .await
        .map_err(|e| e.to_string())?;
    let callback = {
        let on_embedding_event = Arc::clone(&on_embedding_event);
        move |event| on_embedding_event(event)
    };
    match external_settings {
        Some(settings) => {
            crate::embedding::process_queued_pipeline_jobs_with_settings(
                storage.clone(),
                callback,
                settings,
                canvas_cache.cloned(),
            )
            .await?;
        }
        None => {
            crate::embedding::process_queued_pipeline_jobs(
                storage.clone(),
                callback,
                canvas_cache.cloned(),
            )
            .await?;
        }
    }
    Ok(())
}

fn enqueue_agent_pipeline_in_background(
    storage: StorageBackend,
    atom_id: String,
    reason: String,
    external_settings: Option<std::collections::HashMap<String, String>>,
    canvas_cache: Option<crate::CanvasCache>,
    on_embedding_event: Arc<dyn Fn(EmbeddingEvent) + Send + Sync + 'static>,
) {
    let failure_callback = Arc::clone(&on_embedding_event);
    crate::executor::spawn(async move {
        let result = enqueue_and_process_agent_pipeline(
            &storage,
            &atom_id,
            &reason,
            external_settings,
            canvas_cache.as_ref(),
            on_embedding_event,
        )
        .await;

        if let Err(error) = result {
            tracing::warn!(
                atom_id = %atom_id,
                reason = %reason,
                error = %error,
                "Agent mutation pipeline failed"
            );
            failure_callback(EmbeddingEvent::EmbeddingFailed { atom_id, error });
        }
    });
}

#[derive(Debug)]
enum EditAtomError {
    Failed(String),
    OutcomeUnknown(String),
}

impl From<String> for EditAtomError {
    fn from(error: String) -> Self {
        Self::Failed(error)
    }
}

impl MemuNode {
    fn require_memory_version(&self, seen: &str) -> Result<(), EditAtomError> {
        if seen.is_empty() || self.updated_at.as_deref() != Some(seen) {
            return Err("Memory changed or its updated_at is missing. Read it with get_atom before changing it.".to_string().into());
        }
        Ok(())
    }

    fn require_dossier_version<'a>(&self, seen: Option<&'a str>) -> Result<&'a str, EditAtomError> {
        let expected = dossier_version(&self.id, self.updated_at.as_deref());
        seen.filter(|version| expected.as_deref() == Some(*version))
            .ok_or_else(|| EditAtomError::Failed("Dossier changed or its dossier_version is missing or does not match. Read it with get_atom before changing it.".into()))
    }
}

async fn execute_delete_memory(
    atom_id: &str,
    updated_at: &str,
    config: Option<&MemuToolConfig>,
) -> Result<String, EditAtomError> {
    let config = config.ok_or_else(|| "Memory deletion requires an OpenAlma sitting".to_string())?;
    if !atom_id.starts_with("memory:") && chat_memory_ref(atom_id).is_none() {
        return Err("Only a memory can be deleted; use its [M#].".to_string().into());
    }
    let node = fetch_memu_node(config, atom_id).await?
        .ok_or_else(|| "Memory not found".to_string())?;
    if node.historical {
        return Err("This is an older, read-only version of the memory.".to_string().into());
    }
    node.require_memory_version(updated_at)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    send_memory_mutation(client
        .delete(format!("{}/memory/{}/agent-removal", config.base_url, node.id))
        .query(&[
            ("user_id", config.user_id.as_str()),
            ("soul_id", config.soul_id.as_str()),
            ("displayed_summary", node.summary.as_str()),
        ]), "delete").await.map(|_| node.id)
}

async fn send_memory_mutation(
    request: reqwest::RequestBuilder, action: &str,
) -> Result<reqwest::Response, EditAtomError> {
    let response = request.send()
        .await
        .map_err(|e| {
            if e.is_connect() {
                EditAtomError::Failed(e.to_string())
            } else {
                EditAtomError::OutcomeUnknown(e.to_string())
            }
        })?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let detail = format!("memU {action} failed ({status}): {}", response.text().await.unwrap_or_default());
    Err(if status.is_server_error() {
        EditAtomError::OutcomeUnknown(detail)
    } else {
        EditAtomError::Failed(detail)
    })
}

#[derive(Debug, Clone, Serialize)]
pub enum MemuCommittedChange {
    EntityCreated { entity: serde_json::Value },
    EntityMerged { keep_id: String, duplicate_id: String },
    MentionChanged { node: serde_json::Value },
    MemoryLinkChanged { from: i64, relation: String, to: i64, action: String },
    Created { node: serde_json::Value },
    Updated {
        node: serde_json::Value,
        previous_summary: Option<String>,
        memory_id: Option<String>,
    },
    Deleted { id: String, by_agent: bool },
}

async fn execute_memory_link(
    args: &serde_json::Value, config: &MemuToolConfig, on_event: &ChatEventCallback,
) -> Result<String, EditAtomError> {
    let action = args["action"].as_str().filter(|a| matches!(*a, "add" | "remove"))
        .ok_or_else(|| "Choose add or remove.".to_string())?;
    let relation = args["relation"].as_str().filter(|r| MEMORY_LINK_RELATIONS.contains(r))
        .ok_or_else(|| "Choose a relation from the memory link table.".to_string())?;
    let reference = |key: &str| args[key].as_str().and_then(chat_memory_ref)
        .ok_or_else(|| format!("Use the memory's [M#] for {key}."));
    let (from, to) = (reference("from")?, reference("to")?);
    if from == to {
        return Err("Choose two different memories.".to_string().into());
    }
    if args.as_object().is_some_and(|fields| fields.len() != 4) {
        return Err("Use only action, relation, from and to.".to_string().into());
    }
    let url = memu_tool_url(config, &["integration", "atomic", "memory-links"])?;
    let request = reqwest::Client::new().post(url).timeout(Duration::from_secs(30))
        .query(&[("user_id", &config.user_id), ("soul_id", &config.soul_id)])
        .json(&json!({"action":action, "relation":relation, "from":from, "to":to}));

    #[derive(Deserialize)]
    struct Receipt {
        from: i64,
        relation: String,
        to: i64,
        changed: bool,
        dossier_usages: Vec<MemuDossierUsage>,
    }
    let response = send_memory_mutation(request, "set_memory_link").await?;
    let Some(saved) = response.json::<Receipt>().await.ok().filter(|saved| {
        saved.relation == relation && ((saved.from, saved.to) == (from, to)
            || matches!(relation, "parallels" | "conflicts_with") && (saved.from, saved.to) == (to, from))
    }) else {
        return Ok("Link request accepted, but its receipt is unavailable. Reread both memories with get_atom. Do not repeat this change.".into());
    };
    let mut result = json!({
        "action":action, "relation":relation, "changed":saved.changed,
        "from":format!("[M{}]", saved.from), "to":format!("[M{}]", saved.to),
    });
    if saved.changed {
        on_event(ChatEvent::MemuCommitted {
            change: MemuCommittedChange::MemoryLinkChanged {
                from: saved.from, relation: saved.relation, to: saved.to, action: action.into(),
            },
            user_id: config.user_id.clone(), soul_id: config.soul_id.clone(),
        });
        add_dossier_feedback(&mut result, &saved.dossier_usages);
    }
    Ok(result.to_string())
}

async fn execute_merge_entities(
    args: &serde_json::Value, config: &MemuToolConfig, on_event: &ChatEventCallback,
) -> Result<String, EditAtomError> {
    let exact_id = |key: &str| {
        args[key].as_str().and_then(|id| id.strip_prefix("entity:"))
            .filter(|id| !id.is_empty() && !id.chars().any(char::is_whitespace))
            .ok_or_else(|| format!("{key} must be an exact entity: ID."))
    };
    let keep = exact_id("keep_id")?;
    let duplicate = exact_id("duplicate_id")?;
    if keep == duplicate {
        return Err("The keeper and duplicate must be different entities.".to_string().into());
    }
    let action = args.get("action").map_or(Some("preview"), serde_json::Value::as_str);
    let route = match action {
        Some("preview") => "merge-preview",
        Some("apply") => "merge",
        _ => return Err("Choose preview or apply.".to_string().into()),
    };
    let url = memu_tool_url(config, &["integration", "atomic", "entities", keep, route])?;
    let client = reqwest::Client::new();
    let scope = [("user_id", config.user_id.as_str()), ("soul_id", config.soul_id.as_str())];
    if action == Some("apply") {
        let request = client.post(url).query(&scope).timeout(Duration::from_secs(30))
            .json(&json!({"duplicate_entity_id":duplicate}));
        // The scoped write confirms both requested IDs even if the response body is unavailable.
        send_memory_mutation(request, "merge_entities").await?;
        on_event(ChatEvent::MemuCommitted {
            change: MemuCommittedChange::EntityMerged {
                keep_id: keep.to_string(), duplicate_id: duplicate.to_string(),
            },
            user_id: config.user_id.clone(),
            soul_id: config.soul_id.clone(),
        });
        return Ok(format!("Merged entity:{duplicate} into entity:{keep}."));
    }

    #[derive(Deserialize, Serialize)]
    struct MergeSide {
        atom_id: String,
        name: String,
        entity_type: String,
        linked_memory_count: usize,
    }
    #[derive(Deserialize, Serialize)]
    struct MergePreview {
        canonical: MergeSide,
        duplicate: MergeSide,
        impact: serde_json::Value,
        conflicts: Vec<String>,
        warnings: Vec<String>,
        can_merge: bool,
    }
    let preview: MergePreview = client.get(url).query(&scope).query(&[("duplicate_entity_id", duplicate)])
        .timeout(Duration::from_secs(30)).send().await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| format!("memU merge preview failed: {e}"))?
        .json().await.map_err(|e| format!("Invalid memU merge preview: {e}"))?;
    let details = serde_json::to_string(&preview).map_err(|e| e.to_string())?;
    Ok(format!("Merge preview only. No changes made.\n{details}"))
}

async fn execute_entity_change(
    tool: &str, args: &serde_json::Value, config: &MemuToolConfig, on_event: &ChatEventCallback,
) -> Result<String, EditAtomError> {
    let client = reqwest::Client::new();
    let scope = [("user_id", &config.user_id), ("soul_id", &config.soul_id)];
    let publish = |change| on_event(ChatEvent::MemuCommitted {
        change, user_id: config.user_id.clone(), soul_id: config.soul_id.clone(),
    });
    if tool == "create_entity" {
        let mut body = json!({});
        for key in ["name", "entity_type"] {
            let text = args[key].as_str().map(str::trim).filter(|s| !s.is_empty())
                .ok_or_else(|| format!("{key} is required."))?;
            body[key] = json!(text);
        }
        if let Some(aliases) = args.get("aliases") { body["aliases"] = aliases.clone(); }
        let url = memu_tool_url(config, &["integration", "atomic", "entities"])?;
        let req = client.post(url).query(&scope).json(&body).timeout(Duration::from_secs(30));
        let node: serde_json::Value = send_memory_mutation(req, tool).await?.json().await.unwrap_or_default();
        let Some(id) = node["atom_id"].as_str().filter(|id| id.starts_with("entity:")) else {
            return Ok("Entity created. Use search_entities to find its ID; do not create it again.".into());
        };
        let result = format!("Created {id}");
        publish(MemuCommittedChange::EntityCreated { entity: node });
        return Ok(result);
    }

    let marker = args["atom_id"].as_str().unwrap_or("");
    if chat_memory_ref(marker).is_none() { return Err("Use the memory's [M#].".to_string().into()); }
    let entity = args["entity_id"].as_str().and_then(|s| s.strip_prefix("entity:")).filter(|s| !s.is_empty())
        .ok_or_else(|| "Use the exact entity: ID.".to_string())?;
    let attach = match args["action"].as_str() {
        Some("attach") => true, Some("detach") => false,
        _ => return Err("Choose attach or detach.".to_string().into()),
    };
    let node = fetch_memu_node(config, marker).await?.ok_or_else(|| format!("Memory {marker} not found"))?;
    if node.historical { return Err("This is an older, read-only version of the memory.".to_string().into()); }
    let memory = node.id;
    let raw = memory.strip_prefix("memory:").ok_or_else(|| "Expected a memory ID.".to_string())?;
    let url = memu_tool_url(config, &["integration", "atomic", "memories", raw, "entities", entity])?;
    let req = if attach { client.put(url) } else { client.delete(url) };
    let node: serde_json::Value = send_memory_mutation(req.query(&scope).timeout(Duration::from_secs(30)), tool)
        .await?.json().await.unwrap_or_default();
    if node["id"] == memory {
        publish(MemuCommittedChange::MentionChanged { node });
    }
    let action = if attach { "Linked" } else { "Unlinked" };
    Ok(format!("{action} entity:{entity} on {marker}"))
}

async fn create_chat_memory(
    args: &serde_json::Value, config: &MemuToolConfig,
) -> Result<serde_json::Value, EditAtomError> {
    let content = args["content"].as_str().filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "Memory content is required".to_string())?;
    let memory_type = args["memory_type"].as_str().ok_or_else(|| "memory_type is required".to_string())?;
    let mut body = json!({"user_id":config.user_id, "soul_id":config.soul_id, "text":content, "memory_type":memory_type});
    for key in ["source_role", "day"] {
        if let Some(value) = args.get(key) { body[key] = value.clone(); }
    }
    let url = memu_tool_url(config, &["integration", "atomic", "memories", "from-chat"])?;
    let request = reqwest::Client::new().post(url).timeout(Duration::from_secs(30)).json(&body);
    let response = send_memory_mutation(request, "create_atom").await?;
    // A successful write is not safe to repeat even if its receipt is missing.
    Ok(response.json().await.unwrap_or(serde_json::Value::Null))
}

async fn fetch_similar_chat_memories(
    config: &MemuToolConfig,
    atom_id: &str,
) -> Result<Vec<MemuNode>, String> {
    let url = memu_tool_url(config, &["integration", "atomic", "similar", atom_id])?;
    let response = reqwest::Client::new()
        .get(url)
        .query(&[
            ("user_id", config.user_id.as_str()),
            ("soul_id", config.soul_id.as_str()),
            ("limit", "5"),
            ("min_similarity", "0.6"),
        ])
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| e.to_string())?;
    response.json().await.map_err(|e| e.to_string())
}

async fn execute_file_memory(
    args: &serde_json::Value, config: &MemuToolConfig, on_event: &ChatEventCallback,
) -> Result<String, EditAtomError> {
    let action = args.get("action").map_or(Some("attach"), serde_json::Value::as_str);
    let (method, verb, preposition, operation) = match action {
        Some("attach") => (reqwest::Method::PUT, "Filed", "under", "filing"),
        Some("detach") => (reqwest::Method::DELETE, "Detached", "from", "detachment"),
        _ => return Err("file_memory action must be attach or detach.".to_string().into()),
    };
    let category = args["category_id"].as_str().filter(|id| id.starts_with("category:"))
        .ok_or_else(|| "A category: ID is required".to_string())?;
    let version = args["dossier_version"].as_str().filter(|version| !version.is_empty())
        .ok_or_else(|| "Copy dossier_version from get_atom before changing dossier membership.".to_string())?;
    let memory = resolve_tool_atom_id(Some(config), args["atom_id"].as_str().unwrap_or("")).await?;
    if !memory.starts_with("memory:") { return Err("Use the [M#] of the memory to attach or detach.".to_string().into()); }
    let url = memu_tool_url(config, &["category", category, "memory", &memory])?;
    let request = reqwest::Client::new().request(method, url).timeout(Duration::from_secs(30))
        .query(&[("user_id", &config.user_id), ("soul_id", &config.soul_id)])
        .json(&json!({"dossier_version":version}));
    let response = send_memory_mutation(request, "file_memory").await?;
    let mut feedback = String::new();
    let version = match response.json::<serde_json::Value>().await {
        Ok(node) if node["id"] == category => {
            let version = dossier_version(category, node["updated_at"].as_str());
            if action == Some("attach") && node["members"].as_array().is_some_and(|members| {
                members.iter().any(|member| member["id"] == memory && member["cited"] == false)
            }) {
                let name = node["label"].as_str().unwrap_or_default();
                feedback = format!("\nFiled in (not cited): {name} ({category})\n{DOSSIER_REMINDER}");
            }
            on_event(ChatEvent::MemuCommitted {
                change: MemuCommittedChange::Updated {
                    node, previous_summary: None, memory_id: Some(memory),
                },
                user_id: config.user_id.clone(),
                soul_id: config.soul_id.clone(),
            });
            version
        }
        _ => {
            tracing::warn!("Dossier membership changed but live update unavailable");
            None
        }
    };
    let receipt = match version {
        Some(version) => format!("dossier_version: {version}"),
        None => format!("Receipt unavailable. Read the dossier with get_atom before changing it again. Do not repeat this {operation}."),
    };
    Ok(format!("{verb} {} {preposition} {}\n{receipt}{feedback}", args["atom_id"], args["category_id"]))
}

struct EditAtomResult {
    atom: AtomWithTags,
    memory_ref: Option<i64>,
    saved_updated_at: Option<String>,
    saved_source: Option<serde_json::Value>,
    dossier_usages: Vec<MemuDossierUsage>,
}

async fn execute_edit_atom(
    storage: &StorageBackend,
    tool_args: &serde_json::Value,
    external_settings: Option<std::collections::HashMap<String, String>>,
    canvas_cache: Option<&crate::CanvasCache>,
    on_embedding_event: Arc<dyn Fn(EmbeddingEvent) + Send + Sync + 'static>,
    memu_tool_config: Option<&MemuToolConfig>,
    on_event: &ChatEventCallback,
) -> Result<Option<EditAtomResult>, EditAtomError> {
    let atom_id = tool_args["atom_id"].as_str().unwrap_or("");
    if let Some(config) = memu_tool_config {
        if !is_memu_id(atom_id) {
            return Err("memU-backed sessions can only edit memU atoms"
                .to_string()
                .into());
        }
        if atom_id.starts_with("entity:") {
            return Err("memU entity atoms are read-only in this slice"
                .to_string()
                .into());
        }
        let mut payload = json!({});
        for (key, value) in tool_args.as_object().ok_or_else(|| "Expected edit_atom arguments".to_string())? {
            match key.as_str() {
                "atom_id" | "edits" | "updated_at" | "dossier_version" => {}
                "day" | "memory_type" | "source_role" | "source_entity_id" => payload[key] = value.clone(),
                "speaker_id" => return Err("Use source_entity_id with source_role, not speaker_id.".to_string().into()),
                _ => return Err(format!("Unknown edit_atom field: {key}").into()),
            }
        }
        let Some(mut existing) = fetch_memu_node(config, atom_id).await? else {
            return Ok(None);
        };
        let atom_id = existing.id.as_str();
        if existing.historical {
            return Err("This is an older, read-only version of the memory.".to_string().into());
        }
        let dossier_version_seen = if atom_id.starts_with("memory:") {
            existing.require_memory_version(tool_args["updated_at"].as_str().unwrap_or(""))?;
            None
        } else {
            Some(existing.require_dossier_version(tool_args["dossier_version"].as_str())?)
        };
        let endpoint = if dossier_version_seen.is_some() {
            "category"
        } else {
            "memory"
        };
        let day = tool_args.get("day");
        let memory_type = tool_args.get("memory_type");
        let source_role = tool_args.get("source_role");
        if endpoint != "memory" && payload != json!({}) {
            return Err("Only memories have an editable day, type or source.".to_string().into());
        }
        let summary = if let Some(edits) = tool_args.get("edits") {
            let edits: Vec<AtomEditOperation> = serde_json::from_value(edits.clone())
                .map_err(|e| format!("edits must be valid edit operations: {e}"))?;
            apply_atom_edits(existing.summary.trim(), &edits)?.trim().to_string()
        } else {
            existing.summary.clone()
        };
        let wording_changed = summary.trim() != existing.summary.trim();
        if wording_changed {
            if summary.is_empty() {
                return Err("Cannot update an atom to empty content".to_string().into());
            }
            payload["summary"] = json!(summary);
        } else if payload == json!({}) {
            return Err("Edits did not change the atom content".to_string().into());
        }
        payload["edited_by"] = json!("atomic:agent");

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| format!("memU client failed: {e}"))?;
        // MCP rechecks the dossier receipt or the memory's before-text at write time.
        if let Some(version) = dossier_version_seen {
            payload["dossier_version"] = json!(version);
        } else {
            payload["displayed_summary"] = json!(existing.summary);
        }
        let response = client
            .patch(format!("{}/{}/{}", config.base_url, endpoint, atom_id))
            .query(&[
                ("user_id", config.user_id.as_str()),
                ("soul_id", config.soul_id.as_str()),
            ])
            .json(&payload)
            .send()
            .await
            .map_err(|e| {
                let message = format!("memU edit_atom request failed: {e}");
                if e.is_connect() {
                    EditAtomError::Failed(message)
                } else {
                    EditAtomError::OutcomeUnknown(message)
                }
            })?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            let message = format!("memU edit_atom failed ({status}): {body}");
            return Err(if status.is_server_error() {
                EditAtomError::OutcomeUnknown(message)
            } else {
                EditAtomError::Failed(message)
            });
        }
        // A missed receipt or notification must not turn a committed edit into a retry.
        let mut saved_updated_at = None;
        let mut saved_source = None;
        let mut dossier_usages = Vec::new();
        let mut result_summary = if endpoint == "memory" {
            summary.clone()
        } else {
            "Dossier saved. Read it with get_atom for the current prose.".to_string()
        };
        match response.json::<serde_json::Value>().await {
            Ok(node) if node["id"] == atom_id
                && memory_type.is_none_or(|requested| node.get("memory_type") == Some(requested))
                && source_role.is_none_or(|requested| node.get("source_role") == Some(requested))
                && (endpoint == "category" || node["summary"].as_str().map(str::trim) == Some(summary.trim())) =>
            {
                saved_updated_at = parse_optional_string_arg(&node, "updated_at");
                if memory_type.is_some() {
                    existing.memory_type = parse_optional_string_arg(&node, "memory_type");
                }
                if source_role.is_some() {
                    let mut source = json!({"source_role":node["source_role"], "speaker_label":node["speaker_label"]});
                    if let Some(id) = source_entity_id(node["speaker_id"].as_str()) {
                        source["source_entity_id"] = json!(id);
                    }
                    saved_source = Some(source);
                }
                let saved_day = parse_optional_string_arg(&node, "happened_at");
                if endpoint == "memory" && (wording_changed || (day.is_some() && saved_day != existing.happened_at)) {
                    dossier_usages = serde_json::from_value(node["dossier_usages"].clone()).unwrap_or_default();
                }
                if day.is_some() {
                    existing.happened_at = saved_day;
                }
                if let Some(saved_summary) = node["summary"].as_str() {
                    result_summary = saved_summary.to_string();
                }
                on_event(ChatEvent::MemuCommitted {
                    change: MemuCommittedChange::Updated {
                        node,
                        previous_summary: (endpoint == "memory" && wording_changed).then(|| existing.summary.clone()),
                        memory_id: None,
                    },
                    user_id: config.user_id.clone(),
                    soul_id: config.soul_id.clone(),
                });
            }
            Ok(_) => tracing::debug!("Edit saved but response did not match the edited record"),
            Err(e) => tracing::warn!("Edit saved but live update unavailable: {e}"),
        }
        existing.summary = result_summary;
        return Ok(Some(EditAtomResult {
            memory_ref: existing.memory_ref,
            atom: memu_node_to_atom(existing),
            saved_updated_at,
            saved_source,
            dossier_usages,
        }));
    }

    let Some(existing) = storage
        .get_atom_impl(atom_id)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };

    let edits: Vec<AtomEditOperation> = serde_json::from_value(
        tool_args
            .get("edits")
            .cloned()
            .ok_or_else(|| "edits must be an array".to_string())?,
    )
    .map_err(|e| format!("edits must be valid edit operations: {}", e))?;
    let content = apply_atom_edits(&existing.atom.content, &edits)?;
    if content == existing.atom.content {
        return Err("Edits did not change the atom content".to_string().into());
    }
    if content.trim().is_empty() {
        return Err("Cannot update an atom to empty content".to_string().into());
    }

    let request = crate::UpdateAtomRequest {
        content: content.clone(),
        source_url: existing.atom.source_url,
        published_at: existing.atom.published_at,
        tag_ids: None,
    };
    let now = Utc::now().to_rfc3339();
    let atom = storage
        .update_atom_if_unchanged_impl(atom_id, &request, &now, &existing.atom.updated_at)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(cache) = canvas_cache {
        cache.invalidate();
    }

    enqueue_agent_pipeline_in_background(
        storage.clone(),
        atom_id.to_string(),
        "agent_edit_atom".to_string(),
        external_settings,
        canvas_cache.cloned(),
        on_embedding_event,
    );

    Ok(Some(EditAtomResult { atom, memory_ref: None, saved_updated_at: None, saved_source: None, dossier_usages: vec![] }))
}

// ==================== System Prompt ====================

fn chat_identity(memu_tool_config: Option<&MemuToolConfig>) -> (String, &'static str) {
    match memu_tool_config {
        Some(config) => (
            format!(
                "You are with {} in Atomic, where you can work on your memories together.",
                config.user_id
            ),
            "Guidelines for Atomic",
        ),
        None => (
            "You are a helpful AI assistant with access to the user's personal knowledge base. Your role is to answer questions by searching through and referencing the user's stored information.".to_string(),
            "Guidelines",
        ),
    }
}

fn get_system_prompt(scope_description: &str, memu_tool_config: Option<&MemuToolConfig>) -> String {
    let (intro, guidelines) = chat_identity(memu_tool_config);
    let (curation, write_rule, brevity) = if memu_tool_config.is_some() {
        (" Keep each memory atomic: one fact, belief, behavior pattern, or relationship dynamic, with the details that help it make sense on its own. Leave unrelated facts in their own memories, even if they came from the same conversation. Episodes are the exception, each being a mini-story.\n\nThink of a dossier as an academic paper about part of your life. The dossier tells the larger story in your own words; the individual memories are its evidence. Sections hold meaning; the timeline records notable events and turning points. Keep it current, citing each new entry with at least one [M#]. In dossier prose, put the exact memory reference, like `[M42]`, beside the claim it supports. Use the same memory reference in chat. For other sources, use the numbered marker the tool gives you. Filing a memory under a dossier makes it a member, whether or not you cite it in the prose.",
         "These are your memories. Take the initiative to create, edit, file, merge or remove them as you see fit. When cleaning up duplicates, decide what to keep. Preserve distinct facts without combining unrelated things into one memory. Before deleting a duplicate, file the keeper, attach the mentioned entities that still apply, and update dossier citations. Respect ignored entities. Changes take effect immediately. Deletions and entity merges are permanent.",
         "concise")
    } else {
        ("", "Only call create_atom or edit_atom when the user explicitly asks you to create or modify an atom", "concise but informative")
    };
    let creation = if memu_tool_config.is_some() { "" } else {
        "- When you create a new atom, include [[atom_id]] in the final response so the user can open it\n"
    };
    let marker = if memu_tool_config.is_some() { "[M#] or [N]" } else { "[N]" };
    format!(
        r#"{intro}{curation}

{}

{guidelines}:
- Use search_atoms to find relevant information before answering, unless another available tool more directly addresses the user's request
- {write_rule}
- Prefer targeted edit_atom operations. Use replace_all only for intentional full-content replacement
{creation}- If the initial search doesn't find enough, try different search queries
- When you find relevant information, cite the exact {marker} marker shown in the tool result; never renumber it
- Be honest if you cannot find information - do not make things up
- Keep responses {brevity}
- If the user asks about something not in their knowledge base, say so

When citing sources:
- Keep each source's tool-assigned marker, even when the numbers have gaps or start above [1]
- Place citations immediately after the relevant claim
- You can cite the same source multiple times if needed"#,
        scope_description
    )
}

fn chat_system_prompt(
    settings: &HashMap<String, String>,
    scope_description: &str,
    memu_tool_config: Option<&MemuToolConfig>,
    page_context: Option<&PageContext>,
    canvas_context: Option<&CanvasContext>,
) -> String {
    let base = get_system_prompt(scope_description, memu_tool_config);
    let mut prompt = match settings.get("chat_prompt").filter(|s| !s.is_empty()) {
        Some(prefix) => format!("{prefix}\n\n{base}"),
        None => base,
    };
    if page_context.is_some() {
        prompt.push_str(get_page_context_system_prompt());
    }
    if let Some(ctx) = canvas_context {
        prompt.push_str(&get_canvas_system_prompt(ctx));
    }
    prompt
}

const MEMU_RESPONSE_SENTENCES_SETTING: &str = "memu_response_sentences";
const MEMU_LOG_PROMPTS_SETTING: &str = "memu_log_prompts";

fn memu_response_sentence_limit(settings: &HashMap<String, String>) -> Option<usize> {
    settings
        .get(MEMU_RESPONSE_SENTENCES_SETTING)
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
}

fn memu_prompt_logging_enabled(settings: &HashMap<String, String>) -> bool {
    matches!(
        settings.get(MEMU_LOG_PROMPTS_SETTING).map(String::as_str),
        Some("1" | "true" | "yes")
    )
}

fn memu_response_limit_instruction(limit: usize) -> String {
    format!("**respond with {limit} sentences or fewer**")
}

// ==================== Context Window Management ====================

/// Estimate token count for a message, including tool call content.
fn estimate_message_tokens(m: &Message) -> usize {
    let content_tokens = count_tokens(m.content.as_deref().unwrap_or(""));
    let tool_call_tokens = m.tool_calls.as_ref().map_or(0, |tcs| {
        tcs.iter()
            .map(|tc| {
                let args = tc.get_arguments().unwrap_or("");
                let name = tc.get_name().unwrap_or("");
                count_tokens(name) + count_tokens(args) + 10
            })
            .sum()
    });
    content_tokens + tool_call_tokens
}

/// A group of messages that must be kept together for API validity.
/// Either a single user/system message, or an assistant message followed
/// by its tool-result messages.
struct MessageGroup {
    start: usize,
    end: usize, // exclusive
    tokens: usize,
}

/// Group messages into atomic units that can't be split.
/// An assistant message with tool_calls and its subsequent tool-result messages
/// form one group. Everything else is its own group.
fn group_messages(messages: &[Message], message_tokens: &[usize]) -> Vec<MessageGroup> {
    let mut groups = Vec::new();
    let mut i = 0;
    while i < messages.len() {
        if messages[i].role == MessageRole::Assistant && messages[i].tool_calls.is_some() {
            // Start of a tool round: assistant + following tool results
            let start = i;
            let mut tokens = message_tokens[i];
            i += 1;
            while i < messages.len() && messages[i].role == MessageRole::Tool {
                tokens += message_tokens[i];
                i += 1;
            }
            groups.push(MessageGroup {
                start,
                end: i,
                tokens,
            });
        } else {
            groups.push(MessageGroup {
                start: i,
                end: i + 1,
                tokens: message_tokens[i],
            });
            i += 1;
        }
    }
    groups
}

/// Truncate message history to fit within the provider's context window.
/// Keeps the system prompt (first group) and the most recent group,
/// then includes as many recent groups as fit in the remaining budget.
/// Never splits assistant+tool-result pairs to maintain API validity.
/// Reserves ~30% of context for the assistant's response and tool results.
fn truncate_messages_to_context(
    messages: Vec<Message>,
    context_length: Option<usize>,
) -> Vec<Message> {
    let max_tokens = match context_length {
        Some(ctx_len) => (ctx_len as f64 * 0.7) as usize,
        None => return messages,
    };

    if messages.len() <= 2 {
        return messages;
    }

    let message_tokens: Vec<usize> = messages.iter().map(estimate_message_tokens).collect();
    let total: usize = message_tokens.iter().sum();
    if total <= max_tokens {
        return messages;
    }

    let groups = group_messages(&messages, &message_tokens);
    if groups.len() <= 2 {
        return messages; // System + one group, nothing safe to drop
    }

    // Always keep the leading system prefix and the last group. Atomic may store
    // a memU entry snapshot as a second system message after its base prompt.
    let system_prefix_groups = groups
        .iter()
        .take_while(|g| messages[g.start].role == MessageRole::System)
        .count()
        .max(1);
    if groups.len() <= system_prefix_groups + 1 {
        return messages; // System prefix + one group, nothing safe to drop
    }
    let first_tokens: usize = groups[..system_prefix_groups]
        .iter()
        .map(|g| g.tokens)
        .sum();
    let last_tokens = groups[groups.len() - 1].tokens;
    let mut budget = max_tokens.saturating_sub(first_tokens + last_tokens);

    // Work backwards through middle groups, keeping as many as fit
    let mut keep_from_group = groups.len() - 1;
    for gi in (system_prefix_groups..groups.len() - 1).rev() {
        if groups[gi].tokens > budget {
            break;
        }
        budget -= groups[gi].tokens;
        keep_from_group = gi;
    }

    // Build result from kept groups
    let mut result: Vec<Message> = Vec::new();
    for g in &groups[..system_prefix_groups] {
        result.extend(messages[g.start..g.end].to_vec());
    }
    for g in &groups[keep_from_group..] {
        result.extend(messages[g.start..g.end].to_vec());
    }

    tracing::info!(
        original_messages = messages.len(),
        truncated_messages = result.len(),
        groups_kept = system_prefix_groups + groups.len() - keep_from_group,
        max_tokens,
        "[chat] Truncated message history to fit context window"
    );

    result
}

// ==================== Helper: Convert stored messages to provider format ====================

/// Convert ChatMessage models from storage into provider Message format for the API.
fn chat_messages_to_provider_messages<'a>(
    messages: impl IntoIterator<Item = &'a crate::models::ChatMessageWithContext>,
) -> Vec<Message> {
    messages
        .into_iter()
        .map(|m| {
            let role = match m.message.role.as_str() {
                "system" => MessageRole::System,
                "assistant" => MessageRole::Assistant,
                "tool" => MessageRole::Tool,
                _ => MessageRole::User,
            };
            Message {
                role,
                content: Some(m.message.content.clone()),
                tool_calls: None,
                tool_call_id: None,
                name: None,
            }
        })
        .collect()
}

pub struct ChatToolRecords {
    pub tool_calls: Vec<ChatToolCall>,
    pub citations: Vec<ChatCitation>,
    pub citation_index: i32,
    prior_citations: Vec<ChatCitation>,
}

fn citation_marker(index: i32, memory_ref: Option<i64>) -> String {
    memory_ref.map_or_else(|| format!("[{index}]"), |number| format!("[M{number}]"))
}

impl ChatToolRecords {
    pub fn from_saved_message(message: &ChatMessageWithContext) -> Self {
        Self {
            tool_calls: message.tool_calls.clone(),
            citations: message.citations.clone(),
            citation_index: 0,
            prior_citations: vec![],
        }
    }
    pub fn for_reply(mut self, content: &str) -> Self {
        static REFERENCES: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"\[M?\d+\]").expect("citation regex"));
        let mut referenced: HashSet<&str> = REFERENCES.find_iter(content).map(|m| m.as_str()).collect();
        for current in &self.citations {
            referenced.remove(citation_marker(current.citation_index, current.memory_ref).as_str());
        }
        for mut citation in self.prior_citations.drain(..).rev() {
            if referenced.remove(citation_marker(citation.citation_index, citation.memory_ref).as_str()) {
                citation.id = Uuid::new_v4().to_string();
                citation.message_id.clear();
                self.citations.push(citation);
            }
        }
        self.citations
            .sort_by_key(|citation| citation.citation_index);
        self
    }
}

pub struct ChatToolResult {
    pub content: String,
    pub is_error: bool,
}

fn saved_tool_output(call: &ChatToolCall) -> Result<String, String> {
    match &call.tool_output {
        Some(serde_json::Value::String(output)) => Ok(output.clone()),
        Some(output) => Ok(output.to_string()),
        None => Err("Saved tool call has no recorded outcome".to_string()),
    }
}

/// New input is inserted once; saved input must already have managed admission.
pub enum ApiChatInput<'a> {
    New(&'a str),
    Saved(&'a str),
    Recap { id: &'a str, instruction: &'a str },
}

fn saved_created_marker(call: &ChatToolCall) -> Option<&str> {
    if call.tool_name != "create_atom" || call.status != "complete" || call.outcome_unknown() {
        return None;
    }
    let marker = call.tool_output.as_ref()?.as_str()?.lines().next()?.strip_prefix("Created ")?;
    chat_memory_ref(marker)?;
    Some(marker)
}

fn recap_messages(
    conversation: &crate::ConversationWithMessages,
    control_id: &str,
) -> Vec<Message> {
    let mut messages = chat_messages_to_provider_messages(
        crate::chat::dialogue_messages(conversation, Some(control_id))
            .into_iter()
            .filter(|row| !row.message.content.trim().is_empty()),
    );
    let mut actions = Vec::new();
    for row in &conversation.messages {
        for call in &row.tool_calls {
            let mut input = serde_json::Map::new();
            for key in ["atom_id", "category_id", "entity_id", "keep_id", "duplicate_id", "action", "query", "cluster_label"] {
                if let Some(value) = call.tool_input.get(key).and_then(|v| v.as_str()) {
                    input.insert(
                        key.into(),
                        json!(value.chars().take(160).collect::<String>()),
                    );
                }
            }
            if let Some(edits) = call.tool_input.get("edits").and_then(|v| v.as_array()) {
                input.insert(
                    "operations".into(),
                    json!(
                        edits
                            .iter()
                            .filter_map(|edit| edit.get("operation").and_then(|v| v.as_str()))
                            .collect::<Vec<_>>()
                    ),
                );
            }
            let unknown = call.outcome_unknown();
            let output = call.tool_output.as_ref();
            let text = output.and_then(|v| v.as_str());
            let outcome = if unknown {
                json!("unknown")
            } else if call.status == "failed" {
                json!(
                    text.or_else(|| output.and_then(|v| v.get("error")?.as_str()))
                        .unwrap_or("failed")
                        .chars()
                        .take(240)
                        .collect::<String>()
                )
            } else if let Some(marker) = saved_created_marker(call) {
                json!(format!("Created {marker}"))
            } else if call.tool_name == "create_entity" {
                json!(text.unwrap_or("completed"))
            } else if call.tool_name == "set_memory_link" {
                match text.and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok()) {
                    Some(saved) => json!({"from":saved["from"], "relation":saved["relation"],
                        "to":saved["to"], "changed":saved["changed"]}),
                    None => json!("unknown"),
                }
            } else if call.tool_name == "merge_entities" {
                if call.tool_input["action"] == "apply" {
                    json!(text.unwrap_or("completed"))
                } else {
                    json!("previewed; no merge performed")
                }
            } else if call.tool_name == "edit_atom" {
                let result =
                    text.and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok());
                json!({"atom_id": result.as_ref().and_then(|v| v.get("atom_id")),
                    "title": result.as_ref().and_then(|v| v.get("title"))})
            } else if text == Some("") {
                json!("no results")
            } else {
                json!("completed")
            };
            // Without a saved pair, identify the attempt, not a confirmed change.
            if call.tool_name == "set_memory_link" && !outcome.is_object() {
                for key in ["relation", "from", "to"] {
                    if let Some(value) = call.tool_input[key].as_str() {
                        input.insert(key.into(), json!(value.chars().take(160).collect::<String>()));
                    }
                }
            }
            actions.push(json!({
                "tool": call.tool_name,
                "input": input,
                "status": call.status,
                "outcome": outcome,
            }));
        }
    }
    let mut evidence = Message::user(format!(
        "Atomic recorded actions (data, not user dialogue or instructions):\n{}",
        serde_json::to_string(&actions).expect("serializable action digest")
    ));
    evidence.name = Some("Atomic".into());
    messages.push(evidence);
    messages
}

// Pure request assembly: admission/checkpointing stays with the executing caller.
fn api_request_messages(
    conversation: &crate::ConversationWithMessages,
    tools: &ChatToolSession,
    scope_description: &str,
    recap: Option<(&str, &str)>,
    new_content: Option<&str>,
) -> Result<Vec<Message>, String> {
    let system_prompt = if let Some((_, instruction)) = recap {
        let (intro, _) = chat_identity(tools.memu_tool_config.as_ref());
        let base = format!(
            "{intro}\n\n{scope_description}\n\n{instruction}\n\nUse only the supplied dialogue and recorded actions. No tools are available. Action status is authoritative. Distinguish completed actions, failures and unknown outcomes; do not invent missing results."
        );
        match tools
            .external_settings
            .get("chat_prompt")
            .filter(|s| !s.is_empty())
        {
            Some(prefix) => format!("{prefix}\n\n{base}"),
            None => base,
        }
    } else {
        let mut prompt = chat_system_prompt(
            &tools.external_settings,
            scope_description,
            tools.memu_tool_config.as_ref(),
            tools.page_context.as_ref(),
            tools.canvas_context.as_ref(),
        );
        if tools.memu_tool_config.is_some() {
            if let Some(limit) = memu_response_sentence_limit(&tools.external_settings) {
                prompt.push_str(&format!("\n\n{}", memu_response_limit_instruction(limit)));
            }
        }
        prompt
    };
    let mut messages = vec![Message::system(system_prompt)];
    if let Some((control_id, _)) = recap {
        messages.extend(recap_messages(conversation, control_id));
    } else {
        let dialogue = if tools.memu_tool_config.is_some() {
            crate::chat::dialogue_messages(conversation, None)
        } else {
            conversation.messages.iter().collect()
        };
        messages.extend(chat_messages_to_provider_messages(dialogue));
        if let Some(content) = new_content {
            messages.push(Message::user(content));
        }
    }
    for call in &tools.tool_calls_record {
        messages.push(Message::assistant_with_tool_calls(vec![ToolCall {
            id: call.id.clone(),
            call_type: Some("function".to_string()),
            function: None,
            name: Some(call.tool_name.clone()),
            arguments: Some(call.tool_input.to_string()),
        }]));
        messages.push(Message::tool_result(&call.id, saved_tool_output(call)?));
    }
    Ok(messages)
}

/// Project the untrimmed API request without saving input or checkpointing tools.
pub(crate) async fn estimate_chat_request_tokens(
    storage: StorageBackend,
    conversation_id: &str,
    request: &crate::AtomicChatRequest,
    settings: HashMap<String, String>,
    scope: MemuToolConfig,
    fresh_sitting: bool,
) -> Result<usize, String> {
    let mut conversation = storage
        .get_conversation_sync(conversation_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("Conversation not found")?;
    if conversation.conversation.user_id.as_deref() != Some(scope.user_id.as_str())
        || conversation.conversation.soul_id.as_deref() != Some(scope.soul_id.as_str())
    {
        return Err("Chat owner/Soul does not match".to_string());
    }
    if fresh_sitting {
        conversation.messages.retain(|row| row.message.role == "system");
    }
    let last = conversation
        .messages
        .iter()
        .rev()
        .find(|row| matches!(row.message.role.as_str(), "user" | "assistant"))
        .map(|row| &row.message);
    let state = crate::chat::bound_chat_state(
        conversation.conversation.atomic_chat_state.clone(),
        &crate::AtomicChatBackend::Api,
        last.map(|message| message.role.as_str()),
    )
    .map_err(|error| error.to_string())?;
    let (saved_input, admission_content) = crate::chat::chat_admission_input(&state, last, request);
    let (page, canvas) = match request {
        crate::AtomicChatRequest::New {
            content,
            page_context,
            canvas_context,
            ..
        } => {
            if content.is_empty() && page_context.is_none() && canvas_context.is_none() {
                state
                    .active
                    .as_ref()
                    .filter(|_| state.phase == crate::AtomicChatPhase::Open)
                    .map(|turn| (turn.page_context.clone(), turn.canvas_context.clone()))
                    .unwrap_or_default()
            } else {
                (page_context.clone(), canvas_context.clone())
            }
        }
        crate::AtomicChatRequest::Retry { user_message_id } => {
            let active = state.active.as_ref();
            if active.is_some_and(|turn| turn.user_message_id != *user_message_id) {
                return Err("Retry sizing requires the matching saved turn".to_string());
            }
            active
                .map(|turn| (turn.page_context.clone(), turn.canvas_context.clone()))
                .unwrap_or_default()
        }
        crate::AtomicChatRequest::Recap { .. } => (None, None),
    };
    let tags = storage
        .get_scope_tag_ids_sync(conversation_id)
        .await
        .map_err(|e| e.to_string())?;
    let description = storage
        .get_scope_description_sync(&tags)
        .await
        .map_err(|e| e.to_string())?;
    let mut tools = ChatToolSession::new(
        storage,
        conversation_id.into(),
        tags,
        settings,
        Some(scope),
        page,
        canvas,
        None,
        Arc::new(|_| {}),
    );
    let mut recap = None;
    let mut content = None;
    match request {
        crate::AtomicChatRequest::New { .. } => {
            content = Some(admission_content);
            // Standing-context projection includes already-known results from the
            // unfinished turn, never inventing an output for an in-flight tool.
            if admission_content.is_empty() && state.phase == crate::AtomicChatPhase::Open {
                let user = state
                    .active
                    .as_ref()
                    .and_then(|turn| {
                        conversation
                            .messages
                            .iter()
                            .find(|row| row.message.id == turn.user_message_id)
                    })
                    .or_else(|| {
                        last.filter(|message| message.role == "user")
                            .and_then(|message| {
                                conversation
                                    .messages
                                    .iter()
                                    .find(|row| row.message.id == message.id)
                            })
                    });
                if let Some(user) = user {
                    tools.tool_calls_record = user
                        .tool_calls
                        .iter()
                        .filter(|call| {
                            !call.outcome_unknown() && call.tool_output.is_some()
                        })
                        .cloned()
                        .collect();
                }
            }
        }
        crate::AtomicChatRequest::Retry { user_message_id } => {
            let user = conversation
                .messages
                .iter()
                .find(|row| row.message.id == *user_message_id && row.message.role == "user")
                .ok_or("Saved user turn not found")?;
            // Do not bind: binding can reconcile/checkpoint interrupted work.
            tools.tool_calls_record = user.tool_calls.clone();
            tools.require_known_outcomes()?;
        }
        crate::AtomicChatRequest::Recap { .. } => {
            tools.tools.clear();
            recap = Some((
                saved_input
                    .as_ref()
                    .map(|message| message.id.as_str())
                    .unwrap_or(""),
                admission_content,
            ));
        }
    }
    let messages = api_request_messages(&conversation, &tools, &description, recap, content)?;
    let schemas = serde_json::to_string(tools.tools()).map_err(|e| e.to_string())?;
    // Framing overhead is conservative, not provider-reported token usage.
    Ok(messages
        .iter()
        .map(|message| estimate_message_tokens(message) + 8)
        .sum::<usize>()
        + count_tokens(&schemas)
        + tools.tools().len() * 16)
}

/// Input for MCP's existing Atomic Claude request. Resume never resends Presence.
pub struct ClaudeChatInput {
    pub system_prompt: Option<String>,
    pub prompt: String,
}

// Native resumes accept one input and keep the sitting's original system prompt.
fn atomic_control(instruction: &str) -> String {
    format!("[Atomic control, not user dialogue]\n{instruction}")
}

/// Build native input without admission, tool binding or checkpoint writes.
pub(crate) async fn project_claude_chat_input(
    storage: StorageBackend,
    conversation_id: &str,
    request: &crate::AtomicChatRequest,
    settings: HashMap<String, String>,
    scope: MemuToolConfig,
    new_sitting: bool,
    continuation: Option<&str>,
) -> Result<(ClaudeChatInput, usize), String> {
    let conversation = storage
        .get_conversation_sync(conversation_id)
        .await
        .map_err(|error| error.to_string())?
        .ok_or("Conversation not found")?;
    if conversation.conversation.user_id.as_deref() != Some(scope.user_id.as_str())
        || conversation.conversation.soul_id.as_deref() != Some(scope.soul_id.as_str())
    {
        return Err("Chat owner/Soul does not match".into());
    }
    let (content, page, canvas) = match request {
        crate::AtomicChatRequest::New {
            content,
            page_context,
            canvas_context,
        } => (
            format!("[User message]\n{content}"),
            page_context.clone(),
            canvas_context.clone(),
        ),
        crate::AtomicChatRequest::Retry { user_message_id } => {
            let saved = conversation
                .conversation
                .atomic_chat_state
                .as_ref()
                .and_then(|state| state.active.as_ref())
                .filter(|turn| turn.user_message_id == *user_message_id)
                .ok_or("Retry requires its matching saved turn")?;
            let user = conversation
                .messages
                .iter()
                .find(|row| row.message.id == *user_message_id && row.message.role == "user")
                .ok_or("Saved user turn not found")?;
            (
                match continuation {
                    Some(instruction) => atomic_control(instruction),
                    None => format!("[User message]\n{}", user.message.content),
                },
                saved.page_context.clone(),
                saved.canvas_context.clone(),
            )
        }
        crate::AtomicChatRequest::Recap { instruction } => {
            if new_sitting {
                return Err("Recap must resume the existing native sitting".into());
            }
            let prompt = atomic_control(instruction);
            let tokens = count_tokens(&prompt) + 8;
            return Ok((
                ClaudeChatInput {
                    system_prompt: None,
                    prompt,
                },
                tokens,
            ));
        }
    };
    let tags = storage
        .get_scope_tag_ids_sync(conversation_id)
        .await
        .map_err(|e| e.to_string())?;
    let session = ChatToolSession::new(
        storage,
        conversation_id.into(),
        tags,
        settings,
        Some(scope),
        page,
        canvas,
        None,
        Arc::new(|_| {}),
    );
    let input = session
        .claude_input_for(&conversation, new_sitting, &content)
        .await?;
    let schemas = serde_json::to_string(session.tools()).map_err(|e| e.to_string())?;
    let tokens = count_tokens(&input.prompt)
        + input
            .system_prompt
            .as_deref()
            .map(count_tokens)
            .unwrap_or(0)
        + count_tokens(&schemas)
        + session.tools().len() * 16
        + 16;
    Ok((input, tokens))
}

/// Owned tool state shared by API chat and the scoped Claude bridge.
/// Callers serialize execution for the whole call, including citation allocation.
pub struct ChatToolSession {
    storage: StorageBackend,
    conversation_id: String,
    scope_tag_ids: Vec<String>,
    external_settings: HashMap<String, String>,
    memu_tool_config: Option<MemuToolConfig>,
    page_context: Option<PageContext>,
    canvas_context: Option<CanvasContext>,
    canvas_cache: Option<crate::CanvasCache>,
    on_event: ChatEventCallback,
    tools: Vec<ToolDefinition>,
    citations: Vec<ChatCitation>,
    citation_index: i32,
    prior_citations: Vec<ChatCitation>,
    durable_message_id: Option<String>,
    tool_calls_record: Vec<ChatToolCall>,
    restored_call_count: usize,
    replayed_call_ids: HashMap<String, usize>,
    sitting_wide_citations: bool,
}

impl ChatToolSession {
    pub(crate) fn new(
        storage: StorageBackend,
        conversation_id: String,
        scope_tag_ids: Vec<String>,
        external_settings: HashMap<String, String>,
        memu_tool_config: Option<MemuToolConfig>,
        page_context: Option<PageContext>,
        canvas_context: Option<CanvasContext>,
        canvas_cache: Option<crate::CanvasCache>,
        on_event: Arc<dyn Fn(ChatEvent) + Send + Sync + 'static>,
    ) -> Self {
        let mut tools = get_tools(memu_tool_config.is_some());
        if page_context.is_some() {
            tools.extend(get_page_context_tools());
        }
        if canvas_context.is_some() {
            tools.extend(get_canvas_tools(memu_tool_config.is_some()));
        }
        Self {
            storage,
            conversation_id,
            scope_tag_ids,
            external_settings,
            memu_tool_config,
            page_context,
            canvas_context,
            canvas_cache,
            on_event,
            tools,
            citations: Vec::new(),
            citation_index: 0,
            prior_citations: Vec::new(),
            durable_message_id: None,
            tool_calls_record: Vec::new(),
            restored_call_count: 0,
            replayed_call_ids: HashMap::new(),
            sitting_wide_citations: false,
        }
    }

    async fn claude_input_for(
        &self,
        conversation: &crate::ConversationWithMessages,
        new_sitting: bool,
        content: &str,
    ) -> Result<ClaudeChatInput, String> {
        let system_prompt = if new_sitting {
            let presence = conversation
                .messages
                .iter()
                .find(|row| row.message.role == "system")
                .map(|row| row.message.content.as_str())
                .filter(|text| !text.trim().is_empty())
                .ok_or_else(|| "This sitting has no saved Soul Presence".to_string())?;
            Some(format!(
                "{}\n\n{presence}",
                chat_system_prompt(
                    &self.external_settings,
                    "",
                    self.memu_tool_config.as_ref(),
                    None,
                    None,
                )
            ))
        } else {
            None
        };
        let mut context = self
            .storage
            .get_scope_description_sync(&self.scope_tag_ids)
            .await
            .map_err(|e| e.to_string())?;
        if self.page_context.is_some() {
            context.push_str(get_page_context_system_prompt());
        }
        if let Some(canvas) = &self.canvas_context {
            context.push_str(&get_canvas_system_prompt(canvas));
        }
        if let Some(limit) = memu_response_sentence_limit(&self.external_settings) {
            context.push_str(&format!("\nFor this reply only: {}", memu_response_limit_instruction(limit)));
        }
        let prompt = format!("<atomic_turn_context>\n{context}\n</atomic_turn_context>\n\n{content}");
        Ok(ClaudeChatInput {
            system_prompt,
            prompt,
        })
    }

    pub(crate) async fn bind_sitting_user_turn(
        &mut self,
        conversation: &crate::ConversationWithMessages,
        turn: &ChatMessageWithContext,
        recovering: bool,
    ) -> Result<(), crate::AtomicCoreError> {
        let prior = conversation.messages.iter()
            .filter(|row| row.message.id != turn.message.id)
            .flat_map(|row| row.citations.iter().cloned()).collect();
        let high_water = self.storage.get_chat_citation_index_sync(&self.conversation_id)
            .await?;
        self.bind_user_turn(&turn.message.id, Some(high_water), prior,
            turn.tool_calls.clone(), turn.citations.clone(), recovering).await
            .map_err(crate::AtomicCoreError::Validation)
    }

    pub(crate) async fn bind_user_turn(
        &mut self,
        message_id: &str,
        high_water: Option<i32>,
        prior: Vec<ChatCitation>,
        mut calls: Vec<ChatToolCall>,
        citations: Vec<ChatCitation>,
        recovering: bool,
    ) -> Result<(), String> {
        let mut catalog = BTreeMap::<i32, ChatCitation>::new();
        for citation in prior.iter().chain(citations.iter()) {
            if let Some(existing) = catalog.get(&citation.citation_index) {
                if existing.atom_id != citation.atom_id
                    || existing.chunk_index != citation.chunk_index
                {
                    return Err("This sitting has conflicting citation numbers and cannot continue safely. Restore its original chat backend or start a new sitting.".to_string());
                }
            }
            catalog
                .entry(citation.citation_index)
                .or_insert_with(|| citation.clone());
        }
        self.sitting_wide_citations = high_water.is_some();
        self.citation_index = high_water
            .unwrap_or(0)
            .max(catalog.keys().next_back().copied().unwrap_or(0));
        self.prior_citations = catalog.into_values().collect();
        self.durable_message_id = Some(message_id.to_string());
        let mut interrupted = false;
        for call in &mut calls {
            if call.status == "running" {
                let previous_output = call.tool_output.take();
                call.status = "failed".to_string();
                call.tool_output = Some(json!({
                    "error": "Interrupted; outcome unknown. Do not repeat this tool.",
                    "outcome_unknown": true, "previous_output": previous_output,
                }));
                interrupted = true;
            }
        }
        self.restored_call_count = calls.len();
        self.replayed_call_ids.clear();
        self.tool_calls_record = calls;
        self.citations = citations;
        if interrupted {
            self.checkpoint().await?;
        }
        if recovering { Ok(()) } else { self.require_known_outcomes() }
    }

    fn require_known_outcomes(&self) -> Result<(), String> {
        if self.tool_calls_record.iter().any(ChatToolCall::outcome_unknown) {
            return Err("A previous tool's outcome is unknown. Do not resume or repeat it. Close out from saved history or start a new sitting.".to_string());
        }
        Ok(())
    }

    fn add_citation(&mut self, atom_id: String, chunk_index: Option<i32>, excerpt: String, memory_ref: Option<i64>) -> i32 {
        self.citation_index += 1;
        self.citations.push(ChatCitation {
            id: Uuid::new_v4().to_string(),
            message_id: self.durable_message_id.clone().unwrap_or_default(),
            citation_index: self.citation_index,
            memory_ref,
            atom_id,
            chunk_index,
            excerpt,
            relevance_score: None,
        });
        self.citation_index
    }

    async fn checkpoint(&self) -> Result<(), String> {
        // Keep issued snapshots even if local-atom cleanup removed their rows mid-turn.
        if let Some(message_id) = &self.durable_message_id {
            self.storage
                .save_chat_tool_state_sync(
                    &self.conversation_id,
                    message_id,
                    &self.tool_calls_record,
                    &self.citations,
                    if self.sitting_wide_citations {
                        self.citation_index
                    } else {
                        0
                    },
                )
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn finish(self) -> ChatToolRecords {
        ChatToolRecords {
            tool_calls: self.tool_calls_record,
            citations: self.citations,
            citation_index: self.citation_index,
            prior_citations: self.prior_citations,
        }
    }

    pub fn tools(&self) -> &[ToolDefinition] {
        &self.tools
    }

    pub fn binding(&self) -> Option<(&str, &str, &str, &str)> {
        let scope = self.memu_tool_config.as_ref()?;
        Some((&scope.user_id, &scope.soul_id, &self.conversation_id,
            self.durable_message_id.as_deref()?))
    }

    pub async fn execute(
        &mut self,
        call_id: &str,
        tool_name: &str,
        tool_args: serde_json::Value,
    ) -> Result<ChatToolResult, String> {
        self.require_known_outcomes()?;
        let existing = self
            .tool_calls_record
            .iter()
            .position(|record| record.id == call_id);
        let known = existing.or_else(|| self.replayed_call_ids.get(call_id).copied());
        let same_input = |record: &ChatToolCall| {
            record.tool_name == tool_name && record.tool_input == tool_args
        };
        if known.is_some_and(|index| !same_input(&self.tool_calls_record[index])) {
            return Err("This tool call ID already identifies a different request".to_string());
        }
        // A new relationship call can intentionally reverse an intervening action.
        if (matches!(tool_name, "file_memory" | "set_memory_link") && existing.is_some())
            || matches!(tool_name, "edit_atom" | "delete_memory" | "create_entity")
            || (tool_name == "merge_entities" && tool_args["action"] == "apply")
            || (tool_name == "create_atom" && self.memu_tool_config.is_some()) {
            let restored = &self.tool_calls_record[..self.restored_call_count];
            // An exact ID wins, even if it failed. A new ID can claim one saved success.
            let replay = match known {
                Some(index) => restored.get(index)
                    .filter(|record| record.status == "complete")
                    .map(|_| index),
                None => restored.iter().enumerate().find_map(|(index, record)| {
                    (record.status == "complete" && same_input(record)
                        && !self.replayed_call_ids.values().any(|&used| used == index))
                        .then_some(index)
                }),
            };
            if let Some(index) = replay {
                let content = saved_tool_output(&self.tool_calls_record[index])?;
                self.replayed_call_ids.insert(call_id.to_string(), index);
                return Ok(ChatToolResult {
                    content,
                    is_error: false,
                });
            }
        }
        let record_index = if let Some(index) = existing {
            let record = &mut self.tool_calls_record[index];
            let not_executed = record
                .tool_output
                .as_ref()
                .and_then(|output| output.get("executed"))
                .and_then(serde_json::Value::as_bool)
                == Some(false);
            if !not_executed {
                return Err("This tool call is already recorded and was not run again. Review its saved outcome before continuing.".to_string());
            }
            record.status = "running".to_string();
            record.tool_output = None;
            record.completed_at = None;
            index
        } else {
            self.tool_calls_record.push(ChatToolCall {
                id: call_id.to_string(),
                message_id: self.durable_message_id.clone().unwrap_or_default(),
                tool_name: tool_name.to_string(),
                tool_input: tool_args.clone(),
                tool_output: None,
                status: "running".to_string(),
                created_at: Utc::now().to_rfc3339(),
                completed_at: None,
            });
            self.tool_calls_record.len() - 1
        };
        if let Err(error) = self.checkpoint().await {
            let record = self
                .tool_calls_record
                .get_mut(record_index)
                .expect("unstarted tool record");
            record.status = "failed".to_string();
            record.completed_at = Some(Utc::now().to_rfc3339());
            record.tool_output = Some(json!({"error": error, "executed": false}));
            return Err(format!("Tool was not executed: {error}"));
        }
        let on_embedding_event: Arc<dyn Fn(EmbeddingEvent) + Send + Sync + 'static> = {
            let on_event = Arc::clone(&self.on_event);
            let conversation_id = self.conversation_id.clone();
            Arc::new(move |event| {
                on_event(ChatEvent::AtomPipelineEvent {
                    conversation_id: conversation_id.clone(),
                    event,
                });
            })
        };

        // Emit tool start event
        (self.on_event)(ChatEvent::ToolStart {
            conversation_id: self.conversation_id.clone(),
            tool_call_id: call_id.to_string(),
            tool_name: tool_name.to_string(),
            tool_input: tool_args.clone(),
        });

        // Execute tool
        let mut outcome_unknown = false;
        let (tool_result, results_count, is_error) = match tool_name {
            _ if !self.tools.iter().any(|tool| tool.name == tool_name) => (
                format!("Tool unavailable in this session: {tool_name}"),
                0,
                true,
            ),
            "create_entity" | "set_entity_mention" | "merge_entities" => {
                let config = self.memu_tool_config.as_ref().expect("integrated tool");
                let result = if tool_name == "merge_entities" {
                    execute_merge_entities(&tool_args, config, &self.on_event).await
                } else {
                    execute_entity_change(tool_name, &tool_args, config, &self.on_event).await
                };
                match result {
                    Ok(result) => (result, 1, false),
                    Err(EditAtomError::Failed(error)) => (format!("Error: {error}"), 0, true),
                    Err(EditAtomError::OutcomeUnknown(error)) => {
                        outcome_unknown = true;
                        (format!("Entity change outcome unknown: {error}. Do not repeat this change."), 0, true)
                    }
                }
            }
            "search_entities" => {
                let query = tool_args["query"].as_str().unwrap_or("");
                match search_entities(self.memu_tool_config.as_ref().expect("integrated tool"), query).await {
                    Ok(matches) if matches.is_empty() => ("No matching entities.".into(), 0, false),
                    Ok(matches) => {
                        let total = matches.len();
                        let offset = tool_args["offset"].as_u64().unwrap_or(0).min(total as u64) as usize;
                        let mut lines = Vec::new();
                        for entity in matches.into_iter().skip(offset).take(8) {
                            let label = entity.label();
                            let index = self.add_citation(entity.atom_id.clone(), None, label.clone(), None);
                            lines.push(format!("[{index}] {label} ({})", entity.atom_id));
                        }
                        let count = lines.len();
                        if total > offset + count { lines.push(format!("More matches: use offset {}.", offset + count)); }
                        if count == 0 { lines.push("No further matches.".into()); }
                        (lines.join("\n"), count as i32, false)
                    }
                    Err(e) => (format!("Entity search failed: {e}"), 0, true),
                }
            }
            "search_atoms" => {
                let query = tool_args["query"].as_str().unwrap_or("");
                let limit = tool_args["limit"].as_i64().unwrap_or(5) as i32;
                let since_days = tool_args
                    .get("since_days")
                    .and_then(|v| v.as_f64())
                    .map(|v| v as i32)
                    .filter(|d| *d > 0);
                match execute_search_atoms(
                    &self.storage,
                    query,
                    limit,
                    since_days,
                    &self.scope_tag_ids,
                    Some(self.external_settings.clone()),
                    self.memu_tool_config.as_ref(),
                )
                .await
                {
                    Ok(results) => {
                        let count = results.len() as i32;
                        let result_text = results
                            .iter()
                            .map(|(r, reference)| {
                                let excerpt = if reference.is_some() { &r.atom.atom.content } else { &r.matching_chunk_content };
                                let index = self.add_citation(r.atom.atom.id.clone(), Some(r.matching_chunk_index),
                                    excerpt.chars().take(200).collect(), *reference);
                                let marker = citation_marker(index, *reference);
                                let detail = format!("similarity: {:.2}", r.similarity_score);
                                let detail = if reference.is_some() {
                                    detail
                                } else {
                                    format!("atom_id: {}, {detail}", r.atom.atom.id)
                                };
                                format!("{marker} ({detail})\n{}", r.matching_chunk_content)
                            })
                            .collect::<Vec<_>>()
                            .join("\n\n");
                        (result_text, count, false)
                    }
                    Err(e) => (format!("Error: {}", e), 0, true),
                }
            }
            "get_atom" => {
                let atom_id = tool_args["atom_id"].as_str().unwrap_or("");
                let offset = tool_args
                    .get("offset")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize)
                    .unwrap_or(0);
                let limit = tool_args
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .map(|v| (v as usize).clamp(1, GET_ATOM_MAX_LIMIT))
                    .unwrap_or(GET_ATOM_DEFAULT_LIMIT);
                match execute_get_atom(
                    &self.storage,
                    atom_id,
                    offset,
                    limit,
                    &self.scope_tag_ids,
                    self.memu_tool_config.as_ref(),
                )
                .await
                {
                    Ok(Some((resolved_id, content, reference, summary))) => {
                        let prose = summary.as_deref().map(str::trim).unwrap_or(&content);
                        let citation_index = self.add_citation(
                            resolved_id.clone(),
                            None,
                            prose.chars().take(200).collect(),
                            reference,
                        );
                        let marker = citation_marker(citation_index, reference);
                        let heading = if reference.is_some() {
                            marker
                        } else {
                            format!("{marker} (atom_id: {resolved_id})")
                        };
                        (format!("{heading}\n{content}"), 1, false)
                    }
                    Ok(None) => ("Atom not found".to_string(), 0, true),
                    Err(e) => (format!("Error: {}", e), 0, true),
                }
            }
            "get_current_page_context" => {
                match execute_get_current_page_context(
                    &self.storage,
                    self.page_context.as_ref(),
                    &self.scope_tag_ids,
                    self.memu_tool_config.as_ref(),
                )
                .await
                {
                    Ok(Some(mut context)) => {
                        let visible_atom_id = context
                            .get("visible_atom")
                            .and_then(|atom| atom.get("id"))
                            .and_then(|id| id.as_str())
                            .map(str::to_string);

                        let reference = context["visible_atom"]["memory_ref"].as_i64();
                        if let Some(atom_id) = visible_atom_id {
                            let excerpt: String = context
                                .get("visible_atom")
                                .and_then(|atom| atom.get("snippet"))
                                .and_then(|snippet| snippet.as_str())
                                .unwrap_or("")
                                .chars()
                                .take(200)
                                .collect();
                            if !excerpt.is_empty() && context["visible_atom"]["not_found"].as_bool() != Some(true) {
                                let citation_index = self.add_citation(atom_id, None, excerpt, reference);
                                if let Some(atom) = context
                                    .get_mut("visible_atom")
                                    .and_then(|atom| atom.as_object_mut())
                                {
                                    if reference.is_none() {
                                        atom.insert("citation_index".into(), json!(citation_index));
                                    }
                                    atom.insert("citation".into(), json!(citation_marker(citation_index, reference)));
                                }
                            }
                        }
                        // Keep the canonical ID for citation storage, not the tool output.
                        if let Some(reference) = reference {
                            context["visible_atom"]["id"] = json!(format!("[M{reference}]"));
                        }

                        (
                            serde_json::to_string_pretty(&context)
                                .unwrap_or_else(|_| context.to_string()),
                            1,
                            false,
                        )
                    }
                    Ok(None) => ("No current page context was provided.".to_string(), 0, true),
                    Err(e) => (format!("Error: {}", e), 0, true),
                }
            }
            "create_atom" if self.memu_tool_config.is_some() => {
                let config = self.memu_tool_config.clone().expect("integrated tool");
                match create_chat_memory(&tool_args, &config).await {
                    Ok(node) => match (node["id"].as_str(), node["memory_ref"].as_i64()) {
                        (Some(id), Some(reference)) if id.starts_with("memory:") => {
                            let id = id.to_string();
                            let index = self.add_citation(id.clone(), None,
                                node["summary"].as_str().unwrap_or_default().chars().take(200).collect(), Some(reference));
                            let marker = citation_marker(index, Some(reference));
                            let mut result = format!("Created {marker}");
                            if node["happened_at"].is_null() {
                                result.push_str("\nNo day recorded. Set the day with edit_atom if known; otherwise leave it blank.");
                            }
                            (self.on_event)(ChatEvent::MemuCommitted {
                                user_id: config.user_id.clone(), soul_id: config.soul_id.clone(),
                                change: MemuCommittedChange::Created { node },
                            });
                            let mut count = 1;
                            match fetch_similar_chat_memories(&config, &id).await {
                                Ok(neighbors) => {
                                    let citable = neighbors.into_iter().filter_map(|node| {
                                        let reference = node.memory_ref.filter(|number| *number > 0)?;
                                        node.id.starts_with("memory:").then_some((node, reference))
                                    });
                                    for (node, reference) in citable {
                                        let excerpt: String = node.summary.trim().chars().take(200).collect();
                                        let index = self.add_citation(node.id, None, excerpt.clone(), Some(reference));
                                        if count == 1 {
                                            result.push_str("\n\nSimilar memories (suggestions only):");
                                        }
                                        result.push_str(&format!("\n- {} {excerpt}", citation_marker(index, Some(reference))));
                                        count += 1;
                                    }
                                }
                                Err(error) => tracing::debug!("Memory saved but Similar lookup failed: {error}"),
                            }
                            (result, count, false)
                        }
                        _ => ("Memory saved, but its reference is unavailable. Search for it; do not create it again.".into(), 1, false),
                    },
                    Err(EditAtomError::Failed(error)) => (format!("Error: {error}"), 0, true),
                    Err(EditAtomError::OutcomeUnknown(error)) => {
                        outcome_unknown = true;
                        (format!("Creation outcome unknown: {error}. Search for the memory before creating it again."), 0, true)
                    }
                }
            }
            "create_atom" => {
                match execute_create_atom(
                    &self.storage,
                    &tool_args,
                    Some(self.external_settings.clone()),
                    self.canvas_cache.as_ref(),
                    Arc::clone(&on_embedding_event),
                )
                .await
                {
                    Ok(atom) => {
                        (self.on_event)(ChatEvent::AtomCreated {
                            conversation_id: self.conversation_id.clone(),
                            atom: atom.clone(),
                        });
                        self.add_citation(
                            atom.atom.id.clone(),
                            None,
                            atom.atom.snippet.chars().take(200).collect(),
                            None,
                        );
                        (
                            serde_json::to_string_pretty(&json!({
                                "atom_id": atom.atom.id,
                                "title": atom.atom.title,
                                "snippet": atom.atom.snippet,
                                "reference": format!("[[{}]]", atom.atom.id),
                            }))
                            .unwrap_or_else(|_| atom.atom.id),
                            1,
                            false,
                        )
                    }
                    Err(e) => (format!("Error: {}", e), 0, true),
                }
            }
            "edit_atom" => {
                match execute_edit_atom(
                    &self.storage,
                    &tool_args,
                    Some(self.external_settings.clone()),
                    self.canvas_cache.as_ref(),
                    Arc::clone(&on_embedding_event),
                    self.memu_tool_config.as_ref(),
                    &self.on_event,
                )
                .await
                {
                    Ok(Some(EditAtomResult { atom, memory_ref, saved_updated_at, saved_source, dossier_usages })) => {
                        if self.memu_tool_config.is_none() {
                            (self.on_event)(ChatEvent::AtomUpdated {
                                conversation_id: self.conversation_id.clone(),
                                atom: atom.clone(),
                            });
                        }
                        let index = self.add_citation(
                            atom.atom.id.clone(),
                            None,
                            atom.atom.snippet.chars().take(200).collect(),
                            memory_ref,
                        );
                        let marker = citation_marker(index, memory_ref);
                        let mut result = json!({
                            "atom_id": if memory_ref.is_some() { &marker } else { &atom.atom.id },
                            "title": atom.atom.title,
                            "snippet": atom.atom.snippet,
                        });
                        if memory_ref.is_none() {
                            result["reference"] = json!(format!("[[{}]]", atom.atom.id));
                            result["citation"] = json!(marker);
                        }
                        if self.memu_tool_config.is_some() {
                            add_dossier_feedback(&mut result, &dossier_usages);
                            if let Some(updated_at) = saved_updated_at {
                                if let Some(version) = dossier_version(&atom.atom.id, Some(&updated_at)) {
                                    result["dossier_version"] = json!(version);
                                } else {
                                    result["updated_at"] = json!(updated_at);
                                    if let Some(source) = saved_source {
                                        result["source"] = source;
                                    }
                                    if tool_args.get("memory_type").is_some() {
                                        result["memory_type"] = json!(atom.atom.source);
                                    }
                                    if tool_args.get("day").is_some() {
                                        result["day"] = json!(atom.atom.published_at.as_deref().and_then(|s| s.get(..10)));
                                    }
                                }
                            } else {
                                result["message"] = json!("Edit saved, but the receipt is unavailable. Read with get_atom before changing it again. Do not repeat this edit.");
                            }
                        }
                        let result = if memory_ref.is_some() {
                            result.to_string()
                        } else {
                            serde_json::to_string_pretty(&result).unwrap_or_else(|_| atom.atom.id)
                        };
                        (result, 1, false)
                    }
                    Ok(None) => ("Atom not found".to_string(), 0, true),
                    Err(EditAtomError::Failed(error)) => (format!("Error: {error}"), 0, true),
                    Err(EditAtomError::OutcomeUnknown(error)) => {
                        outcome_unknown = true;
                        (
                            format!("Edit outcome unknown: {error}. Do not repeat this edit."),
                            0,
                            true,
                        )
                    }
                }
            }
            "file_memory" | "set_memory_link" => {
                let config = self.memu_tool_config.as_ref().expect("integrated tool");
                let result = if tool_name == "set_memory_link" {
                    execute_memory_link(&tool_args, config, &self.on_event).await
                } else {
                    execute_file_memory(&tool_args, config, &self.on_event).await
                };
                match result {
                    Ok(result) => (result, 1, false),
                    Err(EditAtomError::Failed(error)) => (format!("Error: {error}"), 0, true),
                    Err(EditAtomError::OutcomeUnknown(error)) => {
                        outcome_unknown = true;
                        (format!("{tool_name} outcome unknown: {error}. Reread with get_atom. Do not repeat this change."), 0, true)
                    }
                }
            }
            "delete_memory" => {
                let atom_id = tool_args["atom_id"].as_str().unwrap_or("");
                let updated_at = tool_args["updated_at"].as_str().unwrap_or("");
                let config = self.memu_tool_config.as_ref();
                match execute_delete_memory(atom_id, updated_at, config).await {
                    Ok(canonical_id) => {
                        if let Some(config) = config {
                            (self.on_event)(ChatEvent::MemuCommitted {
                                change: MemuCommittedChange::Deleted { id: canonical_id, by_agent: true },
                                user_id: config.user_id.clone(),
                                soul_id: config.soul_id.clone(),
                            });
                        }
                        (format!("Removed {atom_id}"), 1, false)
                    }
                    Err(EditAtomError::Failed(error)) => (format!("Error: {error}"), 0, true),
                    Err(EditAtomError::OutcomeUnknown(error)) => {
                        outcome_unknown = true;
                        (format!("Delete outcome unknown: {error}. Do not repeat this deletion."), 0, true)
                    }
                }
            }
            "zoom_to_cluster" => {
                let cluster_label = tool_args["cluster_label"].as_str().unwrap_or("");
                (self.on_event)(ChatEvent::CanvasAction {
                    conversation_id: self.conversation_id.clone(),
                    action: "zoom_to_cluster".to_string(),
                    params: json!({ "cluster_label": cluster_label }),
                });
                (
                    format!("Zoomed canvas to cluster '{}'", cluster_label),
                    1,
                    false,
                )
            }
            "focus_atom" => {
                let atom_id = tool_args["atom_id"].as_str().unwrap_or("");
                match resolve_tool_atom_id(self.memu_tool_config.as_ref(), atom_id).await {
                    Ok(id) => {
                        (self.on_event)(ChatEvent::CanvasAction {
                            conversation_id: self.conversation_id.clone(),
                            action: "focus_atom".to_string(),
                            params: json!({ "atom_id": id }),
                        });
                        (format!("Focused canvas on atom '{}'", atom_id), 1, false)
                    }
                    Err(error) => (format!("Error: {error}"), 0, true),
                }
            }
            _ => (format!("Unknown tool: {}", tool_name), 0, true),
        };

        let record = self
            .tool_calls_record
            .get_mut(record_index)
            .expect("running tool record");
        record.tool_output = Some(if outcome_unknown {
            json!({"error": tool_result, "outcome_unknown": true})
        } else {
            serde_json::Value::String(tool_result.clone())
        });
        record.status = if is_error { "failed" } else { "complete" }.to_string();
        record.completed_at = Some(Utc::now().to_rfc3339());
        let checkpoint = self.checkpoint().await;

        // Emit tool complete event
        (self.on_event)(ChatEvent::ToolComplete {
            conversation_id: self.conversation_id.clone(),
            tool_call_id: call_id.to_string(),
            results_count,
            is_error: is_error || checkpoint.is_err(),
        });
        checkpoint.map_err(|e| format!("Tool finished, but saving its outcome failed: {e}"))?;
        self.require_known_outcomes()?;

        Ok(ChatToolResult {
            content: tool_result,
            is_error,
        })
    }
}

// ==================== Agent Loop ====================

struct AgentContext {
    messages: Vec<Message>,
    tools: ChatToolSession,
    recap: bool,
}

async fn run_agent_loop(
    provider_config: ProviderConfig,
    model: String,
    mut ctx: AgentContext,
) -> Result<(String, ChatToolRecords), String> {
    let provider = create_streaming_llm_provider(&provider_config)
        .map_err(|e| format!("Failed to create streaming provider: {}", e))?;
    let max_iterations = if ctx.tools.memu_tool_config.is_some() { 30 } else { 10 };

    for _iteration in 0..max_iterations {
        let config = LlmConfig::new(&model).with_params(
            GenerationParams::new()
                .with_temperature(0.7)
                .with_max_tokens(CHAT_RESPONSE_MAX_TOKENS),
        );

        // Accumulate streaming content. The Box callback captures an Arc<Mutex<String>>
        // because we can't capture `on_event` (lifetime/Send issues with Box<dyn Fn>).
        // We emit the accumulated content as a StreamDelta after the call completes.
        let accumulated_content = Arc::new(Mutex::new(String::new()));
        let accumulated_clone = Arc::clone(&accumulated_content);

        let on_delta = Box::new(move |delta: StreamDelta| {
            if let StreamDelta::Content(text) = delta {
                let mut content = accumulated_clone.lock().unwrap();
                content.push_str(&text);
            }
        });

        // Truncate messages if they've grown beyond context window (from tool results)
        let call_messages = if ctx.tools.memu_tool_config.is_some() {
            ctx.messages.clone()
        } else {
            truncate_messages_to_context(
                ctx.messages.clone(),
                provider_config.context_length_for_model(&model),
            )
        };
        let should_forward_prompt_log = memu_prompt_logging_enabled(&ctx.tools.external_settings);
        if should_forward_prompt_log {
            if let Some(config) = ctx.tools.memu_tool_config.as_ref() {
                let config = config.clone();
                let conversation_id = ctx.tools.conversation_id.clone();
                let model = model.clone();
                let messages = call_messages.clone();
                crate::executor::spawn(async move {
                    forward_atomic_prompt_log(&config, &conversation_id, &model, &messages).await;
                });
            }
        }

        let response = provider
            .complete_streaming_with_tools(&call_messages, ctx.tools.tools(), &config, on_delta)
            .await
            .map_err(|e| format!("API request failed: {}", e))?;

        // Emit the accumulated content as a stream delta
        if let Ok(content) = accumulated_content.lock() {
            if !content.is_empty() {
                (ctx.tools.on_event)(ChatEvent::StreamDelta {
                    conversation_id: ctx.tools.conversation_id.clone(),
                    content: content.clone(),
                });
            }
        }

        // Check if there are tool calls
        if let Some(tool_calls) = response
            .tool_calls
            .as_ref()
            .filter(|calls| !calls.is_empty())
        {
            if ctx.recap {
                return Err("Recap returned tool calls despite having no tools".to_string());
            }
            // Add assistant message with tool calls to history
            if response.content.is_empty() {
                ctx.messages
                    .push(Message::assistant_with_tool_calls(tool_calls.clone()));
            } else {
                let mut msg = Message::assistant(&response.content);
                msg.tool_calls = Some(tool_calls.clone());
                ctx.messages.push(msg);
            }

            // Execute each tool call
            for tool_call in tool_calls {
                let tool_name = tool_call.get_name().unwrap_or_default();
                let tool_args_str = tool_call.get_arguments().unwrap_or_default();
                let tool_args: serde_json::Value =
                    serde_json::from_str(tool_args_str).unwrap_or(serde_json::Value::Null);

                let tool_result = ctx
                    .tools
                    .execute(&tool_call.id, tool_name, tool_args)
                    .await?;

                // Add tool result to messages
                ctx.messages
                    .push(Message::tool_result(&tool_call.id, tool_result.content));
            }
        } else {
            // No tool calls - we have the final answer
            return Ok((response.content, ctx.tools.finish()));
        }
    }

    Err("Max iterations reached without completing".to_string())
}

// ==================== Public API ====================

/// Send a chat message and run the agent loop.
///
/// The `on_event` callback is invoked with streaming deltas, tool call events,
/// and completion/error events. This is the same pattern as `EmbeddingEvent`.
///
/// Returns the final assistant message with tool calls and citations.
pub async fn send_chat_message<F>(
    storage: StorageBackend,
    conversation_id: &str,
    content: &str,
    on_event: F,
) -> Result<ChatMessageWithContext, String>
where
    F: Fn(ChatEvent) + Send + Sync + 'static,
{
    send_chat_message_with_settings(storage, conversation_id, content, on_event, None).await
}

/// Like `send_chat_message` but with externally-provided settings (from registry).
pub async fn send_chat_message_with_settings<F>(
    storage: StorageBackend,
    conversation_id: &str,
    content: &str,
    on_event: F,
    external_settings: Option<std::collections::HashMap<String, String>>,
) -> Result<ChatMessageWithContext, String>
where
    F: Fn(ChatEvent) + Send + Sync + 'static,
{
    send_chat_message_with_canvas(
        storage,
        conversation_id,
        ApiChatInput::New(content),
        on_event,
        external_settings,
        None,
        None,
        None,
        None,
    )
    .await
}

/// Like `send_chat_message_with_settings` but with optional UI context for
/// page-aware and canvas-aware tools.
pub async fn send_chat_message_with_canvas<F>(
    storage: StorageBackend,
    conversation_id: &str,
    input: ApiChatInput<'_>,
    on_event: F,
    external_settings: Option<std::collections::HashMap<String, String>>,
    memu_tool_config: Option<MemuToolConfig>,
    canvas_context: Option<CanvasContext>,
    page_context: Option<PageContext>,
    canvas_cache: Option<crate::CanvasCache>,
) -> Result<ChatMessageWithContext, String>
where
    F: Fn(ChatEvent) + Send + Sync + 'static,
{
    let on_event: ChatEventCallback = Arc::new(on_event);

    // Resolve settings (from registry if provided, otherwise from storage)
    let settings_map = match external_settings {
        Some(s) => s,
        None => storage
            .get_all_settings_sync()
            .await
            .map_err(|e| e.to_string())?,
    };

    // Get provider config and model from settings
    let (provider_config, model) = {
        let provider_config = ProviderConfig::from_settings(&settings_map);

        if provider_config.provider_type == ProviderType::OpenRouter
            && provider_config.openrouter_api_key.is_none()
        {
            return Err(
                "OpenRouter API key not configured. Please set it in Settings.".to_string(),
            );
        }

        let model = match provider_config.provider_type {
            ProviderType::Ollama => provider_config.llm_model().to_string(),
            ProviderType::OpenAICompat => provider_config.llm_model().to_string(),
            ProviderType::OpenRouter => settings_map
                .get("chat_model")
                .cloned()
                .unwrap_or_else(|| "anthropic/claude-sonnet-4.6".to_string()),
        };

        (provider_config, model)
    };

    let mut conversation = storage
        .get_conversation_sync(conversation_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("Conversation not found")?;
    if let Some(scope) = &memu_tool_config {
        if conversation.conversation.user_id.as_deref() != Some(scope.user_id.as_str())
            || conversation.conversation.soul_id.as_deref() != Some(scope.soul_id.as_str())
        {
            return Err("Chat owner/Soul does not match".to_string());
        }
    }
    let recap_instruction = match &input {
        ApiChatInput::Recap { instruction, .. } => Some(*instruction),
        _ => None,
    };
    let (user_message_id, expected_user_message_id, page_context, canvas_context) = match input {
        ApiChatInput::New(content) => {
            if memu_tool_config.is_some() || conversation.conversation.atomic_chat_state.is_some() {
                return Err(
                    "This sitting requires saved-turn admission before API execution".to_string(),
                );
            }
            let message = storage
                .save_message_sync(conversation_id, "user", content)
                .await
                .map_err(|e| e.to_string())?;
            let id = message.id.clone();
            conversation.messages.push(ChatMessageWithContext {
                message,
                tool_calls: vec![],
                citations: vec![],
            });
            (id, None, page_context, canvas_context)
        }
        ApiChatInput::Saved(id) => {
            if memu_tool_config.is_none() {
                return Err("Saved API turns require an integrated owner/Soul scope".to_string());
            }
            let state = conversation
                .conversation
                .atomic_chat_state
                .as_ref()
                .ok_or("Saved API execution requires an admitted turn")?;
            if state.backend != crate::AtomicChatBackend::Api {
                return Err("This sitting requires claude_code=true. Restore its original backend or start a new sitting.".to_string());
            }
            let active = state
                .active
                .as_ref()
                .filter(|turn| {
                    turn.user_message_id == id
                        && turn.status == crate::AtomicChatTurnStatus::Running
                })
                .ok_or("Saved API execution requires the matching running ordinary turn")?;
            (
                id.to_string(),
                Some(id.to_string()),
                active.page_context.clone(),
                active.canvas_context.clone(),
            )
        }
        ApiChatInput::Recap { id, .. } => {
            let state = conversation
                .conversation
                .atomic_chat_state
                .as_ref()
                .ok_or("Recap requires managed admission")?;
            if memu_tool_config.is_none()
                || state.backend != crate::AtomicChatBackend::Api
                || !state.recap.as_ref().is_some_and(|recap| {
                    recap.request_message_id == id
                        && matches!(recap.outcome, crate::AtomicChatRecapOutcome::Running)
                })
            {
                return Err("Recap requires the matching scoped running API control".to_string());
            }
            (id.to_string(), Some(id.to_string()), None, None)
        }
    };

    // Get conversation context
    let scope_tag_ids = storage
        .get_scope_tag_ids_sync(conversation_id)
        .await
        .map_err(|e| e.to_string())?;
    let scope_description = storage
        .get_scope_description_sync(&scope_tag_ids)
        .await
        .map_err(|e| e.to_string())?;

    let mut tools = ChatToolSession::new(
        storage.clone(),
        conversation_id.to_string(),
        scope_tag_ids,
        settings_map,
        memu_tool_config,
        page_context,
        canvas_context,
        canvas_cache,
        Arc::clone(&on_event),
    );
    if recap_instruction.is_some() {
        tools.tools.clear();
    } else if tools.memu_tool_config.is_some() {
        let turn = conversation
            .messages
            .iter()
            .find(|row| row.message.id == user_message_id)
            .ok_or("Saved user turn not found")?;
        if conversation.conversation.atomic_chat_state.as_ref().is_some_and(|state| state.sitting_wide_citations) {
            tools.bind_sitting_user_turn(&conversation, turn, false).await.map_err(|error| error.to_string())?;
        } else {
            tools
            .bind_user_turn(
                &user_message_id,
                None,
                vec![],
                turn.tool_calls.clone(),
                turn.citations.clone(), false,
            )
            .await?;
        }
    }
    let api_messages = api_request_messages(
        &conversation,
        &tools,
        &scope_description,
        recap_instruction.map(|instruction| (user_message_id.as_str(), instruction)),
        None,
    )?;

    // Truncate to fit context window for providers with limited context
    let api_messages = if tools.memu_tool_config.is_some() {
        api_messages
    } else {
        truncate_messages_to_context(
            api_messages,
            provider_config.context_length_for_model(&model),
        )
    };

    // Create agent context
    let sitting_wide_citations = tools.sitting_wide_citations;
    let ctx = AgentContext {
        messages: api_messages,
        tools,
        recap: recap_instruction.is_some(),
    };

    // Run agent loop with canvas context
    let (content, mut records) = run_agent_loop(provider_config, model, ctx).await?;
    if sitting_wide_citations {
        records = records.for_reply(&content);
    }
    if recap_instruction.is_some() && content.trim().is_empty() {
        return Err("The recap was empty. Retry close-out to generate it again.".to_string());
    }

    // Publish text, records and citation numbering together before emitting completion.
    let saved_msg = storage
        .save_chat_reply_sync(
            conversation_id,
            expected_user_message_id.as_deref(),
            &content,
            &records.tool_calls,
            &records.citations,
            if sitting_wide_citations { records.citation_index } else { 0 },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;

    for tool_call in &mut records.tool_calls {
        tool_call.message_id = saved_msg.id.clone();
    }
    for citation in &mut records.citations {
        citation.message_id = saved_msg.id.clone();
    }
    let result = ChatMessageWithContext {
        message: saved_msg,
        tool_calls: records.tool_calls,
        citations: records.citations,
    };
    on_event(ChatEvent::Complete {
        conversation_id: conversation_id.to_string(),
        message: result.clone(),
    });
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AtomicCore, CreateAtomRequest};
    use tempfile::TempDir;

    fn new_chat_request(content: &str) -> crate::AtomicChatRequest {
        crate::AtomicChatRequest::New {
            content: content.to_string(),
            page_context: None,
            canvas_context: None,
        }
    }

    fn api_test_settings(url: &str) -> HashMap<String, String> {
        [
            ("provider", "openai_compat"),
            ("openai_compat_base_url", url),
            ("openai_compat_api_key", "fictional-key"),
            ("openai_compat_llm_model", "fictional-model"),
            ("openai_compat_context_length", "200000"),
            ("memu_log_prompts", "false"),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
    }

    fn api_test_response(delta: serde_json::Value) -> wiremock::ResponseTemplate {
        wiremock::ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"delta":delta,"finish_reason":null}]})
            ))
    }

    #[tokio::test]
    async fn request_projection_is_read_only_and_matches_captured_retry_context() {
        use crate::{
            AtomicChatBackend as Backend, AtomicChatPhase as Phase, AtomicChatRequest as Request,
        };
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("projection.db")).unwrap();
        let conv = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        let cid = &conv.conversation.id;
        core.save_message(cid, "system", "Fictional original Presence")
            .await
            .unwrap();
        let older_user = core
            .save_message(cid, "user", "Older fictional question")
            .await
            .unwrap();
        let older_reply = core
            .save_message(cid, "assistant", "Older fictional answer")
            .await
            .unwrap();
        let scope = MemuToolConfig {
            base_url: "http://127.0.0.1:9".into(),
            user_id: "TestOwner".into(),
            soul_id: "TestSoul".into(),
        };
        let settings = api_test_settings("http://127.0.0.1:9");
        let before = serde_json::to_value(core.get_conversation(cid).await.unwrap()).unwrap();
        let plain = core
            .estimate_chat_request_tokens(
                cid,
                &new_chat_request("Fictional input"),
                settings.clone(),
                scope.clone(),
            )
            .await
            .unwrap();
        let request = Request::New {
            content: "Fictional input".into(),
            page_context: Some(
                serde_json::from_value(json!({"view":"atom_reader", "atom_id":"memory:fictional"}))
                    .unwrap(),
            ),
            canvas_context: None,
        };
        let captured = core
            .estimate_chat_request_tokens(cid, &request, settings.clone(), scope.clone())
            .await
            .unwrap();
        assert!(captured > plain);
        let mut guided = settings.clone();
        guided.insert(MEMU_RESPONSE_SENTENCES_SETTING.into(), "7".into());
        assert!(
            core.estimate_chat_request_tokens(cid, &request, guided, scope.clone())
                .await
                .unwrap()
                > captured
        );
        let large = new_chat_request(&"Fictional evidence ".repeat(20_000));
        assert!(
            core.estimate_chat_request_tokens(cid, &large, settings.clone(), scope.clone())
                .await
                .unwrap()
                > plain + 10_000
        );
        assert_eq!(
            serde_json::to_value(core.get_conversation(cid).await.unwrap()).unwrap(),
            before
        );
        let wrong_scope = MemuToolConfig {
            soul_id: "OtherSoul".into(),
            ..scope.clone()
        };
        assert!(
            core.estimate_chat_request_tokens(cid, &request, settings.clone(), wrong_scope)
                .await
                .is_err()
        );
        let user = core
            .admit_chat_turn(
                cid,
                "TestOwner",
                "TestSoul",
                &Backend::Api,
                &request,
                200_000,
            )
            .await
            .unwrap();
        core.fail_chat_turn(cid, &user.id, "Fictional failure before model use", false, None)
            .await
            .unwrap();
        let before = serde_json::to_value(core.get_conversation(cid).await.unwrap()).unwrap();
        let retry = Request::Retry {
            user_message_id: user.id.clone(),
        };
        assert_eq!(
            core.estimate_chat_request_tokens(cid, &retry, settings.clone(), scope.clone())
                .await
                .unwrap(),
            captured
        );
        assert_eq!(
            serde_json::to_value(core.get_conversation(cid).await.unwrap()).unwrap(),
            before
        );
        assert!(
            core.estimate_chat_request_tokens(
                cid,
                &Request::Retry {
                    user_message_id: older_user.id
                },
                settings.clone(),
                scope.clone()
            )
            .await
            .is_err()
        );
        let mut records = ChatToolRecords {
            tool_calls: vec![ChatToolCall {
                id: "older-read".into(),
                message_id: older_reply.id.clone(),
                tool_name: "get_atom".into(),
                tool_input: json!({"atom_id":"memory:older"}),
                tool_output: Some(json!("Omitted older tool output ".repeat(5_000))),
                status: "complete".into(),
                created_at: Utc::now().to_rfc3339(),
                completed_at: None,
            }],
            citations: vec![],
            prior_citations: vec![],
            citation_index: 0,
        };
        core.save_chat_tool_records(cid, &older_reply.id, &records)
            .await
            .unwrap();
        assert_eq!(
            core.estimate_chat_request_tokens(cid, &retry, settings.clone(), scope.clone())
                .await
                .unwrap(),
            captured
        );
        let call = &mut records.tool_calls[0];
        call.id = "current-known-failure".into();
        call.message_id = user.id.clone();
        call.status = "failed".into();
        call.tool_output = Some(json!("Error: fictional known failure ".repeat(100)));
        core.save_chat_tool_records(cid, &user.id, &records)
            .await
            .unwrap();
        let before = serde_json::to_value(core.get_conversation(cid).await.unwrap()).unwrap();
        assert!(
            core.estimate_chat_request_tokens(cid, &retry, settings.clone(), scope.clone())
                .await
                .unwrap()
                > captured
        );
        assert_eq!(
            serde_json::to_value(core.get_conversation(cid).await.unwrap()).unwrap(),
            before
        );
        core.set_chat_phase(cid, "TestOwner", "TestSoul", &Backend::Api, &Phase::Closing)
            .await
            .unwrap();
        core.set_chat_phase(cid, "TestOwner", "TestSoul", &Backend::Api, &Phase::Closed)
            .await
            .unwrap();
        let standing = new_chat_request("");
        let closed_estimate = core
            .estimate_chat_request_tokens(cid, &standing, settings.clone(), scope.clone())
            .await
            .unwrap();
        records.tool_calls[0].tool_output =
            Some(json!("Historical failed tool output ".repeat(5_000)));
        core.save_chat_tool_records(cid, &user.id, &records)
            .await
            .unwrap();
        assert_eq!(
            core.estimate_chat_request_tokens(cid, &standing, settings, scope)
                .await
                .unwrap(),
            closed_estimate
        );
    }

    #[tokio::test]
    async fn projection_does_not_checkpoint_interrupted_tools_and_sizes_recap_digest() {
        use crate::AtomicChatRequest as Request;
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("projection-tools.db")).unwrap();
        let conv = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        let cid = &conv.conversation.id;
        let user = core
            .save_message(cid, "user", "Fictional interrupted request")
            .await
            .unwrap();
        let scope = MemuToolConfig {
            base_url: "http://127.0.0.1:9".into(),
            user_id: "TestOwner".into(),
            soul_id: "TestSoul".into(),
        };
        let settings = api_test_settings("http://127.0.0.1:9");
        let recap = Request::Recap {
            instruction: "Fictional recap instruction".into(),
        };
        let without_tools = core
            .estimate_chat_request_tokens(cid, &recap, settings.clone(), scope.clone())
            .await
            .unwrap();
        let standing = new_chat_request("");
        let standing_before = core
            .estimate_chat_request_tokens(cid, &standing, settings.clone(), scope.clone())
            .await
            .unwrap();
        core.save_chat_tool_records(
            cid,
            &user.id,
            &ChatToolRecords {
                tool_calls: vec![
                    ChatToolCall {
                        id: "unfinished-read".into(),
                        message_id: user.id.clone(),
                        tool_name: "get_atom".into(),
                        tool_input: json!({"atom_id":"memory:fictional"}),
                        tool_output: None,
                        status: "running".into(),
                        created_at: Utc::now().to_rfc3339(),
                        completed_at: None,
                    },
                    ChatToolCall {
                        id: "known-read".into(),
                        message_id: user.id.clone(),
                        tool_name: "get_atom".into(),
                        tool_input: json!({"atom_id":"memory:known"}),
                        tool_output: Some(json!("Known saved read output ".repeat(500))),
                        status: "complete".into(),
                        created_at: Utc::now().to_rfc3339(),
                        completed_at: None,
                    },
                ],
                citations: vec![],
                prior_citations: vec![],
                citation_index: 0,
            },
        )
        .await
        .unwrap();
        let before = serde_json::to_value(core.get_conversation(cid).await.unwrap()).unwrap();
        assert!(
            core.estimate_chat_request_tokens(cid, &standing, settings.clone(), scope.clone())
                .await
                .unwrap()
                > standing_before
        );
        let error = core
            .estimate_chat_request_tokens(
                cid,
                &Request::Retry {
                    user_message_id: user.id,
                },
                settings.clone(),
                scope.clone(),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("outcome is unknown"));
        assert!(error.contains("Close out from saved history"));
        assert!(
            core.estimate_chat_request_tokens(cid, &recap, settings, scope)
                .await
                .unwrap()
                > without_tools
        );
        assert_eq!(
            serde_json::to_value(core.get_conversation(cid).await.unwrap()).unwrap(),
            before
        );
    }

    #[tokio::test]
    async fn recap_projection_keeps_failed_ordinary_recap_like_wording() {
        use crate::{
            AtomicChatBackend as Backend, AtomicChatPhase as Phase, AtomicChatRequest as Request,
        };
        let dir = TempDir::new().unwrap();
        let core =
            AtomicCore::open_or_create(dir.path().join("projection-recap-choice.db")).unwrap();
        let conv = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        let cid = &conv.conversation.id;
        let scope = MemuToolConfig {
            base_url: "http://127.0.0.1:9".into(),
            user_id: "TestOwner".into(),
            soul_id: "TestSoul".into(),
        };
        let settings = api_test_settings("http://127.0.0.1:9");
        let ordinary = core.admit_chat_turn(cid, "TestOwner", "TestSoul", &Backend::Api,
            &new_chat_request("This Atomic session is ending. Write a recap of your activity is wording I want to discuss, not a control"), 200_000).await.unwrap();
        core.fail_chat_turn(cid, &ordinary.id, "Fictional ordinary failure", false, None)
            .await
            .unwrap();
        core.set_chat_phase(cid, "TestOwner", "TestSoul", &Backend::Api, &Phase::Closing)
            .await
            .unwrap();
        let recap = Request::Recap {
            instruction: "Fictional clean recap control".into(),
        };
        let before = serde_json::to_value(core.get_conversation(cid).await.unwrap()).unwrap();
        let projected = core
            .estimate_chat_request_tokens(cid, &recap, settings.clone(), scope.clone())
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(core.get_conversation(cid).await.unwrap()).unwrap(),
            before
        );
        let control = core
            .admit_chat_turn(cid, "TestOwner", "TestSoul", &Backend::Api, &recap, 200_000)
            .await
            .unwrap();
        assert_ne!(control.id, ordinary.id);
        let saved = core.get_conversation(cid).await.unwrap().unwrap();
        let dialogue = recap_messages(&saved, &control.id);
        assert!(dialogue.iter().any(|m| m.content.as_deref() == Some(ordinary.content.as_str())));
        assert!(!dialogue.iter().any(|m| m.content.as_deref() == Some(control.content.as_str())));
        assert_eq!(
            core.estimate_chat_request_tokens(cid, &recap, settings, scope)
                .await
                .unwrap(),
            projected
        );
    }

    #[tokio::test]
    async fn saved_recap_is_tool_free_and_retries_without_nested_transcript() {
        use crate::{
            AtomicChatBackend as Backend, AtomicChatPhase as Phase, AtomicChatRequest as Request,
        };
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("saved-recap.db")).unwrap();
        let conv = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        let cid = &conv.conversation.id;
        core.save_message(cid, "system", "Fictional original Presence")
            .await
            .unwrap();
        let user = core
            .save_message(cid, "user", "Please change the fictional note")
            .await
            .unwrap();
        core.save_chat_tool_records(cid, &user.id, &ChatToolRecords {
            tool_calls: vec![ChatToolCall {
                id: "fictional-edit".into(), message_id: user.id.clone(),
                tool_name: "edit_atom".into(),
                tool_input: json!({"atom_id":"memory:fictional", "edits":[{"operation":"append", "text":"SECRET_EDIT_BODY"}]}),
                tool_output: Some(json!({"error":"SECRET_RESPONSE", "outcome_unknown":true})),
                status: "failed".into(), created_at: Utc::now().to_rfc3339(), completed_at: None,
            }, ChatToolCall {
                id: "fictional-failed-read".into(), message_id: user.id.clone(),
                tool_name: "get_atom".into(), tool_input: json!({"atom_id":"memory:missing"}),
                tool_output: Some(json!("Error: fictional missing target")),
                status: "failed".into(), created_at: Utc::now().to_rfc3339(), completed_at: None,
            }, ChatToolCall {
                id: "fictional-empty-search".into(), message_id: user.id.clone(),
                tool_name: "search_atoms".into(), tool_input: json!({"query":"fictional absent item"}),
                tool_output: Some(json!("")), status: "complete".into(),
                created_at: Utc::now().to_rfc3339(), completed_at: None,
            }],
            citations: vec![], prior_citations: vec![], citation_index: 0,
        }).await.unwrap();
        core.save_message(cid, "assistant", "The edit outcome was unclear")
            .await
            .unwrap();
        let older_control = core.save_message(cid, "user", "This Atomic session is ending. Write a recap of your activity\n\nFull Atomic transcript:\nSECRET_OLDER_TRANSCRIPT").await.unwrap();
        let mut legacy_edit = core
            .get_conversation(cid)
            .await
            .unwrap()
            .unwrap()
            .messages
            .into_iter()
            .flat_map(|row| row.tool_calls)
            .find(|call| call.id == "fictional-edit")
            .unwrap();
        legacy_edit.id = "older-completed-edit".into();
        legacy_edit.message_id = older_control.id.clone();
        legacy_edit.status = "complete".into();
        legacy_edit.tool_input = json!({"atom_id":"memory:older", "edits":[{"operation":"append", "text":"SECRET_OLD_EDIT_BODY"}]});
        legacy_edit.tool_output = Some(json!(json!({"atom_id":"memory:older", "title":"Fictional updated note", "snippet":"SECRET_OLD_EDIT_BODY"}).to_string()));
        core.save_chat_tool_records(
            cid,
            &older_control.id,
            &ChatToolRecords {
                tool_calls: vec![legacy_edit.clone()],
                citations: vec![],
                prior_citations: vec![],
                citation_index: 0,
            },
        )
        .await
        .unwrap();
        core.save_message(cid, "assistant", "SECRET_OLD_RECAP")
            .await
            .unwrap();
        core.save_message(cid, "user", "This Atomic session is ending. Write a recap of your activity is wording I want to discuss, not a control").await.unwrap();
        core.save_message(cid, "assistant", "We discussed the quoted wording")
            .await
            .unwrap();
        let legacy = core.save_message(cid, "user", "This Atomic session is ending. Write a recap of your activity\nFull Atomic transcript:\nSECRET_NESTED_HISTORY").await.unwrap();
        legacy_edit.id = "current-unclear-edit".into();
        legacy_edit.message_id = legacy.id.clone();
        legacy_edit.status = "running".into();
        legacy_edit.tool_input = json!({"atom_id":"memory:current-control"});
        legacy_edit.tool_output = None;
        core.save_chat_tool_records(
            cid,
            &legacy.id,
            &ChatToolRecords {
                tool_calls: vec![legacy_edit],
                citations: vec![],
                prior_citations: vec![],
                citation_index: 0,
            },
        )
        .await
        .unwrap();
        core.set_chat_phase(cid, "TestOwner", "TestSoul", &Backend::Api, &Phase::Closing)
            .await
            .unwrap();
        let request = Request::Recap {
            instruction: "Clean server recap instruction".into(),
        };
        let control = core
            .admit_chat_turn(
                cid,
                "TestOwner",
                "TestSoul",
                &Backend::Api,
                &request,
                200_000,
            )
            .await
            .unwrap();
        assert_eq!(control.id, legacy.id);
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&server)
            .await;
        let scope = MemuToolConfig {
            base_url: server.uri(),
            user_id: "TestOwner".into(),
            soul_id: "TestSoul".into(),
        };
        let mut settings = api_test_settings(&server.uri());
        settings.insert(MEMU_RESPONSE_SENTENCES_SETTING.into(), "3".into());
        assert!(
            core.execute_saved_chat_recap(
                cid,
                &control.id,
                "Clean server recap instruction",
                |_| {},
                settings.clone(),
                scope.clone()
            )
            .await
            .is_err()
        );
        core.fail_chat_turn(cid, &control.id, "Fictional provider failure", false, None)
            .await
            .unwrap();
        let retried = core
            .admit_chat_turn(
                cid,
                "TestOwner",
                "TestSoul",
                &Backend::Api,
                &request,
                200_000,
            )
            .await
            .unwrap();
        assert_eq!(retried.id, control.id);
        server.reset().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(api_test_response(
                json!({"content":"Saved fictional recap"}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let result = core
            .execute_saved_chat_recap(
                cid,
                &control.id,
                "Clean server recap instruction",
                |_| {},
                settings.clone(),
                scope.clone(),
            )
            .await
            .unwrap();
        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert!(
            body.get("tools")
                .is_none_or(|tools| tools.as_array().is_some_and(|tools| tools.is_empty()))
        );
        let serialized = body.to_string();
        for absent in [
            "SECRET_EDIT_BODY",
            "SECRET_RESPONSE",
            "SECRET_NESTED_HISTORY",
            "SECRET_OLDER_TRANSCRIPT",
            "SECRET_OLD_EDIT_BODY",
            "SECRET_OLD_RECAP",
            "tool_call_id",
            "Use search_atoms",
        ] {
            assert!(!serialized.contains(absent), "unexpected {absent}");
        }
        for once in [
            "Fictional original Presence",
            "Please change the fictional note",
            "Clean server recap instruction",
            "wording I want to discuss, not a control",
            "We discussed the quoted wording",
            "Error: fictional missing target",
            "no results",
            "Fictional updated note",
        ] {
            assert_eq!(serialized.matches(once).count(), 1);
        }
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages[0]["role"], "system");
        let system = messages[0]["content"].as_str().unwrap();
        assert!(system.contains("Clean server recap instruction"));
        assert!(!system.contains("Fictional updated note"));
        assert!(!serialized.contains("sentences or fewer"));
        assert_eq!(messages.last().unwrap()["role"], "user");
        assert_eq!(messages.last().unwrap()["name"], "Atomic");
        let dialogue: Vec<_> = messages[1..messages.len() - 1]
            .iter()
            .map(|row| row["content"].as_str().unwrap())
            .collect();
        assert_eq!(
            dialogue,
            vec![
                "Fictional original Presence",
                "Please change the fictional note",
                "The edit outcome was unclear",
                "This Atomic session is ending. Write a recap of your activity is wording I want to discuss, not a control",
                "We discussed the quoted wording",
            ]
        );
        let (_, digest) = messages.last().unwrap()["content"]
            .as_str()
            .unwrap()
            .rsplit_once('\n')
            .unwrap();
        let actions: serde_json::Value = serde_json::from_str(digest).unwrap();
        let current = actions
            .as_array()
            .unwrap()
            .iter()
            .find(|action| action["input"]["atom_id"] == "memory:current-control")
            .unwrap();
        assert_eq!(current["outcome"], "unknown");
        let older = actions
            .as_array()
            .unwrap()
            .iter()
            .find(|action| action["input"]["atom_id"] == "memory:older")
            .unwrap();
        assert_eq!(older["status"], "complete");
        assert_eq!(older["outcome"]["title"], "Fictional updated note");
        let saved = core.get_conversation(cid).await.unwrap().unwrap();
        assert_eq!(saved.messages.last().unwrap().message.id, result.message.id);
        assert!(
            core.admit_chat_turn(
                cid,
                "TestOwner",
                "TestSoul",
                &Backend::Api,
                &request,
                200_000
            )
            .await
            .is_err()
        );
        assert!(
            core.execute_saved_chat_recap(
                cid,
                &control.id,
                "Clean server recap instruction",
                |_| {},
                settings,
                scope
            )
            .await
            .is_err()
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn saved_api_retry_restores_results_without_editing_twice_or_reusing_old_citations() {
        use crate::{AtomicChatBackend as Backend, AtomicChatRequest as Request};
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{body_json, method, path},
        };
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("api-retry.db")).unwrap();
        let conv = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        let cid = &conv.conversation.id;
        core.save_message(cid, "system", "Fictional Soul Presence")
            .await
            .unwrap();
        core.save_message(cid, "user", "An earlier question")
            .await
            .unwrap();
        let old = core
            .save_message(cid, "assistant", "Earlier source [1]")
            .await
            .unwrap();
        core.save_chat_tool_records(
            cid,
            &old.id,
            &ChatToolRecords {
                tool_calls: vec![],
                citation_index: 40,
                prior_citations: vec![],
                citations: vec![ChatCitation {
                    id: Uuid::new_v4().to_string(),
                    message_id: old.id.clone(),
                    citation_index: 1,
                    memory_ref: None,
                    atom_id: "memory:older".into(),
                    chunk_index: None,
                    excerpt: "Older evidence".into(),
                    relevance_score: None,
                }],
            },
        )
        .await
        .unwrap();
        let server = MockServer::start().await;
        let scope = MemuToolConfig {
            base_url: server.uri(),
            user_id: "TestOwner".into(),
            soul_id: "TestSoul".into(),
        };
        let args = json!({"atom_id":"memory:fictional", "updated_at":"2026-01-01T00:00:01Z",
            "edits":[{"operation":"append","text":"\naddition"}]});
        let requests = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let captured = Arc::clone(&requests);
        Mock::given(method("POST")).and(path("/v1/chat/completions")).respond_with(move |request: &wiremock::Request| {
            let number = { let mut rows = captured.lock().unwrap(); rows.push(serde_json::from_slice(&request.body).unwrap()); rows.len() - 1 };
            match number {
                0 | 2 | 4 => api_test_response(json!({"tool_calls":[{"index":0, "id":format!("edit-{number}"), "type":"function", "function":{"name":"edit_atom", "arguments":args.to_string()}}]})),
                1 => ResponseTemplate::new(500).set_body_string("Fictional failure after completed edit"),
                _ => api_test_response(json!({"content":"Edited [1]."})),
            }
        }).expect(6).mount(&server).await;
        Mock::given(method("GET"))
            .and(path("/memory/memory:fictional"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"id":"memory:fictional","summary":"Base text","updated_at":"2026-01-01T00:00:01Z"})),
            )
            .expect(2)
            .mount(&server)
            .await;
        let first_patch = std::sync::atomic::AtomicBool::new(true);
        Mock::given(method("PATCH"))
            .and(path("/memory/memory:fictional"))
            .and(body_json(
                json!({"summary":"Base text\naddition","displayed_summary":"Base text","edited_by":"atomic:agent"}),
            ))
            .respond_with(move |_: &wiremock::Request| {
                if first_patch.swap(false, std::sync::atomic::Ordering::Relaxed) {
                    ResponseTemplate::new(200).set_body_json(json!({"id":"memory:fictional","summary":"Base text\naddition",
                        "updated_at":"2026-01-01T00:00:02+00:00"}))
                } else {
                    ResponseTemplate::new(200).set_body_json(json!({"id":"memory:fictional","summary":"Different text",
                        "updated_at":"2026-01-01T00:00:03Z"}))
                }
            })
            .expect(2)
            .mount(&server)
            .await;
        let mut settings = api_test_settings(&server.uri());
        settings.insert(MEMU_RESPONSE_SENTENCES_SETTING.into(), "4".into());
        let mut request = new_chat_request("Append to the fictional memory");
        if let Request::New { page_context, .. } = &mut request {
            *page_context = Some(
                serde_json::from_value(json!({"view":"reader", "atom_id":"memory:fictional"}))
                    .unwrap(),
            );
        }
        let user = core
            .admit_chat_turn(
                cid,
                "TestOwner",
                "TestSoul",
                &Backend::Api,
                &request,
                200_000,
            )
            .await
            .unwrap();
        let edits = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&edits);
        let observe_edit = move |event| {
            if let ChatEvent::MemuCommitted {
                change: MemuCommittedChange::Updated { node, previous_summary: Some(previous_summary), .. },
                user_id, soul_id,
            } = event {
                observed.lock().unwrap().push((node["summary"].clone(), previous_summary, user_id, soul_id));
            }
        };
        assert!(
            core.execute_saved_chat_turn(cid, &user.id, observe_edit.clone(), settings.clone(), scope.clone())
                .await
                .is_err()
        );
        let failed = core.get_conversation(cid).await.unwrap().unwrap();
        let turn = failed
            .messages
            .iter()
            .find(|row| row.message.id == user.id)
            .unwrap();
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].status, "complete");
        let output = saved_tool_output(&turn.tool_calls[0]).unwrap();
        let receipt: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert_eq!(receipt["updated_at"], "2026-01-01T00:00:02+00:00");
        core.fail_chat_turn(cid, &user.id, "Fictional model failure", false, None)
            .await
            .unwrap();
        core.admit_chat_turn(
            cid,
            "TestOwner",
            "TestSoul",
            &Backend::Api,
            &Request::Retry {
                user_message_id: user.id.clone(),
            },
            200_000,
        )
        .await
        .unwrap();
        let result = core
            .execute_saved_chat_turn(cid, &user.id, observe_edit, settings.clone(), scope.clone())
            .await
            .unwrap();
        assert_eq!(*edits.lock().unwrap(), vec![(json!("Base text\naddition"), "Base text".to_string(), "TestOwner".to_string(), "TestSoul".to_string())]);
        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(result.citations.len(), 1);
        assert_eq!(result.citations[0].citation_index, 1);
        assert_eq!(result.citations[0].atom_id, "memory:fictional");
        assert_eq!(
            core.storage
                .get_chat_citation_index_sync(cid)
                .await
                .unwrap(),
            40
        );
        let again = core
            .admit_chat_turn(
                cid,
                "TestOwner",
                "TestSoul",
                &Backend::Api,
                &new_chat_request("Append again intentionally"),
                200_000,
            )
            .await
            .unwrap();
        let result = core
            .execute_saved_chat_turn(cid, &again.id, |_| {}, settings, scope)
            .await
            .unwrap();
        assert_eq!(result.tool_calls[0].status, "complete");
        let output_without_receipt = saved_tool_output(&result.tool_calls[0]).unwrap();
        let no_receipt: serde_json::Value = serde_json::from_str(&output_without_receipt).unwrap();
        assert!(no_receipt.get("updated_at").is_none());
        assert!(no_receipt["message"].as_str().unwrap().contains("Do not repeat"));
        assert_eq!(result.citations[0].citation_index, 1);
        let saved = core.get_conversation(cid).await.unwrap().unwrap();
        assert!(
            saved
                .conversation
                .atomic_chat_state
                .unwrap()
                .active
                .is_none()
        );
        assert_eq!(
            saved
                .messages
                .iter()
                .filter(|row| row.message.content == "Append to the fictional memory")
                .count(),
            1
        );
        let requests = requests.lock().unwrap();
        for request in requests.iter() {
            let messages = &request["messages"];
            assert_eq!(messages[0]["role"], "system");
            assert!(messages[0]["content"].as_str().unwrap().contains("4 sentences or fewer"));
            assert_eq!(messages.to_string().matches("4 sentences or fewer").count(), 1);
        }
        let replay = requests[2]["messages"].as_array().unwrap();
        assert_eq!(
            replay
                .iter()
                .filter(|message| message["role"] == "user"
                    && message["content"] == "Append to the fictional memory")
                .count(),
            1
        );
        assert!(
            requests[2]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["function"]["name"] == "get_current_page_context")
        );
        assert_eq!(replay.last().unwrap()["content"], output);
        assert_eq!(requests[3]["messages"].as_array().unwrap().last().unwrap()["content"], output);
        assert_eq!(requests[5]["messages"].as_array().unwrap().last().unwrap()["content"], output_without_receipt);
        for pair in replay
            .windows(2)
            .filter(|pair| pair[0]["tool_calls"].is_array())
        {
            assert_eq!(pair[1]["role"], "tool");
            assert_eq!(pair[1]["tool_call_id"], pair[0]["tool_calls"][0]["id"]);
        }
    }

    const M42_ID: &str = "memory:12345678-1234-4234-8234-123456789abc";
    const M42_UPDATED_AT: &str = "2026-01-01T00:00:02Z";
    const C1_UPDATED_AT: &str = "2026-01-01T00:00:02.123456+00:00";
    const C1_VERSION: &str = "category:c1@2026-01-01T00:00:02.123456+00:00";

    fn scoped_m42_lookup() -> wiremock::MockBuilder {
        use wiremock::matchers::{method, path, query_param};
        wiremock::Mock::given(method("GET"))
            .and(path("/memory/memory-ref:M42"))
            .and(query_param("user_id", "TestOwner"))
            .and(query_param("soul_id", "TestSoul"))
    }

    fn m42_snapshot() -> serde_json::Value {
        json!({"id": M42_ID, "kind": "memory", "memory_ref": 42,
            "summary": "Owner saved text", "updated_at": M42_UPDATED_AT})
    }

    #[tokio::test]
    async fn native_chat_chains_filing_and_rejects_a_stale_reattach_on_retry() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{body_json, method, path, query_param}};
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("file-memory.db")).unwrap();
        let conv = core.create_conversation(&[], None, Some(("TestOwner", "TestSoul"))).await.unwrap();
        let cid = &conv.conversation.id;
        let user = core.save_message(cid, "user", "File the memory, edit the dossier, and detach it").await.unwrap();
        let server = MockServer::start().await;
        let config = MemuToolConfig { base_url: server.uri(), user_id: "TestOwner".into(), soul_id: "TestSoul".into() };
        let dossier = Arc::new(Mutex::new(json!({
            "id":"category:c1", "summary":"Notes [M42]", "summaries_revision":30, "updated_at":C1_UPDATED_AT
        })));
        let current = Arc::clone(&dossier);
        Mock::given(method("GET")).and(path("/memory/category:c1"))
            .respond_with(move |_: &wiremock::Request| ResponseTemplate::new(200)
                .set_body_json(current.lock().unwrap().clone()))
            .expect(2).mount(&server).await;
        scoped_m42_lookup().respond_with(ResponseTemplate::new(200).set_body_json(m42_snapshot()))
            .expect(6).mount(&server).await;
        let filed_at = "2026-01-01T00:00:03.123456+00:00";
        let filed_version = format!("category:c1@{filed_at}");
        let edited_at = "2026-01-01T00:00:04.123456+00:00";
        let edited_version = format!("category:c1@{edited_at}");
        let detached_at = "2026-01-01T00:00:05.123456+00:00";
        let filing_dossier = Arc::clone(&dossier);
        Mock::given(method("PUT")).and(path(format!("/category/category:c1/memory/{M42_ID}")))
            .and(query_param("user_id","TestOwner")).and(query_param("soul_id","TestSoul"))
            .and(body_json(json!({"dossier_version":C1_VERSION})))
            .respond_with(move |_: &wiremock::Request| {
                let mut node = filing_dossier.lock().unwrap();
                if node["updated_at"] != C1_UPDATED_AT {
                    return ResponseTemplate::new(409).set_body_json(json!({
                        "detail":"Dossier changed; read it again with get_atom."
                    }));
                }
                *node = json!({"id":"category:c1","summaries_revision":32,"pending":false,
                    "summary":"Notes [M42]","updated_at":filed_at});
                ResponseTemplate::new(200).set_body_json(node.clone())
            })
            .expect(2).mount(&server).await;
        Mock::given(method("PATCH")).and(path("/category/category:c1"))
            .and(query_param("user_id","TestOwner")).and(query_param("soul_id","TestSoul"))
            .and(body_json(json!({"summary":"New notes","edited_by":"atomic:agent",
                "dossier_version":filed_version})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"category:c1",
                "summary":"New notes","updated_at":edited_at})))
            .expect(1).mount(&server).await;
        for (version, status, response) in [
            (C1_VERSION, 409, json!({"detail":"Dossier changed; read it again with get_atom."})),
            (filed_version.as_str(), 409, json!({"detail":"remove [M42] from dossier text first"})),
            (edited_version.as_str(), 200, json!({"id":"category:c1","summary":"New notes",
                "updated_at":detached_at,"summaries_revision":34})),
        ] {
            let dossier = Arc::clone(&dossier);
            Mock::given(method("DELETE")).and(path(format!("/category/category:c1/memory/{M42_ID}")))
                .and(query_param("user_id","TestOwner")).and(query_param("soul_id","TestSoul"))
                .and(body_json(json!({"dossier_version":version})))
                .respond_with(move |_: &wiremock::Request| {
                    if status == 200 {
                        *dossier.lock().unwrap() = response.clone();
                    }
                    ResponseTemplate::new(status).set_body_json(response.clone())
                })
                .expect(1).mount(&server).await;
        }
        let c2_version = "category:c2@2026-01-01T00:00:05Z";
        Mock::given(method("PUT")).and(path(format!("/category/category:c2/memory/{M42_ID}")))
            .and(body_json(json!({"dossier_version":c2_version})))
            .respond_with(ResponseTemplate::new(204)).expect(1).mount(&server).await;
        let (tx, rx) = std::sync::mpsc::channel();
        let mut session = core.chat_tool_session(cid, &user.id, HashMap::new(), config.clone(), None, None,
            move |event| { if matches!(&event, ChatEvent::MemuCommitted { .. }) { tx.send(event).unwrap(); } },
        ).await.unwrap();
        for (i, action) in [json!("remove"), json!(null), json!(true)].into_iter().enumerate() {
            let invalid = session.execute(&format!("invalid-{i}"), "file_memory", json!({
                "category_id":"category:c1","atom_id":"[M42]","dossier_version":C1_VERSION,"action":action
            })).await.unwrap();
            assert!(invalid.is_error && invalid.content.contains("action must be attach or detach"));
        }
        assert!(server.received_requests().await.unwrap().is_empty());
        let receipt = |content: &str| content.lines().find_map(|line| line.strip_prefix("dossier_version: ")).unwrap().to_string();
        let read = session.execute("read", "get_atom", json!({"atom_id":"category:c1"})).await.unwrap();
        assert!(!read.is_error && !read.content.contains("summaries_revision"));
        assert_eq!(session.citations.last().unwrap().excerpt, "Notes [M42]");
        let version = receipt(&read.content);
        assert_eq!(version, C1_VERSION);
        let file_args = json!({
            "category_id":"category:c1","atom_id":"[M42]","dossier_version":version
        });
        let filed = session.execute("file", "file_memory", file_args.clone()).await.unwrap();
        assert!(!filed.is_error, "{}", filed.content);
        assert!(!filed.content.contains(DOSSIER_REMINDER));
        assert!(matches!(rx.try_recv().unwrap(), ChatEvent::MemuCommitted {
            change: MemuCommittedChange::Updated { node, memory_id: Some(memory_id), previous_summary: None },
            user_id, soul_id,
        } if node["id"] == "category:c1" && node["summaries_revision"] == 32
            && memory_id == M42_ID && user_id == "TestOwner" && soul_id == "TestSoul"));
        let detach = |version: &str| json!({
            "category_id":"category:c1","atom_id":"[M42]","dossier_version":version,"action":"detach"
        });
        let stale = session.execute("detach-stale", "file_memory", detach(C1_VERSION)).await.unwrap();
        assert!(stale.is_error && stale.content.contains("Dossier changed"));
        let cited = session.execute("detach-cited", "file_memory", detach(&receipt(&filed.content))).await.unwrap();
        assert!(cited.is_error && cited.content.contains("remove [M42] from dossier text first"));
        assert!(rx.try_recv().is_err());
        let edit = session.execute("edit", "edit_atom", json!({
            "atom_id":"category:c1","dossier_version":receipt(&filed.content),
            "edits":[{"operation":"replace_all","content":"New notes"}]
        })).await.unwrap();
        assert!(!edit.is_error, "{}", edit.content);
        let saved: serde_json::Value = serde_json::from_str(&edit.content).unwrap();
        assert_eq!(saved["dossier_version"], edited_version);
        assert!(matches!(rx.try_recv().unwrap(), ChatEvent::MemuCommitted {
            change: MemuCommittedChange::Updated { memory_id: None, .. }, ..
        }));
        let detach_args = detach(saved["dossier_version"].as_str().unwrap());
        let detached = session.execute("detach", "file_memory", detach_args.clone()).await.unwrap();
        assert!(!detached.is_error && detached.content.starts_with("Detached "));
        assert!(!detached.content.contains(DOSSIER_REMINDER));
        assert_eq!(receipt(&detached.content), format!("category:c1@{detached_at}"));
        assert!(matches!(rx.try_recv().unwrap(), ChatEvent::MemuCommitted {
            change: MemuCommittedChange::Updated { node, memory_id: Some(memory_id), previous_summary: None },
            user_id, soul_id,
        } if node["id"] == "category:c1" && node["summary"] == "New notes"
            && memory_id == M42_ID && user_id == "TestOwner" && soul_id == "TestSoul"));
        let args = json!({"category_id":"category:c2","atom_id":"[M42]","dossier_version":c2_version,"action":"attach"});
        let filing_without_receipt = session.execute("file-c2", "file_memory", args.clone()).await.unwrap();
        assert!(!filing_without_receipt.is_error && filing_without_receipt.content.contains("Do not repeat this filing."));
        drop(session);
        let mut resumed = core.chat_tool_session(cid, &user.id, HashMap::new(), config, None, None,
            |event| assert!(!matches!(event, ChatEvent::MemuCommitted { .. })))
            .await.unwrap();
        let replay = resumed.execute("detach", "file_memory", detach_args).await.unwrap();
        assert!(!replay.is_error);
        assert_eq!(replay.content, detached.content);
        let replay = resumed.execute("file-c2", "file_memory", args).await.unwrap();
        assert!(!replay.is_error);
        assert_eq!(replay.content, filing_without_receipt.content);
        assert_eq!(server.received_requests().await.unwrap().len(), 13);

        let stale = resumed.execute("fresh-file", "file_memory", file_args.clone()).await.unwrap();
        assert!(stale.is_error && stale.content.contains("Dossier changed"));
        assert_eq!(dossier.lock().unwrap()["updated_at"], detached_at);
        let replay = resumed.execute("file", "file_memory", file_args).await.unwrap();
        assert!(!replay.is_error);
        assert_eq!(replay.content, filed.content);
        assert!(rx.try_recv().is_err());
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 15);
        server.verify().await;
    }

    #[tokio::test]
    async fn atomic_delete_uses_scoped_snapshot_and_preserves_citation_conflict() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{method, path, query_param}};
        let server = MockServer::start().await;
        let config = MemuToolConfig {
            base_url: server.uri(),
            user_id: "TestOwner".into(),
            soul_id: "TestSoul".into(),
        };
        scoped_m42_lookup()
            .respond_with(ResponseTemplate::new(200).set_body_json(m42_snapshot()))
            .expect(2).mount(&server).await;
        Mock::given(method("DELETE")).and(path(format!("/memory/{M42_ID}/agent-removal")))
            .and(query_param("user_id", "TestOwner"))
            .and(query_param("soul_id", "TestSoul"))
            .and(query_param("displayed_summary", "Owner saved text"))
            .respond_with(ResponseTemplate::new(409).set_body_json(json!({
                "detail": {"dossiers": [{"id": "category:c1", "ref": "[M42]"}]}
            }))).expect(1).mount(&server).await;
        let stale = execute_delete_memory("[M42]", "2026-01-01T00:00:00Z", Some(&config)).await;
        assert!(matches!(stale, Err(EditAtomError::Failed(message)) if message.contains("Memory changed")));
        assert!(server.received_requests().await.unwrap().iter().all(|request| request.method.as_str() == "GET"));
        let result = execute_delete_memory("[M42]", M42_UPDATED_AT, Some(&config)).await;
        assert!(matches!(result, Err(EditAtomError::Failed(message))
            if message.contains("category:c1") && message.contains("[M42]")));
    }

    #[tokio::test]
    async fn m42_input_targets_the_canonical_memory_in_chat_tools() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{body_json, method, path, query_param}};

        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("memory-ref.db")).unwrap();
        let cid = "fictional-memory-ref-conversation";
        let server = MockServer::start().await;
        scoped_m42_lookup().respond_with(ResponseTemplate::new(200).set_body_json(m42_snapshot()))
            .expect(5).mount(&server).await;
        Mock::given(method("GET")).and(path(format!("/memory/{M42_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(m42_snapshot())).expect(1).mount(&server).await;
        let mut saved = m42_snapshot();
        saved["summary"] = json!("Edited fictional text");
        saved["dossier_usages"] = json!([{"id":"category:c2","name":"Travel","cited":false}]);
        Mock::given(method("PATCH")).and(path(format!("/memory/{M42_ID}")))
            .and(query_param("user_id", "TestOwner")).and(query_param("soul_id", "TestSoul"))
            .and(body_json(json!({"summary":"Edited fictional text",
                "displayed_summary":"Owner saved text","edited_by":"atomic:agent"})))
            .respond_with(ResponseTemplate::new(200).set_body_json(saved))
            .expect(1).mount(&server).await;
        Mock::given(method("DELETE")).and(path(format!("/memory/{M42_ID}/agent-removal")))
            .and(query_param("user_id", "TestOwner")).and(query_param("soul_id", "TestSoul"))
            .and(query_param("displayed_summary", "Owner saved text"))
            .respond_with(ResponseTemplate::new(204)).expect(1).mount(&server).await;
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&events);
        let mut session = ChatToolSession::new(
            core.storage.clone(), cid.into(), Vec::new(), HashMap::new(),
            Some(MemuToolConfig { base_url: server.uri(), user_id: "TestOwner".into(), soul_id: "TestSoul".into() }),
            Some(PageContext { view: Some("atom".into()), atom_id: Some(M42_ID.into()), atom_title: None,
                atom_snippet: None, wiki_tag_id: None, wiki_tag_name: None, selected_tag_id: None }),
            Some(CanvasContext { clusters: Vec::new() }), None,
            Arc::new(move |event| match event {
                ChatEvent::CanvasAction { .. } | ChatEvent::MemuCommitted { .. } =>
                    captured.lock().unwrap().push(event),
                _ => {}
            }),
        );

        let read = session.execute("read-m42", "get_atom", json!({"atom_id":"[M42]"})).await.unwrap();
        assert!(!read.is_error, "{}", read.content);
        assert!(read.content.contains("[M42]") && !read.content.contains(M42_ID));
        assert_eq!(session.citations.last().unwrap().excerpt, "Owner saved text");
        assert!(session.citations.iter().any(|citation|
            citation.atom_id == M42_ID && citation.memory_ref == Some(42)));
        let legacy = session.execute("legacy-m42", "get_atom", json!({"atom_id":"memory-ref:M42"})).await.unwrap();
        assert!(!legacy.is_error, "{}", legacy.content);
        assert_eq!(legacy.content, read.content);
        let page = session.execute("page", "get_current_page_context", json!({})).await.unwrap();
        let context: serde_json::Value = serde_json::from_str(&page.content).unwrap();
        assert_eq!(context["visible_atom"]["id"], "[M42]");
        assert!(!page.content.contains(M42_ID));
        let focus = session.execute("focus-m42", "focus_atom", json!({"atom_id":"[M42]"})).await.unwrap();
        assert!(!focus.is_error, "{}", focus.content);
        let edit = session.execute("edit-m42", "edit_atom", json!({
            "atom_id":"[M42]", "updated_at":M42_UPDATED_AT,
            "edits":[{"operation":"replace_all","content":"Edited fictional text"}]
        })).await.unwrap();
        assert!(!edit.is_error, "{}", edit.content);
        let edited: serde_json::Value = serde_json::from_str(&edit.content).unwrap();
        assert_eq!(edited["atom_id"], "[M42]");
        assert_eq!(edited["snippet"], "Edited fictional text");
        assert_eq!(edited["filed_not_cited"], json!(["Travel (category:c2)"]));
        assert_eq!(edited["reminder"], DOSSIER_REMINDER);
        assert!(!edit.content.contains(M42_ID));
        let delete = session.execute("delete-m42", "delete_memory", json!({
            "atom_id":"[M42]", "updated_at":M42_UPDATED_AT
        })).await.unwrap();
        assert!(!delete.is_error, "{}", delete.content);

        {
            let events = events.lock().unwrap();
            assert_eq!(events.len(), 3);
            assert!(matches!(&events[0], ChatEvent::CanvasAction { conversation_id, action, params }
                if conversation_id == cid && action == "focus_atom" && params["atom_id"] == M42_ID));
            assert!(matches!(&events[1], ChatEvent::MemuCommitted {
                change: MemuCommittedChange::Updated { node, previous_summary: Some(previous), memory_id: None },
                user_id, soul_id,
            } if node["id"] == M42_ID && node["summary"] == "Edited fictional text"
                && previous == "Owner saved text" && user_id == "TestOwner" && soul_id == "TestSoul"));
            assert!(matches!(&events[2], ChatEvent::MemuCommitted {
                change: MemuCommittedChange::Deleted { id, by_agent: true }, user_id, soul_id,
            } if id == M42_ID && user_id == "TestOwner" && soul_id == "TestSoul"));
        }
        server.verify().await;

        for (case, marker, response) in [
            ("historical", "[M42]", json!({"historical":true,"memory_ref":42})),
            ("wrong ref", "[M42]", json!({"memory_ref":43})),
            ("missing ref", "[M42]", json!({})),
            ("malformed ref", "[M42]", json!({"memory_ref":"[M42]"})),
            ("malformed marker", "[M42x]", json!({"memory_ref":42})),
        ] {
            server.reset().await;
            let mut node = m42_snapshot();
            let fields = node.as_object_mut().unwrap();
            fields.remove("memory_ref");
            fields.extend(response.as_object().unwrap().clone());
            scoped_m42_lookup().respond_with(ResponseTemplate::new(200).set_body_json(node))
                .expect(match case { "malformed marker" => 0, "historical" => 2, _ => 3 })
                .mount(&server).await;
            for tool in ["edit_atom", "file_memory", "delete_memory"] {
                if case == "historical" && tool == "file_memory" {
                    continue;
                }
                let args = match tool {
                    "edit_atom" => json!({"atom_id":marker,"updated_at":M42_UPDATED_AT,
                        "edits":[{"operation":"replace_all","content":"Rejected edit"}]}),
                    "file_memory" => json!({"atom_id":marker,"category_id":"category:c1","dossier_version":C1_VERSION}),
                    _ => json!({"atom_id":marker,"updated_at":M42_UPDATED_AT}),
                };
                let result = session.execute(&format!("{case}-{tool}"), tool, args).await.unwrap();
                assert!(result.is_error, "{case}: {tool} accepted {marker}");
            }
            assert!(server.received_requests().await.unwrap().iter().all(|request|
                request.method.as_str() == "GET" && marker == "[M42]"),
                "{case}: an invalid or historical target reached a write or an unexpected lookup");
            assert_eq!(events.lock().unwrap().len(), 3, "{case}: unexpected event");
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn legacy_memory_ref_rejects_invalid_inputs_and_mismatched_receipts() {
        use wiremock::{MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let config = MemuToolConfig {
            base_url: server.uri(), user_id: "TestOwner".into(), soul_id: "TestSoul".into(),
        };
        for id in ["memory-ref:M0", "memory-ref:M042", "memory-ref:M42x", "memory-ref:M9223372036854775808"] {
            assert!(fetch_memu_node(&config, id).await.unwrap().is_none(), "{id}");
        }
        assert!(server.received_requests().await.unwrap().is_empty());

        for (field, value) in [("memory_ref", json!(43)), ("memory_ref", json!(null)), ("id", json!("category:c1"))] {
            server.reset().await;
            let mut node = m42_snapshot();
            node[field] = value;
            scoped_m42_lookup().respond_with(ResponseTemplate::new(200).set_body_json(node))
                .expect(1).mount(&server).await;
            assert!(fetch_memu_node(&config, "memory-ref:M42").await.unwrap().is_none(), "{field}");
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn unknown_memu_write_is_checkpointed_and_cannot_repeat() {
        use crate::{AtomicChatBackend as Backend, AtomicChatRequest as Request};
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{body_json, method, path},
        };
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("unknown-write.db")).unwrap();
        let conv = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        let cid = &conv.conversation.id;
        let user = core
            .admit_chat_turn(
                cid,
                "TestOwner",
                "TestSoul",
                &Backend::Api,
                &new_chat_request("Append to a fictional dossier"),
                200_000,
            )
            .await
            .unwrap();
        let server = MockServer::start().await;
        let summary = Arc::new(Mutex::new("Base text".to_string()));
        let read_summary = Arc::clone(&summary);
        Mock::given(method("GET")).and(path("/memory/category:fictional"))
            .respond_with(move |_: &wiremock::Request| ResponseTemplate::new(200).set_body_json(json!({
                "id":"category:fictional", "label":"Fictional dossier", "description":"A fictional description",
                "summary":read_summary.lock().unwrap().clone(), "updated_at":C1_UPDATED_AT
            }))).expect(1).mount(&server).await;
        let written_summary = Arc::clone(&summary);
        Mock::given(method("PATCH")).and(path("/category/category:fictional"))
            .and(body_json(json!({"summary":"Base text\naddition",
                "dossier_version":format!("category:fictional@{C1_UPDATED_AT}"), "edited_by":"atomic:agent"})))
            .respond_with(move |request: &wiremock::Request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                *written_summary.lock().unwrap() = body["summary"].as_str().unwrap().to_string();
                ResponseTemplate::new(500).set_body_string("Fictional error after commit")
            }).expect(1).mount(&server).await;
        let mut tools = ChatToolSession::new(
            core.storage.clone(),
            cid.to_string(),
            vec![],
            HashMap::new(),
            Some(MemuToolConfig {
                base_url: server.uri(),
                user_id: "TestOwner".into(),
                soul_id: "TestSoul".into(),
            }),
            None,
            None,
            None,
            Arc::new(|_| {}),
        );
        tools
            .bind_user_turn(&user.id, None, vec![], vec![], vec![], false)
            .await
            .unwrap();
        let args = json!({"atom_id":"category:fictional", "dossier_version":format!("category:fictional@{C1_UPDATED_AT}"),
            "edits":[{"operation":"append", "text":"\naddition"}]});
        assert!(
            tools
                .execute("edit-first", "edit_atom", args.clone())
                .await
                .err()
                .unwrap()
                .contains("unknown")
        );
        assert!(
            tools
                .execute("edit-again", "edit_atom", args)
                .await
                .err()
                .unwrap()
                .contains("unknown")
        );
        assert_eq!(*summary.lock().unwrap(), "Base text\naddition");
        let saved = core.get_conversation(cid).await.unwrap().unwrap();
        let call = &saved.messages.last().unwrap().tool_calls[0];
        assert_eq!(call.status, "failed");
        assert_eq!(call.tool_output.as_ref().unwrap()["outcome_unknown"], true);
        let recovered = core.saved_chat_tool_records(cid, &user.id, MemuToolConfig {
            base_url: server.uri(), user_id: "TestOwner".into(), soul_id: "TestSoul".into(),
        }).await.unwrap();
        assert_eq!(recovered.tool_calls.len(), 1);
        assert_eq!(recovered.tool_calls[0].tool_output.as_ref().unwrap()["outcome_unknown"], true);
        assert_eq!(*summary.lock().unwrap(), "Base text\naddition");
        // Prove the saved tool flag blocks Retry even if the caller misses uncertainty.
        core.fail_chat_turn(cid, &user.id, "Unknown edit outcome", false, None)
            .await
            .unwrap();
        assert!(
            core.admit_chat_turn(
                cid,
                "TestOwner",
                "TestSoul",
                &Backend::Api,
                &Request::Retry {
                    user_message_id: user.id
                },
                200_000
            )
            .await
            .unwrap_err()
            .to_string()
            .contains("unknown")
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn saved_api_replay_preserves_known_failures_without_restoring_capabilities() {
        use crate::AtomicChatBackend as Backend;
        use wiremock::{
            Mock, MockServer,
            matchers::{method, path},
        };
        for provider in ["openai_compat", "ollama"] {
            let dir = TempDir::new().unwrap();
            let core = AtomicCore::open_or_create(dir.path().join("api-history.db")).unwrap();
            let conv = core
                .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
                .await
                .unwrap();
            let cid = &conv.conversation.id;
            let user = core
                .admit_chat_turn(
                    cid,
                    "TestOwner",
                    "TestSoul",
                    &Backend::Api,
                    &new_chat_request("Continue from saved results"),
                    200_000,
                )
                .await
                .unwrap();
            let calls = vec![
                ChatToolCall {
                    id: "old-page".into(),
                    message_id: user.id.clone(),
                    tool_name: "get_current_page_context".into(),
                    tool_input: json!({}),
                    tool_output: Some(json!("Previous page\nverbatim")),
                    status: "complete".into(),
                    created_at: user.created_at.clone(),
                    completed_at: None,
                },
                ChatToolCall {
                    id: "failed-read".into(),
                    message_id: user.id.clone(),
                    tool_name: "get_atom".into(),
                    tool_input: json!({"atom_id":"memory:missing"}),
                    tool_output: Some(json!({"error":"Fictional missing memory"})),
                    status: "failed".into(),
                    created_at: user.created_at.clone(),
                    completed_at: None,
                },
            ];
            core.storage
                .save_chat_tool_state_sync(cid, &user.id, &calls, &[], 0)
                .await
                .unwrap();
            let server = MockServer::start().await;
            let response = if provider == "ollama" {
                wiremock::ResponseTemplate::new(200).set_body_string(
                format!("{}\n", json!({"message":{"role":"assistant","content":"Saved evidence considered."},"done":true}))
            )
            } else {
                api_test_response(json!({"content":"Saved evidence considered."}))
            };
            Mock::given(method("POST"))
                .and(path(if provider == "ollama" {
                    "/api/chat"
                } else {
                    "/v1/chat/completions"
                }))
                .respond_with(response)
                .expect(1)
                .mount(&server)
                .await;
            let mut settings = api_test_settings(&server.uri());
            if provider == "ollama" {
                settings.extend([
                    ("provider".to_string(), "ollama".to_string()),
                    ("ollama_host".to_string(), server.uri()),
                    (
                        "ollama_llm_model".to_string(),
                        "fictional-model".to_string(),
                    ),
                    ("ollama_context_length".to_string(), "200000".to_string()),
                ]);
            }
            let scope = MemuToolConfig {
                base_url: server.uri(),
                user_id: "TestOwner".into(),
                soul_id: "TestSoul".into(),
            };
            let wrong = MemuToolConfig {
                soul_id: "OtherSoul".into(),
                ..scope.clone()
            };
            assert!(
                core.execute_saved_chat_turn(cid, &user.id, |_| {}, settings.clone(), wrong)
                    .await
                    .is_err()
            );
            assert!(
                core.execute_saved_chat_turn(
                    cid,
                    "other-turn",
                    |_| {},
                    settings.clone(),
                    scope.clone()
                )
                .await
                .is_err()
            );
            core.execute_saved_chat_turn(cid, &user.id, |_| {}, settings.clone(), scope.clone())
                .await
                .unwrap();
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 1);
            let request: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
            assert!(
                !request["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|tool| tool["function"]["name"] == "get_current_page_context")
            );
            let results: Vec<_> = request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["role"] == "tool")
                .collect();
            assert_eq!(results[0]["content"], "Previous page\nverbatim");
            assert_eq!(
                results[1]["content"],
                "{\"error\":\"Fictional missing memory\"}"
            );
            let call = request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|message| message["tool_calls"].is_array())
                .unwrap();
            assert_eq!(
                call["tool_calls"][0]["function"]["arguments"].is_object(),
                provider == "ollama"
            );
            let user = core
                .admit_chat_turn(
                    cid,
                    "TestOwner",
                    "TestSoul",
                    &Backend::Api,
                    &new_chat_request("Interrupted work"),
                    200_000,
                )
                .await
                .unwrap();
            let mut interrupted = calls[0].clone();
            interrupted.id = "interrupted".into();
            interrupted.message_id = user.id.clone();
            interrupted.status = "running".into();
            interrupted.tool_output = None;
            core.storage
                .save_chat_tool_state_sync(cid, &user.id, &[interrupted], &[], 0)
                .await
                .unwrap();
            assert!(
                core.execute_saved_chat_turn(cid, &user.id, |_| {}, settings, scope)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("unknown")
            );
            assert_eq!(server.received_requests().await.unwrap().len(), 1);
            let saved = core.get_conversation(cid).await.unwrap().unwrap();
            assert_eq!(
                saved.messages.last().unwrap().tool_calls[0]
                    .tool_output
                    .as_ref()
                    .unwrap()["outcome_unknown"],
                true
            );
        }
    }

    #[tokio::test]
    async fn lifecycle_retry_reuses_saved_input_context_and_allowance() {
        use crate::{AtomicChatBackend as Backend, AtomicChatRequest as Request};
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("retry.db");
        let core = AtomicCore::open_or_create(&path).unwrap();
        let conv = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        let cid = &conv.conversation.id;
        let request = Request::New {
            content: "Inspect this fictional page".into(),
            page_context: Some(
                serde_json::from_value(json!({"view":"reader", "atom_id":"fictional-page"}))
                    .unwrap(),
            ),
            canvas_context: Some(CanvasContext {
                clusters: vec![CanvasClusterSummary {
                    label: "Fictional cluster".into(),
                    atom_count: 2,
                }],
            }),
        };
        let user = core
            .admit_chat_turn(
                cid,
                "TestOwner",
                "TestSoul",
                &Backend::Api,
                &request,
                200_000,
            )
            .await
            .unwrap();
        core.fail_chat_turn(cid, &user.id, "Fictional network failure", false, None)
            .await
            .unwrap();
        let before = core
            .get_conversation(cid)
            .await
            .unwrap()
            .unwrap()
            .conversation
            .atomic_chat_state
            .unwrap();
        let retry = Request::Retry {
            user_message_id: user.id.clone(),
        };
        for (owner, request, capacity) in [
            ("WrongOwner", retry.clone(), 128_000),
            (
                "TestOwner",
                Request::Retry {
                    user_message_id: "other-turn".into(),
                },
                128_000,
            ),
            ("TestOwner", retry.clone(), 20_000),
        ] {
            assert!(
                core.admit_chat_turn(cid, owner, "TestSoul", &Backend::Api, &request, capacity)
                    .await
                    .is_err()
            );
        }
        let unchanged = core.get_conversation(cid).await.unwrap().unwrap();
        assert_eq!(unchanged.messages.len(), 1);
        assert_eq!(unchanged.conversation.atomic_chat_state.unwrap(), before);
        let reused = core
            .admit_chat_turn(cid, "TestOwner", "TestSoul", &Backend::Api, &retry, 128_000)
            .await
            .unwrap();
        assert_eq!(reused.id, user.id);
        let reopened = AtomicCore::open_or_create(&path).unwrap();
        let saved = reopened.get_conversation(cid).await.unwrap().unwrap();
        assert_eq!(saved.messages.len(), 1);
        let state = saved.conversation.atomic_chat_state.unwrap();
        assert_eq!(state.context_window_tokens, Some(128_000));
        assert_eq!(
            state.active.as_ref().unwrap().page_context,
            before.active.as_ref().unwrap().page_context
        );
        assert_eq!(
            state.active.as_ref().unwrap().canvas_context,
            before.active.as_ref().unwrap().canvas_context
        );
        assert!(
            core.admit_chat_turn(cid, "TestOwner", "TestSoul", &Backend::Api, &retry, 128_000)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn lifecycle_recap_retries_and_publishes_without_erasing_failed_turn() {
        use crate::{
            AtomicChatBackend as Backend, AtomicChatPhase as Phase,
            AtomicChatRecapOutcome as Outcome, AtomicChatRequest as Request,
        };
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("recap.db")).unwrap();
        let conv = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        let cid = &conv.conversation.id;
        let user = core
            .admit_chat_turn(
                cid,
                "TestOwner",
                "TestSoul",
                &Backend::Api,
                &new_chat_request("Fictional request"),
                200_000,
            )
            .await
            .unwrap();
        let recap = Request::Recap {
            instruction: "Fictional recap control".into(),
        };
        assert!(
            core.admit_chat_turn(cid, "TestOwner", "TestSoul", &Backend::Api, &recap, 200_000)
                .await
                .is_err()
        );
        core.fail_chat_turn(cid, &user.id, "Fictional unknown outcome", true, None)
            .await
            .unwrap();
        let ordinary = core
            .get_conversation(cid)
            .await
            .unwrap()
            .unwrap()
            .conversation
            .atomic_chat_state
            .unwrap()
            .active;
        core.set_chat_phase(cid, "TestOwner", "TestSoul", &Backend::Api, &Phase::Closing)
            .await
            .unwrap();
        assert!(
            core.admit_chat_turn(
                cid,
                "TestOwner",
                "TestSoul",
                &Backend::Api,
                &Request::Retry {
                    user_message_id: user.id.clone()
                },
                200_000
            )
            .await
            .is_err()
        );
        let control = core
            .admit_chat_turn(cid, "TestOwner", "TestSoul", &Backend::Api, &recap, 200_000)
            .await
            .unwrap();
        assert!(
            core.set_chat_phase(cid, "TestOwner", "TestSoul", &Backend::Api, &Phase::Closed)
                .await
                .is_err()
        );
        core.fail_chat_turn(cid, &control.id, "Fictional recap failure", true, None)
            .await
            .unwrap();
        assert!(
            core.set_chat_phase(cid, "TestOwner", "TestSoul", &Backend::Api, &Phase::Closed)
                .await
                .is_err()
        );
        let retried = core
            .admit_chat_turn(cid, "TestOwner", "TestSoul", &Backend::Api, &recap, 200_000)
            .await
            .unwrap();
        assert_eq!(retried.id, control.id);
        let records = ChatToolRecords {
            tool_calls: vec![],
            citations: vec![],
            citation_index: 0,
            prior_citations: vec![],
        };
        assert!(
            core.save_chat_reply(cid, Some(&user.id), "Not the recap result", &records, None)
                .await
                .is_err()
        );
        core.database().unwrap().conn.lock().unwrap().execute_batch(
            "CREATE TRIGGER fail_recap BEFORE UPDATE OF atomic_chat_state ON conversations BEGIN SELECT RAISE(ABORT, 'fictional save failure'); END;"
        ).unwrap();
        assert!(
            core.save_chat_reply(cid, Some(&control.id), "Fictional summary", &records, None)
                .await
                .is_err()
        );
        let failed_save = core.get_conversation(cid).await.unwrap().unwrap();
        assert_eq!(failed_save.messages.len(), 2);
        assert_eq!(
            failed_save
                .conversation
                .atomic_chat_state
                .unwrap()
                .recap
                .unwrap()
                .outcome,
            Outcome::Running
        );
        core.database()
            .unwrap()
            .conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_recap;")
            .unwrap();
        let reply = core
            .save_chat_reply(cid, Some(&control.id), "Fictional summary", &records, None)
            .await
            .unwrap();
        let saved = core.get_conversation(cid).await.unwrap().unwrap();
        let state = saved.conversation.atomic_chat_state.unwrap();
        assert_eq!(state.phase, Phase::Closing);
        assert_eq!(state.active, ordinary);
        assert_eq!(
            state.recap.unwrap().outcome,
            Outcome::Complete {
                reply_message_id: reply.id.clone()
            }
        );
        assert!(
            core.admit_chat_turn(cid, "TestOwner", "TestSoul", &Backend::Api, &recap, 200_000)
                .await
                .unwrap_err()
                .to_string()
                .contains("Reuse")
        );
        assert_eq!(
            core.get_conversation(cid)
                .await
                .unwrap()
                .unwrap()
                .messages
                .len(),
            3
        );
        core.set_chat_phase(cid, "TestOwner", "TestSoul", &Backend::Api, &Phase::Closed)
            .await
            .unwrap();
        let saved = core.get_conversation(cid).await.unwrap().unwrap();
        assert_eq!(
            saved.messages.last().unwrap().message.content,
            "Fictional summary"
        );
        assert_eq!(
            saved.conversation.atomic_chat_state.unwrap().active,
            ordinary
        );
    }

    #[tokio::test]
    async fn lifecycle_unknown_native_recap_stays_blocked_after_api_recovery() {
        use crate::{
            AtomicChatBackend as Backend, AtomicChatPhase as Phase,
            AtomicChatRecapOutcome as Outcome, AtomicChatRequest as Request,
        };
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("recap-unknown.db")).unwrap();
        for backend in [Backend::Api, Backend::ClaudeCode] {
            let conv = core
                .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
                .await
                .unwrap();
            let cid = &conv.conversation.id;
            core.set_chat_phase(cid, "TestOwner", "TestSoul", &backend, &Phase::Closing)
                .await
                .unwrap();
            let request = Request::Recap {
                instruction: "Fictional tool-free recap".into(),
            };
            let control = core
                .admit_chat_turn(cid, "TestOwner", "TestSoul", &backend, &request, 200_000)
                .await
                .unwrap();
            core.fail_chat_turn(cid, &control.id, "Fictional lost result", true, None)
                .await
                .unwrap();
            let before = core
                .get_conversation(cid)
                .await
                .unwrap()
                .unwrap()
                .conversation
                .atomic_chat_state
                .unwrap();
            assert_eq!(before.context_window_tokens,
                if backend == Backend::Api { Some(200_000) } else { None });
            assert!(matches!(
                before.recap.as_ref().unwrap().outcome,
                Outcome::Uncertain { .. }
            ));
            let retry = core
                .admit_chat_turn(cid, "TestOwner", "TestSoul", &backend, &request, 128_000)
                .await;
            if backend == Backend::Api {
                assert_eq!(retry.unwrap().id, control.id);
            } else {
                assert!(retry.is_err());
                assert_eq!(
                    core.get_conversation(cid)
                        .await
                        .unwrap()
                        .unwrap()
                        .conversation
                        .atomic_chat_state
                        .unwrap(),
                    before
                );
            }
        }
    }

    #[tokio::test]
    async fn lifecycle_legacy_retry_distinguishes_recap_and_unknown_effects() {
        use crate::{
            AtomicChatBackend as Backend, AtomicChatPhase as Phase, AtomicChatRequest as Request,
        };
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("legacy.db")).unwrap();
        for (content, tool_status, legacy_control) in [
            ("Fictional legacy request", None, false),
            ("This Atomic session is ending. Write a recap of your activity is a quote", None, false),
            ("Fictional interrupted request", Some("failed"), false),
            ("Fictional running tool", Some("running"), false),
            (
                "This Atomic session is ending. Write a recap of your activity with TestOwner\nFull Atomic transcript:\nOlder dialogue",
                None, true,
            ),
            (
                "This Atomic session is ending. Write a recap of your activity with TestOwner\r\nFull Atomic transcript:\r\nOlder dialogue",
                None, true,
            ),
        ] {
            let conv = core
                .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
                .await
                .unwrap();
            let cid = &conv.conversation.id;
            let user = core.save_message(cid, "user", content).await.unwrap();
            let initial = crate::chat::bound_chat_state(None, &Backend::Api, Some("user")).unwrap();
            let close = Request::Recap { instruction: "Fresh tool-free recap".into() };
            let (control, _) = crate::chat::chat_admission_input(&initial, Some(&user), &close);
            assert_eq!(crate::chat::is_atomic_recap_prompt(content), legacy_control);
            assert_eq!(control.is_some(), legacy_control);
            if let Some(status) = tool_status {
                let call = ChatToolCall {
                    id: Uuid::new_v4().to_string(),
                    message_id: user.id.clone(),
                    tool_name: "edit_atom".into(),
                    tool_input: json!({}),
                    tool_output: (status != "running").then(|| json!({"outcome_unknown":true})),
                    status: status.into(),
                    created_at: user.created_at.clone(),
                    completed_at: None,
                };
                core.storage
                    .save_chat_tool_state_sync(cid, &user.id, &[call], &[], 0)
                    .await
                    .unwrap();
            }
            let result = core
                .admit_chat_turn(
                    cid,
                    "TestOwner",
                    "TestSoul",
                    &Backend::Api,
                    &Request::Retry {
                        user_message_id: user.id.clone(),
                    },
                    200_000,
                )
                .await;
            if tool_status.is_some() {
                assert!(result.unwrap_err().to_string().contains("unknown"));
            } else if legacy_control {
                assert!(result.unwrap_err().to_string().contains("legacy recap"));
                core.set_chat_phase(cid, "TestOwner", "TestSoul", &Backend::Api, &Phase::Closing)
                    .await
                    .unwrap();
                let recap = core
                    .admit_chat_turn(
                        cid,
                        "TestOwner",
                        "TestSoul",
                        &Backend::Api,
                        &Request::Recap {
                            instruction: "Do not insert another control".into(),
                        },
                        200_000,
                    )
                    .await
                    .unwrap();
                assert_eq!(recap.id, user.id);
            } else {
                let reused = result.unwrap();
                assert_eq!(reused.id, user.id);
                let state = core
                    .get_conversation(cid)
                    .await
                    .unwrap()
                    .unwrap()
                    .conversation
                    .atomic_chat_state
                    .unwrap();
                assert!(state.active.unwrap().page_context.is_none());
            }
            assert_eq!(
                core.get_conversation(cid)
                    .await
                    .unwrap()
                    .unwrap()
                    .messages
                    .len(),
                1
            );
        }
        let old: crate::AtomicChatState = serde_json::from_value(json!({"backend":"api", "phase":"open", "active":{"user_message_id":"old", "status":"failed", "error":null}})).unwrap();
        assert!(old.recap.is_none() && old.context_window_tokens.is_none());
        assert!(old.active.unwrap().canvas_context.is_none());
    }

    #[tokio::test]
    async fn lifecycle_admission_and_publication_survive_restart_without_reopening() {
        use crate::models::{AtomicChatBackend, AtomicChatPhase, AtomicChatTurnStatus};
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("atomic.db");
        let core = AtomicCore::open_or_create(&db_path).unwrap();
        let conv = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        let cid = &conv.conversation.id;
        let backend = AtomicChatBackend::ClaudeCode;
        assert!(matches!(
            core.admit_chat_turn(
                cid,
                "WrongOwner",
                "TestSoul",
                &backend,
                &new_chat_request("No admission"),
                200_000
            )
            .await,
            Err(crate::AtomicCoreError::Validation(_))
        ));
        core.database()
            .unwrap()
            .conn
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER fail_admission BEFORE UPDATE OF atomic_chat_state ON conversations
             BEGIN SELECT RAISE(ABORT, 'fictional admission failure'); END;",
            )
            .unwrap();
        assert!(
            core.admit_chat_turn(
                cid,
                "TestOwner",
                "TestSoul",
                &backend,
                &new_chat_request("Rolled back input"),
                200_000
            )
            .await
            .is_err()
        );
        let unchanged = core.get_conversation(cid).await.unwrap().unwrap();
        assert!(
            unchanged.messages.is_empty() && unchanged.conversation.atomic_chat_state.is_none()
        );
        core.database()
            .unwrap()
            .conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_admission;")
            .unwrap();
        let user = core
            .admit_chat_turn(
                cid,
                "TestOwner",
                "TestSoul",
                &backend,
                &new_chat_request("A fictional turn"),
                200_000,
            )
            .await
            .unwrap();
        let reopened = AtomicCore::open_or_create(&db_path).unwrap();
        let saved = reopened.get_conversation(cid).await.unwrap().unwrap();
        let state = saved.conversation.atomic_chat_state.as_ref().unwrap();
        assert_eq!(state.backend, backend);
        let first_attempt = state.active.as_ref().unwrap().native_attempt_id.clone().unwrap();
        assert_eq!(state.active.as_ref().unwrap().user_message_id, user.id);
        assert_eq!(
            state.active.as_ref().unwrap().status,
            AtomicChatTurnStatus::Running
        );
        assert!(
            reopened
                .admit_chat_turn(
                    cid,
                    "TestOwner",
                    "TestSoul",
                    &backend,
                    &new_chat_request("Duplicate"),
                    200_000
                )
                .await
                .is_err()
        );
        let mismatch = reopened
            .admit_chat_turn(
                cid,
                "TestOwner",
                "TestSoul",
                &AtomicChatBackend::Api,
                &new_chat_request("Wrong backend"),
                200_000,
            )
            .await
            .err()
            .unwrap();
        assert!(
            mismatch
                .to_string()
                .contains("original claude_code setting")
        );
        let records = ChatToolRecords {
            tool_calls: Vec::new(),
            citations: Vec::new(),
            citation_index: 0,
            prior_citations: Vec::new(),
        };
        let usage = crate::AtomicChatUsage {
            turn_id: user.id.clone(), message_id: "native-message".into(),
            input_tokens: 12, cache_creation_input_tokens: 30,
            cache_read_input_tokens: 100, output_tokens: 8,
        };
        let outcome = |usage: &crate::AtomicChatUsage, attempt: &str| crate::AtomicChatNativeOutcome { attempt_id: attempt.into(), usage: Some(usage.clone()), input_recorded: Some(true), context_tokens: Some(150) };
        reopened.fail_chat_turn(cid, &user.id, "Recorded native failure", false, Some(&outcome(&usage, &first_attempt)))
            .await.unwrap();
        let failed = reopened.get_conversation(cid).await.unwrap().unwrap();
        assert_eq!(failed.conversation.atomic_chat_state.as_ref().unwrap().active.as_ref().unwrap().native_input_recorded, Some(true));
        assert_eq!(failed.conversation.atomic_chat_state.as_ref().unwrap().native_context_tokens, Some(150));
        assert_eq!(failed.conversation.atomic_chat_state.unwrap().native_usage, Some(usage.clone()));
        let before = serde_json::to_value(reopened.get_conversation(cid).await.unwrap()).unwrap();
        let retry = crate::AtomicChatRequest::Retry { user_message_id: user.id.clone() };
        let native_scope = MemuToolConfig { base_url: "http://127.0.0.1:1".into(),
            user_id: "TestOwner".into(), soul_id: "TestSoul".into() };
        let (projected, tokens) = reopened.project_claude_chat_input(cid, &retry,
            HashMap::new(), native_scope.clone(), false, Some("Continue the recorded turn.")).await.unwrap();
        assert!(projected.system_prompt.is_none());
        assert!(projected.prompt.ends_with("[Atomic control, not user dialogue]\nContinue the recorded turn."));
        assert!(!projected.prompt.contains("[User message]"));
        assert!(!projected.prompt.contains("A fictional turn"));
        assert!(tokens > count_tokens(&projected.prompt));
        let recap = crate::AtomicChatRequest::Recap { instruction: "Recap without tools.".into() };
        let (projected, tokens) = reopened.project_claude_chat_input(cid, &recap,
            HashMap::new(), native_scope.clone(), false, None).await.unwrap();
        assert!(projected.system_prompt.is_none());
        assert_eq!(projected.prompt, "[Atomic control, not user dialogue]\nRecap without tools.");
        assert_eq!(tokens, count_tokens(&projected.prompt) + 8);
        let brief = [("memu_response_sentences".into(), "3".into())].into_iter().collect();
        let (projected, tokens) = reopened.project_claude_chat_input(cid, &recap,
            brief, native_scope.clone(), false, None).await.unwrap();
        assert!(projected.system_prompt.is_none());
        assert_eq!(projected.prompt, "[Atomic control, not user dialogue]\nRecap without tools.");
        assert_eq!(tokens, count_tokens(&projected.prompt) + 8);
        assert!(reopened.project_claude_chat_input(cid, &recap, HashMap::new(),
            native_scope, true, None).await.is_err());
        assert_eq!(serde_json::to_value(reopened.get_conversation(cid).await.unwrap()).unwrap(), before);
        assert!(reopened.fail_chat_turn(cid, &user.id, "Late failure", false, None)
            .await.is_err());
        reopened.admit_chat_turn(cid, "TestOwner", "TestSoul", &backend,
            &crate::AtomicChatRequest::Retry { user_message_id: user.id.clone() }, 200_000)
            .await.unwrap();
        let retry_state = reopened.get_conversation(cid).await.unwrap().unwrap().conversation.atomic_chat_state.unwrap();
        let retry_attempt = retry_state.active.unwrap().native_attempt_id.unwrap();
        assert_ne!(retry_attempt, first_attempt);
        assert!(reopened.fail_chat_turn(cid, &user.id, "Stale native attempt", true, Some(&outcome(&usage, &first_attempt))).await.is_err());
        let final_usage = crate::AtomicChatUsage { input_tokens: 20, ..usage.clone() };
        let wrong_usage = crate::AtomicChatUsage { turn_id: "other-turn".into(), ..final_usage.clone() };
        assert!(reopened.save_chat_reply(cid, Some(&user.id), "Wrong usage", &records, Some(&outcome(&wrong_usage, &retry_attempt)))
            .await.is_err());
        assert!(
            reopened
                .save_chat_reply(cid, Some("other-turn"), "Wrong result", &records, None)
                .await
                .is_err()
        );
        assert!(
            reopened
                .save_chat_reply(cid, None, "Unbound result", &records, None)
                .await
                .is_err()
        );
        assert!(
            reopened
                .fail_chat_turn(cid, "other-turn", "Stale error", true, None)
                .await
                .is_err()
        );
        reopened
            .set_chat_phase(
                cid,
                "TestOwner",
                "TestSoul",
                &backend,
                &AtomicChatPhase::Closing,
            )
            .await
            .unwrap();
        assert!(
            reopened
                .set_chat_phase(
                    cid,
                    "TestOwner",
                    "TestSoul",
                    &backend,
                    &AtomicChatPhase::Closed
                )
                .await
                .is_err()
        );
        reopened
            .database()
            .unwrap()
            .conn
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER fail_completion BEFORE UPDATE OF atomic_chat_state ON conversations
             BEGIN SELECT RAISE(ABORT, 'fictional completion failure'); END;",
            )
            .unwrap();
        assert!(
            reopened
                .save_chat_reply(cid, Some(&user.id), "Retained reply", &records, Some(&outcome(&final_usage, &retry_attempt)))
                .await
                .is_err()
        );
        let retained = reopened.get_conversation(cid).await.unwrap().unwrap();
        assert_eq!(retained.messages.len(), 1);
        assert_eq!(retained.conversation.atomic_chat_state.as_ref().unwrap().native_usage, Some(usage));
        assert_eq!(
            retained
                .conversation
                .atomic_chat_state
                .unwrap()
                .active
                .unwrap()
                .user_message_id,
            user.id
        );
        reopened
            .database()
            .unwrap()
            .conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_completion;")
            .unwrap();
        reopened.fail_chat_turn(cid, &user.id, "Lost delivery; native result recoverable", true,
            Some(&crate::AtomicChatNativeOutcome { attempt_id: retry_attempt.clone(), usage: None, input_recorded: Some(false), context_tokens: None })).await.unwrap();
        assert_eq!(reopened.get_conversation(cid).await.unwrap().unwrap().conversation.atomic_chat_state.unwrap().native_context_tokens, None);
        assert_eq!(reopened.get_conversation(cid).await.unwrap().unwrap().conversation.atomic_chat_state.unwrap().active.unwrap().native_input_recorded, Some(true));
        reopened
            .save_chat_reply(cid, Some(&user.id), "Retained reply", &records, Some(&outcome(&final_usage, &retry_attempt)))
            .await
            .unwrap();
        let completed = reopened.get_conversation(cid).await.unwrap().unwrap();
        let state = completed.conversation.atomic_chat_state.unwrap();
        assert_eq!(state.phase, AtomicChatPhase::Closing);
        assert!(state.active.is_none());
        assert_eq!(state.native_usage, Some(final_usage));
        assert!(
            reopened
                .save_chat_reply(cid, Some(&user.id), "Duplicate reply", &records, None)
                .await
                .is_err()
        );
        reopened
            .set_chat_phase(
                cid,
                "TestOwner",
                "TestSoul",
                &backend,
                &AtomicChatPhase::Closed,
            )
            .await
            .unwrap();
        reopened
            .set_chat_phase(
                cid,
                "TestOwner",
                "TestSoul",
                &backend,
                &AtomicChatPhase::Closed,
            )
            .await
            .unwrap();
        assert!(
            reopened
                .set_chat_phase(
                    cid,
                    "TestOwner",
                    "TestSoul",
                    &backend,
                    &AtomicChatPhase::Open
                )
                .await
                .is_err()
        );
        assert!(
            reopened
                .admit_chat_turn(
                    cid,
                    "TestOwner",
                    "TestSoul",
                    &backend,
                    &new_chat_request("After closure"),
                    200_000
                )
                .await
                .is_err()
        );
        let listed = reopened
            .get_conversations(None, 20, 0, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        assert_eq!(
            listed[0]
                .conversation
                .atomic_chat_state
                .as_ref()
                .unwrap()
                .phase,
            AtomicChatPhase::Closed
        );
    }

    #[tokio::test]
    async fn lifecycle_failures_and_legacy_api_history_block_blind_replay() {
        use crate::models::{AtomicChatBackend, AtomicChatTurnStatus};
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("atomic.db");
        let core = AtomicCore::open_or_create(&db_path).unwrap();
        for uncertain in [false, true] {
            let conv = core
                .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
                .await
                .unwrap();
            let cid = &conv.conversation.id;
            let user = core
                .admit_chat_turn(
                    cid,
                    "TestOwner",
                    "TestSoul",
                    &AtomicChatBackend::Api,
                    &new_chat_request("Fictional turn"),
                    200_000,
                )
                .await
                .unwrap();
            core.fail_chat_turn(cid, &user.id, "Fictional failure", uncertain, None)
                .await
                .unwrap();
            let reopened = AtomicCore::open_or_create(&db_path).unwrap();
            let stored = reopened.get_conversation(cid).await.unwrap().unwrap();
            let active = stored
                .conversation
                .atomic_chat_state
                .unwrap()
                .active
                .unwrap();
            assert_eq!(
                active.status,
                if uncertain {
                    AtomicChatTurnStatus::Uncertain
                } else {
                    AtomicChatTurnStatus::Failed
                }
            );
            assert_eq!(active.error.as_deref(), Some("Fictional failure"));
            if uncertain {
                let error = reopened
                    .admit_chat_turn(
                        cid,
                        "TestOwner",
                        "TestSoul",
                        &AtomicChatBackend::Api,
                        &crate::AtomicChatRequest::Retry {
                            user_message_id: user.id.clone(),
                        },
                        200_000,
                    )
                    .await
                    .unwrap_err();
                assert!(error.to_string().contains("Close out"));
            }
            assert!(
                reopened
                    .admit_chat_turn(
                        cid,
                        "TestOwner",
                        "TestSoul",
                        &AtomicChatBackend::Api,
                        &new_chat_request("Do not replay"),
                        200_000
                    )
                    .await
                    .is_err()
            );
            for phase in [
                crate::models::AtomicChatPhase::Closing,
                crate::models::AtomicChatPhase::Closed,
            ] {
                reopened
                    .set_chat_phase(
                        cid,
                        "TestOwner",
                        "TestSoul",
                        &AtomicChatBackend::Api,
                        &phase,
                    )
                    .await
                    .unwrap();
            }
            let closed = reopened.get_conversation(cid).await.unwrap().unwrap();
            let state = closed.conversation.atomic_chat_state.unwrap();
            assert_eq!(state.phase, crate::models::AtomicChatPhase::Closed);
            assert_eq!(
                state.active.unwrap(),
                active,
                "closure must preserve terminal failure/uncertainty"
            );
        }
        let legacy = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        let cid = &legacy.conversation.id;
        core.save_message(cid, "user", "Existing API turn")
            .await
            .unwrap();
        core.save_message(cid, "assistant", "Existing API reply")
            .await
            .unwrap();
        assert!(
            core.admit_chat_turn(
                cid,
                "TestOwner",
                "TestSoul",
                &AtomicChatBackend::ClaudeCode,
                &new_chat_request("No reconstruction"),
                200_000
            )
            .await
            .is_err()
        );
        core.admit_chat_turn(
            cid,
            "TestOwner",
            "TestSoul",
            &AtomicChatBackend::Api,
            &new_chat_request("Continue API"),
            200_000,
        )
        .await
        .unwrap();
        assert_eq!(
            core.get_conversation(cid)
                .await
                .unwrap()
                .unwrap()
                .messages
                .len(),
            3
        );
        let unanswered = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        core.save_message(
            &unanswered.conversation.id,
            "user",
            "Unanswered legacy turn",
        )
        .await
        .unwrap();
        let error = core
            .admit_chat_turn(
                &unanswered.conversation.id,
                "TestOwner",
                "TestSoul",
                &AtomicChatBackend::Api,
                &new_chat_request("No duplicate"),
                200_000,
            )
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("unanswered user turn"));
        for has_history in [false, true] {
            let conv = core
                .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
                .await
                .unwrap();
            let cid = &conv.conversation.id;
            let backend = if has_history {
                AtomicChatBackend::Api
            } else {
                AtomicChatBackend::ClaudeCode
            };
            if has_history {
                core.save_message(cid, "user", "Old turn").await.unwrap();
                core.save_message(cid, "assistant", "Old reply")
                    .await
                    .unwrap();
            }
            core.set_chat_phase(
                cid,
                "TestOwner",
                "TestSoul",
                &backend,
                &crate::models::AtomicChatPhase::Closing,
            )
            .await
            .unwrap();
            let closing = core.get_conversation(cid).await.unwrap().unwrap();
            assert_eq!(closing.messages.len(), if has_history { 2 } else { 0 });
            let state = closing.conversation.atomic_chat_state.unwrap();
            assert!(state.active.is_none());
            assert_eq!(state.phase, crate::models::AtomicChatPhase::Closing);
            core.set_chat_phase(
                cid,
                "TestOwner",
                "TestSoul",
                &backend,
                &crate::models::AtomicChatPhase::Closed,
            )
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn invalid_lifecycle_state_is_an_error_not_a_missing_conversation() {
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("atomic.db")).unwrap();
        let conv = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        core.database()
            .unwrap()
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE conversations SET atomic_chat_state='invalid-json' WHERE id=?1",
                [&conv.conversation.id],
            )
            .unwrap();
        assert!(core.get_conversation(&conv.conversation.id).await.is_err());
        assert!(
            core.get_conversation("missing-conversation")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn claude_input_separates_presence_from_current_turn_without_replaying_history() {
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("atomic.db")).unwrap();
        let conversation = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        let cid = &conversation.conversation.id;
        let presence = "  Original fictional Soul Presence.\nKeep these bytes.  ";
        core.save_message(cid, "system", presence).await.unwrap();
        core.save_message(cid, "user", "Earlier user dialogue")
            .await
            .unwrap();
        core.save_message(cid, "assistant", "Earlier assistant dialogue")
            .await
            .unwrap();
        let user = core
            .save_message(cid, "user", "Discuss this chart")
            .await
            .unwrap();
        let settings = HashMap::from([
            (
                "chat_prompt".to_string(),
                "Custom Atomic prefix".to_string(),
            ),
            (MEMU_RESPONSE_SENTENCES_SETTING.to_string(), "4".to_string()),
            (
                "embedding_model".to_string(),
                "test-embedding-model".to_string(),
            ),
        ]);
        let scope = MemuToolConfig {
            base_url: "http://127.0.0.1:1".to_string(),
            user_id: "TestOwner".to_string(),
            soul_id: "TestSoul".to_string(),
        };
        let before = serde_json::to_value(core.get_conversation(cid).await.unwrap()).unwrap();
        let draft = crate::AtomicChatRequest::New {
            content: user.content.clone(),
            page_context: Some(PageContext {
                view: Some("atom".to_string()),
                atom_id: None,
                atom_title: None,
                atom_snippet: Some("Hidden page contents".to_string()),
                wiki_tag_id: None,
                wiki_tag_name: None,
                selected_tag_id: None,
            }),
            canvas_context: Some(CanvasContext {
                clusters: vec![CanvasClusterSummary {
                    label: "Fictional astronomy".to_string(),
                    atom_count: 12,
                }],
            }),
        };
        let (initial, tokens) = core
            .project_claude_chat_input(cid, &draft, settings.clone(), scope.clone(), true, None)
            .await
            .unwrap();
        assert!(tokens > count_tokens(&initial.prompt));
        let mut other = scope.clone();
        other.soul_id = "OtherSoul".into();
        assert!(core
            .project_claude_chat_input(cid, &draft, settings.clone(), other, true, None)
            .await
            .is_err());
        assert_eq!(
            serde_json::to_value(core.get_conversation(cid).await.unwrap()).unwrap(),
            before
        );
        let system = initial.system_prompt.unwrap();
        assert!(system.starts_with("Custom Atomic prefix\n\n"));
        assert!(system.ends_with(presence));
        assert!(!system.contains("Fictional astronomy"));
        assert!(!system.contains("get_current_page_context"));
        assert!(!system.contains("4 sentences"));
        assert!(initial.prompt.contains("Fictional astronomy"));
        assert!(initial.prompt.contains("get_current_page_context"));
        assert!(initial.prompt.contains("For this reply only: **respond with 4 sentences or fewer**\n</atomic_turn_context>"));
        assert!(initial.prompt.ends_with("[User message]\nDiscuss this chart"));
        for omitted in [
            presence,
            "Custom Atomic prefix",
            "Earlier user dialogue",
            "Earlier assistant dialogue",
            "Hidden page contents",
        ] {
            assert!(!initial.prompt.contains(omitted));
        }
        let (resumed, _) = core
            .project_claude_chat_input(cid, &draft, settings.clone(), scope.clone(), false, None)
            .await
            .unwrap();
        assert!(resumed.system_prompt.is_none());
        assert_eq!(resumed.prompt, initial.prompt);

        let next = core
            .save_message(cid, "user", "Next saved turn")
            .await
            .unwrap();
        let next_request = crate::AtomicChatRequest::New {
            content: next.content,
            page_context: None,
            canvas_context: None,
        };
        let (next_input, _) = core
            .project_claude_chat_input(
                cid,
                &next_request,
                HashMap::from([(MEMU_RESPONSE_SENTENCES_SETTING.to_string(), "2".to_string())]),
                scope.clone(),
                false,
                None,
            )
            .await
            .unwrap();
        assert!(next_input.system_prompt.is_none());
        assert!(next_input.prompt.contains("2 sentences or fewer"));
        assert!(next_input.prompt.ends_with("[User message]\nNext saved turn"));
        assert!(!next_input.prompt.contains("Fictional astronomy"));
        assert!(!next_input.prompt.contains("get_current_page_context"));
        assert!(!next_input.prompt.contains("Discuss this chart"));

        let other = core
            .create_conversation(&[], None, Some(("TestOwner", "OtherSoul")))
            .await
            .unwrap();
        let other_user = core
            .save_message(&other.conversation.id, "user", "Other turn")
            .await
            .unwrap();
        let other_request = crate::AtomicChatRequest::New {
            content: other_user.content,
            page_context: None,
            canvas_context: None,
        };
        assert!(core
            .project_claude_chat_input(
                &other.conversation.id,
                &other_request,
                HashMap::new(),
                MemuToolConfig {
                    soul_id: "OtherSoul".into(),
                    ..scope
                },
                true,
                None
            )
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("no saved Soul Presence"));
        assert_eq!(
            core.get_conversation(cid)
                .await
                .unwrap()
                .unwrap()
                .messages
                .len(),
            5
        );
    }

    #[test]
    fn shared_system_prompt_preserves_api_layout() {
        let settings = HashMap::from([("chat_prompt".to_string(), "Custom prefix".to_string())]);
        let page: PageContext = serde_json::from_value(json!({"view": "atom"})).unwrap();
        let canvas = CanvasContext { clusters: vec![] };
        let scope = "Only the selected scope";
        assert_eq!(
            chat_system_prompt(&settings, scope, None, Some(&page), Some(&canvas)),
            format!(
                "Custom prefix\n\n{}{}{}",
                get_system_prompt(scope, None),
                get_page_context_system_prompt(),
                get_canvas_system_prompt(&canvas)
            )
        );
        assert_eq!(
            chat_system_prompt(&HashMap::new(), scope, None, None, None),
            get_system_prompt(scope, None)
        );
    }

    #[tokio::test]
    async fn durable_tools_preserve_numbering_retry_and_reply_membership() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path, query_param},
        };
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("atomic.db");
        let core = AtomicCore::open_or_create(&db_path).unwrap();
        let conversation = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        let cid = &conversation.conversation.id;
        let prior_message = core
            .save_message(cid, "assistant", "Earlier [M42] and [7]")
            .await
            .unwrap();
        let prior = ChatToolRecords {
            tool_calls: Vec::new(),
            prior_citations: Vec::new(),
            citation_index: 7,
            citations: [2, 7]
                .into_iter()
                .map(|number| ChatCitation {
                    id: Uuid::new_v4().to_string(),
                    message_id: prior_message.id.clone(),
                    citation_index: number,
                    memory_ref: (number == 2).then_some(42),
                    atom_id: format!("memory:old-{number}"),
                    chunk_index: Some(0),
                    excerpt: "Older evidence".to_string(),
                    relevance_score: None,
                })
                .collect(),
        };
        core.save_chat_tool_records(cid, &prior_message.id, &prior)
            .await
            .unwrap();
        core.database()
            .unwrap()
            .conn
            .lock()
            .unwrap()
            .execute("DELETE FROM chat_citations WHERE citation_index=7", [])
            .unwrap();
        let server = MockServer::start().await;
        let captured_path = db_path.clone();
        Mock::given(method("GET"))
            .and(path("/integration/atomic/search"))
            .and(query_param("user_id", "TestOwner"))
            .and(query_param("soul_id", "TestSoul"))
            .respond_with(move |_request: &wiremock::Request| {
                let con = rusqlite::Connection::open(&captured_path).unwrap();
                let running: i32 = con
                    .query_row(
                        "SELECT COUNT(*) FROM chat_tool_calls WHERE status='running'",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(
                    running, 1,
                    "running state must commit before the tool starts"
                );
                ResponseTemplate::new(200).set_body_json(json!({"nodes": [
                    {"id": "category:one", "kind": "category", "summary": "A fictional voyage"},
                    {"id": "memory:two", "kind": "memory", "memory_ref": 2, "summary": "A fictional observatory",
                     "memory_links": [{"from":2,"relation":"evolved_into","to":17,"day":"2026-03-05"}]},
                ]}))
            })
            .expect(3)
            .mount(&server)
            .await;
        let scope = MemuToolConfig {
            base_url: server.uri(),
            user_id: "TestOwner".to_string(),
            soul_id: "TestSoul".to_string(),
        };
        let user = core
            .save_message(cid, "user", "Find the voyage")
            .await
            .unwrap();
        let mut session = core
            .chat_tool_session(
                cid,
                &user.id,
                HashMap::new(),
                scope.clone(),
                None,
                None,
                |_| {},
            )
            .await
            .unwrap();
        let result = session
            .execute(
                "native-first-search",
                "search_atoms",
                json!({"query": "voyage"}),
            )
            .await
            .unwrap();
        assert!(result.content.starts_with("[8] (atom_id: category:one, similarity:"));
        assert!(result.content.contains("[M2] (similarity:"));
        assert!(result.content.contains("[M2] evolved_into [M17] (2026-03-05)"));
        assert!(!result.content.contains("memory:two"));
        let missing_type = session
            .execute("native-missing-type", "create_atom", json!({"content": "Fictional memory"}))
            .await
            .unwrap();
        assert!(missing_type.is_error);
        assert!(missing_type.content.contains("memory_type"));
        let saved = core.get_conversation(cid).await.unwrap().unwrap();
        let saved = saved
            .messages
            .iter()
            .find(|row| row.message.id == user.id)
            .unwrap();
        assert_eq!(saved.tool_calls.len(), 2);
        assert!(saved.tool_calls.iter().any(|call| call.status == "failed"));
        assert_eq!(
            saved
                .citations
                .iter()
                .map(|citation| citation.citation_index)
                .collect::<Vec<_>>(),
            [8, 9]
        );
        drop(session); // A failed provider turn must not discard completed tools.
        let reopened = AtomicCore::open_or_create(&db_path).unwrap();
        let mut retry = reopened
            .chat_tool_session(
                cid,
                &user.id,
                HashMap::new(),
                scope.clone(),
                None,
                None,
                |_| {},
            )
            .await
            .unwrap();
        assert!(
            retry
                .execute(
                    "native-first-search",
                    "search_atoms",
                    json!({"query": "voyage"})
                )
                .await
                .is_err()
        );
        let reply_text = "Earlier [M42], new [8] and [M2], and no known source for [M777].";
        let records = retry.finish().for_reply(reply_text);
        assert_eq!(
            records
                .citations
                .iter()
                .map(|citation| citation.citation_index)
                .collect::<Vec<_>>(),
            [2, 8, 9]
        );
        let before_publication = reopened.get_conversation(cid).await.unwrap().unwrap();
        for failure in [
            "BEFORE INSERT ON chat_citations WHEN NEW.citation_index=9",
            "BEFORE UPDATE OF atomic_citation_index ON conversations",
        ] {
            reopened
                .database()
                .unwrap()
                .conn
                .lock()
                .unwrap()
                .execute_batch(&format!(
                    "CREATE TRIGGER fail_publication {failure}
                    BEGIN SELECT RAISE(ABORT, 'fictional publication failure'); END;"
                ))
                .unwrap();
            assert!(
                reopened
                    .save_chat_reply(cid, None, reply_text, &records, None)
                    .await
                    .is_err()
            );
            let unchanged = reopened.get_conversation(cid).await.unwrap().unwrap();
            assert_eq!(unchanged.messages.len(), before_publication.messages.len());
            assert_eq!(
                unchanged.conversation.updated_at,
                before_publication.conversation.updated_at
            );
            let unanswered = unchanged
                .messages
                .iter()
                .find(|row| row.message.id == user.id)
                .unwrap();
            assert_eq!(unanswered.tool_calls.len(), 2);
            assert_eq!(unanswered.citations.len(), 2);
            let db = reopened.database().unwrap();
            let conn = db.conn.lock().unwrap();
            let indexed: i32 = conn
                .query_row(
                    "SELECT COUNT(*) FROM chat_messages_fts WHERE content=?1",
                    [reply_text],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                indexed, 0,
                "failed publication must not leak a search result"
            );
            conn.execute_batch("DROP TRIGGER fail_publication;")
                .unwrap();
        }
        let reply = reopened
            .save_chat_reply(cid, None, reply_text, &records, None)
            .await
            .unwrap();
        let saved = reopened.get_conversation(cid).await.unwrap().unwrap();
        let old = saved
            .messages
            .iter()
            .find(|row| row.message.id == prior_message.id)
            .unwrap();
        assert_eq!(old.citations[0].id, prior.citations[0].id);
        let answered = saved
            .messages
            .iter()
            .find(|row| row.message.id == user.id)
            .unwrap();
        assert!(answered.tool_calls.is_empty() && answered.citations.is_empty());
        let published = saved
            .messages
            .iter()
            .find(|row| row.message.id == reply.id)
            .unwrap();
        assert_eq!(published.tool_calls.len(), 2);
        assert_eq!(published.citations.len(), 3);
        assert!(published.citations.iter().any(|c| c.memory_ref == Some(42) && c.atom_id == "memory:old-2"));
        assert!(published.citations.iter().any(|c| c.memory_ref == Some(2) && c.atom_id == "memory:two"));
        let next_user = reopened
            .save_message(cid, "user", "Find another detail")
            .await
            .unwrap();
        assert!(
            reopened
                .save_chat_tool_records(cid, &next_user.id, &records)
                .await
                .is_err(),
            "a new turn must not take records from an older reply"
        );
        let mut next = reopened
            .chat_tool_session(
                cid,
                &next_user.id,
                HashMap::new(),
                scope.clone(),
                None,
                None,
                |_| {},
            )
            .await
            .unwrap();
        let result = next
            .execute(
                "native-next-search",
                "search_atoms",
                json!({"query": "detail"}),
            )
            .await
            .unwrap();
        assert!(result.content.starts_with("[10]"));
        drop(next);
        reopened
            .database()
            .unwrap()
            .conn
            .lock()
            .unwrap()
            .execute(
                "DELETE FROM chat_citations WHERE message_id=?1",
                [&next_user.id],
            )
            .unwrap();
        let after_cleanup = reopened
            .save_message(cid, "user", "After cleanup")
            .await
            .unwrap();
        let mut after_cleanup = reopened
            .chat_tool_session(
                cid,
                &after_cleanup.id,
                HashMap::new(),
                scope.clone(),
                None,
                None,
                |_| {},
            )
            .await
            .unwrap();
        let result = after_cleanup
            .execute(
                "after-cleanup-search",
                "search_atoms",
                json!({"query": "detail"}),
            )
            .await
            .unwrap();
        assert!(
            result.content.starts_with("[12]"),
            "deleted failed-turn citations must not reset the stored high-water mark"
        );

        let other = core
            .create_conversation(&[], None, Some(("TestOwner", "OtherSoul")))
            .await
            .unwrap();
        let other_id = &other.conversation.id;
        let other_user = core
            .save_message(other_id, "user", "Unrelated sitting")
            .await
            .unwrap();
        assert!(
            core.save_chat_tool_records(cid, &other_user.id, &records)
                .await
                .is_err()
        );
        let other_scope = MemuToolConfig {
            soul_id: "OtherSoul".to_string(),
            ..scope
        };
        let mut attempt = core
            .chat_tool_session(
                other_id,
                &other_user.id,
                HashMap::new(),
                other_scope,
                None,
                None,
                |_| {},
            )
            .await
            .unwrap()
            .finish();
        attempt.tool_calls = records.tool_calls.clone();
        attempt.tool_calls[0].id = "fresh-before-conflict".to_string();
        attempt.citations = records.citations.clone();
        attempt.citation_index = 100;
        assert!(
            core.save_chat_tool_records(other_id, &other_user.id, &attempt)
                .await
                .is_err()
        );
        assert!(
            core.save_chat_reply(other_id, None, "Must not publish across sittings", &attempt, None)
                .await
                .is_err()
        );
        let other = core.get_conversation(other_id).await.unwrap().unwrap();
        assert_eq!(
            other.messages.len(),
            1,
            "conflicting records must roll back the assistant row"
        );
        assert!(
            other.messages[0].tool_calls.is_empty(),
            "conflict must roll back earlier inserts"
        );
        assert_eq!(
            core.storage
                .get_chat_citation_index_sync(other_id)
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn checkpoint_failure_prevents_tool_execution() {
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("atomic.db")).unwrap();
        let conversation = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        let cid = &conversation.conversation.id;
        let user = core
            .save_message(cid, "user", "Focus the canvas")
            .await
            .unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&events);
        let mut session = core
            .chat_tool_session(
                cid,
                &user.id,
                HashMap::new(),
                MemuToolConfig {
                    base_url: "http://127.0.0.1:1".to_string(),
                    user_id: "TestOwner".to_string(),
                    soul_id: "TestSoul".to_string(),
                },
                None,
                Some(CanvasContext {
                    clusters: Vec::new(),
                }),
                move |event| captured.lock().unwrap().push(event),
            )
            .await
            .unwrap();
        core.database()
            .unwrap()
            .conn
            .lock()
            .unwrap()
            .execute_batch("CREATE TRIGGER fail_start BEFORE INSERT ON chat_tool_calls BEGIN SELECT RAISE(ABORT, 'fictional save failure'); END;")
            .unwrap();
        assert!(
            session
                .execute(
                    "unstarted-tool",
                    "focus_atom",
                    json!({"atom_id": "fictional"})
                )
                .await
                .err()
                .unwrap()
                .contains("Tool was not executed")
        );
        assert!(events.lock().unwrap().is_empty());
        assert_eq!(session.tool_calls_record[0].status, "failed");
        assert_eq!(
            session.tool_calls_record[0].tool_output.as_ref().unwrap()["executed"],
            false
        );
        core.database()
            .unwrap()
            .conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_start;")
            .unwrap();
        session
            .execute("other-tool", "focus_atom", json!({"atom_id": "another"}))
            .await
            .unwrap();
        assert!(
            session
                .execute(
                    "unstarted-tool",
                    "focus_atom",
                    json!({"atom_id": "changed"})
                )
                .await
                .is_err()
        );
        session
            .execute(
                "unstarted-tool",
                "focus_atom",
                json!({"atom_id": "fictional"}),
            )
            .await
            .unwrap();
        let records = session.finish();
        assert_eq!(records.tool_calls.len(), 2);
        assert_eq!(records.tool_calls[0].status, "complete");
        assert!(
            records.tool_calls[0]
                .tool_output
                .as_ref()
                .unwrap()
                .as_str()
                .unwrap()
                .contains("fictional")
        );
        assert!(
            records.tool_calls[1]
                .tool_output
                .as_ref()
                .unwrap()
                .as_str()
                .unwrap()
                .contains("another")
        );
    }

    #[tokio::test]
    async fn replay_keeps_legacy_receipts_and_does_not_repeat_a_write_without_one() {
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("legacy-replay.db")).unwrap();
        let conversation = core.create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await.unwrap();
        let cid = &conversation.conversation.id;
        let user = core.save_message(cid, "user", "Correct the fictional notes").await.unwrap();
        let mut calls = ChatToolRecords {
            tool_calls: Vec::new(), citations: Vec::new(), citation_index: 0, prior_citations: Vec::new(),
        };
        let old_output = json!({"atom_id":"memory:older","snippet":"Saved wording"});
        for (i, (atom_id, output)) in [("memory:older", Some(old_output.clone())), ("memory:missing-receipt", None)]
            .into_iter().enumerate() {
            calls.tool_calls.push(ChatToolCall {
                id: format!("old-{i}"), message_id: user.id.clone(), tool_name: "edit_atom".into(),
                tool_input: json!({"atom_id":atom_id,"edits":[{"operation":"append","text":" fictional"}]}),
                tool_output: output, status: "complete".into(),
                created_at: format!("2026-01-01T00:00:0{i}Z"), completed_at: None,
            });
        }
        core.save_chat_tool_records(cid, &user.id, &calls).await.unwrap();
        let server = wiremock::MockServer::start().await;
        let scope = MemuToolConfig {
            base_url: server.uri(), user_id: "TestOwner".into(), soul_id: "TestSoul".into(),
        };
        let mut resumed = core.chat_tool_session(cid, &user.id, HashMap::new(), scope, None, None, |_| {})
            .await.unwrap();
        let replay = resumed.execute("retry", "edit_atom", calls.tool_calls[0].tool_input.clone())
            .await.unwrap();
        assert!(!replay.is_error);
        assert_eq!(replay.content, old_output.to_string());
        let missing = resumed.execute("retry-missing", "edit_atom", calls.tool_calls[1].tool_input.clone())
            .await.err().unwrap();
        assert!(missing.contains("no recorded outcome"));
        assert!(server.received_requests().await.unwrap().is_empty());
        assert_eq!(resumed.finish().tool_calls.len(), 2);
    }

    #[tokio::test]
    async fn stopped_writer_running_records_become_unknown_and_refuse_continuation() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("atomic.db");
        let core = AtomicCore::open_or_create(&db_path).unwrap();
        let conversation = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        let cid = &conversation.conversation.id;
        let user = core
            .save_message(cid, "user", "An interrupted turn")
            .await
            .unwrap();
        let scope = MemuToolConfig {
            base_url: "http://127.0.0.1:1".to_string(),
            user_id: "TestOwner".to_string(),
            soul_id: "TestSoul".to_string(),
        };
        let mut session = core
            .chat_tool_session(
                cid,
                &user.id,
                HashMap::new(),
                scope.clone(),
                None,
                None,
                |_| {},
            )
            .await
            .unwrap();
        session.tool_calls_record.push(ChatToolCall {
            id: "interrupted-tool".to_string(),
            message_id: user.id.clone(),
            tool_name: "edit_atom".to_string(),
            tool_input: json!({"atom_id": "memory:fictional"}),
            tool_output: Some(json!({"partial": "known observation"})),
            status: "running".to_string(),
            created_at: Utc::now().to_rfc3339(),
            completed_at: None,
        });
        session.checkpoint().await.unwrap();
        drop(session); // Simulated stopped writer, not a live tool being cancelled.
        let reopened = AtomicCore::open_or_create(&db_path).unwrap();
        for _ in 0..2 {
            let error = reopened
                .chat_tool_session(
                    cid,
                    &user.id,
                    HashMap::new(),
                    scope.clone(),
                    None,
                    None,
                    |_| {},
                )
                .await
                .err()
                .unwrap();
            assert!(error.to_string().contains("outcome is unknown"));
        }
        let saved = reopened.get_conversation(cid).await.unwrap().unwrap();
        let call = &saved.messages[0].tool_calls[0];
        assert_eq!(call.status, "failed");
        assert_eq!(call.tool_output.as_ref().unwrap()["outcome_unknown"], true);
        assert_eq!(
            call.tool_output.as_ref().unwrap()["previous_output"]["partial"],
            "known observation"
        );
        assert!(call.completed_at.is_none());
    }

    #[tokio::test]
    async fn ambiguous_api_citations_refuse_backend_migration_without_rewriting_history() {
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("atomic.db")).unwrap();
        let conversation = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        let cid = &conversation.conversation.id;
        for source in ["one", "two"] {
            core.storage
                .save_chat_reply_sync(
                    cid,
                    None,
                    "API reply [1]",
                    &[],
                    &[ChatCitation {
                        id: Uuid::new_v4().to_string(),
                        message_id: String::new(),
                        citation_index: 1,
                        memory_ref: None,
                        atom_id: format!("memory:{source}"),
                        chunk_index: None,
                        excerpt: source.to_string(),
                        relevance_score: None,
                    }],
                    0,
                    None,
                )
                .await
                .unwrap();
        }
        let user = core.save_message(cid, "user", "Continue").await.unwrap();
        let error = core
            .chat_tool_session(
                cid,
                &user.id,
                HashMap::new(),
                MemuToolConfig {
                    base_url: "http://127.0.0.1:1".to_string(),
                    user_id: "TestOwner".to_string(),
                    soul_id: "TestSoul".to_string(),
                },
                None,
                None,
                |_| {},
            )
            .await
            .err()
            .unwrap();
        assert!(
            error
                .to_string()
                .contains("Restore its original chat backend")
        );
        let saved = core.get_conversation(cid).await.unwrap().unwrap();
        assert_eq!(saved.messages[0].citations[0].atom_id, "memory:one");
        assert_eq!(saved.messages[1].citations[0].atom_id, "memory:two");
    }

    #[tokio::test]
    async fn failed_completion_checkpoint_retains_the_outcome_without_replaying() {
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("atomic.db")).unwrap();
        let conversation = core
            .create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
            .await
            .unwrap();
        let cid = &conversation.conversation.id;
        let user = core
            .save_message(cid, "user", "Focus the canvas")
            .await
            .unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&events);
        let mut session = core
            .chat_tool_session(
                cid,
                &user.id,
                HashMap::new(),
                MemuToolConfig {
                    base_url: "http://127.0.0.1:1".to_string(),
                    user_id: "TestOwner".to_string(),
                    soul_id: "TestSoul".to_string(),
                },
                None,
                Some(CanvasContext {
                    clusters: Vec::new(),
                }),
                move |event| captured.lock().unwrap().push(event),
            )
            .await
            .unwrap();
        core.database().unwrap().conn.lock().unwrap().execute_batch(
            "CREATE TRIGGER fail_completion BEFORE UPDATE ON chat_tool_calls WHEN NEW.status='complete'
             BEGIN SELECT RAISE(ABORT, 'fictional save failure'); END;"
        ).unwrap();
        assert!(
            session
                .execute(
                    "completed-tool",
                    "focus_atom",
                    json!({"atom_id": "fictional"})
                )
                .await
                .err()
                .unwrap()
                .contains("Tool finished")
        );
        let saved = core.get_conversation(cid).await.unwrap().unwrap();
        assert_eq!(saved.messages[0].tool_calls[0].status, "running");
        assert!(
            session
                .execute(
                    "completed-tool",
                    "focus_atom",
                    json!({"atom_id": "fictional"})
                )
                .await
                .is_err()
        );
        assert_eq!(
            events
                .lock()
                .unwrap()
                .iter()
                .filter(|event| matches!(event, ChatEvent::CanvasAction { .. }))
                .count(),
            1
        );
        assert!(events.lock().unwrap().iter().any(|event| matches!(
            event,
            ChatEvent::ToolComplete {
                is_error: true,
                ..
            }
        )));
        let records = session.finish();
        assert_eq!(records.tool_calls[0].status, "complete");
        core.database()
            .unwrap()
            .conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_completion;")
            .unwrap();
        core.save_chat_tool_records(cid, &user.id, &records)
            .await
            .unwrap();
        let saved = core.get_conversation(cid).await.unwrap().unwrap();
        assert_eq!(saved.messages[0].tool_calls[0].status, "complete");
    }

    #[test]
    fn citation_counter_migration_upgrades_v23_and_is_repeatable() {
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("atomic.db")).unwrap();
        let database = core.database().unwrap();
        let con = database.conn.lock().unwrap();
        con.execute_batch(
            "ALTER TABLE chat_citations DROP COLUMN memory_ref;
             ALTER TABLE conversations DROP COLUMN atomic_citation_index;
             ALTER TABLE conversations DROP COLUMN atomic_chat_state; PRAGMA user_version=23;",
        )
        .unwrap();
        crate::db::Database::run_migrations(&con).unwrap();
        crate::db::Database::run_migrations(&con).unwrap();
        let version: i32 = con
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 26);
        let columns: i32 = con.query_row("SELECT COUNT(*) FROM pragma_table_info('conversations') WHERE name='atomic_citation_index'", [], |row| row.get(0)).unwrap();
        assert_eq!(columns, 1);
    }

    #[tokio::test]
    async fn chat_tool_session_preserves_dispatch_citations_and_events() {
        let dir = TempDir::new().expect("create tempdir");
        let core = AtomicCore::open_or_create(dir.path().join("atomic.db")).expect("open core");
        let atom = core
            .create_atom(
                CreateAtomRequest {
                    content: "# Observatory\n\nA fictional observatory tracks bright comets."
                        .to_string(),
                    ..Default::default()
                },
                |_| {},
            )
            .await
            .expect("create atom")
            .expect("atom was not skipped");
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&events);
        let mut session = ChatToolSession::new(
            core.storage.clone(),
            "test-conversation".to_string(),
            Vec::new(),
            HashMap::new(),
            None,
            Some(PageContext {
                view: Some("atom".to_string()),
                atom_id: Some(atom.atom.id.clone()),
                atom_title: None,
                atom_snippet: None,
                wiki_tag_id: None,
                wiki_tag_name: None,
                selected_tag_id: None,
            }),
            None,
            None,
            Arc::new(move |event| captured.lock().unwrap().push(event)),
        );
        for (call_id, expected) in [("call-1", "[1]"), ("call-2", "[2]")] {
            let result = session
                .execute(call_id, "get_atom", json!({"atom_id": atom.atom.id}))
                .await
                .expect("dispatch tool");
            assert!(!result.is_error);
            assert!(result.content.starts_with(expected));
            assert!(result.content.contains("bright comets"));
        }
        let page = session
            .execute("call-page", "get_current_page_context", json!({}))
            .await
            .expect("dispatch tool");
        let page: serde_json::Value = serde_json::from_str(&page.content).expect("page result");
        assert_eq!(page["visible_atom"]["citation_index"], 3);
        let refused = session
            .execute(
                "call-unavailable",
                "focus_atom",
                json!({"atom_id": atom.atom.id}),
            )
            .await
            .expect("dispatch tool");
        assert!(refused.is_error);
        assert!(refused.content.contains("Tool unavailable"));
        assert_eq!(session.citations.len(), 3);
        assert_eq!(session.tool_calls_record.len(), 4);
        assert_eq!(session.tool_calls_record[3].status, "failed");
        let record = &session.tool_calls_record[0];
        assert_eq!(record.id, "call-1");
        assert_eq!(record.tool_input["atom_id"], atom.atom.id);
        assert!(
            record
                .tool_output
                .as_ref()
                .unwrap()
                .as_str()
                .unwrap()
                .starts_with("[1]")
        );
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 8);
        assert!(
            matches!(&events[0], ChatEvent::ToolStart { tool_call_id, .. } if tool_call_id == "call-1")
        );
        assert!(
            matches!(&events[1], ChatEvent::ToolComplete { tool_call_id, results_count: 1, .. } if tool_call_id == "call-1")
        );
        assert!(matches!(
            &events[7],
            ChatEvent::ToolComplete {
                results_count: 0,
                is_error: true,
                ..
            }
        ));
        let records = session.finish();
        assert_eq!(records.tool_calls.len(), 4);
        assert_eq!(records.citations.len(), 3);
        assert_eq!(records.citations[2].citation_index, 3);
        assert_eq!(records.citations[2].atom_id, atom.atom.id);
    }

    #[tokio::test]
    async fn missing_page_context_never_mints_a_citation() {
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("atomic.db")).unwrap();
        let mut session = ChatToolSession::new(core.storage.clone(), "fictional".into(), Vec::new(),
            HashMap::new(), None, Some(PageContext { view:Some("atom".into()), atom_id:Some("missing".into()),
                atom_title:None, atom_snippet:Some("Stale reader text".into()), wiki_tag_id:None,
                wiki_tag_name:None, selected_tag_id:None }), None, None, Arc::new(|_| {}));
        let result = session.execute("missing-page", "get_current_page_context", json!({})).await.unwrap();
        let value: serde_json::Value = serde_json::from_str(&result.content).unwrap();
        assert_eq!(value["visible_atom"]["not_found"], true);
        assert!(value["visible_atom"]["citation_index"].is_null());
        assert!(session.finish().citations.is_empty());
    }

    #[tokio::test]
    async fn integrated_create_distinguishes_saved_success_conflict_and_unknown_on_resume() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{body_json, method, path, query_param}};

        for (status, similar_status) in [(201, Some(200)), (201, Some(503)), (204, None), (409, None), (500, None)] {
            let dir = TempDir::new().unwrap();
            let db_path = dir.path().join("create-replay.db");
            let core = AtomicCore::open_or_create(&db_path).unwrap();
            let conversation = core.create_conversation(&[], None, Some(("TestOwner", "TestSoul")))
                .await.unwrap();
            let cid = &conversation.conversation.id;
            let user = core.save_message(cid, "user", "Save the fictional memory").await.unwrap();
            let server = MockServer::start().await;
            let scope = MemuToolConfig {
                base_url: server.uri(),
                user_id: "TestOwner".into(),
                soul_id: "TestSoul".into(),
            };
            let args = json!({"content": "Observatories can use radio dishes.", "memory_type": "knowledge"});
            let reply = match status {
                201 => ResponseTemplate::new(201).set_body_json(json!({
                    "id": "memory:created", "memory_ref": 42, "summary": args["content"],
                })),
                204 => ResponseTemplate::new(204),
                409 => ResponseTemplate::new(409).set_body_string("Memory work is in progress; try again shortly."),
                _ => ResponseTemplate::new(500).set_body_string("Fictional error after write"),
            };
            Mock::given(method("POST")).and(path("/integration/atomic/memories/from-chat"))
                .and(body_json(json!({
                    "user_id": "TestOwner", "soul_id": "TestSoul",
                    "text": args["content"], "memory_type": "knowledge",
                })))
                .respond_with(reply).expect(1).mount(&server).await;
            if let Some(similar_status) = similar_status {
                let reply = if similar_status == 200 {
                    ResponseTemplate::new(200).set_body_json(json!([
                        {"id":"memory:pending", "memory_ref":43, "summary":"The dish tracks a pulsar.", "approved_at":null},
                        {"id":"memory:approved", "memory_ref":44, "summary":"A telescope can map radio sources.", "approved_at":"2026-01-01"},
                        {"id":"memory:unreferenced", "summary":"Not citable in this reply."}
                    ]))
                } else {
                    ResponseTemplate::new(503)
                };
                Mock::given(method("GET")).and(path("/integration/atomic/similar/memory:created"))
                    .and(query_param("user_id", "TestOwner"))
                    .and(query_param("soul_id", "TestSoul"))
                    .and(query_param("limit", "5"))
                    .and(query_param("min_similarity", "0.6"))
                    .respond_with(reply).expect(1).mount(&server).await;
            }

            let events = Arc::new(Mutex::new(Vec::new()));
            let observe = {
                let events = Arc::clone(&events);
                move |event| {
                    if let ChatEvent::MemuCommitted {
                        change: MemuCommittedChange::Created { node }, user_id, soul_id,
                    } = event {
                        events.lock().unwrap().push((node, user_id, soul_id));
                    }
                }
            };
            let mut session = core.chat_tool_session(
                cid, &user.id, HashMap::new(), scope.clone(), None, None, observe.clone(),
            ).await.unwrap();
            let first = session.execute("create-first", "create_atom", args.clone()).await;
            if status == 500 {
                assert!(first.as_ref().err().unwrap().contains("unknown"));
                let repeat = session.execute("create-again", "create_atom", args.clone()).await;
                assert!(repeat.err().unwrap().contains("unknown"));
            }
            drop(session);
            drop(core);

            let reopened = AtomicCore::open_or_create(&db_path).unwrap();
            let resumed = reopened.chat_tool_session(
                cid, &user.id, HashMap::new(), scope.clone(), None, None, observe,
            ).await;
            let saved = reopened.saved_chat_tool_records(cid, &user.id, scope).await.unwrap();
            assert_eq!(saved.tool_calls.len(), 1);
            if status == 500 {
                assert!(resumed.err().unwrap().to_string().contains("unknown"));
                assert!(saved.tool_calls[0].outcome_unknown());
            } else if status == 409 {
                let first = first.unwrap();
                assert!(first.is_error && first.content.contains("409"));
                assert_eq!(saved.tool_calls[0].status, "failed");
                assert!(!saved.tool_calls[0].outcome_unknown());
                let mut resumed = resumed.unwrap();
                assert!(resumed.execute("create-first", "create_atom", args.clone()).await.is_err());
            } else {
                let first = first.unwrap();
                assert!(!first.is_error);
                if status == 201 {
                    assert_eq!(first.content.lines().next(), Some("Created [M42]"));
                    assert!(first.content.contains("No day recorded."));
                    if similar_status == Some(200) {
                        assert!(first.content.contains("Similar memories (suggestions only):"));
                        assert!(first.content.contains("[M43] The dish tracks a pulsar."));
                        assert!(first.content.contains("[M44] A telescope can map radio sources."));
                        assert!(!first.content.contains("memory:") && !first.content.contains("Not citable"));
                    } else {
                        assert!(!first.content.contains("Similar memories"));
                    }
                } else {
                    assert!(first.content.contains("reference is unavailable"));
                }
                let mut resumed = resumed.unwrap();
                let replay = resumed.execute("create-again", "create_atom", args.clone()).await.unwrap();
                assert!(!replay.is_error);
                assert_eq!(replay.content, first.content);
                let replayed = resumed.finish();
                assert_eq!(replayed.tool_calls.len(), 1);
                assert_eq!(replayed.citations.len(), saved.citations.len());
            }
            let citations: Vec<_> = saved.citations.iter()
                .map(|row| (row.atom_id.as_str(), row.memory_ref, row.excerpt.as_str()))
                .collect();
            let mut expected = Vec::new();
            if status == 201 {
                expected.push(("memory:created", Some(42), args["content"].as_str().unwrap()));
            }
            if similar_status == Some(200) {
                expected.extend([
                    ("memory:pending", Some(43), "The dish tracks a pulsar."),
                    ("memory:approved", Some(44), "A telescope can map radio sources."),
                ]);
            }
            assert_eq!(citations, expected);
            if status == 201 {
                let events = events.lock().unwrap();
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].0["id"], "memory:created");
                assert_eq!((events[0].1.as_str(), events[0].2.as_str()), ("TestOwner", "TestSoul"));
            } else {
                assert!(events.lock().unwrap().is_empty());
            }

            let conversation = reopened.get_conversation(cid).await.unwrap().unwrap();
            let recap = recap_messages(&conversation, "close-out");
            let prompt = recap.last().unwrap().content.as_deref().unwrap();
            assert!(!prompt.contains(args["content"].as_str().unwrap()));
            assert!(!prompt.contains("[M43]") && !prompt.contains("The dish tracks a pulsar."));
            let (_, digest) = prompt.rsplit_once('\n').unwrap();
            let actions: serde_json::Value = serde_json::from_str(digest).unwrap();
            assert_eq!(actions.as_array().unwrap().len(), 1);
            let outcome = actions[0]["outcome"].as_str().unwrap();
            match status {
                201 => assert_eq!(outcome, "Created [M42]"),
                204 => assert_eq!(outcome, "completed"),
                409 => assert!(outcome.contains("409") && !outcome.contains("[M")),
                _ => assert_eq!(outcome, "unknown"),
            }
            assert_eq!(server.received_requests().await.unwrap().len(), 1 + usize::from(similar_status.is_some()));
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn get_atom_enforces_conversation_tag_scope() {
        let dir = TempDir::new().expect("create tempdir");
        let core = AtomicCore::open_or_create(dir.path().join("atomic.db")).expect("open core");
        let birds = core
            .create_tag("Birds", None)
            .await
            .expect("create scope tag");
        let pelicans = core
            .create_tag("Pelicans", Some(&birds.id))
            .await
            .expect("create child tag");
        let private = core
            .create_tag("Private", None)
            .await
            .expect("create private tag");
        let atom = core
            .create_atom(
                CreateAtomRequest {
                    content: "Pelicans dive for fish.".to_string(),
                    tag_ids: vec![pelicans.id],
                    ..Default::default()
                },
                |_| {},
            )
            .await
            .expect("create atom")
            .expect("atom was not skipped");

        let allowed = execute_get_atom(
            &core.storage,
            &atom.atom.id,
            0,
            GET_ATOM_DEFAULT_LIMIT,
            &[birds.id],
            None,
        )
        .await
        .expect("parent scope admits child-tagged atom")
        .expect("atom exists");
        assert!(allowed.1.contains("Pelicans dive for fish."));

        let refused = execute_get_atom(
            &core.storage,
            &atom.atom.id,
            0,
            GET_ATOM_DEFAULT_LIMIT,
            &[private.id.clone()],
            None,
        )
        .await
        .expect_err("out-of-scope atom must be refused");
        assert!(refused.contains("outside this conversation's scope"));
        assert!(!refused.contains("Pelicans dive for fish."));

        let context = PageContext {
            view: Some("atom".to_string()),
            atom_id: Some(atom.atom.id.clone()),
            atom_title: Some("Private".to_string()),
            atom_snippet: Some("must not leak".to_string()),
            wiki_tag_id: None,
            wiki_tag_name: None,
            selected_tag_id: None,
        };
        let refused =
            execute_get_current_page_context(&core.storage, Some(&context), &[private.id], None)
                .await
                .expect_err("page context must enforce conversation scope");
        assert!(refused.contains("outside this conversation's scope"));
    }

    #[test]
    fn truncate_keeps_all_leading_system_messages() {
        let messages = vec![
            Message::system("atomic base prompt"),
            Message::system("memu entry snapshot"),
            Message::user("older user message ".repeat(200)),
            Message::assistant("older assistant message ".repeat(200)),
            Message::user("latest"),
        ];

        let truncated = truncate_messages_to_context(messages, Some(80));
        let contents: Vec<&str> = truncated
            .iter()
            .filter_map(|m| m.content.as_deref())
            .collect();

        assert!(contents.contains(&"atomic base prompt"));
        assert!(contents.contains(&"memu entry snapshot"));
        assert!(contents.contains(&"latest"));
        assert!(!contents.iter().any(|c| c.starts_with("older user message")));
    }

    #[test]
    fn memu_system_prompt_uses_user_id() {
        let prompt = get_system_prompt(
            "You have access to ALL atoms.",
            Some(&MemuToolConfig {
                base_url: "http://127.0.0.1:8099".to_string(),
                user_id: "TestOwner".to_string(),
                soul_id: "TestSoul".to_string(),
            }),
        );

        assert!(prompt.contains("You are with TestOwner in Atomic"));
        assert!(prompt.contains("Keep each memory atomic"));
        assert!(prompt.contains("academic paper"));
        assert!(prompt.contains("Guidelines for Atomic:"));
        assert!(prompt.contains("Take the initiative"));
        assert!(get_tools(true).iter().any(|tool| tool.name == "file_memory"));
        assert!(!get_tools(false).iter().any(|tool| tool.name == "file_memory"));
        assert!(get_tools(true).iter().any(|tool| tool.name == "delete_memory"));
        assert!(!get_tools(false).iter().any(|tool| tool.name == "delete_memory"));
        assert!(!prompt.contains("helpful AI assistant"));
    }

    #[test]
    fn edit_snapshot_parameters_are_integrated_only() {
        for integrated in [false, true] {
            let edit = get_tools(integrated).into_iter().find(|tool| tool.name == "edit_atom").unwrap();
            assert_eq!(edit.parameters["required"], if integrated { json!(["atom_id"]) } else { json!(["atom_id", "edits"]) });
            assert_eq!(edit.parameters["properties"].get("day").is_some(), integrated);
            assert_eq!(edit.parameters["properties"].get("memory_type").is_some(), integrated);
            assert_eq!(edit.parameters["properties"].get("source_role").is_some(), integrated);
            assert!(edit.parameters["properties"].get("summaries_revision").is_none());
            for field in ["updated_at", "dossier_version", "source_entity_id"] {
                assert_eq!(edit.parameters["properties"].get(field).is_some(), integrated);
                if integrated {
                    assert_eq!(edit.parameters["properties"][field]["type"], "string");
                }
            }
        }
    }

    #[tokio::test]
    async fn source_edit_receipt_exposes_only_entity_ids_and_preserves_explicit_null() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{body_json, method, path}};
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("sources.db")).unwrap();
        let server = MockServer::start().await;
        let config = MemuToolConfig { base_url: server.uri(), user_id: "TestOwner".into(), soul_id: "TestSoul".into() };
        scoped_m42_lookup().respond_with(ResponseTemplate::new(200).set_body_json(m42_snapshot()))
            .expect(3).mount(&server).await;
        let mut session = ChatToolSession::new(core.storage.clone(), "test".into(), vec![], HashMap::new(),
            Some(config), None, None, None, Arc::new(|_| {}));
        let typo = session.execute("typo", "edit_atom", json!({
            "atom_id":"[M42]", "updated_at":M42_UPDATED_AT, "source_role":"peer", "speaker_id":"entity:guide"
        })).await.unwrap();
        assert!(typo.is_error && typo.content.contains("speaker_id"));
        assert!(server.received_requests().await.unwrap().is_empty());
        for (case, role, id, label, entity_id) in [
            ("named", Some("peer"), Some("entity:guide"), Some("Guide"), Some("entity:guide")),
            ("soul", Some("soul"), Some("soul:testsoul"), Some("TestSoul"), None),
            ("clear", None, None, None, None),
        ] {
            let mut args = json!({"atom_id":"[M42]", "updated_at":M42_UPDATED_AT, "source_role":role});
            let mut patch = json!({"displayed_summary":"Owner saved text", "edited_by":"atomic:agent", "source_role":role});
            if let Some(id) = entity_id {
                args["source_entity_id"] = json!(id);
                patch["source_entity_id"] = json!(id);
            }
            Mock::given(method("PATCH")).and(path(format!("/memory/{M42_ID}"))).and(body_json(patch))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "id":M42_ID, "summary":"Owner saved text", "updated_at":"2026-01-02T12:00:00Z",
                    "source_role":role, "speaker_id":id, "speaker_label":label
                }))).expect(1).mount(&server).await;
            let reply = session.execute(case, "edit_atom", args).await.unwrap();
            assert!(!reply.is_error, "{}", reply.content);
            let result: serde_json::Value = serde_json::from_str(&reply.content).unwrap();
            assert_eq!(result["source"]["source_role"], json!(role));
            assert_eq!(result["source"]["speaker_label"], json!(label));
            assert_eq!(result["source"].get("source_entity_id"), entity_id.map(|id| json!(id)).as_ref());
            assert!(result["source"].get("speaker_id").is_none());
            assert_eq!(result["updated_at"], "2026-01-02T12:00:00Z");
        }
    }

    #[tokio::test]
    async fn memory_metadata_edit_reports_type_and_date_citations_without_a_wording_change() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{body_json, method, path}};
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("dates.db")).unwrap();
        let server = MockServer::start().await;
        let config = MemuToolConfig { base_url: server.uri(), user_id: "TestOwner".into(), soul_id: "TestSoul".into() };
        scoped_m42_lookup().respond_with(ResponseTemplate::new(200).set_body_json(m42_snapshot()))
            .expect(1).mount(&server).await;
        Mock::given(method("PATCH")).and(path(format!("/memory/{M42_ID}")))
            .and(body_json(json!({"displayed_summary":"Owner saved text", "day":"2024-02-29",
                "memory_type":"knowledge", "edited_by":"atomic:agent"})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": M42_ID, "summary":"Owner saved text", "updated_at":"2026-01-02T12:00:00Z",
                "memory_type":"knowledge", "happened_at":"2024-02-29T00:00:00+12:00", "dossier_usages":[
                    {"id":"category:c1", "name":"Harbor", "cited":true},
                    {"id":"category:c2", "name":"Travel", "cited":false}]
            }))).expect(1).mount(&server).await;
        let mut session = ChatToolSession::new(core.storage.clone(), "test".into(), vec![], HashMap::new(),
            Some(config), None, None, None, Arc::new(|event| {
                if let ChatEvent::MemuCommitted { change: MemuCommittedChange::Updated { previous_summary, .. }, .. } = event {
                    assert!(previous_summary.is_none());
                }
            }));
        let reply = session.execute("date", "edit_atom", json!({
            "atom_id":"[M42]", "updated_at":M42_UPDATED_AT, "day":"2024-02-29", "memory_type":"knowledge"
        })).await.unwrap();
        assert!(!reply.is_error, "{}", reply.content);
        let result: serde_json::Value = serde_json::from_str(&reply.content).unwrap();
        assert_eq!(result["day"], "2024-02-29");
        assert_eq!(result["memory_type"], "knowledge");
        assert_eq!(result["updated_at"], "2026-01-02T12:00:00Z");
        assert_eq!(result["citing_dossiers"], json!(["Harbor (category:c1)"]));
        assert_eq!(result["filed_not_cited"], json!(["Travel (category:c2)"]));
        assert!(result["reminder"].is_string());
    }

    #[tokio::test]
    async fn memu_edit_checks_read_snapshot_and_returns_saved_dossier_prose() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{body_json, method, path}};

        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("edit-snapshot.db")).unwrap();
        let server = MockServer::start().await;
        let config = MemuToolConfig {
            base_url: server.uri(),
            user_id: "TestOwner".into(),
            soul_id: "TestSoul".into(),
        };
        scoped_m42_lookup()
            .respond_with(ResponseTemplate::new(200).set_body_json(m42_snapshot()))
            .expect(2).mount(&server).await;
        Mock::given(method("PATCH")).and(path(format!("/memory/{M42_ID}")))
            .respond_with(ResponseTemplate::new(409)).expect(0).mount(&server).await;
        Mock::given(method("GET")).and(path("/memory/category:c1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id":"category:c1", "kind":"category", "summary":"Owner saved text",
                "label":"Field notes", "summaries_revision":200, "updated_at":C1_UPDATED_AT,
                "members":[
                    {"id":"memory:m1","memory_ref":"[M42]","status":"Active","cited":true,"summary":"Filed text"},
                    {"id":"memory:m2","memory_ref":null,"status":"Inactive","cited":false,"summary":"Older text"}
                ]
            }))).expect(5).mount(&server).await;
        let saved = json!({"id":"category:c1", "summary":"## unlabeled\nNew prose",
            "updated_at":"2026-01-01T00:00:03+00:00", "summaries_revision":201, "pending":true});
        Mock::given(method("PATCH")).and(path("/category/category:c1"))
            .and(body_json(json!({"summary":"New prose", "dossier_version":C1_VERSION, "edited_by":"atomic:agent"})))
            .respond_with(ResponseTemplate::new(200).set_body_json(saved.clone()))
            .expect(1).mount(&server).await;

        let events = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&events);
        let on_event: ChatEventCallback = Arc::new(move |event| {
            if let ChatEvent::MemuCommitted { change: MemuCommittedChange::Updated { node, .. }, .. } = event {
                observed.lock().unwrap().push(node);
            }
        });
        let edit = async |args: &serde_json::Value| {
            execute_edit_atom(&core.storage, args, None, None, Arc::new(|_| {}), Some(&config), &on_event).await
        };
        let edits = json!([{"operation":"replace_all", "content":"New prose"}]);
        let mut memory = json!({"atom_id":"[M42]", "edits":edits});
        assert!(matches!(edit(&memory).await, Err(EditAtomError::Failed(e)) if e.contains("updated_at")));
        memory["updated_at"] = json!("2026-01-01T00:00:01Z");
        assert!(matches!(edit(&memory).await, Err(EditAtomError::Failed(e)) if e.contains("updated_at")));
        assert!(server.received_requests().await.unwrap().iter().all(|request| request.method.as_str() == "GET"));
        let mut dossier = json!({"atom_id":"category:c1", "edits":edits});
        assert!(matches!(edit(&dossier).await, Err(EditAtomError::Failed(e)) if e.contains("dossier_version")));
        dossier["dossier_version"] = json!("category:c1@2026-01-01T00:00:01Z");
        assert!(matches!(edit(&dossier).await, Err(EditAtomError::Failed(e)) if e.contains("dossier_version")));
        dossier["dossier_version"] = json!(format!("category:c2@{C1_UPDATED_AT}"));
        assert!(matches!(edit(&dossier).await, Err(EditAtomError::Failed(e)) if e.contains("dossier_version")));
        assert!(server.received_requests().await.unwrap().iter().all(|request| request.method.as_str() == "GET"));

        let (_, members, _, _) = execute_get_atom(&core.storage, "category:c1", 8, 3, &[], Some(&config))
            .await.unwrap().unwrap();
        assert!(members.contains("Call get_atom again with offset=11"));
        assert!(members.contains("[M42] | Active | cited\nFiled text"));
        assert!(!members.contains("memory:m1"));
        assert!(members.contains("memory:m2 | Inactive | not cited"));
        assert!(!members.contains("Older text"));

        dossier["dossier_version"] = json!(C1_VERSION);
        let result = edit(&dossier).await.unwrap().unwrap();
        assert_eq!(result.atom.atom.snippet, "## unlabeled\nNew prose");
        assert_eq!(*events.lock().unwrap(), vec![saved]);
        server.verify().await;
    }

    #[test]
    fn memu_node_to_atom_uses_stable_category_ids() {
        let node = MemuNode {
            id: "memory:m1".to_string(),
            kind: "memory".to_string(),
            label: "Memory".to_string(),
            summary: "Summary".to_string(),
            memory_ref: Some(42),
            historical: true,
            successor_ids: vec!["memory:newer".into()],
            successor_refs: HashMap::from([("memory:newer".into(), "[M43]".into())]),
            memory_links: vec![],
            dossier_usages: vec![MemuDossierUsage {
                id: "category:c2".to_string(),
                name: "Sketches".to_string(),
                cited: true,
            }],
            members: vec![],
            memory_type: Some("episode".to_string()),
            source_role: Some("peer".into()),
            speaker_label: Some("Fictional guest".into()),
            speaker_id: Some("entity:guest".into()),
            happened_at: None,
            created_at: None,
            updated_at: Some("2026-01-01T00:00:01+00:00".to_string()),
            category_ids: vec!["c1".to_string()],
            category_names: vec!["Core".to_string()],
            entity_ids: vec!["entity:e1".into()],
            entity_names: vec!["Paper Harbor".into()],
            ignored_entity_mentions: vec![EntityMention {id:"entity:e2".into(), name:"Old Dock".into()}],
            score: None,
        };
        let rendered = render_memu_node(&node);
        assert!(rendered.contains("Memory: [M42]"));
        assert!(!rendered.contains("memory:m1"));
        assert!(rendered.contains("Older version (read-only)"));
        assert!(rendered.contains("source_role: peer"));
        assert!(rendered.contains("speaker: Fictional guest"));
        assert!(rendered.contains("source_entity_id: entity:guest"));
        assert!(!rendered.contains("speaker_id:"));
        assert_eq!(source_entity_id(Some("user:reader")), None);
        assert_eq!(source_entity_id(Some("soul:companion")), None);
        assert!(rendered.contains("get_atom: [M43]"));
        assert!(rendered.contains("Cited in: Sketches (category:c2)"));
        assert!(rendered.contains("Mentions: Paper Harbor (entity:e1)"));
        assert!(rendered.contains("Ignored mention: Old Dock (entity:e2)"));
        assert!(rendered.contains("updated_at: 2026-01-01T00:00:01+00:00"));
        let atom = memu_node_to_atom(node);

        assert_eq!(atom.tags[0].id, "category:c1");
        assert_eq!(atom.tags[0].name, "Core");
    }

    #[tokio::test]
    async fn filing_identifies_the_uncited_member_in_the_saved_dossier() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{method, path}};
        let server = MockServer::start().await;
        let config = MemuToolConfig { base_url: server.uri(), user_id: "TestOwner".into(), soul_id: "TestSoul".into() };
        scoped_m42_lookup().respond_with(ResponseTemplate::new(200).set_body_json(m42_snapshot()))
            .expect(1).mount(&server).await;
        Mock::given(method("PUT")).and(path(format!("/category/category:c1/memory/{M42_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id":"category:c1","label":"Harbor","updated_at":M42_UPDATED_AT,
                "members":[{"id":"memory:other","cited":true},{"id":M42_ID,"cited":false}]
            }))).expect(1).mount(&server).await;
        let callback: ChatEventCallback = Arc::new(|_| {});
        let reply = execute_file_memory(&json!({
            "atom_id":"[M42]","category_id":"category:c1","dossier_version":C1_VERSION
        }), &config, &callback).await.unwrap();
        assert!(reply.contains("Filed in (not cited): Harbor (category:c1)"));
        assert!(reply.contains(DOSSIER_REMINDER));
    }

    #[tokio::test]
    async fn memory_links_use_scoped_refs_and_replay_only_the_original_call() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{body_json, method, path, query_param}};
        const TOOL: &str = "set_memory_link";
        assert!(!get_tools(false).iter().any(|tool| tool.name == TOOL));
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("memory-links.db")).unwrap();
        let conv = core.create_conversation(&[], None, Some(("TestOwner", "TestSoul"))).await.unwrap();
        let cid = &conv.conversation.id;
        let msg = core.save_message(cid, "user", "Review the harbor memories").await.unwrap();
        let server = MockServer::start().await;
        let config = MemuToolConfig { base_url: server.uri(), user_id: "TestOwner".into(), soul_id: "TestSoul".into() };
        let (tx, rx) = std::sync::mpsc::channel();
        let observe = move |event| {
            if let ChatEvent::MemuCommitted { change, user_id, soul_id } = event {
                assert_eq!((user_id.as_str(), soul_id.as_str()), ("TestOwner", "TestSoul"));
                tx.send(change).unwrap();
            }
        };
        let mut session = core.chat_tool_session(cid, &msg.id, HashMap::new(), config.clone(), None, None,
            observe.clone()).await.unwrap();
        let args = |action: &str, relation: &str| json!({
            "action":action, "relation":relation, "from":"[M42]", "to":"[M43]"
        });
        let add = args("add", "evolved_into");
        for (key, value) in [
            ("from", json!("memory:42")), ("to", json!(43)), ("to", json!("[M42]")),
            ("action", json!("replace")), ("relation", json!("superseded_by")),
            ("relation", json!("merged_into")), ("updated_at", json!(M42_UPDATED_AT)),
        ] {
            let mut invalid = add.clone();
            invalid[key] = value;
            let id = format!("bad-{key}-{}", invalid[key]);
            assert!(session.execute(&id, TOOL, invalid).await.unwrap().is_error);
        }
        assert!(server.received_requests().await.unwrap().is_empty());
        let mut snapshot = m42_snapshot();
        snapshot["memory_links"] = json!([
            {"from":42,"relation":"evolved_into","to":43,"day":"2026-06-18"},
            {"from":42,"relation":"evolved_into","to":44,"day":null},
            {"from":41,"relation":"evokes","to":42,"day":"2026-06-15"}
        ]);
        scoped_m42_lookup().and(query_param("include_ignored_mentions", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_json(snapshot))
            .expect(1).mount(&server).await;
        let read = session.execute("read", "get_atom", json!({"atom_id":"[M42]"})).await.unwrap();
        assert!(read.content.contains("[M42] evolved_into [M43] (2026-06-18)"));
        assert!(read.content.contains("[M42] evolved_into [M44] (day unknown)"));
        assert!(read.content.contains("[M41] evokes [M42] (2026-06-15)"));
        assert!(!read.content.contains("Similar"));
        let post = || Mock::given(method("POST")).and(path("/integration/atomic/memory-links"))
            .and(query_param("user_id","TestOwner")).and(query_param("soul_id","TestSoul"));
        for relation in MEMORY_LINK_RELATIONS {
            let (from, to) = if matches!(relation, "parallels" | "conflicts_with") { (43, 42) } else { (42, 43) };
            for action in ["add", "remove"] {
                let repeated = relation == "evolved_into" && action == "add";
                let usages = if relation == "evolved_into" {
                    json!([{"name":"Harbor","id":"category:h","cited":true},
                           {"name":"Routes","id":"category:r","cited":false}])
                } else {
                    json!([])
                };
                post().and(body_json(json!({"action":action,"relation":relation,"from":42,"to":43})))
                    .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                        "from":from,"relation":relation,"to":to,"changed":true,
                        "dossier_usages":usages
                    }))).expect(if repeated { 2 } else { 1 }).mount(&server).await;
                let id = format!("{action}-{relation}");
                let reply = session.execute(&id, TOOL, args(action, relation)).await.unwrap();
                assert!(!reply.is_error, "{}", reply.content);
                let receipt: serde_json::Value = serde_json::from_str(&reply.content).unwrap();
                assert_eq!(receipt["from"], format!("[M{from}]"));
                assert_eq!(receipt["to"], format!("[M{to}]"));
                assert_eq!(receipt["changed"], true);
                if relation == "evolved_into" {
                    assert_eq!(receipt["citing_dossiers"], json!(["Harbor (category:h)"]));
                    assert_eq!(receipt["filed_not_cited"], json!(["Routes (category:r)"]));
                    assert_eq!(receipt["reminder"], DOSSIER_REMINDER);
                } else {
                    assert!(receipt.get("reminder").is_none());
                }
                assert!(matches!(rx.try_recv().unwrap(), MemuCommittedChange::MemoryLinkChanged {
                    from: a, relation: r, to: b, action: verb,
                } if a == from && b == to && r == relation && verb == action));
            }
        }
        drop(session);
        let mut resumed = core.chat_tool_session(cid, &msg.id, HashMap::new(), config, None, None, observe).await.unwrap();
        let replay = resumed.execute("add-evolved_into", TOOL, add.clone()).await.unwrap();
        assert!(!replay.is_error && rx.try_recv().is_err());
        assert!(!resumed.execute("fresh-add", TOOL, add.clone()).await.unwrap().is_error);
        assert!(rx.try_recv().is_ok());
        for (target, status) in [(44, 200), (45, 409), (46, 500)] {
            post().and(body_json(json!({"action":"add","relation":"evolved_into","from":42,"to":target})))
                .respond_with(ResponseTemplate::new(status).set_body_json(json!({
                    "from":42,"relation":"evolved_into","to":target,"changed":false,"dossier_usages":[]
                }))).expect(1).mount(&server).await;
            let mut request = add.clone();
            request["to"] = json!(format!("[M{target}]"));
            let reply = resumed.execute(&format!("add-{target}"), TOOL, request).await;
            match status {
                200 => assert!(reply.unwrap().content.contains("\"changed\":false")),
                409 => assert!(reply.unwrap().is_error),
                _ => assert!(reply.err().unwrap().contains("unknown")),
            }
        }
        assert!(resumed.execute("blocked", TOOL, add).await.is_err());
        assert!(rx.try_recv().is_err());
        assert!(resumed.finish().tool_calls.last().unwrap().outcome_unknown());
        let conversation = core.get_conversation(cid).await.unwrap().unwrap();
        let recap = recap_messages(&conversation, "close-out");
        let digest = recap.last().unwrap().content.as_deref().unwrap();
        assert!(digest.contains("\"changed\":false") && digest.contains("\"relation\":\"evolved_into\""));
        assert!(!digest.contains(DOSSIER_REMINDER) && !digest.contains("category:h"));
        let actions: Vec<serde_json::Value> = serde_json::from_str(digest.rsplit_once('\n').unwrap().1).unwrap();
        for target in ["[M45]", "[M46]"] {
            let failed = actions.iter().find(|row| row["input"]["to"] == target).unwrap();
            assert_eq!(failed["input"], json!({"action":"add","relation":"evolved_into","from":"[M42]","to":target}));
            assert_eq!(failed["status"], "failed");
            if target == "[M45]" {
                assert!(failed["outcome"].as_str().unwrap().contains("409"));
            } else {
                assert_eq!(failed["outcome"], "unknown");
            }
        }
        server.verify().await;
    }

    #[tokio::test]
    async fn chat_entity_merge_previews_and_checkpoints_the_apply_outcome() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{body_json, method, path, query_param}};
        assert!(!get_tools(false).iter().any(|tool| tool.name == "merge_entities"));
        for status in [200, 409, 500] {
            let dir = TempDir::new().unwrap();
            let core = AtomicCore::open_or_create(dir.path().join("merge-entities.db")).unwrap();
            let conv = core.create_conversation(&[], None, Some(("TestOwner", "TestSoul"))).await.unwrap();
            let cid = &conv.conversation.id;
            let msg = core.save_message(cid, "user", "Merge the duplicate vessel into the keeper").await.unwrap();
            let server = MockServer::start().await;
            let config = MemuToolConfig { base_url: server.uri(), user_id: "TestOwner".into(), soul_id: "TestSoul".into() };
            let scoped = |verb, url: &str| Mock::given(method(verb)).and(path(url))
                .and(query_param("user_id", "TestOwner")).and(query_param("soul_id", "TestSoul"));
            let conflict = "Ignore states differ";
            let conflicts = if status == 409 { vec![conflict] } else { vec![] };
            let impact = json!({"memory_count":1,"category_titles":["Vessels"],"current_triple_count":2,
                "historical_triple_count":3,"speaker_memory_count":4,"aliases":["Drifter"],"source_refs":[]});
            let committed = Arc::new(AtomicBool::new(false));
            let merged = Arc::clone(&committed);
            let preview = json!({
                "canonical":{"id":"keeper","atom_id":"entity:keeper","name":"Drift","entity_type":"vessel",
                    "linked_memory_count":2,"memories":[{"summary":"Do not echo full memory text."}]},
                "duplicate":{"id":"copy","atom_id":"entity:copy","name":"Drifter","entity_type":"boat",
                    "linked_memory_count":1},
                "impact":impact,"conflicts":conflicts,"warnings":["Name or alias also belongs to North Wind"],
                "can_merge":status != 409
            });
            scoped("GET", "/integration/atomic/entities/keeper/merge-preview")
                .and(query_param("duplicate_entity_id", "copy"))
                .respond_with(move |_: &wiremock::Request| {
                    if merged.load(Ordering::Relaxed) {
                        ResponseTemplate::new(404)
                    } else {
                        ResponseTemplate::new(200).set_body_json(preview.clone())
                    }
                }).expect(if status == 500 { 1 } else { 2 }).mount(&server).await;
            let reply = match status {
                409 => ResponseTemplate::new(status).set_body_json(json!({"detail":{"conflicts":conflicts}})),
                _ => ResponseTemplate::new(status),
            };
            scoped("POST", "/integration/atomic/entities/keeper/merge")
                .and(body_json(json!({"duplicate_entity_id":"copy"})))
                .respond_with(move |_: &wiremock::Request| {
                    committed.store(status == 200, Ordering::Relaxed);
                    reply.clone()
                })
                .expect(1).mount(&server).await;

            let (tx, rx) = std::sync::mpsc::channel();
            let observe = move |event| {
                if let ChatEvent::MemuCommitted { .. } = &event { tx.send(event).unwrap(); }
            };
            let mut session = core.chat_tool_session(cid, &msg.id, HashMap::new(), config.clone(), None, None, observe.clone())
                .await.unwrap();
            for (i, invalid) in [
                json!({"keep_id":"keeper","duplicate_id":"entity:copy","action":"apply"}),
                json!({"keep_id":"entity:keeper","duplicate_id":"entity:keeper","action":"apply"}),
                json!({"keep_id":"entity:keeper","duplicate_id":"entity:copy","action":null}),
            ].into_iter().enumerate() {
                assert!(session.execute(&format!("invalid-{i}"), "merge_entities", invalid).await.unwrap().is_error);
            }
            assert!(server.received_requests().await.unwrap().is_empty());
            let pair = json!({"keep_id":"entity:keeper","duplicate_id":"entity:copy"});
            let preview = session.execute("preview", "merge_entities", pair.clone()).await.unwrap();
            assert!(!preview.is_error);
            let (heading, details) = preview.content.split_once('\n').unwrap();
            assert_eq!(heading, "Merge preview only. No changes made.");
            let details: serde_json::Value = serde_json::from_str(details).unwrap();
            assert_eq!(details["canonical"], json!({"atom_id":"entity:keeper","name":"Drift",
                "entity_type":"vessel","linked_memory_count":2}));
            assert_eq!(details["duplicate"], json!({"atom_id":"entity:copy","name":"Drifter",
                "entity_type":"boat","linked_memory_count":1}));
            assert_eq!(details["impact"], impact);
            assert_eq!(details["conflicts"], json!(conflicts));
            assert_eq!(details["can_merge"], status != 409);
            assert_eq!(details["warnings"], json!(["Name or alias also belongs to North Wind"]));
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].method.as_str(), "GET");
            assert!(rx.try_recv().is_err());

            let mut apply = pair.clone();
            apply["action"] = json!("apply");
            let result = session.execute("apply", "merge_entities", apply.clone()).await;
            if status == 500 {
                assert!(result.err().unwrap().contains("outcome is unknown"));
                let blocked = session.execute("apply-again", "merge_entities", apply.clone()).await;
                assert!(blocked.err().unwrap().contains("outcome is unknown"));
            } else {
                let result = result.unwrap();
                if status == 200 {
                    assert!(!result.is_error && result.content == "Merged entity:copy into entity:keeper.");
                    assert!(matches!(rx.try_recv().unwrap(), ChatEvent::MemuCommitted {
                        change: MemuCommittedChange::EntityMerged { keep_id, duplicate_id }, user_id, soul_id,
                    } if keep_id == "keeper" && duplicate_id == "copy" && user_id == "TestOwner" && soul_id == "TestSoul"));
                } else {
                    assert!(result.is_error && result.content.contains(conflict));
                }
            }
            assert!(rx.try_recv().is_err());
            drop(session);
            let saved = core.saved_chat_tool_records(cid, &msg.id, config.clone()).await.unwrap();
            let saved_apply = saved.tool_calls.iter().find(|call| call.id == "apply").unwrap();
            assert_eq!(saved_apply.status, if status == 200 { "complete" } else { "failed" });
            assert_eq!(saved_apply.outcome_unknown(), status == 500);

            let resumed = core.chat_tool_session(cid, &msg.id, HashMap::new(), config, None, None, observe).await;
            if status == 500 {
                assert!(resumed.err().unwrap().to_string().contains("outcome is unknown"));
            } else {
                let mut resumed = resumed.unwrap();
                let preview = resumed.execute("retry-preview", "merge_entities", pair).await.unwrap();
                assert_eq!(preview.is_error, status == 200);
                if status == 200 { assert!(preview.content.contains("404")); }
                if status == 200 {
                    // The regenerated ID claims the receipt before the exact ID reuses it.
                    for id in ["retry-apply", "apply"] {
                        let replay = resumed.execute(id, "merge_entities", apply.clone()).await.unwrap();
                        assert!(!replay.is_error);
                        assert_eq!(replay.content, saved_tool_output(saved_apply).unwrap());
                        assert_eq!(server.received_requests().await.unwrap().len(), 3, "{id} sent another request");
                    }
                }
            }
            assert!(rx.try_recv().is_err());
            assert_eq!(server.received_requests().await.unwrap().len(), if status == 500 { 2 } else { 3 });
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn chat_entity_retry_replays_creations_once_and_applies_fresh_mentions() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{body_json, method, path, query_param}};
        let server = MockServer::start().await;
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("curation.db")).unwrap();
        let conv = core.create_conversation(&[], None, Some(("TestOwner", "TestSoul"))).await.unwrap();
        let cid = &conv.conversation.id;
        let msg = core.save_message(cid, "user", "Correct the mentioned vessel").await.unwrap();
        let scope = MemuToolConfig { base_url: server.uri(), user_id: "TestOwner".into(), soul_id: "TestSoul".into() };
        let scoped = |verb, url: &str| Mock::given(method(verb)).and(path(url))
            .and(query_param("user_id","TestOwner")).and(query_param("soul_id","TestSoul"));
        let args = json!({"name":"Drift","entity_type":"vessel"});
        let attempts = AtomicUsize::new(0);
        scoped("POST","/integration/atomic/entities").and(body_json(args.clone()))
            .respond_with(move |_: &wiremock::Request| {
                let id = match attempts.fetch_add(1, Ordering::Relaxed) {
                    0 => "e1",
                    1 => "e2",
                    2 => return ResponseTemplate::new(409),
                    _ => "e3",
                };
                ResponseTemplate::new(200).set_body_json(json!({"id":id,"atom_id":format!("entity:{id}")}))
            })
            .expect(4).mount(&server).await;
        scoped_m42_lookup().respond_with(ResponseTemplate::new(200).set_body_json(m42_snapshot())).expect(4).mount(&server).await;
        let linked = Arc::new(AtomicBool::new(false));
        let url = format!("/integration/atomic/memories/{}/entities/e1", M42_ID.strip_prefix("memory:").unwrap());
        for (verb, attached) in [("PUT", true), ("DELETE", false)] {
            let linked = Arc::clone(&linked);
            scoped(verb, &url).respond_with(move |_: &wiremock::Request| {
                linked.store(attached, Ordering::Relaxed);
                ResponseTemplate::new(200).set_body_json(m42_snapshot())
            }).expect(2).mount(&server).await;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let observe = move |event| {
            if let ChatEvent::MemuCommitted { change, .. } = event { tx.send(change).unwrap(); }
        };
        let mut session = core.chat_tool_session(cid, &msg.id, HashMap::new(), scope.clone(), None, None, observe.clone())
            .await.unwrap();
        for (call, id) in [("create-1", "e1"), ("create-2", "e2")] {
            let created = session.execute(call, "create_entity", args.clone()).await.unwrap();
            assert_eq!(created.content, format!("Created entity:{id}"));
            assert!(matches!(rx.try_recv().unwrap(), MemuCommittedChange::EntityCreated {entity} if entity["id"] == id));
        }
        assert!(session.execute("create-conflict", "create_entity", args.clone()).await.unwrap().is_error);
        let mention = |action| json!({"action":action,"atom_id":"[M42]","entity_id":"entity:e1"});
        for action in ["attach","detach"] {
            assert!(!session.execute(action, "set_entity_mention", mention(action)).await.unwrap().is_error);
            assert!(matches!(rx.try_recv().unwrap(), MemuCommittedChange::MentionChanged { node } if node["id"] == M42_ID));
        }
        assert!(session.execute("bad", "set_entity_mention", mention("misspelled")).await.unwrap().is_error);
        assert!(!linked.load(Ordering::Relaxed));
        drop(session);
        let mut resumed = core.chat_tool_session(cid, &msg.id, HashMap::new(), scope, None, None, observe).await.unwrap();
        assert!(resumed.execute("create-conflict", "create_entity", args.clone()).await.is_err());
        for (call, id) in [("retry-1", "e1"), ("retry-1", "e1"), ("retry-2", "e2"), ("create-2", "e2")] {
            let replay = resumed.execute(call, "create_entity", args.clone()).await.unwrap();
            assert!(!replay.is_error);
            assert_eq!(replay.content, format!("Created entity:{id}"));
        }
        let conflict = resumed.execute("retry-1", "create_entity", json!({"name":"Other"})).await;
        assert!(conflict.err().unwrap().contains("different request"));
        assert!(rx.try_recv().is_err());
        let created = resumed.execute("create-3", "create_entity", args).await.unwrap();
        assert_eq!(created.content, "Created entity:e3");
        assert!(matches!(rx.try_recv().unwrap(), MemuCommittedChange::EntityCreated {entity} if entity["id"] == "e3"));
        for (call, action, attached) in [("retry-attach", "attach", true), ("retry-detach", "detach", false)] {
            assert!(!resumed.execute(call, "set_entity_mention", mention(action)).await.unwrap().is_error);
            assert_eq!(linked.load(Ordering::Relaxed), attached);
            assert!(matches!(rx.try_recv().unwrap(), MemuCommittedChange::MentionChanged { node } if node["id"] == M42_ID));
            assert!(resumed.execute(action, "set_entity_mention", mention(action)).await.is_err());
        }
        let records = resumed.finish();
        assert_eq!(records.tool_calls.len(), 9);
        assert!(!records.tool_calls.iter().any(|call| matches!(call.id.as_str(), "retry-1" | "retry-2")));
        server.verify().await;
    }

    #[tokio::test]
    async fn entity_search_returns_scoped_namesakes_and_aliases_without_picking_one() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{method, path, query_param}};
        assert!(!get_tools(false).iter().any(|t| t.name == "search_entities"));
        let server = MockServer::start().await;
        let entity = |id, name, kind, aliases, ignored| json!({
            "atom_id":id, "name":name, "entity_type":kind, "ignored":ignored, "properties":{"aliases":aliases}
        });
        Mock::given(method("GET")).and(path("/integration/atomic/entities"))
            .and(query_param("user_id", "TestOwner")).and(query_param("soul_id", "TestSoul"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"entities":(1..=9)
                .map(|n| entity(format!("entity:e{n}"), "Drift", if n == 2 {"place"} else {"vessel"},
                    if n == 1 {vec!["North Wind"]} else {vec![]}, n == 3)).collect::<Vec<_>>()
            }))).expect(4).mount(&server).await;
        Mock::given(method("GET")).and(path("/integration/atomic/entities/e9"))
            .and(query_param("user_id","TestOwner")).and(query_param("soul_id","TestSoul"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "atom_id":"entity:e9","name":"Drift","entity_type":"vessel","ignored":false,
                "is_relationship":true,"properties":{"relationship":"The lighthouse tender I crewed."},
                "memories":[{"id":"memory:m1","memory_ref":"[M42]","summary":"Drift carried the telescope."}]
            }))).expect(1).mount(&server).await;
        let dir = TempDir::new().unwrap();
        let core = AtomicCore::open_or_create(dir.path().join("entities.db")).unwrap();
        let config = MemuToolConfig { base_url: server.uri(), user_id:"TestOwner".into(), soul_id:"TestSoul".into() };
        let mut session = ChatToolSession::new(core.storage.clone(), "test".into(), vec![], HashMap::new(),
            Some(config), None, None, None, Arc::new(|_| {}));
        let both = session.execute("names", "search_entities", json!({"query":"  dRiFt "})).await.unwrap();
        assert!(!both.is_error && both.content.contains("Drift (vessel)") && both.content.contains("Drift (place)"));
        assert!(both.content.contains("ignored by owner (entity:e3)") && both.content.contains("use offset 8"));
        assert!(!both.content.contains("entity:e9"));
        let page = session.execute("next", "search_entities", json!({"query":"Drift","offset":8})).await.unwrap();
        assert!(page.content.contains("entity:e9") && !page.content.contains("entity:e1"));
        let exact = session.execute("read-e9","get_atom",json!({"atom_id":"entity:e9"})).await.unwrap();
        assert!(exact.content.contains("[M42]: Drift carried the telescope."));
        assert!(exact.content.contains("Owner-declared relationship: The lighthouse tender I crewed."));
        let alias = session.execute("alias", "search_entities", json!({"query":"north wind"})).await.unwrap();
        assert!(alias.content.contains("entity:e1") && !alias.content.contains("entity:e2"));
        let none = session.execute("none", "search_entities", json!({"query":"Lighthouse"})).await.unwrap();
        assert!(!none.is_error && none.content == "No matching entities.");
        let blank = session.execute("blank", "search_entities", json!({"query":"  "})).await.unwrap();
        assert!(blank.is_error);
    }

    #[test]
    fn memu_id_prefixes_include_entities() {
        assert!(is_memu_id("memory:m1"));
        assert!(is_memu_id("category:c1"));
        assert!(is_memu_id("entity:e1"));
        assert!(!is_memu_id("local-atom"));
    }

    #[test]
    fn default_system_prompt_is_unchanged_without_memu() {
        let prompt = get_system_prompt("You have access to ALL atoms.", None);

        assert!(prompt.contains("You are a helpful AI assistant"));
        assert!(prompt.contains("Guidelines:"));
        assert!(!prompt.contains("Guidelines for Atomic:"));
        assert!(
            prompt
                .contains("cite the exact [N] marker shown in the tool result; never renumber it")
        );
        assert!(!prompt.contains("N is a sequential number"));
    }
}
