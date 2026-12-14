use super::SqliteStorage;
use crate::error::AtomicCoreError;
use crate::models::*;
use crate::storage::traits::*;
use async_trait::async_trait;

/// Sync helper methods for chat operations.
impl SqliteStorage {
    pub(crate) fn admit_chat_turn_sync(
        &self,
        conversation_id: &str,
        user_id: &str,
        soul_id: &str,
        backend: &AtomicChatBackend,
        request: &AtomicChatRequest,
        context_window_tokens: usize,
    ) -> StorageResult<ChatMessage> {
        let conn = self
            .db
            .conn
            .lock()
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?;
        crate::chat::admit_chat_turn(
            &conn,
            conversation_id,
            user_id,
            soul_id,
            backend,
            request,
            context_window_tokens,
        )
    }
    pub(crate) fn fail_chat_turn_sync(
        &self,
        conversation_id: &str,
        user_message_id: &str,
        error: &str,
        uncertain: bool,
        native_outcome: Option<&AtomicChatNativeOutcome>,
    ) -> StorageResult<()> {
        let conn = self
            .db
            .conn
            .lock()
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?;
        crate::chat::fail_chat_turn(&conn, conversation_id, user_message_id, error, uncertain, native_outcome)
    }
    pub(crate) fn set_chat_phase_sync(
        &self,
        conversation_id: &str,
        user_id: &str,
        soul_id: &str,
        backend: &AtomicChatBackend,
        phase: &AtomicChatTransition,
    ) -> StorageResult<()> {
        let conn = self
            .db
            .conn
            .lock()
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?;
        crate::chat::set_chat_phase(&conn, conversation_id, user_id, soul_id, backend, *phase)
    }
    pub(crate) fn set_chat_maintenance_sync(
        &self, conversation_id: &str, user_id: &str, soul_id: &str,
        expected: &AtomicChatState, maintenance: &AtomicChatMaintenance, context_tokens: Option<usize>,
    ) -> StorageResult<()> {
        let conn = self.db.conn.lock().map_err(|e| AtomicCoreError::Lock(e.to_string()))?;
        crate::chat::set_chat_maintenance(&conn, conversation_id, user_id, soul_id,
                                         expected, maintenance, context_tokens)
    }

    pub(crate) fn create_conversation_sync(
        &self,
        tag_ids: &[String],
        title: Option<&str>,
        owner: Option<(&str, &str)>,
    ) -> StorageResult<ConversationWithTags> {
        let conn = self
            .db
            .conn
            .lock()
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?;
        crate::chat::create_conversation(&conn, tag_ids, title, owner)
    }

    pub(crate) fn get_conversations_sync(
        &self,
        filter_tag_id: Option<&str>,
        limit: i32,
        offset: i32,
        owner: Option<(&str, &str)>,
    ) -> StorageResult<Vec<ConversationWithTags>> {
        let conn = self.db.read_conn()?;
        crate::chat::get_conversations(&conn, filter_tag_id, limit, offset, owner)
    }

    pub(crate) fn get_conversation_sync(
        &self,
        conversation_id: &str,
    ) -> StorageResult<Option<ConversationWithMessages>> {
        let conn = self.db.read_conn()?;
        crate::chat::get_conversation(&conn, conversation_id)
    }

    pub(crate) fn update_conversation_sync(
        &self,
        id: &str,
        title: Option<&str>,
        is_archived: Option<bool>,
    ) -> StorageResult<Conversation> {
        let conn = self
            .db
            .conn
            .lock()
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?;
        crate::chat::update_conversation(&conn, id, title, is_archived)
    }

    pub(crate) fn delete_conversation_sync(&self, id: &str) -> StorageResult<()> {
        let conn = self
            .db
            .conn
            .lock()
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?;
        conn.execute(
            "DELETE FROM chat_messages_fts WHERE conversation_id = ?1",
            [id],
        )?;
        crate::chat::delete_conversation(&conn, id)
    }

    pub(crate) fn set_conversation_scope_sync(
        &self,
        conversation_id: &str,
        tag_ids: &[String],
    ) -> StorageResult<ConversationWithTags> {
        let conn = self
            .db
            .conn
            .lock()
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?;
        crate::chat::set_conversation_scope(&conn, conversation_id, tag_ids)
    }

    pub(crate) fn add_tag_to_scope_sync(
        &self,
        conversation_id: &str,
        tag_id: &str,
    ) -> StorageResult<ConversationWithTags> {
        let conn = self
            .db
            .conn
            .lock()
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?;
        crate::chat::add_tag_to_scope(&conn, conversation_id, tag_id)
    }

    pub(crate) fn remove_tag_from_scope_sync(
        &self,
        conversation_id: &str,
        tag_id: &str,
    ) -> StorageResult<ConversationWithTags> {
        let conn = self
            .db
            .conn
            .lock()
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?;
        crate::chat::remove_tag_from_scope(&conn, conversation_id, tag_id)
    }

    pub(crate) fn save_message_sync(
        &self,
        conversation_id: &str,
        role: &str,
        content: &str,
    ) -> StorageResult<ChatMessage> {
        let conn = self
            .db
            .conn
            .lock()
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?;
        crate::chat::save_message(&conn, conversation_id, role, content)
    }

    pub(crate) fn save_chat_reply_sync(
        &self,
        conversation_id: &str,
        expected_user_message_id: Option<&str>,
        content: &str,
        tool_calls: &[ChatToolCall],
        citations: &[ChatCitation],
        citation_index: i32,
        native_outcome: Option<&AtomicChatNativeOutcome>,
    ) -> StorageResult<ChatMessage> {
        let conn = self
            .db
            .conn
            .lock()
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?;
        crate::chat::save_chat_reply(
            &conn,
            conversation_id,
            expected_user_message_id,
            content,
            tool_calls,
            citations,
            citation_index,
            native_outcome,
        )
    }

    pub(crate) fn get_scope_tag_ids_sync(
        &self,
        conversation_id: &str,
    ) -> StorageResult<Vec<String>> {
        let conn = self
            .db
            .conn
            .lock()
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?;
        crate::chat::get_scope_tag_ids(&conn, conversation_id)
    }

    pub(crate) fn get_chat_citation_index_sync(&self, conversation_id: &str) -> StorageResult<i32> {
        let conn = self.db.read_conn()?;
        Ok(conn.query_row(
            "SELECT atomic_citation_index FROM conversations WHERE id=?1",
            [conversation_id],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn save_chat_tool_state_sync(
        &self,
        conversation_id: &str,
        message_id: &str,
        tool_calls: &[ChatToolCall],
        citations: &[ChatCitation],
        citation_index: i32,
    ) -> StorageResult<()> {
        let conn = self
            .db
            .conn
            .lock()
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?;
        crate::chat::save_chat_tool_state(
            &conn,
            conversation_id,
            message_id,
            tool_calls,
            citations,
            citation_index,
        )
    }

    pub(crate) fn get_scope_description_sync(&self, tag_ids: &[String]) -> StorageResult<String> {
        let conn = self
            .db
            .conn
            .lock()
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?;
        Ok(crate::chat::get_scope_description(&conn, tag_ids))
    }
}

#[async_trait]
impl ChatStore for SqliteStorage {
    async fn admit_chat_turn(
        &self,
        conversation_id: &str,
        user_id: &str,
        soul_id: &str,
        backend: &AtomicChatBackend,
        request: &AtomicChatRequest,
        context_window_tokens: usize,
    ) -> StorageResult<ChatMessage> {
        let (storage, conversation_id, user_id, soul_id, backend, request) = (
            self.clone(),
            conversation_id.to_string(),
            user_id.to_string(),
            soul_id.to_string(),
            *backend,
            request.clone(),
        );
        tokio::task::spawn_blocking(move || {
            storage.admit_chat_turn_sync(
                &conversation_id,
                &user_id,
                &soul_id,
                &backend,
                &request,
                context_window_tokens,
            )
        })
        .await
        .map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }
    async fn fail_chat_turn(
        &self,
        conversation_id: &str,
        user_message_id: &str,
        error: &str,
        uncertain: bool,
        native_outcome: Option<&AtomicChatNativeOutcome>,
    ) -> StorageResult<()> {
        let (storage, conversation_id, user_message_id, error) = (
            self.clone(),
            conversation_id.to_string(),
            user_message_id.to_string(),
            error.to_string(),
        );
        let native_outcome = native_outcome.cloned();
        tokio::task::spawn_blocking(move || {
            storage.fail_chat_turn_sync(&conversation_id, &user_message_id, &error, uncertain, native_outcome.as_ref())
        })
        .await
        .map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }
    async fn set_chat_phase(
        &self,
        conversation_id: &str,
        user_id: &str,
        soul_id: &str,
        backend: &AtomicChatBackend,
        phase: &AtomicChatTransition,
    ) -> StorageResult<()> {
        let (storage, conversation_id, user_id, soul_id, backend, phase) = (
            self.clone(),
            conversation_id.to_string(),
            user_id.to_string(),
            soul_id.to_string(),
            *backend,
            *phase,
        );
        tokio::task::spawn_blocking(move || {
            storage.set_chat_phase_sync(&conversation_id, &user_id, &soul_id, &backend, &phase)
        })
        .await
        .map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }
    async fn set_chat_maintenance(
        &self, conversation_id: &str, user_id: &str, soul_id: &str,
        expected: &AtomicChatState, maintenance: &AtomicChatMaintenance, context_tokens: Option<usize>,
    ) -> StorageResult<()> {
        let (storage, conversation_id, user_id, soul_id, expected, maintenance) = (
            self.clone(), conversation_id.to_string(), user_id.to_string(), soul_id.to_string(),
            expected.clone(), maintenance.clone(),
        );
        tokio::task::spawn_blocking(move || storage.set_chat_maintenance_sync(
            &conversation_id, &user_id, &soul_id, &expected, &maintenance, context_tokens))
            .await.map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }

    async fn save_chat_reply(
        &self,
        conversation_id: &str,
        expected_user_message_id: Option<&str>,
        content: &str,
        tool_calls: &[ChatToolCall],
        citations: &[ChatCitation],
        citation_index: i32,
        native_outcome: Option<&AtomicChatNativeOutcome>,
    ) -> StorageResult<ChatMessage> {
        let storage = self.clone();
        let conversation_id = conversation_id.to_string();
        let expected_user_message_id = expected_user_message_id.map(str::to_string);
        let content = content.to_string();
        let tool_calls = tool_calls.to_vec();
        let citations = citations.to_vec();
        let native_outcome = native_outcome.cloned();
        tokio::task::spawn_blocking(move || {
            storage.save_chat_reply_sync(
                &conversation_id,
                expected_user_message_id.as_deref(),
                &content,
                &tool_calls,
                &citations,
                citation_index,
                native_outcome.as_ref(),
            )
        })
        .await
        .map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }

    async fn get_chat_citation_index(&self, conversation_id: &str) -> StorageResult<i32> {
        let storage = self.clone();
        let conversation_id = conversation_id.to_string();
        tokio::task::spawn_blocking(move || storage.get_chat_citation_index_sync(&conversation_id))
            .await
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }

    async fn save_chat_tool_state(
        &self,
        conversation_id: &str,
        message_id: &str,
        tool_calls: &[ChatToolCall],
        citations: &[ChatCitation],
        citation_index: i32,
    ) -> StorageResult<()> {
        let storage = self.clone();
        let conversation_id = conversation_id.to_string();
        let message_id = message_id.to_string();
        let tool_calls = tool_calls.to_vec();
        let citations = citations.to_vec();
        tokio::task::spawn_blocking(move || {
            storage.save_chat_tool_state_sync(
                &conversation_id,
                &message_id,
                &tool_calls,
                &citations,
                citation_index,
            )
        })
        .await
        .map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }
    async fn create_conversation(
        &self,
        tag_ids: &[String],
        title: Option<&str>,
        owner: Option<(&str, &str)>,
    ) -> StorageResult<ConversationWithTags> {
        let storage = self.clone();
        let tag_ids = tag_ids.to_vec();
        let title = title.map(|s| s.to_string());
        let owner = owner.map(|(user_id, soul_id)| (user_id.to_string(), soul_id.to_string()));
        tokio::task::spawn_blocking(move || {
            storage.create_conversation_sync(
                &tag_ids,
                title.as_deref(),
                owner
                    .as_ref()
                    .map(|(user_id, soul_id)| (user_id.as_str(), soul_id.as_str())),
            )
        })
        .await
        .map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }

    async fn get_conversations(
        &self,
        filter_tag_id: Option<&str>,
        limit: i32,
        offset: i32,
        owner: Option<(&str, &str)>,
    ) -> StorageResult<Vec<ConversationWithTags>> {
        let storage = self.clone();
        let filter_tag_id = filter_tag_id.map(|s| s.to_string());
        let owner = owner.map(|(user_id, soul_id)| (user_id.to_string(), soul_id.to_string()));
        tokio::task::spawn_blocking(move || {
            storage.get_conversations_sync(
                filter_tag_id.as_deref(),
                limit,
                offset,
                owner
                    .as_ref()
                    .map(|(user_id, soul_id)| (user_id.as_str(), soul_id.as_str())),
            )
        })
        .await
        .map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }

    async fn get_conversation(
        &self,
        conversation_id: &str,
    ) -> StorageResult<Option<ConversationWithMessages>> {
        let storage = self.clone();
        let conversation_id = conversation_id.to_string();
        tokio::task::spawn_blocking(move || storage.get_conversation_sync(&conversation_id))
            .await
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }

    async fn update_conversation(
        &self,
        id: &str,
        title: Option<&str>,
        is_archived: Option<bool>,
    ) -> StorageResult<Conversation> {
        let storage = self.clone();
        let id = id.to_string();
        let title = title.map(|s| s.to_string());
        tokio::task::spawn_blocking(move || {
            storage.update_conversation_sync(&id, title.as_deref(), is_archived)
        })
        .await
        .map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }

    async fn delete_conversation(&self, id: &str) -> StorageResult<()> {
        let storage = self.clone();
        let id = id.to_string();
        tokio::task::spawn_blocking(move || storage.delete_conversation_sync(&id))
            .await
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }

    async fn set_conversation_scope(
        &self,
        conversation_id: &str,
        tag_ids: &[String],
    ) -> StorageResult<ConversationWithTags> {
        let storage = self.clone();
        let conversation_id = conversation_id.to_string();
        let tag_ids = tag_ids.to_vec();
        tokio::task::spawn_blocking(move || {
            storage.set_conversation_scope_sync(&conversation_id, &tag_ids)
        })
        .await
        .map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }

    async fn add_tag_to_scope(
        &self,
        conversation_id: &str,
        tag_id: &str,
    ) -> StorageResult<ConversationWithTags> {
        let storage = self.clone();
        let conversation_id = conversation_id.to_string();
        let tag_id = tag_id.to_string();
        tokio::task::spawn_blocking(move || {
            storage.add_tag_to_scope_sync(&conversation_id, &tag_id)
        })
        .await
        .map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }

    async fn remove_tag_from_scope(
        &self,
        conversation_id: &str,
        tag_id: &str,
    ) -> StorageResult<ConversationWithTags> {
        let storage = self.clone();
        let conversation_id = conversation_id.to_string();
        let tag_id = tag_id.to_string();
        tokio::task::spawn_blocking(move || {
            storage.remove_tag_from_scope_sync(&conversation_id, &tag_id)
        })
        .await
        .map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }

    async fn save_message(
        &self,
        conversation_id: &str,
        role: &str,
        content: &str,
    ) -> StorageResult<ChatMessage> {
        let storage = self.clone();
        let conversation_id = conversation_id.to_string();
        let role = role.to_string();
        let content = content.to_string();
        tokio::task::spawn_blocking(move || {
            storage.save_message_sync(&conversation_id, &role, &content)
        })
        .await
        .map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }

    async fn get_scope_tag_ids(&self, conversation_id: &str) -> StorageResult<Vec<String>> {
        let storage = self.clone();
        let conversation_id = conversation_id.to_string();
        tokio::task::spawn_blocking(move || storage.get_scope_tag_ids_sync(&conversation_id))
            .await
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }

    async fn get_scope_description(&self, tag_ids: &[String]) -> StorageResult<String> {
        let storage = self.clone();
        let tag_ids = tag_ids.to_vec();
        tokio::task::spawn_blocking(move || storage.get_scope_description_sync(&tag_ids))
            .await
            .map_err(|e| AtomicCoreError::Lock(e.to_string()))?
    }
}
